// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Eric Leblond

//! Application state and key handling. No drawing code lives here.

use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

use anyhow::{Result, bail};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use git2::Oid;
use ratatui::text::Line;

use crate::assistant::{Assistant, Event, Request, Running};
use crate::config::PaneLayout;
use crate::git::{CommitDetail, CommitDiff, CommitInfo, Pending, RefLabel, Repo, Toward};
use crate::highlight::{Highlighter, Styled};
use crate::prompt::{self, Known, Scope};
use crate::session::Session;

pub mod fix;
pub mod help;
pub mod line;
pub mod lookup;
pub mod mouse;
pub mod search;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Focus {
    Commits,
    Message,
    Diff,
    Chat,
}

/// What the chat pane keeps in view while an answer comes in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Follow {
    /// The newest text, but never past the last question: a long answer is
    /// read from its beginning.
    Question,
    /// The newest text: the user went to the end.
    End,
    /// Nothing: the user scrolled somewhere.
    Off,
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

/// What becomes of the text typed in the bottom line.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Purpose {
    /// A question for the assistant.
    Ask,
    /// A change for the assistant to make.
    Fix,
    /// A review comment, copied for a session outside relu.
    Comment,
    /// Text to look for in the focused pane.
    Search,
    /// The answer to what the assistant asked instead of making a change.
    Reply,
}

/// A question being typed in the bottom line.
pub struct Input {
    pub scope: Scope,
    pub line: line::LineEdit,
    pub purpose: Purpose,
}

/// The cursor or scroll movement a key stands for, in lines, for a pane
/// `height` lines high.
fn motion(key: KeyEvent, ctrl: bool, height: usize) -> Option<isize> {
    let page = height.saturating_sub(1).max(1) as isize;
    let far = isize::MAX / 2;
    match key.code {
        KeyCode::Char('j') | KeyCode::Down => Some(1),
        KeyCode::Char('k') | KeyCode::Up => Some(-1),
        KeyCode::Char('d') if ctrl => Some(page / 2),
        KeyCode::Char('u') if ctrl => Some(-page / 2),
        KeyCode::PageDown | KeyCode::Char(' ') => Some(page),
        KeyCode::PageUp | KeyCode::Char('b') => Some(-page),
        KeyCode::Char('g') | KeyCode::Home => Some(-far),
        KeyCode::Char('G') | KeyCode::End => Some(far),
        _ => None,
    }
}

const REFRESH_EVERY: Duration = Duration::from_secs(2);
const FLASH_FOR: Duration = Duration::from_millis(1500);
/// Lines of context one press of `<` adds to a hunk and `>` takes back.
const EXPAND_BY: u32 = 10;
const EXPLAIN_COMMIT: &str = "Explain this commit: what it changes, why, and what a reviewer should check.";
const EXPLAIN_HUNK: &str = "Explain this hunk: what it does and why the commit needs it.";
const EXPLAIN_LINES: &str = "Explain these lines: what they do and why the commit needs them.";

pub struct App {
    pub repo: Repo,
    pub commits: Vec<Oid>,
    /// Arguments the commit list was built from, to build it again.
    rev_args: Vec<String>,
    infos: HashMap<Oid, CommitInfo>,
    /// Commits that appeared while running and were not looked at yet.
    pub fresh: HashSet<Oid>,
    refs_fingerprint: u64,
    /// Branches and tags pointing at each commit.
    pub labels: HashMap<Oid, Vec<RefLabel>>,
    /// The checked-out branch, as `Repo::head_name` gives it.
    pub head_name: String,
    /// Where the history on screen forked from the mainline branches.
    bases: Vec<Oid>,
    /// Commits for the changes not committed yet, at the top of the list.
    pending: Vec<(Pending, Oid)>,
    last_refresh: Instant,
    /// Until when the arrival of new commits is flashed on screen.
    flash_until: Option<Instant>,
    /// A terminal bell is due.
    bell: bool,
    /// Text to put on the clipboard, for the main loop to send.
    clipboard: Option<String>,
    /// relu takes the mouse, rather than leave it to the terminal.
    pub mouse: bool,
    pub selected: usize,
    pub commits_view: Scroll,

    pub detail: Option<CommitDetail>,
    /// The diff on screen: without the changes to tests when they are hidden.
    pub diff: CommitDiff,
    /// The whole diff, when `diff` leaves the tests out.
    full_diff: Option<CommitDiff>,
    /// Changes to tests are shown (`t`).
    pub show_tests: bool,
    /// Line under the cursor in `diff.lines`.
    pub cursor: usize,
    pub diff_view: Scroll,
    /// Horizontal scroll of the diff pane, in columns.
    pub diff_x: usize,
    /// Where a line selection started (`v`); it extends to the cursor.
    anchor: Option<usize>,
    /// Lines the last question was about; they stay highlighted so the
    /// answer can be read against them.
    pub asked: Option<(usize, usize)>,
    /// Text looked for in each pane, highlighted there.
    pub searches: HashMap<Focus, String>,
    /// The line of the chat, as drawn, of the match last gone to.
    pub chat_match: Option<usize>,
    pub message_view: Scroll,

    assistant: Box<dyn Assistant>,
    sessions: HashMap<Oid, Session>,
    /// The request in flight and the commit it is about.
    running: Option<(Oid, Running)>,
    /// The request in flight writes a review of this, to be copied when done.
    review_of: Option<String>,
    pub chat_visible: bool,
    /// Hidden with `c`: stays so whatever the commit, until shown again.
    chat_hidden: bool,
    pub chat_view: Scroll,
    pub chat_follow: Follow,
    /// The line of the chat where the last question starts, as drawn.
    pub chat_question: usize,
    pub input: Option<Input>,
    /// The conversation as drawn last time, for the same commit, width and
    /// session revision.
    pub chat_cache: Option<((Oid, usize, u64), Vec<Line<'static>>)>,

    /// None when syntax highlighting is turned off.
    pub highlighter: Option<Highlighter>,
    /// Highlighted hunks of the diff on screen, by (file, hunk), filled as
    /// they come into view. None for a file type that is not known.
    pub hunk_styles: HashMap<(usize, usize), Option<Vec<Styled>>>,
    /// Use background tints suited to a light terminal.
    pub light: bool,
    /// Where the panes go.
    pub layout: PaneLayout,

    /// Symbol lookup screens shown over the panes.
    pub lookup: lookup::Lookup,

    /// Where each pane was drawn last, for the mouse.
    pub panes: Vec<(Focus, ratatui::layout::Rect)>,

    /// The `?` window is shown.
    pub help_open: bool,
    /// The change Claude is making to the branch, if any.
    pub fix: Option<fix::FixJob>,
    /// The commit a first `S` offered to squash.
    squash_armed: Option<Oid>,
    pub focus: Focus,
    pub zoom: bool,
    pub status: String,
    pub quit: bool,
}

impl App {
    pub fn new(repo: Repo, rev_args: Vec<String>, assistant: Box<dyn Assistant>) -> Result<Self> {
        let refs_fingerprint = repo.refs_fingerprint();
        let labels = HashMap::new();
        let commits = repo.list_commits(&rev_args)?;
        if commits.is_empty() {
            bail!("no commits to show");
        }
        let pending = repo.pending_changes(commits[0]);
        let commits = pending.iter().map(|p| p.1).chain(commits).collect();
        let mut app = Self {
            repo,
            commits,
            rev_args,
            infos: HashMap::new(),
            fresh: HashSet::new(),
            refs_fingerprint,
            labels,
            head_name: String::new(),
            bases: Vec::new(),
            pending,
            last_refresh: Instant::now(),
            flash_until: None,
            bell: false,
            clipboard: None,
            mouse: true,
            selected: 0,
            commits_view: Scroll::default(),
            detail: None,
            diff: CommitDiff::default(),
            full_diff: None,
            show_tests: true,
            cursor: 0,
            diff_view: Scroll::default(),
            diff_x: 0,
            anchor: None,
            asked: None,
            searches: HashMap::new(),
            chat_match: None,
            message_view: Scroll::default(),
            assistant,
            sessions: HashMap::new(),
            running: None,
            review_of: None,
            chat_visible: false,
            chat_hidden: false,
            chat_view: Scroll::default(),
            chat_follow: Follow::Question,
            chat_question: 0,
            input: None,
            chat_cache: None,
            highlighter: Some(Highlighter::new()),
            hunk_styles: HashMap::new(),
            light: false,
            layout: PaneLayout::default(),
            lookup: lookup::Lookup::default(),
            panes: Vec::new(),
            help_open: false,
            fix: None,
            squash_armed: None,
            focus: Focus::Commits,
            zoom: false,
            status: String::new(),
            quit: false,
        };
        app.load_labels();
        app.load_selected();
        Ok(app)
    }

