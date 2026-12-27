// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Eric Leblond

//! Changing the code under review: Claude makes the change in a worktree at
//! the commit on screen, it is committed right after that commit, and the
//! rest of the branch is replayed on top. A conflict is resolved by Claude
//! and shown for the user to accept. `S` squashes a commit into its parent.

use std::collections::HashMap;

use git2::Oid;

use super::{App, Follow};
use crate::assistant::Request;
use crate::git::{Picked, Worktree};
use crate::prompt::{self, Known, Scope};

/// A change to the code being made, from the request to the moved branch.
pub struct FixJob {
    /// The commit the fix goes after.
    pub(super) base: Oid,
    /// Where the branch was when the fix started.
    head: Oid,
    /// Commits of the branch still to replay, oldest first.
    todo: Vec<Oid>,
    /// Old identity → new one, for the commits replayed so far.
    replayed: Vec<(Oid, Oid)>,
    worktree: Worktree,
    request: String,
    /// The assistant's conversation in the worktree, to go on with it.
    pub(super) session: Option<String>,
    /// The fix, once committed.
    fix: Option<Oid>,
    pub stage: Stage,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Stage {
    /// Claude is making the change.
    Editing,
    /// Claude changed nothing, and may have asked something: the user is to
    /// answer, or drop the fix. Nothing would be lost with it.
    Reply,
    /// Claude is resolving the conflicts of replaying this commit.
    Resolving { commit: Oid, files: Vec<String> },
    /// Claude resolved the conflicts of this commit, as this new commit;
    /// the user is to accept the resolution or drop the fix.
    Confirm { commit: Oid, resolved: Oid },
}

impl App {
    /// Whether something is going on that a fix or a squash must wait for,
    /// said in the status line. A fix waiting for an answer gives way.
    fn fix_busy(&mut self) -> bool {
        let busy = self.running.is_some() || self.fix.as_ref().is_some_and(|f| f.stage != Stage::Reply);
        if busy {
            self.status = format!("{} is busy (Esc to cancel)", self.assistant.name());
        }
        busy
    }

    /// Have Claude change the code of the commit on screen as `request`
    /// says, about `scope`.
    pub(super) fn start_fix(&mut self, scope: Scope, request: &str) {
        if self.fix_busy() {
            return;
        }
        let Some(detail) = &self.detail else { return };
        let base = self.current_oid();
        let prepared = self
            .repo
            .commits_after(base)
            .and_then(|todo| Ok((todo, self.repo.head_oid()?, self.repo.worktree_at(base)?)));
        let (todo, head, worktree) = match prepared {
            Ok(prepared) => prepared,
            Err(e) => {
                self.status = format!("cannot change this commit: {e:#}");
                return;
            }
        };
        let label = match scope {
            Scope::Commit => format!("Fix: {request}"),
            scope => format!("[{}] Fix: {request}", self.scope_label(scope)),
        };
        // The worktree gets a conversation of its own: tell it what was said.
        let said = self.session().map_or(&[][..], |s| &s.turns);
        let request_in_context = prompt::fix_request(request, said);
        let prompt = prompt::build(detail, self.diff_for(scope), scope, &request_in_context, Known::Nothing);
        let job = FixJob {
            base,
            head,
            todo,
            replayed: Vec::new(),
            request: request.to_string(),
            session: None,
            fix: None,
            stage: Stage::Editing,
            worktree,
        };
        if self.ask_in_worktree(&job, label, prompt) {
            self.fix = Some(job);
        }
    }

