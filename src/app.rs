//! Application state and key handling. No drawing code lives here.

use std::collections::HashMap;

use anyhow::Result;
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use git2::Oid;

use crate::assistant::{Assistant, Event, Request, Running};
use crate::git::{CommitDetail, CommitDiff, CommitInfo, Repo};
use crate::prompt::{self, Scope};
use crate::session::{Session, Turn};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Focus {
    Commits,
    Message,
    Diff,
    Chat,
}

/// Scroll state of a pane showing pre-wrapped lines. `height` and `total`
/// are written back by the UI on each draw.
#[derive(Default)]
pub struct Scroll {
    pub top: usize,
    pub height: usize,
    pub total: usize,
}

impl Scroll {
    pub fn by(&mut self, delta: isize) {
        self.top = self.top.saturating_add_signed(delta).min(self.max_top());
    }

    pub fn max_top(&self) -> usize {
        self.total.saturating_sub(self.height)
    }
}

/// A question being typed in the bottom line.
pub struct Input {
    pub scope: Scope,
    pub text: String,
}

const EXPLAIN_COMMIT: &str = "Explain this commit: what it changes, why, and what a reviewer should check.";
const EXPLAIN_HUNK: &str = "Explain this hunk: what it does and why the commit needs it.";

pub struct App {
    pub repo: Repo,
    pub commits: Vec<Oid>,
    infos: HashMap<usize, CommitInfo>,
    pub selected: usize,
    pub commits_view: Scroll,

    pub detail: Option<CommitDetail>,
    pub diff: CommitDiff,
    /// Line under the cursor in `diff.lines`.
    pub cursor: usize,
    pub diff_view: Scroll,
    /// Horizontal scroll of the diff pane, in columns.
    pub diff_x: usize,
    /// Where a line selection started (`v`); it extends to the cursor.
    anchor: Option<usize>,
    pub message_view: Scroll,

    assistant: Box<dyn Assistant>,
    sessions: HashMap<Oid, Session>,
    /// The request in flight and the commit it is about.
    running: Option<(Oid, Running)>,
    pub chat_visible: bool,
    pub chat_view: Scroll,
    /// Keep the chat scrolled to the newest text.
    pub chat_follow: bool,
    pub input: Option<Input>,

    pub focus: Focus,
    pub zoom: bool,
    pub status: String,
    pub quit: bool,
}

impl App {
    pub fn new(repo: Repo, commits: Vec<Oid>, assistant: Box<dyn Assistant>) -> Result<Self> {
        let mut app = Self {
            repo,
            commits,
            infos: HashMap::new(),
            selected: 0,
            commits_view: Scroll::default(),
            detail: None,
            diff: CommitDiff::default(),
            cursor: 0,
            diff_view: Scroll::default(),
            diff_x: 0,
            anchor: None,
            message_view: Scroll::default(),
            assistant,
            sessions: HashMap::new(),
            running: None,
            chat_visible: false,
            chat_view: Scroll::default(),
            chat_follow: true,
            input: None,
            focus: Focus::Commits,
            zoom: false,
            status: String::new(),
            quit: false,
        };
        app.load_selected();
        Ok(app)
    }

    /// Summary information for the commit at `idx`, loaded on first use.
    pub fn info(&mut self, idx: usize) -> Option<&CommitInfo> {
        if !self.infos.contains_key(&idx) {
            let info = self.repo.info(*self.commits.get(idx)?).ok()?;
            self.infos.insert(idx, info);
        }
        self.infos.get(&idx)
    }

    pub fn current_oid(&self) -> Oid {
        self.commits[self.selected]
    }

    /// The conversation about the commit on screen, if one was started.
    pub fn session(&self) -> Option<&Session> {
        self.sessions.get(&self.current_oid())
    }

    /// True while a request is in flight (for any commit).
    pub fn busy(&self) -> bool {
        self.running.is_some()
    }