    /// Summary information for the commit at `idx`, loaded on first use.
    pub fn info(&mut self, idx: usize) -> Option<&CommitInfo> {
        let oid = *self.commits.get(idx)?;
        if !self.infos.contains_key(&oid) {
            let info = match self.pending_of(oid) {
                Some(kind) => CommitInfo { short: " ".repeat(10), date: " ".repeat(10), summary: kind.title().into() },
                None => self.repo.info(oid).ok()?,
            };
            self.infos.insert(oid, info);
        }
        self.infos.get(&oid)
    }

    pub fn current_oid(&self) -> Oid {
        self.commits[self.selected]
    }

    /// Which changes not committed yet `oid` stands for, if it does.
    pub fn pending_of(&self, oid: Oid) -> Option<Pending> {
        self.pending.iter().find(|p| p.1 == oid).map(|p| p.0)
    }

    /// The conversation about the commit on screen, if one was started.
    pub fn session(&self) -> Option<&Session> {
        self.sessions.get(&self.current_oid())
    }

    /// True while a request is in flight (for any commit).
    /// How the assistant is called on screen.
    pub fn assistant_name(&self) -> &'static str {
        self.assistant.name()
    }

    pub fn busy(&self) -> bool {
        self.running.is_some()
    }

    fn load_selected(&mut self) {
        let oid = self.current_oid();
        self.fresh.remove(&oid);
        match (self.repo.detail(oid), self.repo.diff(oid)) {
            (Ok(detail), Ok(diff)) => {
                let mut detail = detail;
                if self.pending_of(oid).is_some() {
                    detail.date = "not committed yet".into();
                }
                self.detail = Some(detail);
                self.set_diff(diff);
            }
            (Err(e), _) | (_, Err(e)) => {
                self.detail = None;
                self.set_diff(CommitDiff::default());
                self.status = format!("cannot load commit: {e}");
            }
        }
        self.cursor = 0;
        self.diff_view.top = 0;
        self.diff_x = 0;
        self.anchor = None;
        self.asked = None;
        self.message_view.top = 0;
        self.chat_view.top = 0;
        self.chat_match = None;
        self.chat_follow = Follow::Question;
    }

    /// Put the diff of the selected commit on screen, without its tests if
    /// they are hidden.
    fn set_diff(&mut self, whole: CommitDiff) {
        self.hunk_styles.clear();
        if self.show_tests {
            (self.diff, self.full_diff) = (whole, None);
        } else {
            self.diff = self.repo.without_tests(self.current_oid(), &whole);
            self.full_diff = Some(whole);
        }
    }

    /// The diff of the selected commit, tests included.
    pub fn whole_diff(&self) -> &CommitDiff {
        self.full_diff.as_ref().unwrap_or(&self.diff)
    }

    /// The diff to take a question about `scope` from: hidden or not, tests
    /// are part of the commit.
    fn diff_for(&self, scope: Scope) -> &CommitDiff {
        match scope {
            Scope::Commit => self.whole_diff(),
            Scope::Lines(..) => &self.diff,
        }
    }

    /// Lines added and removed in the tests left out of the diff on screen.
    pub fn hidden_tests(&self) -> Option<(usize, usize)> {
        let count = |d: &CommitDiff| d.files.iter().fold((0, 0), |(a, r), f| (a + f.added, r + f.deleted));
        let (whole, shown) = (self.full_diff.as_ref()?, &self.diff);
        let (all, left) = (count(whole), count(shown));
        (all != left || whole.files.len() != shown.files.len()).then(|| (all.0 - left.0, all.1 - left.1))
    }

    /// Hide the tests in the diff, or show them again, staying at the same
    /// place or the nearest one left.
    pub fn toggle_tests(&mut self) {
        let whole = match self.repo.diff(self.current_oid()) {
            Ok(diff) => diff,
            Err(e) => {
                self.status = format!("cannot load commit: {e}");
                return;
            }
        };
        let row = self.cursor.saturating_sub(self.diff_view.top);
        let before = std::mem::take(&mut self.diff);
        self.show_tests = !self.show_tests;
        self.set_diff(whole);
        self.anchor = None;
        // Lines asked about stay so only if they are the same ones.
        let same = |i: usize| self.diff.same_line(&before, i);
        self.asked = self.asked.and_then(|(a, b)| Some((same(a)?, same(b)?)).filter(|(x, y)| y - x == b - a));
        self.cursor = self.diff.nearest_line(&before, self.cursor);
        self.diff_view.top = self.cursor.saturating_sub(row);
        self.status = match (self.show_tests, self.hidden_tests()) {
            (true, _) => "tests shown".into(),
            (false, Some(_)) => "tests hidden: t shows them".into(),
            (false, None) => "tests hidden: there are none in this commit".into(),
        };
    }

    // ----- following a repository that is being committed to -----

    /// Rebuild the branch and tag labels, including where the newest commit
    /// on screen forked from the mainline.
    fn load_labels(&mut self) {
        self.labels = self.repo.ref_labels();
        self.head_name = self.repo.head_name();
        let tip = self.commits[self.pending.len()];
        self.bases = self.repo.fork_points(tip);
        for (oid, label) in self.repo.base_labels(tip) {
            self.labels.entry(oid).or_default().push(label);
        }
    }

    /// Look for new commits, at most every `REFRESH_EVERY`. Returns true if
    /// the list changed.
    pub fn refresh(&mut self) -> bool {
        // What is being typed is about lines of the diff on screen: it is
        // not to change under it.
        if self.input.is_some() || self.last_refresh.elapsed() < REFRESH_EVERY {
            return false;
        }
        self.reload()
    }

    /// Rebuild the commit list if any ref moved or the changes not committed
    /// yet changed, keeping the commit on screen selected and marking the
    /// newcomers.
    pub fn reload(&mut self) -> bool {
        self.last_refresh = Instant::now();
        let fingerprint = self.repo.refs_fingerprint();
        let refs_moved = fingerprint != self.refs_fingerprint;
        let mut history = self.commits[self.pending.len()..].to_vec();
        if refs_moved {
            self.refs_fingerprint = fingerprint;
            match self.repo.list_commits(&self.rev_args) {
                Ok(list) if !list.is_empty() => history = list,
                Ok(_) => {}
                Err(e) => self.status = format!("refresh failed: {e:#}"),
            }
        }
        let pending = self.repo.pending_changes(history[0]);
        if !refs_moved && pending == self.pending {
            return false;
        }
        let rewritten = history[..] != self.commits[self.pending.len()..];
        let known: HashSet<Oid> = self.commits.iter().copied().collect();
        let arrived: Vec<Oid> = history.iter().copied().filter(|o| !known.contains(o)).collect();
        let current = self.current_oid();
        let current_kind = self.pending_of(current);
        // A conversation about changes follows them as they change.
        for (kind, new) in &pending {
            let Some(&(_, old)) = self.pending.iter().find(|(k, o)| k == kind && o != new) else { continue };
            if let Some(session) = self.sessions.remove(&old) {
                self.sessions.insert(*new, session);
            }
            if let Some((oid, _)) = &mut self.running
                && *oid == old
            {
                *oid = *new;
            }
        }
        self.pending = pending;
        self.commits = self.pending.iter().map(|p| p.1).chain(history).collect();
        // A ref moved: labels changed even if the list turns out the same.
        if refs_moved {
            self.load_labels();
        }
        let present: HashSet<Oid> = self.commits.iter().copied().collect();
        self.fresh.retain(|o| present.contains(o));
        self.fresh.extend(&arrived);
        let same_kind = || current_kind.and_then(|k| self.pending.iter().position(|p| p.0 == k));
        match (self.commits.iter().position(|o| *o == current), same_kind()) {
            // Same commit stays on screen, cursor and scroll untouched.
            (Some(idx), _) => self.selected = idx,
            // The changes on screen changed: show them as they are now.
            (None, Some(idx)) => {
                self.selected = idx;
                let (cursor, top, x) = (self.cursor, self.diff_view.top, self.diff_x);
                let (chat_top, chat_follow) = (self.chat_view.top, self.chat_follow);
                self.load_selected();
                (self.chat_view.top, self.chat_follow) = (chat_top, chat_follow);
                self.cursor = cursor.min(self.diff.lines.len().saturating_sub(1));
                (self.diff_view.top, self.diff_x) = (top, x);
            }
            // The commit on screen left the list (rebase, amend, commit).
            (None, None) => {
                self.selected = self.selected.min(self.commits.len() - 1);
                self.load_selected();
                self.chat_follows_commit();
            }
        }
        if !rewritten {
            return true;
        }
        self.status = match arrived.len() {
            0 => "history was rewritten: commit list reloaded".into(),
            1 => "1 new commit (g in the commit list goes to it)".into(),
            n => format!("{n} new commits (g in the commit list goes to the newest)"),
        };
        self.flash_until = Some(Instant::now() + FLASH_FOR);
        self.bell = true;
        true
    }