    /// Go on with the fix that changed nothing so far, with the user's
    /// answer, in the same conversation and worktree.
    pub(super) fn reply_to_fix(&mut self, scope: Scope, answer: &str) {
        if self.fix_busy() || !self.awaiting_reply() {
            return;
        }
        let (Some(detail), Some(mut job)) = (&self.detail, self.fix.take()) else { return };
        // The branch may have moved in the meantime.
        match self.repo.commits_after(job.base).and_then(|todo| Ok((todo, self.repo.head_oid()?))) {
            Ok((todo, head)) => (job.todo, job.head) = (todo, head),
            Err(e) => {
                self.status = format!("cannot change this commit: {e:#}");
                return;
            }
        }
        let label = match scope {
            Scope::Commit => answer.to_string(),
            scope => format!("[{}] {answer}", self.scope_label(scope)),
        };
        // Without a conversation to go on with, start again from what was said.
        let prompt = if job.session.is_some() {
            prompt::build(detail, &self.diff, scope, answer, Known::Current)
        } else {
            let said = self.session().map_or(&[][..], |s| &s.turns);
            prompt::build(detail, self.diff_for(scope), scope, &prompt::fix_request(answer, said), Known::Nothing)
        };
        job.request.push_str(&format!("\n\n{answer}"));
        job.stage = if self.ask_in_worktree(&job, label, prompt) { Stage::Editing } else { Stage::Reply };
        self.fix = Some(job);
    }

    /// Start Claude on the worktree of `job`, shown with the conversation of
    /// the commit being fixed. Returns false if it could not be started.
    fn ask_in_worktree(&mut self, job: &FixJob, label: String, prompt: String) -> bool {
        let request = Request {
            prompt,
            system: prompt::SYSTEM_FIX.into(),
            // The conversation about the commit lives in the repository and
            // cannot go on in the worktree, which has its own.
            resume: job.session.clone(),
            cwd: job.worktree.path.clone(),
            edit: true,
        };
        match self.assistant.ask(request) {
            Ok(running) => {
                let session = self.sessions.entry(job.base).or_default();
                session.start_turn(label);
                session.turns.last_mut().unwrap().aside = true;
                self.running = Some((job.base, running));
                self.chat_visible = true;
                self.chat_hidden = false;
                self.chat_follow = Follow::Question;
                true
            }
            Err(e) => {
                self.status = format!("{e:#}");
                false
            }
        }
    }

    /// Claude finished the step in progress, with `error` if it failed.
    pub(super) fn fix_step_done(&mut self, error: Option<String>) {
        let Some(job) = &self.fix else { return };
        if let Some(e) = error {
            return self.drop_fix(&format!("the fix stopped: {e}"));
        }
        match job.stage.clone() {
            Stage::Editing => {
                let subject = self.repo.info(job.base).map(|i| i.summary).unwrap_or_default();
                let message = format!("fixup! {subject}\n\n{}\n", job.request);
                match job.worktree.commit_all(&message) {
                    Ok(Some(fix)) => {
                        self.fix.as_mut().unwrap().fix = Some(fix);
                        self.replay();
                    }
                    Ok(None) => {
                        self.fix.as_mut().unwrap().stage = Stage::Reply;
                        let name = self.assistant.name();
                        self.status = format!("{name} changed nothing: f answers it, Esc drops the fix");
                    }
                    Err(e) => self.drop_fix(&format!("cannot commit the fix: {e:#}")),
                }
            }
            Stage::Resolving { commit, files } => match job.worktree.conclude_pick(commit, &files) {
                Ok(resolved) => {
                    let patch = job.worktree.patch(resolved, &files);
                    let base = job.base;
                    if let Some(session) = self.sessions.get_mut(&base) {
                        session.note(&format!("Resolved commit, in {}:\n\n```diff\n{patch}\n```", files.join(", ")));
                    }
                    self.fix.as_mut().unwrap().stage = Stage::Confirm { commit, resolved };
                    // The conversation is shown with the commit being fixed.
                    if let Some(idx) = self.commits.iter().position(|o| *o == base) {
                        self.select(idx);
                    }
                    // The resolution to accept or not is at the end, to be
                    // seen even if the pane was hidden.
                    self.chat_visible = true;
                    self.chat_follow = Follow::End;
                }
                Err(e) => self.drop_fix(&format!("the conflict is not resolved: {e:#}")),
            },
            Stage::Reply | Stage::Confirm { .. } => {}
        }
    }