    fn load_selected(&mut self) {
        let oid = self.current_oid();
        match (self.repo.detail(oid), self.repo.diff(oid)) {
            (Ok(detail), Ok(diff)) => {
                self.detail = Some(detail);
                self.diff = diff;
            }
            (Err(e), _) | (_, Err(e)) => {
                self.detail = None;
                self.diff = CommitDiff::default();
                self.status = format!("cannot load commit: {e}");
            }
        }
        self.cursor = 0;
        self.diff_view.top = 0;
        self.diff_x = 0;
        self.anchor = None;
        self.message_view.top = 0;
        self.chat_view.top = 0;
        self.chat_follow = true;
    }

    pub fn select(&mut self, idx: usize) {
        let idx = idx.min(self.commits.len() - 1);
        if idx != self.selected {
            self.selected = idx;
            self.load_selected();
        }
    }

    fn select_by(&mut self, delta: isize) {
        self.select(self.selected.saturating_add_signed(delta));
    }

    fn set_cursor(&mut self, line: usize) {
        self.cursor = line.min(self.diff.lines.len().saturating_sub(1));
    }

    /// Move the cursor and put the target line at the top of the pane.
    fn jump_to(&mut self, line: usize) {
        self.set_cursor(line);
        self.diff_view.top = self.cursor;
    }