    /// True for a short while after new commits arrived.
    pub fn flashing(&self) -> bool {
        self.flash_until.is_some_and(|t| Instant::now() < t)
    }

    /// Text to copy to the clipboard, once.
    pub fn take_clipboard(&mut self) -> Option<String> {
        self.clipboard.take()
    }

    /// True once per arrival of commits: time to ring the terminal bell.
    pub fn take_bell(&mut self) -> bool {
        std::mem::take(&mut self.bell)
    }

    pub fn select(&mut self, idx: usize) {
        let idx = idx.min(self.commits.len() - 1);
        if idx != self.selected {
            self.selected = idx;
            self.load_selected();
            self.chat_follows_commit();
        }
    }

    /// Another commit is on screen: show the chat if there is a conversation
    /// about it, and leave the room to the diff otherwise.
    fn chat_follows_commit(&mut self) {
        let talked = self.session().is_some_and(|s| !s.turns.is_empty());
        self.set_chat_visible(talked && !self.chat_hidden);
    }

    fn set_chat_visible(&mut self, visible: bool) {
        self.chat_visible = visible;
        if !visible && self.focus == Focus::Chat {
            self.focus = Focus::Diff;
        }
    }

    /// Select the first commit after the base branch, the oldest one to
    /// review, so a pull request can be read in the order it was written.
    fn select_first_after_base(&mut self) {
        let is_base = |oid: &Oid| self.bases.contains(oid);
        let listed = self.commits.iter().position(is_base);
        let target = match listed {
            // The commit just newer than the base.
            Some(0) => {
                self.status = "the base is the newest commit: nothing after it".into();
                return;
            }
            Some(idx) => idx - 1,
            // The range leaves the base out (base..branch): the oldest listed.
            None if !self.bases.is_empty() => self.commits.len() - 1,
            None => {
                self.status = "no base found: the history on screen is on main, master or its upstream".into();
                return;
            }
        };
        self.select(target);
        let behind = self.selected + 1;
        self.status = format!("first commit after the base, {behind} to review: K or p goes to the next one");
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

    /// The hunk under the cursor, by (file, hunk).
    fn cursor_hunk(&mut self) -> Option<(usize, usize)> {
        let found = self.diff.lines.get(self.cursor).and_then(|l| Some((l.file, l.hunk?)));
        if found.is_none() {
            self.status = "not in a hunk".into();
        }
        found
    }

    /// Show `EXPAND_BY` more lines of context at the end of the hunk nearer
    /// the cursor, and put the cursor on the farthest of them so that the
    /// next press widens the same end again.
    fn expand_hunk(&mut self) {
        let Some((f, h)) = self.cursor_hunk() else { return };
        let toward = self.diff.files[f].hunks[h].nearer_end(self.cursor);
        let file = &self.diff.files[f];
        let (oid, old) = (self.current_oid(), file.status == 'D');
        let content = if old { self.repo.file_before(oid, &file.path) } else { self.repo.file_at(oid, &file.path) };
        let Some(content) = content else {
            self.status = format!("cannot read {}", file.path);
            return;
        };
        let Some((at, k)) = self.diff.expand(f, h, toward, EXPAND_BY, &content, old) else {
            let neighbour = match toward {
                _ if self.diff.beside_hidden(f, h, toward) => "hidden tests (t shows them)",
                Toward::Above if h > 0 => "the previous hunk",
                Toward::Above => "the start of the file",
                Toward::Below if h + 1 < self.diff.files[f].hunks.len() => "the next hunk",
                Toward::Below => "the end of the file",
            };
            self.status = format!("the hunk already reaches {neighbour}");
            return;
        };
        let moved = |i: usize| if i >= at { i + k } else { i };
        self.anchor = self.anchor.map(moved);
        self.asked = self.asked.map(|(a, b)| (moved(a), moved(b)));
        self.diff_view.top = moved(self.diff_view.top);
        self.hunk_styles.remove(&(f, h));
        self.cursor = match toward {
            Toward::Above => at,
            Toward::Below => at + k - 1,
        };
    }

    /// Take back the last lines `expand_hunk` added at the end of the hunk
    /// nearer the cursor; the hunk never gets smaller than git made it.
    fn shrink_hunk(&mut self) {
        let Some((f, h)) = self.cursor_hunk() else { return };
        let hunk = &self.diff.files[f].hunks[h];
        let toward = hunk.nearer_end(self.cursor);
        let added = match toward {
            Toward::Above => hunk.added_above,
            Toward::Below => hunk.added_below,
        };
        // Undo one press: only the last one can have added fewer lines.
        let step = match added % EXPAND_BY {
            0 => EXPAND_BY,
            partial => partial,
        };
        let Some((at, k)) = self.diff.shrink(f, h, toward, step) else {
            let side = if toward == Toward::Above { "above" } else { "below" };
            self.status = format!("no lines were added {side} this hunk");
            return;
        };
        // Lines that went away are replaced by the line now at that end.
        let edge = if toward == Toward::Above { at } else { at - 1 };
        let moved = |i: usize| match i {
            i if i >= at + k => i - k,
            i if i >= at => edge,
            i => i,
        };
        self.anchor = self.anchor.map(moved);
        self.asked = self.asked.map(|(a, b)| (moved(a), moved(b)));
        self.diff_view.top = moved(self.diff_view.top);
        self.hunk_styles.remove(&(f, h));
        self.cursor = edge;
    }

    // ----- assistant -----

    /// Send a question about the commit on screen. `label` is what the chat
    /// pane shows for it.
    fn ask(&mut self, scope: Scope, label: String, question: &str) {
        if self.running.is_some() {
            self.status = format!("{} is still answering (Esc to cancel)", self.assistant.name());
            return;
        }
        let Some(detail) = &self.detail else {
            return;
        };
        let oid = self.commits[self.selected];
        // Not `diff_for`: the session is borrowed too.
        let diff = match scope {
            Scope::Commit => self.full_diff.as_ref().unwrap_or(&self.diff),
            Scope::Lines(..) => &self.diff,
        };
        let session = self.sessions.entry(oid).or_default();
        let known = match (&session.id, session.shown) {
            (None, _) => Known::Nothing,
            (Some(_), shown) if shown != Some(oid) => Known::Outdated,
            _ => Known::Current,
        };
        let question = prompt::after_fixes(question, session.untold());
        let request = Request {
            prompt: prompt::build(detail, diff, scope, &question, known),
            system: prompt::SYSTEM.into(),
            resume: session.id.clone(),
            cwd: self.repo.workdir().to_path_buf(),
            edit: false,
        };
        match self.assistant.ask(request) {
            Ok(running) => {
                session.start_turn(label);
                session.shown = Some(oid);
                self.asked = match scope {
                    Scope::Lines(start, end) => Some((start, end)),
                    Scope::Commit => None,
                };
                self.running = Some((oid, running));
                self.chat_visible = true;
                self.chat_hidden = false;
                self.chat_follow = Follow::Question;
            }
            Err(e) => self.status = format!("{e:#}"),
        }
    }

    /// Apply events received from the assistant. Returns true if anything changed.
    pub fn poll_assistant(&mut self) -> bool {
        let Some((oid, running)) = &self.running else {
            return false;
        };
        // A fix that lands changes what is on screen: not while something is
        // being typed about it. Its events wait.
        let fixing = self.fix_running();
        if fixing && self.input.is_some() {
            return false;
        }
        let mut events: Vec<Event> = running.events.try_iter().collect();
        if events.is_empty() {
            return false;
        }
        let finished = events.iter().find_map(|e| match e {
            Event::Done { error } => Some(error.clone()),
            _ => None,
        });
        // Claude works on a fix in a conversation of its own: the one about
        // the commit is not to be replaced by it.
        if fixing {
            for event in &events {
                if let (Event::Session(id), Some(job)) = (event, &mut self.fix) {
                    job.session = Some(id.clone());
                }
            }
            events.retain(|e| !matches!(e, Event::Session(_)));
        }
        if let Some(session) = self.sessions.get_mut(oid) {
            events.drain(..).for_each(|e| session.apply(e));
        }
        if let Some(error) = finished {
            let oid = *oid;
            self.running = None;
            if let Some(what) = self.review_of.take() {
                self.review_done(oid, &what, error.is_some());
            }
            // A question asked while a resolution awaits is no step of the fix.
            if fixing {
                self.fix_step_done(error);
            }
        }
        true
    }

    /// Claude resolved a conflict and the user is to accept it or not.
    pub fn awaiting_confirmation(&self) -> bool {
        self.fix.as_ref().is_some_and(|f| matches!(f.stage, fix::Stage::Confirm { .. }))
    }

    /// The assistant is at work on a fix: the request in flight is a step of it.
    fn fix_running(&self) -> bool {
        self.fix.as_ref().is_some_and(|f| matches!(f.stage, fix::Stage::Editing | fix::Stage::Resolving { .. }))
    }

    /// The assistant answered the request for a fix of the commit on screen
    /// without changing anything, maybe with a question.
    pub fn awaiting_reply(&self) -> bool {
        self.fix.as_ref().is_some_and(|f| f.stage == fix::Stage::Reply && f.base == self.current_oid())
    }

    /// Put the last answer about the commit on screen on the clipboard, as
    /// the Markdown Claude wrote.
    fn copy_answer(&mut self) {
        let answer = self.session().and_then(|s| s.turns.iter().rev().map(|t| t.answer.trim()).find(|a| !a.is_empty()));
        let answer = answer.map(str::to_string);
        match answer {
            Some(answer) => {
                self.status = format!("answer copied to the clipboard ({} lines)", answer.lines().count());
                self.clipboard = Some(answer);
            }
            None => self.status = "no answer to copy".into(),
        }
    }

    /// Have the assistant write its review of the commit, out of the
    /// conversation about it, for the session that works on the code.
    fn ask_review(&mut self) {
        let Some(detail) = &self.detail else { return };
        let what = prompt::subject(detail, self.pending_of(self.current_oid()));
        let (busy, asked) = (self.running.is_some(), self.asked);
        self.ask(Scope::Commit, "Review for the session working on the code".into(), prompt::REVIEW);
        if !busy && self.running.is_some() {
            self.review_of = Some(what);
            // The lines being discussed stay so.
            self.asked = asked;
            self.status = "writing a review: it is copied to the clipboard when done".into();
        }
    }

    /// The review of `what` asked for commit `oid` is written: copy it.
    fn review_done(&mut self, oid: Oid, what: &str, failed: bool) {
        let turn = self.sessions.get(&oid).and_then(|s| s.turns.last());
        let text = turn.map(|t| t.final_answer()).unwrap_or_default();
        if failed || text.is_empty() {
            self.status = "no review written, nothing copied".into();
        } else if prompt::nothing_raised(text) {
            self.status = "the review raises nothing, nothing copied".into();
        } else {
            self.clipboard = Some(prompt::review(what, text));
            self.status = "review copied to the clipboard: paste it in the session working on the code".into();
        }
    }

    /// Put a review comment on the clipboard, with what it is about, to be
    /// pasted in the session that works on the code.
    fn copy_comment(&mut self, scope: Scope, comment: &str) {
        let Some(detail) = &self.detail else { return };
        let pending = self.pending_of(self.current_oid());
        self.clipboard = Some(prompt::comment(detail, &self.diff, pending, scope, comment));
        self.status = "comment copied to the clipboard: paste it in the session working on the code".into();
    }

    /// Give the mouse to the terminal, for selecting text, or take it back.
    fn toggle_mouse(&mut self) {
        self.mouse = !self.mouse;
        self.status = if self.mouse {
            "mouse back to relu".into()
        } else {
            "mouse left to the terminal: drag to select text (z zooms a pane first), M takes it back".into()
        };
    }

    fn cancel_request(&mut self) {
        let Some((oid, running)) = self.running.take() else {
            return;
        };
        running.cancel();
        let fixing = self.fix_running();
        self.review_of = None;
        if let Some(session) = self.sessions.get_mut(&oid) {
            session.apply(Event::Done { error: Some("cancelled".into()) });
            // A conversation cancelled during its first answer may not exist
            // on the assistant side: start over next time.
            if session.turns.len() == 1 {
                session.id = None;
            }
        }
        self.status = "request cancelled".into();
        if fixing {
            self.drop_fix("fix cancelled");
        }
    }

    /// Open the question line: about the selected lines if there are any,
    /// else about the lines still highlighted from the last question, so
    /// that follow-ups stay on them, else about the whole commit.
    fn open_input(&mut self, purpose: Purpose) {
        if purpose == Purpose::Fix && self.pending_of(self.current_oid()).is_some() {
            self.status = "f changes a commit: commit these changes first".into();
            return;
        }
        // A fix waiting for an answer goes on, with only the lines selected
        // since: it knows the others.
        let reply = purpose == Purpose::Fix && self.awaiting_reply();
        let purpose = if reply { Purpose::Reply } else { purpose };
        let lines = self.selection().or(self.asked.filter(|_| !reply));
        let scope = lines.map_or(Scope::Commit, |(a, b)| Scope::Lines(a, b));
        self.input = Some(Input { scope, line: line::LineEdit::default(), purpose });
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
        let text = input.line.text();
        let question = text.trim();
        if question.is_empty() {
            return;
        }
        match input.purpose {
            Purpose::Ask => {}
            // As typed: blanks may matter.
            Purpose::Search => return self.start_search(&text),
            Purpose::Fix => {
                self.start_fix(input.scope, question);
                self.anchor = None;
                return;
            }
            Purpose::Reply => {
                self.reply_to_fix(input.scope, question);
                self.anchor = None;
                return;
            }
            Purpose::Comment => {
                self.copy_comment(input.scope, question);
                self.anchor = None;
                return;
            }
        }
        let label = match input.scope {
            Scope::Commit => question.to_string(),
            scope => format!("[{}] {question}", self.scope_label(scope)),
        };
        self.ask(input.scope, label, question);
        self.anchor = None;
    }

    /// Explain the most specific thing at hand: the selected lines, else the
    /// hunk under the cursor when in the diff pane, else the whole commit.
    fn explain(&mut self) {
        let hunk = self.diff.lines.get(self.cursor).and_then(|l| Some(&self.diff.files[l.file].hunks[l.hunk?]));
        let hunk = hunk.filter(|_| self.focus == Focus::Diff).map(|h| (h.start, h.end - 1));
        let (range, what, question) = match (self.selection(), hunk) {
            (Some(range), _) => (range, "these lines", EXPLAIN_LINES),
            (None, Some(range)) => (range, "this hunk", EXPLAIN_HUNK),
            (None, None) => return self.explain_commit(),
        };
        let label = format!("[{}] Explain {what}", prompt::describe_lines(&self.diff, range.0, range.1));
        self.ask(Scope::Lines(range.0, range.1), label, question);
        self.anchor = None;
    }

    fn explain_commit(&mut self) {
        self.ask(Scope::Commit, "Explain this commit".into(), EXPLAIN_COMMIT);
    }

    // ----- keys -----

    pub fn on_key(&mut self, key: KeyEvent) {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        if ctrl && key.code == KeyCode::Char('c') {
            self.quit = true;
            return;
        }
        if self.input.is_some() {
            self.on_input_key(key);
            return;
        }
        self.status.clear();
        // Any key closes the help; it does nothing else.
        if std::mem::take(&mut self.help_open) {
            return;
        }
        if key.code == KeyCode::Char('?') {
            self.help_open = true;
            return;
        }
        // A first `S` only arms the squash; any other key disarms it.
        let armed = self.squash_armed.take();
        if key.code == KeyCode::Char('S') {
            return self.squash_key(armed);
        }
        if self.awaiting_confirmation() {
            match key.code {
                KeyCode::Char('y') => return self.confirm_resolution(true),
                KeyCode::Char('n') | KeyCode::Esc => return self.confirm_resolution(false),
                _ => {}
            }
        }
        if self.on_lookup_key(key, ctrl) {
            return;
        }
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
        let motion = motion(key, ctrl, page as usize + 1);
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
            Focus::Chat if key.code == KeyCode::Char('y') => self.copy_answer(),
            _ => {}
        }
    }