    /// Replay the rest of the branch on top of the fix, until a conflict
    /// needs Claude or the branch can move.
    fn replay(&mut self) {
        loop {
            let Some(job) = &mut self.fix else { return };
            if job.todo.is_empty() {
                return self.finish_fix();
            }
            let commit = job.todo.remove(0);
            match job.worktree.pick(commit) {
                Ok(Picked::Clean(new)) => job.replayed.push((commit, new)),
                Ok(Picked::Conflict(files)) => {
                    let info = self.repo.info(commit).ok();
                    let (short, subject) = info.map(|i| (i.short, i.summary)).unwrap_or_default();
                    let mut job = self.fix.take().unwrap();
                    // Another task, told what was said before it.
                    job.session = None;
                    let said = self.sessions.get(&job.base).map_or(&[][..], |s| &s.turns);
                    let request = prompt::fix_request(&job.request, said);
                    let label = format!("Resolve the conflict with {short} {subject}");
                    let prompt = prompt::resolve(&short, &subject, &files, &request);
                    if self.ask_in_worktree(&job, label, prompt) {
                        self.fix = Some(FixJob { stage: Stage::Resolving { commit, files }, ..job });
                    } else {
                        self.fix = Some(job);
                        self.drop_fix(&format!("cannot ask {} to resolve the conflict", self.assistant.name()));
                    }
                    return;
                }
                Err(e) => return self.drop_fix(&format!("{e:#}")),
            }
        }
    }

    /// The answer to a resolution shown for confirmation.
    pub(super) fn confirm_resolution(&mut self, keep: bool) {
        let Some(FixJob { stage: Stage::Confirm { commit, resolved }, .. }) = &self.fix else { return };
        let (commit, resolved) = (*commit, *resolved);
        if !keep {
            return self.drop_fix("fix dropped");
        }
        // The next conflict may need the assistant.
        if self.running.is_some() {
            self.status = format!("{} is still answering: press y again when it is done", self.assistant.name());
            return;
        }
        let job = self.fix.as_mut().unwrap();
        job.replayed.push((commit, resolved));
        job.stage = Stage::Editing;
        self.replay();
    }

    /// The whole branch was replayed: move it, and show the fix.
    fn finish_fix(&mut self) {
        let Some(job) = self.fix.take() else { return };
        let Some(fix) = job.fix else { return };
        let tip = match job.worktree.head() {
            Ok(tip) => tip,
            Err(e) => {
                self.fix = Some(job);
                return self.drop_fix(&format!("{e:#}"));
            }
        };
        if let Err(e) = self.repo.move_head(job.head, tip) {
            self.fix = Some(job);
            return self.drop_fix(&format!("cannot move the branch: {e:#}"));
        }
        let renamed: HashMap<Oid, Oid> = job.replayed.iter().copied().collect();
        self.after_rewrite(&renamed, fix);
        let base = self.repo.info(job.base).map(|i| i.short).unwrap_or_default();
        self.status = format!("fix committed after {base}: review it, S S squashes it into {base}");
    }

    /// Give up on the fix in progress, leaving the branch as it was. A fix
    /// already committed stays reachable under `refs/relu/`.
    pub(super) fn drop_fix(&mut self, why: &str) {
        let Some(job) = self.fix.take() else { return };
        self.status = why.to_string();
        if let Some(fix) = job.fix {
            let name = format!("refs/relu/fix-{}", &job.base.to_string()[..10]);
            if self.repo.keep_ref(&name, fix).is_ok() {
                self.status = format!("{why}; the fix is kept as {name}");
            }
        }
    }

