//! Application state and key handling. No drawing code lives here.

use std::collections::HashMap;

use anyhow::Result;
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use git2::Oid;

use crate::git::{CommitDetail, CommitDiff, CommitInfo, Repo};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Focus {
    Commits,
    Message,
    Diff,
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
        let max = self.total.saturating_sub(self.height);
        self.top = self.top.saturating_add_signed(delta).min(max);
    }
}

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
    pub message_view: Scroll,

    pub focus: Focus,
    pub zoom: bool,
    pub status: String,
    pub quit: bool,
}

impl App {
    pub fn new(repo: Repo, commits: Vec<Oid>) -> Result<Self> {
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
            message_view: Scroll::default(),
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
        self.message_view.top = 0;
        self.on_commit_changed();
    }

    fn on_commit_changed(&mut self) {}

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

    pub fn on_key(&mut self, key: KeyEvent) {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        if ctrl && key.code == KeyCode::Char('c') {
            self.quit = true;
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
            KeyCode::Esc => self.on_escape(),
            _ => return false,
        }
        true
    }

    fn on_escape(&mut self) {
        self.zoom = false;
    }

    fn focus_order(&self) -> Vec<Focus> {
        vec![Focus::Commits, Focus::Message, Focus::Diff]
    }

    fn cycle_focus(&mut self, step: isize) {
        let order = self.focus_order();
        let at = order.iter().position(|f| *f == self.focus).unwrap_or(0) as isize;
        self.focus = order[(at + step).rem_euclid(order.len() as isize) as usize];
    }

    fn scroll_focused(&mut self, delta: isize) {
        match self.focus {
            Focus::Commits => self.select_by(delta),
            Focus::Message => self.message_view.by(delta),
            Focus::Diff => self.set_cursor(self.cursor.saturating_add_signed(delta)),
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
            KeyCode::Char('l') | KeyCode::Right => self.diff_x += 8,
            KeyCode::Char('h') | KeyCode::Left => self.diff_x = self.diff_x.saturating_sub(8),
            _ => {}
        }
    }
}

impl App {
    /// Selected line range in the diff (inclusive), if any.
    pub fn selection(&self) -> Option<(usize, usize)> {
        None
    }

    /// One-line key reminder for the bottom bar.
    pub fn hints(&self) -> String {
        let common = "Tab pane  J/K commit  z zoom  q back/quit";
        match self.focus {
            Focus::Diff => format!("j/k move  [/] hunk  {{/}} file  h/l scroll  {common}"),
            _ => format!("j/k move  Enter diff  {common}"),
        }
    }
}