    fn on_input_key(&mut self, key: KeyEvent) {
        let Some(input) = &mut self.input else {
            return;
        };
        match key.code {
            KeyCode::Esc => self.input = None,
            KeyCode::Enter => self.submit_input(),
            _ => {
                input.line.key(key);
            }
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
            KeyCode::Char('t') => self.toggle_tests(),
            KeyCode::Char('/') => self.open_search(),
            KeyCode::Char('M') => self.toggle_mouse(),
            KeyCode::Char('B') => self.select_first_after_base(),
            KeyCode::Char(c @ ('n' | 'N')) if self.searching() => {
                self.search_again(c == 'n');
            }
            KeyCode::Char('J') | KeyCode::Char('n') => self.select_by(1),
            KeyCode::Char('K') | KeyCode::Char('p') => self.select_by(-1),
            KeyCode::Char('c') => {
                self.chat_hidden = self.chat_visible;
                self.set_chat_visible(!self.chat_visible);
            }
            KeyCode::Char('e') => self.explain(),
            KeyCode::Char('E') => self.explain_commit(),
            KeyCode::Char('a') => self.open_input(Purpose::Ask),
            KeyCode::Char('f') => self.open_input(Purpose::Fix),
            KeyCode::Char('r') if self.focus == Focus::Chat => self.ask_review(),
            KeyCode::Char('r') => self.open_input(Purpose::Comment),
            KeyCode::Esc => self.on_escape(),
            _ => return false,
        }
        true
    }