    /// `S`: squash the commit on screen into its parent, at the second press.
    pub(super) fn squash_key(&mut self, armed: Option<Oid>) {
        if self.fix_busy() {
            return;
        }
        let oid = self.current_oid();
        if self.pending_of(oid).is_some() {
            self.status = "changes not committed yet cannot be squashed".into();
            return;
        }
        let Some(parent) = self.repo.parent_of(oid) else {
            self.status = "nothing to squash this commit into".into();
            return;
        };
        if armed != Some(oid) {
            let into = self.repo.info(parent).map(|i| format!("{} {}", i.short, i.summary)).unwrap_or_default();
            self.status = format!("press S again to squash this commit into {into}");
            self.squash_armed = Some(oid);
            return;
        }
        let done = self.repo.head_oid().and_then(|head| {
            let (tip, folded) = self.repo.squash_into_parent(oid)?;
            self.repo.move_head(head, tip)?;
            Ok(folded)
        });
        match done {
            Ok(folded) => {
                // The parent's conversation goes on with the folded commit.
                self.after_rewrite(&HashMap::from([(parent, folded)]), folded);
                let short = self.repo.info(folded).map(|i| i.short).unwrap_or_default();
                self.status = format!("squashed into {short}");
            }
            Err(e) => self.status = format!("cannot squash: {e:#}"),
        }
    }