    fn hunk_starts(&self) -> impl DoubleEndedIterator<Item = usize> + '_ {
        self.diff.files.iter().flat_map(|f| f.hunks.iter().map(|h| h.start))
    }

    fn file_starts(&self) -> impl DoubleEndedIterator<Item = usize> + '_ {
        self.diff.files.iter().map(|f| f.start)
    }

    fn jump(&mut self, target: Option<usize>, what: &str) {
        match target {
            Some(line) => self.jump_to(line),
            None => self.status = format!("no more {what}"),
        }
    }

    // ----- assistant -----

    /// Send a question about the commit on screen. `label` is what the chat
    /// pane shows for it.
    fn ask(&mut self, scope: Scope, label: String, question: &str) {
        if self.running.is_some() {
            self.status = "Claude is still answering (Esc to cancel)".into();
            return;
        }
        let Some(detail) = &self.detail else {
            return;
        };
        let oid = self.commits[self.selected];
        let session = self.sessions.entry(oid).or_default();
        let request = Request {
            prompt: prompt::build(detail, &self.diff, scope, question, session.id.is_none()),
            system: prompt::SYSTEM.into(),
            resume: session.id.clone(),
            cwd: self.repo.workdir().to_path_buf(),
        };
        match self.assistant.ask(request) {
            Ok(running) => {
                session.turns.push(Turn { question: label, ..Turn::default() });
                self.running = Some((oid, running));
                self.chat_visible = true;
                self.chat_follow = true;
            }
            Err(e) => self.status = format!("{e:#}"),
        }
    }

    /// Apply events received from the assistant. Returns true if anything changed.
    pub fn poll_assistant(&mut self) -> bool {
        let Some((oid, running)) = &self.running else {
            return false;
        };
        let mut events: Vec<Event> = running.events.try_iter().collect();
        if events.is_empty() {
            return false;
        }
        let finished = events.iter().any(|e| matches!(e, Event::Done { .. }));
        if let Some(session) = self.sessions.get_mut(oid) {
            events.drain(..).for_each(|e| session.apply(e));
        }
        if finished {
            self.running = None;
        }
        true
    }

    fn cancel_request(&mut self) {
        let Some((oid, running)) = self.running.take() else {
            return;
        };
        running.cancel();
        if let Some(session) = self.sessions.get_mut(&oid) {
            session.apply(Event::Done { error: Some("cancelled".into()) });
            // A conversation cancelled during its first answer may not exist
            // on the assistant side: start over next time.
            if session.turns.len() == 1 {
                session.id = None;
            }
        }
        self.status = "request cancelled".into();
    }

    /// Open the question line: about the selected lines if there are any,
    /// about the whole commit otherwise.
    fn open_input(&mut self) {
        let scope = self.selection().map_or(Scope::Commit, |(a, b)| Scope::Lines(a, b));
        self.input = Some(Input { scope, text: String::new() });
    }

    /// What the question being typed is about, for the input prompt.
    pub fn scope_label(&self, scope: Scope) -> String {
        match scope {
            Scope::Commit => "commit".into(),
            Scope::Lines(a, b) => prompt::describe_lines(&self.diff, a, b),
        }
    }

    fn submit_input(&mut self) {
        let Some(input) = self.input.take() else {
            return;
        };
        let question = input.text.trim();
        if question.is_empty() {
            return;
        }
        let label = match input.scope {
            Scope::Commit => question.to_string(),
            scope => format!("[{}] {question}", self.scope_label(scope)),
        };
        self.ask(input.scope, label, question);
        self.anchor = None;
    }

    /// Ask for an explanation of the hunk under the cursor.
    fn explain_hunk(&mut self) {
        let hunk = self.diff.lines.get(self.cursor).and_then(|l| Some(&self.diff.files[l.file].hunks[l.hunk?]));
        let Some((start, end)) = hunk.map(|h| (h.start, h.end - 1)) else {
            self.status = "no hunk under the cursor".into();
            return;
        };
        let label = format!("[{}] Explain this hunk", prompt::describe_lines(&self.diff, start, end));
        self.ask(Scope::Lines(start, end), label, EXPLAIN_HUNK);
    }

    // ----- keys -----

    pub fn on_key(&mut self, key: KeyEvent) {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        if ctrl && key.code == KeyCode::Char('c') {
            self.quit = true;
            return;
        }
        if self.input.is_some() {
            self.on_input_key(key, ctrl);
            return;
        }
        self.status.clear();
        if self.on_global_key(key) {
            return;
        }
        let page = match self.focus {
            Focus::Commits => self.commits_view.height,
            Focus::Message => self.message_view.height,
            Focus::Diff => self.diff_view.height,
            Focus::Chat => self.chat_view.height,
        }
        .saturating_sub(1)
        .max(1) as isize;
        let far = isize::MAX / 2;
        let motion = match key.code {
            KeyCode::Char('j') | KeyCode::Down => Some(1),
            KeyCode::Char('k') | KeyCode::Up => Some(-1),
            KeyCode::Char('d') if ctrl => Some(page / 2),
            KeyCode::Char('u') if ctrl => Some(-page / 2),
            KeyCode::PageDown | KeyCode::Char(' ') => Some(page),
            KeyCode::PageUp | KeyCode::Char('b') => Some(-page),
            KeyCode::Char('g') | KeyCode::Home => Some(-far),
            KeyCode::Char('G') | KeyCode::End => Some(far),
            _ => None,
        };
        if let Some(delta) = motion {
            self.scroll_focused(delta);
            return;
        }
        match self.focus {
            Focus::Commits => {
                if key.code == KeyCode::Enter {
                    self.focus = Focus::Diff;
                }
            }
            Focus::Diff => self.on_diff_key(key),
            _ => {}
        }
    }

    fn on_input_key(&mut self, key: KeyEvent, ctrl: bool) {
        let Some(input) = &mut self.input else {
            return;
        };
        match key.code {
            KeyCode::Esc => self.input = None,
            KeyCode::Enter => self.submit_input(),
            KeyCode::Backspace => {
                input.text.pop();
            }
            KeyCode::Char('u') if ctrl => input.text.clear(),
            KeyCode::Char('w') if ctrl => {
                let kept = input.text.trim_end().rfind(' ').map_or(0, |i| i + 1);
                input.text.truncate(kept);
            }
            KeyCode::Char(c) if !ctrl => input.text.push(c),
            _ => {}
        }
    }

    /// Keys that work whatever pane is focused. Returns true when handled.
    fn on_global_key(&mut self, key: KeyEvent) -> bool {
        match key.code {
            KeyCode::Char('Q') => self.quit = true,
            KeyCode::Char('q') => {
                if self.zoom {
                    self.zoom = false;
                } else if self.focus == Focus::Commits {
                    self.quit = true;
                } else {
                    self.focus = Focus::Commits;
                }
            }
            KeyCode::Tab => self.cycle_focus(1),
            KeyCode::BackTab => self.cycle_focus(-1),
            KeyCode::Char('z') => self.zoom = !self.zoom,
            KeyCode::Char('J') | KeyCode::Char('n') => self.select_by(1),
            KeyCode::Char('K') | KeyCode::Char('p') => self.select_by(-1),
            KeyCode::Char('c') => {
                self.chat_visible = !self.chat_visible;
                if !self.chat_visible && self.focus == Focus::Chat {
                    self.focus = Focus::Diff;
                }
            }
            KeyCode::Char('e') => self.ask(Scope::Commit, "Explain this commit".into(), EXPLAIN_COMMIT),
            KeyCode::Char('a') => self.open_input(),
            KeyCode::Esc => self.on_escape(),
            _ => return false,
        }
        true
    }

    fn on_escape(&mut self) {
        if self.anchor.take().is_some() {
            // Selection dropped; nothing else to do.
        } else if self.running.is_some() {
            self.cancel_request();
        } else {
            self.zoom = false;
        }
    }

    fn cycle_focus(&mut self, step: isize) {
        let mut order = vec![Focus::Commits, Focus::Message, Focus::Diff];
        if self.chat_visible {
            order.push(Focus::Chat);
        }
        let at = order.iter().position(|f| *f == self.focus).unwrap_or(0) as isize;
        self.focus = order[(at + step).rem_euclid(order.len() as isize) as usize];
    }

    fn scroll_focused(&mut self, delta: isize) {
        match self.focus {
            Focus::Commits => self.select_by(delta),
            Focus::Message => self.message_view.by(delta),
            Focus::Diff => self.set_cursor(self.cursor.saturating_add_signed(delta)),
            Focus::Chat => {
                self.chat_view.by(delta);
                self.chat_follow = self.chat_view.top >= self.chat_view.max_top();
            }
        }
    }

    fn on_diff_key(&mut self, key: KeyEvent) {
        let cur = self.cursor;
        match key.code {
            KeyCode::Char(']') => {
                let t = self.hunk_starts().find(|s| *s > cur);
                self.jump(t, "hunks");
            }
            KeyCode::Char('[') => {
                let t = self.hunk_starts().rev().find(|s| *s < cur);
                self.jump(t, "hunks");
            }
            KeyCode::Char('}') => {
                let t = self.file_starts().find(|s| *s > cur);
                self.jump(t, "files");
            }
            KeyCode::Char('{') => {
                let t = self.file_starts().rev().find(|s| *s < cur);
                self.jump(t, "files");
            }
            KeyCode::Char('v') => self.anchor = if self.anchor.is_some() { None } else { Some(cur) },
            KeyCode::Char('E') => self.explain_hunk(),
            KeyCode::Char('l') | KeyCode::Right => self.diff_x += 8,
            KeyCode::Char('h') | KeyCode::Left => self.diff_x = self.diff_x.saturating_sub(8),
            _ => {}
        }
    }

    /// Selected line range in the diff (inclusive), if any.
    pub fn selection(&self) -> Option<(usize, usize)> {
        self.anchor.map(|a| (a.min(self.cursor), a.max(self.cursor)))
    }

    /// One-line key reminder for the bottom bar.
    pub fn hints(&self) -> String {
        let common = "e explain  a ask  c chat  Tab pane  J/K commit  z zoom  q back/quit";
        match self.focus {
            Focus::Diff if self.anchor.is_some() => "j/k extend selection  a ask about it  Esc drop selection".into(),
            Focus::Diff => format!("v select  E explain hunk  [/] hunk  {{/}} file  {common}"),
            Focus::Commits => format!("j/k move  Enter diff  {common}"),
            _ => format!("j/k scroll  {common}"),
        }
    }
}