    fn on_escape(&mut self) {
        if self.anchor.take().is_some() {
            // Selection dropped; nothing else to do.
        } else if self.searches.remove(&self.focus).is_some() {
            // Highlight of the text searched dropped.
        } else if self.running.is_some() {
            self.cancel_request();
        } else if self.awaiting_reply() {
            self.drop_fix("fix dropped");
        } else if self.asked.take().is_some() {
            // Highlight of the lines last asked about dropped.
        } else {
            self.zoom = false;
        }
    }

    fn cycle_focus(&mut self, step: isize) {
        // The message comes last, though it is next to the list on screen: it
        // needs the focus only when it is too long for its pane.
        let mut order = vec![Focus::Commits, Focus::Diff];
        if self.chat_visible {
            order.push(Focus::Chat);
        }
        order.push(Focus::Message);
        let at = order.iter().position(|f| *f == self.focus).unwrap_or(0) as isize;
        self.focus = order[(at + step).rem_euclid(order.len() as isize) as usize];
    }

    /// Scroll the chat; going down to its end follows it from there.
    fn scroll_chat(&mut self, delta: isize) {
        self.chat_view.by(delta);
        let at_end = delta > 0 && self.chat_view.top >= self.chat_view.max_top();
        self.chat_follow = if at_end { Follow::End } else { Follow::Off };
    }