    /// The branch was rewritten: list its commits again, carry the
    /// conversations of `renamed` commits over, and show `select`.
    fn after_rewrite(&mut self, renamed: &HashMap<Oid, Oid>, select: Oid) {
        for (old, new) in renamed {
            if let Some(session) = self.sessions.remove(old) {
                self.sessions.insert(*new, session);
            }
        }
        self.reload();
        self.flash_until = None;
        self.bell = false;
        if let Some(idx) = self.commits.iter().position(|o| *o == select) {
            self.selected = idx;
        }
        self.load_selected();
        self.chat_follows_commit();
        // Marked as new in the list, though it is on screen.
        self.fresh.clear();
        self.fresh.insert(select);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::assistant::{Assistant, Event, Running};
    use crate::git::Repo;
    use crate::git::rewrite_tests::branch;
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    use std::cell::RefCell;
    use std::collections::VecDeque;
    use std::path::Path;
    use std::rc::Rc;

    type Edit = Box<dyn Fn(&Path)>;
    type Place = (Option<String>, std::path::PathBuf);

    /// Plays Claude: each request applies the next edit to the directory it
    /// runs in, and records the prompt.
    struct Scripted {
        edits: RefCell<VecDeque<Edit>>,
        prompts: Rc<RefCell<Vec<String>>>,
        /// The conversations and directories of the changes asked for.
        places: Rc<RefCell<Vec<Place>>>,
        /// What it says to a question, which edits nothing.
        answer: RefCell<Option<Vec<Event>>>,
    }

    impl Assistant for Scripted {
        fn ask(&self, request: Request) -> anyhow::Result<Running> {
            if !request.edit {
                self.prompts.borrow_mut().push(request.prompt);
                let (tx, rx) = std::sync::mpsc::channel();
                let events = self.answer.borrow_mut().take().expect("a question was not expected");
                events.into_iter().for_each(|e| tx.send(e).unwrap());
                return Ok(Running::new(rx, || {}));
            }
            self.places.borrow_mut().push((request.resume, request.cwd.clone()));
            if let Some(edit) = self.edits.borrow_mut().pop_front() {
                edit(&request.cwd);
            }
            self.prompts.borrow_mut().push(request.prompt);
            let (tx, rx) = std::sync::mpsc::channel();
            tx.send(Event::Session("worktree".into())).unwrap();
            tx.send(Event::Text("done".into())).unwrap();
            tx.send(Event::Done { error: None }).unwrap();
            Ok(Running::new(rx, || {}))
        }
    }

    fn write(text: &'static str) -> Edit {
        Box::new(move |dir: &Path| std::fs::write(dir.join("f.txt"), text).unwrap())
    }

    /// An app on the test branch, showing its first commit, with Claude
    /// playing `edits`.
    fn app(edits: Vec<Edit>) -> (tempfile::TempDir, App, Vec<Oid>, Rc<RefCell<Vec<String>>>) {
        let (dir, repo, ids) = branch();
        let prompts = Rc::new(RefCell::new(Vec::new()));
        let claude = Scripted {
            edits: RefCell::new(edits.into()),
            prompts: prompts.clone(),
            places: Rc::default(),
            answer: RefCell::new(Some(vec![
                Event::Text("f.txt:2: why?".into()),
                Event::Done { error: Some("overloaded".into()) },
            ])),
        };
        let mut app = App::new(repo, Vec::new(), Box::new(claude)).unwrap();
        app.select(2);
        assert_eq!(app.current_oid(), ids[0]);
        (dir, app, ids, prompts)
    }

    fn press(app: &mut App, code: KeyCode) {
        app.on_key(KeyEvent::new(code, KeyModifiers::NONE));
        app.poll_assistant();
    }

    fn request(app: &mut App, text: &str) {
        press(app, KeyCode::Char('f'));
        text.chars().for_each(|c| press(app, KeyCode::Char(c)));
        press(app, KeyCode::Enter);
    }

    fn head_text(app: &App) -> String {
        app.repo.file_at(app.repo.head_oid().unwrap(), "f.txt").unwrap()
    }

    fn summary(app: &mut App) -> String {
        app.info(app.selected).unwrap().summary.clone()
    }

    #[test]
    fn a_fix_lands_after_the_commit_and_squashes_into_it() {
        let (dir, mut app, ids, prompts) = app(vec![write("A\n1\n2\nb\n3\n4\nc\n")]);
        request(&mut app, "upcase a");
        assert!(prompts.borrow()[0].contains("We are reviewing commit") && prompts.borrow()[0].ends_with("upcase a\n"));
        assert!(app.fix.is_none() && app.status.starts_with("fix committed after"), "{}", app.status);
        assert_eq!(app.commits.len(), 4);
        assert_eq!(summary(&mut app), "fixup! one");
        assert_eq!(app.repo.parent_of(app.current_oid()), Some(ids[0]));
        assert!(app.fresh.contains(&app.current_oid()) && app.fresh.len() == 1);
        assert_eq!(head_text(&app), "A\n1\n2\nB\n3\n4\nC\n");
        assert_eq!(std::fs::read_to_string(dir.path().join("notes.txt")).unwrap(), "mine\n");
        // The conversation of the commit kept its own session id.
        assert_eq!(app.sessions[&ids[0]].id, None);
        assert_eq!(app.sessions[&ids[0]].turns[0].question, "Fix: upcase a");

        // S once offers, any other key forgets, S S squashes.
        press(&mut app, KeyCode::Char('S'));
        assert!(app.status.starts_with("press S again to squash this commit into"), "{}", app.status);
        press(&mut app, KeyCode::Char('j'));
        press(&mut app, KeyCode::Char('k'));
        press(&mut app, KeyCode::Char('S'));
        press(&mut app, KeyCode::Char('S'));
        assert!(app.status.starts_with("squashed into"), "{}", app.status);
        assert_eq!(app.commits.len(), 3);
        assert_eq!(summary(&mut app), "one");
        assert_eq!(app.repo.file_at(app.current_oid(), "f.txt").unwrap(), "A\n1\n2\nb\n3\n4\nc\n");
        assert_eq!(head_text(&app), "A\n1\n2\nB\n3\n4\nC\n");
        assert!(app.session().is_some_and(|s| s.turns.len() == 1), "the conversation followed the squash");
    }

    #[test]
    fn a_conflict_is_resolved_by_claude_and_kept_on_confirmation() {
        let (_dir, mut app, ids, prompts) =
            app(vec![write("a\n1\n2\nbee\n3\n4\nc\n"), write("a\n1\n2\nBee\n3\n4\nc\n")]);
        request(&mut app, "say bee");
        app.poll_assistant();
        // The resolution came back at once: it waits for the user.
        assert!(app.awaiting_confirmation());
        let help = app.help();
        assert_eq!((help[0].title.as_str(), help[0].keys[0].0), ("Claude resolved a conflict", "y"));
        assert!(prompts.borrow()[1].contains("conflicts in: f.txt"));
        assert_eq!(app.current_oid(), ids[0], "the conversation is on screen");
        assert!(app.session().unwrap().turns[1].answer.contains("+Bee"));
        assert!(app.hints().starts_with("Claude resolved a conflict"));
        assert_eq!(app.repo.head_oid().unwrap(), ids[2], "nothing moved yet");

        press(&mut app, KeyCode::Char('y'));
        assert!(app.fix.is_none());
        assert_eq!(app.commits.len(), 4);
        assert_eq!(head_text(&app), "a\n1\n2\nBee\n3\n4\nC\n");
    }

    #[test]
    fn a_question_during_a_confirmation_is_no_step_of_the_fix() {
        let (_dir, mut app, _, _) = app(vec![write("a\n1\n2\nbee\n3\n4\nc\n"), write("a\n1\n2\nBee\n3\n4\nc\n")]);
        request(&mut app, "say bee");
        app.poll_assistant();
        assert!(app.awaiting_confirmation());
        app.focus = super::super::Focus::Chat;
        let key = |app: &mut App, c| app.on_key(KeyEvent::from(KeyCode::Char(c)));
        key(&mut app, 'r');
        assert!(app.busy());
        // The fix does not go on over the request in flight.
        key(&mut app, 'y');
        assert!(app.awaiting_confirmation() && app.busy());
        assert!(app.status.contains("press y again"), "{}", app.status);
        // Failed, it does not take the fix down.
        app.poll_assistant();
        assert!(app.awaiting_confirmation() && !app.busy());
        assert_eq!(app.take_clipboard(), None);
        key(&mut app, 'y');
        assert!(app.fix.is_none() && app.status.starts_with("fix committed after"), "{}", app.status);
        assert_eq!(app.take_clipboard(), None);
    }

    #[test]
    fn a_fix_does_not_land_under_what_is_being_typed() {
        let (_dir, mut app, ids, _) = app(vec![write("A\n1\n2\nb\n3\n4\nc\n")]);
        let key = |app: &mut App, code| app.on_key(KeyEvent::from(code));
        key(&mut app, KeyCode::Char('f'));
        key(&mut app, KeyCode::Char('x'));
        key(&mut app, KeyCode::Enter);
        key(&mut app, KeyCode::Char('r'));
        app.poll_assistant();
        assert!(app.fix.is_some() && app.current_oid() == ids[0]);
        key(&mut app, KeyCode::Esc);
        app.poll_assistant();
        assert!(app.fix.is_none() && app.status.starts_with("fix committed after"), "{}", app.status);
    }

    #[test]
    fn a_dropped_fix_leaves_the_branch_alone_and_is_kept_aside() {
        let (_dir, mut app, ids, _) = app(vec![write("a\n1\n2\nbee\n3\n4\nc\n"), write("a\n1\n2\nBee\n3\n4\nc\n")]);
        request(&mut app, "say bee");
        app.poll_assistant();
        press(&mut app, KeyCode::Char('n'));
        assert!(app.fix.is_none());
        assert_eq!(app.repo.head_oid().unwrap(), ids[2]);
        assert_eq!(app.commits.len(), 3);
        let name = format!("refs/relu/fix-{}", &ids[0].to_string()[..10]);
        assert!(app.status.ends_with(&format!("the fix is kept as {name}")), "{}", app.status);

        // Nothing changed: nothing to commit.
        let (_dir, mut app, ids, _) = app_without_edits();
        request(&mut app, "nothing");
        assert_eq!(app.status, "Claude changed nothing: f answers it, Esc drops the fix");
        press(&mut app, KeyCode::Esc);
        assert!(app.fix.is_none() && app.status == "fix dropped", "{}", app.status);
        assert_eq!(app.repo.head_oid().unwrap(), ids[2]);
    }

    #[test]
    fn a_fix_that_asks_goes_on_with_the_answer() {
        let (_dir, repo, ids) = branch();
        let (prompts, places) = (Rc::new(RefCell::new(Vec::new())), Rc::new(RefCell::new(Vec::new())));
        let claude = Scripted {
            edits: RefCell::new(vec![Box::new(|_: &Path| ()) as Edit, write("A\n1\n2\nb\n3\n4\nc\n")].into()),
            prompts: prompts.clone(),
            places: places.clone(),
            answer: RefCell::new(Some(vec![Event::Text("Upcase it.".into()), Event::Done { error: None }])),
        };
        let mut app = App::new(repo, Vec::new(), Box::new(claude)).unwrap();
        app.select(2);
        press(&mut app, KeyCode::Char('E'));

        // The fix knows what was said before it.
        request(&mut app, "do that");
        let told = "Assistant: Upcase it.\n\n</conversation>\n\nThe change to make now: do that\n";
        assert!(prompts.borrow()[1].ends_with(told), "{}", prompts.borrow()[1]);
        assert!(app.awaiting_reply() && !app.busy());
        app.select(1);
        assert!(!app.awaiting_reply(), "only on its commit");
        app.select(2);
        assert!(app.hints().starts_with("Claude changed nothing"), "{}", app.hints());
        assert!(app.title().ends_with("answer?"));
        // Giving up the answer keeps the fix waiting.
        press(&mut app, KeyCode::Char('f'));
        assert_eq!(app.input.as_ref().unwrap().purpose, super::super::Purpose::Reply);
        press(&mut app, KeyCode::Esc);
        assert!(app.awaiting_reply());

        // The answer goes to the same conversation, in the same worktree.
        request(&mut app, "the first line");
        assert_eq!(prompts.borrow()[2], "the first line\n");
        assert_eq!(places.borrow()[0].0, None);
        assert_eq!(places.borrow()[1], (Some("worktree".into()), places.borrow()[0].1.clone()));
        assert!(app.fix.is_none() && app.status.starts_with("fix committed after"), "{}", app.status);
        assert_eq!(head_text(&app), "A\n1\n2\nB\n3\n4\nC\n");
        // The conversation about the commit will be told of the fix.
        let untold: Vec<&str> = app.sessions[&ids[0]].untold().iter().map(|t| t.question.as_str()).collect();
        assert_eq!(untold, ["Fix: do that", "the first line"]);
    }

    fn app_without_edits() -> (tempfile::TempDir, App, Vec<Oid>, Rc<RefCell<Vec<String>>>) {
        app(Vec::new())
    }

    #[test]
    fn commits_off_the_branch_cannot_be_fixed() {
        let (dir, repo, ids) = branch();
        drop(repo);
        // The branch is listed while another one, at its first commit, is
        // checked out.
        let git = git2::Repository::open(dir.path()).unwrap();
        let listed = git.head().unwrap().shorthand().unwrap().to_string();
        git.branch("old", &git.find_commit(ids[0]).unwrap(), false).unwrap();
        git.set_head("refs/heads/old").unwrap();
        let repo = Repo::open(dir.path()).unwrap();
        let mut app = App::new(repo, vec![listed], Box::new(crate::app::tests::NoAssistant)).unwrap();
        assert_eq!(app.current_oid(), ids[2]);
        request(&mut app, "anything");
        assert!(app.status.starts_with("cannot change this commit"), "{}", app.status);
    }
}