    fn scroll_focused(&mut self, delta: isize) {
        match self.focus {
            Focus::Commits => self.select_by(delta),
            Focus::Message => self.message_view.by(delta),
            Focus::Diff => self.set_cursor(self.cursor.saturating_add_signed(delta)),
            Focus::Chat => {
                self.scroll_chat(delta);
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
            KeyCode::Char('<') => self.expand_hunk(),
            KeyCode::Char('>') => self.shrink_hunk(),
            KeyCode::Char('v') if !self.diff.lines.is_empty() => {
                self.anchor = if self.anchor.is_some() { None } else { Some(cur) };
                self.asked = None;
            }
            KeyCode::Char('l') | KeyCode::Right => self.diff_x += 8,
            KeyCode::Char('h') | KeyCode::Left => self.diff_x = self.diff_x.saturating_sub(8),
            _ => {}
        }
    }

    /// Selected line range in the diff (inclusive), if any.
    pub fn selection(&self) -> Option<(usize, usize)> {
        self.anchor.map(|a| (a.min(self.cursor), a.max(self.cursor)))
    }

    /// The terminal title: repository, branch, the revisions asked for, and
    /// what deserves attention when the window is in the background.
    pub fn title(&self) -> String {
        let workdir = self.repo.workdir();
        let name = workdir.file_name().map_or_else(|| workdir.to_string_lossy(), |n| n.to_string_lossy());
        let mut title = format!("relu: {name} [{}]", self.head_name);
        let revs = self.rev_args.join(" ");
        if !revs.is_empty() {
            let mut revs: String = revs.chars().take(40).collect();
            if revs.chars().count() < self.rev_args.join(" ").chars().count() {
                revs.push('…');
            }
            title.push(' ');
            title.push_str(&revs);
        }
        let state = if self.awaiting_confirmation() {
            Some("y/n?".to_string())
        } else if self.fix.as_ref().is_some_and(|f| f.stage == fix::Stage::Reply) && !self.busy() {
            Some("answer?".to_string())
        } else if self.busy() {
            Some(format!("{} answering", self.assistant.name()))
        } else if !self.fresh.is_empty() {
            Some(format!("{} new", self.fresh.len()))
        } else {
            None
        };
        if let Some(state) = state {
            title.push_str(" · ");
            title.push_str(&state);
        }
        title
    }

    /// One-line key reminder for the bottom bar.
    pub fn hints(&self) -> String {
        if let Some(hints) = self.lookup_hints() {
            return hints;
        }
        if self.awaiting_confirmation() {
            return format!(
                "{} resolved a conflict (see its pane): y keep the resolution and go on  n drop the fix",
                self.assistant.name()
            );
        }
        if self.awaiting_reply() && !self.busy() && self.anchor.is_none() {
            return format!(
                "{} changed nothing (see its pane): f answer it and go on with the fix  Esc drop the fix  ? keys",
                self.assistant.name()
            );
        }
        let r = if self.focus == Focus::Chat { "r review to copy" } else { "r comment" };
        let common = format!("a ask  f fix  {r}  c chat  Tab pane  J/K commit  z zoom  q back/quit  ? keys");
        match self.focus {
            Focus::Diff if self.anchor.is_some() => {
                "j/k extend selection  e explain it  a ask about it  r comment on it  Esc drop selection".into()
            }
            _ if self.searching() => {
                format!("n/N next/previous match  / search  Esc end the search  e explain  {common}")
            }
            Focus::Diff => format!(
                "e explain hunk  E commit  d symbol  v select  / search  [/] hunk  {{/}} file  </> more/less context  t tests  {common}"
            ),
            Focus::Commits => format!("j/k move  Enter diff  / search  e explain  {common}"),
            Focus::Chat => format!("j/k scroll  / search  y copy answer  d symbol  e explain  {common}"),
            _ => format!("j/k scroll  e explain  {common}"),
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::git::tests::{commit, sample};

    pub(crate) struct NoAssistant;

    impl Assistant for NoAssistant {
        fn ask(&self, _: Request) -> Result<Running> {
            bail!("no assistant in tests")
        }
    }

    /// Records the prompts it is asked and answers nothing.
    pub(crate) struct Recorder(pub(crate) std::rc::Rc<std::cell::RefCell<Vec<String>>>);

    impl Assistant for Recorder {
        fn ask(&self, request: Request) -> Result<Running> {
            self.0.borrow_mut().push(request.prompt);
            let (tx, rx) = std::sync::mpsc::channel();
            tx.send(Event::Done { error: None }).unwrap();
            Ok(Running::new(rx, || {}))
        }
    }

    #[test]
    fn the_chat_shows_with_the_commits_that_have_a_conversation() {
        let (_dir, repo, _) = sample();
        let mut app = App::new(repo, Vec::new(), Box::new(Recorder(Default::default()))).unwrap();
        let press = |app: &mut App, c| app.on_key(KeyEvent::from(KeyCode::Char(c)));
        assert!(!app.chat_visible);
        press(&mut app, 'E');
        assert!(app.chat_visible, "asking opens it");

        // Gone with the commit, focus included, and back with it.
        app.focus = Focus::Chat;
        press(&mut app, 'J');
        assert_eq!((app.selected, app.chat_visible, app.focus), (1, false, Focus::Diff));
        press(&mut app, 'K');
        assert_eq!((app.chat_visible, app.focus), (true, Focus::Diff));

        // Opened without a conversation: for this commit only.
        press(&mut app, 'J');
        press(&mut app, 'c');
        assert!(app.chat_visible);
        press(&mut app, 'K');
        press(&mut app, 'J');
        assert!(!app.chat_visible);

        // Hidden: it stays so until asked for.
        press(&mut app, 'K');
        press(&mut app, 'c');
        press(&mut app, 'J');
        press(&mut app, 'K');
        assert!(!app.chat_visible);
        press(&mut app, 'c');
        press(&mut app, 'J');
        press(&mut app, 'K');
        assert!(app.chat_visible);
    }

    #[test]
    fn a_chat_opened_on_uncommitted_changes_stays_as_they_change() {
        let (dir, _repo, _) = sample();
        std::fs::write(dir.path().join("b.txt"), "one\n").unwrap();
        let repo = Repo::open(dir.path()).unwrap();
        let mut app = App::new(repo, Vec::new(), Box::new(NoAssistant)).unwrap();
        app.on_key(KeyEvent::from(KeyCode::Char('c')));
        let before = app.current_oid();
        std::fs::write(dir.path().join("b.txt"), "one\ntwo\n").unwrap();
        assert!(app.reload());
        assert_ne!(app.current_oid(), before);
        assert!(app.chat_visible);
    }

    #[test]
    fn tests_are_hidden_from_the_diff_but_not_from_the_assistant() {
        let dir = tempfile::tempdir().unwrap();
        let git = git2::Repository::init(dir.path()).unwrap();
        let write = |name: &str, text: &str| std::fs::write(dir.path().join(name), text).unwrap();
        write("a.rs", "fn a() {}\n");
        commit(&git, "first\n");
        write("a.rs", "fn b() {}\n#[cfg(test)]\nmod t {}\n");
        write("test_b.py", "one\n");
        commit(&git, "second\n");
        write("test_b.py", "two\n");
        commit(&git, "only tests\n");
        let asked = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
        let repo = Repo::open(dir.path()).unwrap();
        let mut app = App::new(repo, Vec::new(), Box::new(Recorder(asked.clone()))).unwrap();
        let press = |app: &mut App, c| app.on_key(KeyEvent::from(KeyCode::Char(c)));
        let find = |app: &App, text: &str| app.diff.lines.iter().position(|l| l.text == text);
        app.focus = Focus::Diff;

        // Nothing left: every key is safe there.
        press(&mut app, 't');
        assert!(app.diff.lines.is_empty());
        assert_eq!((app.hidden_tests(), app.whole_diff().files.len()), (Some((1, 1)), 1));
        "vjk[]{}<>".chars().for_each(|c| press(&mut app, c));
        assert_eq!(app.selection(), None);

        // It holds for the other commits.
        press(&mut app, 'J');
        assert_eq!((app.diff.files.len(), app.hidden_tests()), (1, Some((3, 0))));
        assert_eq!((find(&app, "mod t {}"), find(&app, "one")), (None, None));
        press(&mut app, 'E');
        app.poll_assistant();
        assert!(asked.borrow()[0].contains("+mod t {}") && asked.borrow()[0].contains("+one"));

        // The cursor and the lines asked about stay on their lines.
        app.cursor = find(&app, "fn b() {}").unwrap();
        app.asked = Some((app.cursor - 1, app.cursor));
        press(&mut app, 't');
        let b = find(&app, "fn b() {}").unwrap();
        assert_eq!((app.cursor, app.asked, app.hidden_tests()), (b, Some((b - 1, b)), None));
        // From a hidden line: the nearest one left in the file.
        app.cursor = find(&app, "mod t {}").unwrap();
        app.asked = Some((b, app.cursor));
        press(&mut app, 't');
        assert_eq!((app.cursor, app.asked), (find(&app, "fn b() {}").unwrap(), None));
    }

    #[test]
    fn tab_goes_from_the_list_to_the_diff_and_the_message_comes_last() {
        let (_dir, repo, _) = sample();
        let mut app = App::new(repo, Vec::new(), Box::new(NoAssistant)).unwrap();
        let mut order = |code, chat| -> Vec<Focus> {
            app.chat_visible = chat;
            app.focus = Focus::Commits;
            let mut press = || {
                app.on_key(KeyEvent::from(code));
                app.focus
            };
            (0..4).map(|_| press()).collect()
        };
        use Focus::{Chat, Commits, Diff, Message};
        assert_eq!(order(KeyCode::Tab, false), [Diff, Message, Commits, Diff]);
        assert_eq!(order(KeyCode::Tab, true), [Diff, Chat, Message, Commits]);
        assert_eq!(order(KeyCode::BackTab, true), [Message, Chat, Diff, Commits]);
    }

    #[test]
    fn explain_targets_selection_then_hunk_then_commit() {
        let (_dir, repo, _) = sample();
        let asked = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
        let mut app = App::new(repo, Vec::new(), Box::new(Recorder(asked.clone()))).unwrap();
        let hunk = app.diff.files[0].hunks[0].start;
        let key = |c| KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE);
        // Press a key and let the (empty) answer complete.
        let press = |app: &mut App, c| {
            app.on_key(key(c));
            app.poll_assistant();
        };

        // In the commit list: the commit, wherever the diff cursor is.
        app.cursor = hunk + 2;
        press(&mut app, 'e');
        // In the diff, inside a hunk: that hunk.
        app.focus = Focus::Diff;
        press(&mut app, 'e');
        // With a selection: those lines only.
        press(&mut app, 'v');
        press(&mut app, 'j');
        press(&mut app, 'e');
        // The selection is over but its lines stay highlighted.
        assert_eq!((app.selection(), app.asked), (None, Some((hunk + 2, hunk + 3))));
        // On a file header there is no hunk: the commit. E: always the commit.
        app.cursor = 0;
        press(&mut app, 'e');
        app.cursor = hunk + 2;
        press(&mut app, 'E');

        assert_eq!(app.asked, None, "a question about the commit highlights nothing");
        let asked = asked.borrow();
        assert_eq!(asked.len(), 5);
        assert!(asked[0].ends_with(&format!("{EXPLAIN_COMMIT}\n")));
        assert!(asked[1].ends_with(&format!("{EXPLAIN_HUNK}\n")) && asked[1].contains("(a.c:1-4)"));
        assert!(asked[2].ends_with(&format!("{EXPLAIN_LINES}\n")));
        assert!(asked[2].contains("```diff\n@@ -1,3 +1,4 @@\n-int b;\n+long b;\n```"));
        assert!(asked[3].ends_with(&format!("{EXPLAIN_COMMIT}\n")));
        assert!(asked[4].ends_with(&format!("{EXPLAIN_COMMIT}\n")));
    }

    #[test]
    fn angle_brackets_widen_and_narrow_the_hunk_end_nearer_the_cursor() {
        let dir = tempfile::tempdir().unwrap();
        let git = git2::Repository::init(dir.path()).unwrap();
        let old: Vec<String> = (1..=30).map(|i| format!("line {i}")).collect();
        std::fs::write(dir.path().join("f.txt"), old.join("\n") + "\n").unwrap();
        commit(&git, "first\n");
        let mut new = old.clone();
        new[14] = "changed".into();
        std::fs::write(dir.path().join("f.txt"), new.join("\n") + "\n").unwrap();
        commit(&git, "second\n");
        let mut app = App::new(Repo::open(dir.path()).unwrap(), Vec::new(), Box::new(NoAssistant)).unwrap();
        app.focus = Focus::Diff;
        let press = |app: &mut App, c| app.on_key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE));
        let at_cursor = |app: &App| app.diff.lines[app.cursor].text.clone();

        // On the header: the top end grows, and the cursor stays at that end.
        app.cursor = app.diff.files[0].hunks[0].start;
        let changed = app.diff.lines.iter().position(|l| l.text == "changed").unwrap();
        app.anchor = Some(changed);
        press(&mut app, '<');
        assert_eq!(at_cursor(&app), "line 2");
        assert_eq!(app.diff.lines[app.anchor.unwrap()].text, "changed", "the selection followed its line");
        press(&mut app, '<');
        assert_eq!(at_cursor(&app), "line 1");
        press(&mut app, '<');
        assert_eq!(app.status, "the hunk already reaches the start of the file");
        app.anchor = None;

        // `>` takes the presses back one at a time, down to what git showed.
        press(&mut app, '>');
        assert_eq!(at_cursor(&app), "line 2");
        press(&mut app, '>');
        assert_eq!(at_cursor(&app), "line 12");
        press(&mut app, '>');
        assert_eq!(app.status, "no lines were added above this hunk");

        // On the last line of the hunk: the bottom end.
        app.cursor = app.diff.lines.iter().position(|l| l.text == "line 18").unwrap();
        press(&mut app, '<');
        assert_eq!(at_cursor(&app), "line 28");
        press(&mut app, '<');
        assert_eq!(at_cursor(&app), "line 30");
        press(&mut app, '>');
        assert_eq!(at_cursor(&app), "line 28");
        assert_eq!(app.diff.lines.len(), app.diff.files[0].hunks[0].end);
        assert_eq!(app.diff.lines.last().unwrap().text, "line 28");

        app.cursor = 0;
        press(&mut app, '<');
        assert_eq!(app.status, "not in a hunk");
    }

    #[test]
    fn follow_up_questions_stay_on_the_lines_asked_about() {
        let (_dir, repo, _) = sample();
        let asked = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
        let mut app = App::new(repo, Vec::new(), Box::new(Recorder(asked.clone()))).unwrap();
        let press = |app: &mut App, code| {
            app.on_key(KeyEvent::new(code, KeyModifiers::NONE));
            app.poll_assistant();
        };
        let ask = |app: &mut App, question: &str| {
            press(app, KeyCode::Char('a'));
            question.chars().for_each(|c| press(app, KeyCode::Char(c)));
            press(app, KeyCode::Enter);
        };
        app.focus = Focus::Diff;
        let hunk = app.diff.files[0].hunks[0].start;
        app.cursor = hunk + 2;
        press(&mut app, KeyCode::Char('v'));
        press(&mut app, KeyCode::Char('j'));
        ask(&mut app, "why");
        ask(&mut app, "really");
        // Esc clears the highlight: the next question is about the commit.
        press(&mut app, KeyCode::Esc);
        ask(&mut app, "and");

        let lines = "```diff\n@@ -1,3 +1,4 @@\n-int b;\n+long b;\n```";
        let asked = asked.borrow();
        assert!(asked[0].contains(lines) && asked[0].ends_with("why\n"));
        assert!(asked[1].contains(lines) && asked[1].ends_with("really\n"), "the follow-up kept the lines");
        assert!(!asked[2].contains(lines) && asked[2].ends_with("and\n"));
        assert_eq!(app.asked, None);
    }

    #[test]
    fn title_shows_repository_branch_revisions_and_what_needs_attention() {
        let (dir, repo, second) = sample();
        let name = dir.path().file_name().unwrap().to_string_lossy().into_owned();
        let git = git2::Repository::open(dir.path()).unwrap();
        let branch = git.head().unwrap().shorthand().unwrap().to_string();
        let mut app = App::new(repo, vec!["HEAD~1..HEAD".into()], Box::new(NoAssistant)).unwrap();
        assert_eq!(app.title(), format!("relu: {name} [{branch}] HEAD~1..HEAD"));
        app.fresh.insert(second);
        assert!(app.title().ends_with(" · 1 new"));

        // Leaving the branch shows up at the next refresh.
        git.set_head_detached(second).unwrap();
        app.reload();
        assert!(app.title().contains(&format!("[detached at {}]", &second.to_string()[..7])), "{}", app.title());
    }

    #[test]
    fn r_copies_a_comment_on_the_selected_lines_and_asks_nothing() {
        let (_dir, repo, _) = sample();
        let asked = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
        let mut app = App::new(repo, Vec::new(), Box::new(Recorder(asked.clone()))).unwrap();
        let press = |app: &mut App, code| app.on_key(KeyEvent::from(code));
        let comment = |app: &mut App, text: &str| {
            press(app, KeyCode::Char('r'));
            text.chars().for_each(|c| press(app, KeyCode::Char(c)));
            press(app, KeyCode::Enter);
            app.take_clipboard()
        };
        app.focus = Focus::Diff;
        app.cursor = app.diff.files[0].hunks[0].start + 2;
        press(&mut app, KeyCode::Char('v'));
        press(&mut app, KeyCode::Char('j'));
        let copied = comment(&mut app, "use int").unwrap();
        assert!(copied.contains("-int b;\n+long b;\n```\n\nuse int\n"), "{copied}");
        assert!(app.status.starts_with("comment copied"));
        assert_eq!(app.selection(), None);
        // Without a selection, about the commit.
        let copied = comment(&mut app, "split it").unwrap();
        assert!(!copied.contains("```") && copied.ends_with(":\n\nsplit it\n"), "{copied}");
        assert_eq!(comment(&mut app, " "), None);
        assert!(asked.borrow().is_empty() && !app.chat_visible);
    }

    #[test]
    fn changes_edited_under_a_review_are_followed_with_care() {
        let (dir, _repo, _) = sample();
        let write = |text: &str| std::fs::write(dir.path().join("b.txt"), text).unwrap();
        let long: String = (0..50).map(|i| format!("line {i}\n")).collect();
        write(&long);
        let asked = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
        let repo = Repo::open(dir.path()).unwrap();
        let mut app = App::new(repo, Vec::new(), Box::new(Recorder(asked.clone()))).unwrap();
        let press = |app: &mut App, code| app.on_key(KeyEvent::from(code));
        let refresh = |app: &mut App| {
            app.last_refresh = Instant::now() - REFRESH_EVERY;
            app.refresh()
        };
        let mut terminal = ratatui::Terminal::new(ratatui::backend::TestBackend::new(120, 40)).unwrap();

        // A comment on the last lines, which go away as it is typed.
        app.focus = Focus::Diff;
        press(&mut app, KeyCode::Char('G'));
        press(&mut app, KeyCode::Char('v'));
        press(&mut app, KeyCode::Char('r'));
        write("short\n");
        assert!(!refresh(&mut app));
        terminal.draw(|f| crate::ui::draw(f, &mut app)).unwrap();
        press(&mut app, KeyCode::Char('x'));
        press(&mut app, KeyCode::Enter);
        assert!(app.take_clipboard().unwrap().contains("+line 49\n"));
        assert!(refresh(&mut app), "caught up after it");
        assert!(app.diff.lines.len() < 20);

        // The assistant is shown the changes again only when they changed.
        app.sessions.entry(app.current_oid()).or_default().id = Some("s".into());
        for _ in 0..2 {
            press(&mut app, KeyCode::Char('E'));
            app.poll_assistant();
        }
        // The place in the chat is kept when they do.
        (app.chat_view.top, app.chat_follow) = (7, Follow::Off);
        write("other\n");
        assert!(refresh(&mut app));
        assert_eq!((app.chat_view.top, app.chat_follow), (7, Follow::Off));
        press(&mut app, KeyCode::Char('E'));
        app.poll_assistant();
        let asked = asked.borrow();
        assert_eq!(asked[1], format!("{EXPLAIN_COMMIT}\n"));
        assert!(asked[2].starts_with("The code under review changed") && asked[2].contains("+other\n"), "{}", asked[2]);
    }

    /// Gives the same answer to everything.
    struct Answering(Vec<Event>);

    impl Assistant for Answering {
        fn ask(&self, _: Request) -> Result<Running> {
            let (tx, rx) = std::sync::mpsc::channel();
            self.0.iter().for_each(|e| tx.send(e.clone()).unwrap());
            Ok(Running::new(rx, || {}))
        }
    }

    #[test]
    fn r_in_the_chat_has_the_review_written_and_copied() {
        let done = |error: Option<&str>| Event::Done { error: error.map(str::to_string) };
        let review = |events: Vec<Event>, cancel: bool| {
            let (_dir, repo, _) = sample();
            let mut app = App::new(repo, Vec::new(), Box::new(Answering(events))).unwrap();
            let short = app.detail.as_ref().unwrap().short.clone();
            app.focus = Focus::Chat;
            app.on_key(KeyEvent::from(KeyCode::Char('r')));
            assert!(app.input.is_none() && app.busy());
            if cancel {
                app.on_key(KeyEvent::from(KeyCode::Esc));
            }
            // Whatever commit is on screen when it comes.
            app.on_key(KeyEvent::from(KeyCode::Char('J')));
            app.poll_assistant();
            assert!(!app.busy() && app.review_of.is_none());
            (app.take_clipboard().map(|c| c.replace(&short, "SHORT")), app.status.clone())
        };
        let text = |t: &str| Event::Text(t.into());
        let working = [text("Let me look."), Event::Tool("Read a.c".into()), Event::Break];

        let (copied, status) = review([&working[..], &[text("a.c:2: use int."), done(None)]].concat(), false);
        let copied = copied.unwrap();
        assert!(copied.starts_with("Review of commit SHORT (second: change b). "), "{copied}");
        assert!(copied.ends_with("\n\na.c:2: use int.\n") && !copied.contains("Let me look"), "{copied}");
        assert!(status.starts_with("review copied"));

        let (copied, status) = review(vec![text("No comments."), done(None)], false);
        assert_eq!((copied, status.as_str()), (None, "the review raises nothing, nothing copied"));
        assert_eq!(review(vec![text("a.c:2: u"), done(Some("overloaded"))], false).0, None);
        assert_eq!(review(vec![text("a.c:2: use int."), done(None)], true).0, None, "cancelled");
    }

    #[test]
    fn y_copies_the_last_answer_and_m_hands_the_mouse_over() {
        let (_dir, repo, _) = sample();
        let mut app = App::new(repo, Vec::new(), Box::new(NoAssistant)).unwrap();
        let press = |app: &mut App, c| app.on_key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE));
        app.focus = Focus::Chat;
        press(&mut app, 'y');
        assert_eq!(app.take_clipboard(), None);
        assert_eq!(app.status, "no answer to copy");

        let session = app.sessions.entry(app.current_oid()).or_default();
        session.start_turn("why".into());
        session.apply(Event::Text("Because **this**.\n\n```c\nint a;\n```\n".into()));
        session.start_turn("cancelled".into());
        press(&mut app, 'y');
        // The newest answer that has text, as written.
        assert_eq!(app.take_clipboard().as_deref(), Some("Because **this**.\n\n```c\nint a;\n```"));
        assert_eq!(app.take_clipboard(), None, "sent once");
        assert!(app.status.starts_with("answer copied"));

        assert!(app.mouse);
        press(&mut app, 'M');
        assert!(!app.mouse && app.status.starts_with("mouse left to the terminal"));
        press(&mut app, 'M');
        assert!(app.mouse);
    }

    #[test]
    fn b_selects_the_first_commit_after_the_base() {
        let press = |app: &mut App| app.on_key(KeyEvent::new(KeyCode::Char('B'), KeyModifiers::NONE));
        // first ← second ← third, all on the checked-out branch.
        let (dir, _repo, second) = sample();
        let git = git2::Repository::open(dir.path()).unwrap();
        std::fs::write(dir.path().join("b.txt"), "third\n").unwrap();
        let third = commit(&git, "third\n");
        let first = git.find_commit(second).unwrap().parent_id(0).unwrap();
        let open = |revs: Vec<String>| App::new(Repo::open(dir.path()).unwrap(), revs, Box::new(NoAssistant)).unwrap();

        // On the mainline itself: no base.
        let mut app = open(Vec::new());
        press(&mut app);
        assert!(app.status.starts_with("no base found"), "{}", app.status);
        assert_eq!(app.current_oid(), third);

        // origin/main still at the first commit: the review starts at the second.
        git.remote("origin", "https://example.org/x.git").unwrap();
        git.reference("refs/remotes/origin/main", first, false, "").unwrap();
        let mut app = open(Vec::new());
        press(&mut app);
        assert_eq!(app.current_oid(), second);
        assert_eq!(app.status, "first commit after the base, 2 to review: K or p goes to the next one");

        // origin/main moved on since: same place.
        let sig = git2::Signature::now("Ada", "ada@example.org").unwrap();
        let parent = git.find_commit(first).unwrap();
        let moved = git.commit(None, &sig, &sig, "upstream", &parent.tree().unwrap(), &[&parent]).unwrap();
        git.reference("refs/remotes/origin/main", moved, true, "").unwrap();
        let mut app = open(Vec::new());
        press(&mut app);
        assert_eq!(app.current_oid(), second);

        // A range that leaves the base out: its oldest commit.
        let mut app = open(vec![format!("{first}..HEAD")]);
        press(&mut app);
        assert_eq!((app.commits.len(), app.current_oid()), (2, second));
    }

    #[test]
    fn uncommitted_changes_are_listed_first_and_followed() {
        let (dir, _repo, second) = sample();
        let git = git2::Repository::open(dir.path()).unwrap();
        let file = dir.path().join("a.c");
        let stage = || {
            let mut index = git.index().unwrap();
            index.add_path(std::path::Path::new("a.c")).unwrap();
            index.write().unwrap();
        };
        std::fs::write(&file, "int a;\nlong b;\n\nint c;\nint d;\n").unwrap();
        stage();
        std::fs::write(&file, "int a;\nlong b;\n\nint c;\nint d;\nint e;\n").unwrap();
        let asked = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
        let open = |args: Vec<String>, assistant: Box<dyn Assistant>| {
            App::new(Repo::open(dir.path()).unwrap(), args, assistant).unwrap()
        };
        let mut app = open(Vec::new(), Box::new(Recorder(asked.clone())));
        let press = |app: &mut App, c| app.on_key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE));

        // Unstaged, staged, then the commits.
        let summaries: Vec<String> = (0..3).map(|i| app.info(i).unwrap().summary.clone()).collect();
        assert_eq!(summaries, ["Unstaged changes", "Staged changes", "second: change b"]);
        assert_eq!(app.commits[2], second);
        assert_eq!(app.detail.as_ref().unwrap().date, "not committed yet");
        let added: Vec<&str> =
            app.diff.lines.iter().filter(|l| l.kind == crate::git::LineKind::Add).map(|l| l.text.as_str()).collect();
        assert_eq!(added, ["int e;"]);
        // Not for a history that does not end at HEAD.
        assert_eq!(open(vec![format!("{second}~1")], Box::new(NoAssistant)).commits.len(), 1);

        // Questions work; changing them does not.
        press(&mut app, 'e');
        app.poll_assistant();
        assert!(asked.borrow()[0].contains("Unstaged changes"));
        press(&mut app, 'f');
        assert!(app.input.is_none() && app.status == "f changes a commit: commit these changes first");
        press(&mut app, 'S');
        assert_eq!(app.status, "changes not committed yet cannot be squashed");

        // Edited again: the entry follows, with its conversation, quietly.
        app.focus = Focus::Diff;
        app.cursor = 4;
        app.status.clear();
        let before = app.current_oid();
        std::fs::write(&file, "int a;\nlong b;\n\nint c;\nint d;\nint e;\nint f;\n").unwrap();
        assert!(app.reload());
        assert_ne!(app.current_oid(), before);
        assert!(!app.take_bell(), "no bell for changes");
        assert_eq!((app.selected, app.cursor, app.status.as_str()), (0, 4, ""));
        assert!(app.session().is_some(), "the conversation followed");
        assert!(!app.reload(), "nothing changed since");

        // Staged: the unstaged entry goes, the staged one is now on screen.
        stage();
        assert!(app.reload());
        assert_eq!((app.commits.len(), app.info(0).unwrap().summary.as_str()), (3, "Staged changes"));

        // Committed: a new commit, no changes left.
        let sig = git2::Signature::now("Ada", "ada@example.org").unwrap();
        let tree = git.find_tree(git.index().unwrap().write_tree().unwrap()).unwrap();
        let parent = git.find_commit(second).unwrap();
        let third = git.commit(Some("HEAD"), &sig, &sig, "third", &tree, &[&parent]).unwrap();
        assert!(app.reload());
        assert_eq!(app.commits, [third, second, parent.parent_id(0).unwrap()]);
        assert_eq!((app.current_oid(), app.status.as_str()), (third, "1 new commit (g in the commit list goes to it)"));
    }

    #[test]
    fn reload_picks_up_new_commits_and_keeps_the_selection() {
        let (dir, repo, second) = sample();
        let mut app = App::new(repo, Vec::new(), Box::new(NoAssistant)).unwrap();
        assert_eq!((app.commits.len(), app.current_oid()), (2, second));
        app.cursor = 3;
        assert!(!app.reload(), "nothing moved yet");

        let git = git2::Repository::open(dir.path()).unwrap();
        std::fs::write(dir.path().join("b.txt"), "hello again\n").unwrap();
        let third = commit(&git, "third\n");

        assert!(app.reload());
        assert_eq!(app.commits.len(), 3);
        assert_eq!(app.commits[0], third);
        // Still on the same commit, at the same place in its diff.
        assert_eq!((app.selected, app.current_oid(), app.cursor), (1, second, 3));
        assert!(app.fresh.contains(&third) && app.flashing() && app.take_bell());
        assert!(!app.take_bell(), "the bell rings once");
        assert!(app.status.starts_with("1 new commit"));

        // Looking at the new commit clears its marker.
        app.select(0);
        assert!(app.fresh.is_empty());
        assert!(!app.reload());
    }
}
