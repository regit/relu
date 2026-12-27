// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Eric Leblond

//! Searching for text (`/`) in the commit list, the diff or the conversation:
//! each keeps its own search.

use std::ops::Range;

use super::line::LineEdit;
use super::{App, Focus, Follow, Input, Purpose};
use crate::git::CommitDiff;
use crate::prompt::Scope;
use crate::text::expand_tabs;

/// Where `query` is in `text`, in characters. Case only matters when the
/// query has capitals.
pub fn matches(text: &str, query: &str) -> Vec<Range<usize>> {
    let exact = query.chars().any(char::is_uppercase);
    // One character for one, so that positions hold.
    let fold = |c: char| if exact { c } else { c.to_lowercase().next().unwrap_or(c) };
    let text: Vec<char> = text.chars().map(fold).collect();
    let query: Vec<char> = query.chars().map(fold).collect();
    let mut out = Vec::new();
    let mut i = 0;
    while !query.is_empty() && i + query.len() <= text.len() {
        if text[i..].starts_with(&query) {
            out.push(i..i + query.len());
            i += query.len();
        } else {
            i += 1;
        }
    }
    out
}

/// Whether `query` is the beginning of the hash `sha`: long enough not to be
/// one by chance.
pub fn is_hash(sha: &str, query: &str) -> bool {
    query.len() >= 4 && sha.starts_with(&query.to_lowercase())
}

fn matching_lines(diff: &CommitDiff, query: &str) -> Vec<usize> {
    let has = |i: &usize| !matches(&expand_tabs(&diff.lines[*i].text), query).is_empty();
    (0..diff.lines.len()).filter(has).collect()
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Step {
    /// The match here, or the next one.
    Here,
    Next,
    Previous,
}

impl Step {
    /// Which of the lines `found`, of which there is one at least, to go to
    /// from line `at`.
    fn choose(self, found: &[usize], at: usize) -> usize {
        match self {
            Self::Here => found.iter().position(|l| *l >= at).unwrap_or(0),
            Self::Next => found.iter().position(|l| *l > at).unwrap_or(0),
            Self::Previous => found.iter().rposition(|l| *l < at).unwrap_or(found.len() - 1),
        }
    }
}

impl App {
    /// A search is active in the focused pane.
    pub fn searching(&self) -> bool {
        self.searches.contains_key(&self.focus)
    }

    /// Open the line where the text to look for is typed.
    pub(super) fn open_search(&mut self) {
        if self.focus == Focus::Message {
            self.status = format!("/ searches the commit list, the diff or the {} pane", self.assistant.name());
            return;
        }
        self.input = Some(Input { scope: Scope::Commit, line: LineEdit::default(), purpose: Purpose::Search });
    }

    /// Look for `query` in the focused pane, from where it is on.
    pub(super) fn start_search(&mut self, query: &str) {
        self.searches.insert(self.focus, query.to_string());
        if self.focus == Focus::Chat {
            self.chat_match = None;
        }
        self.go_to(query, Step::Here);
    }

    /// Go to the next match, or the previous one, around the ends.
    pub(super) fn search_again(&mut self, forward: bool) {
        if let Some(query) = self.searches.get(&self.focus).cloned() {
            self.go_to(&query, if forward { Step::Next } else { Step::Previous });
        }
    }

    fn go_to(&mut self, query: &str, step: Step) {
        match self.focus {
            Focus::Commits => self.go_to_commit(query, step),
            Focus::Chat => self.go_to_said(query, step),
            _ => self.go_to_line(query, step),
        }
    }

    /// Select a commit that matches. Those not on screen yet are read for
    /// this, so it stops at the first one found.
    fn go_to_commit(&mut self, query: &str, step: Step) {
        let (n, at) = (self.commits.len(), self.selected);
        let found = match step {
            Step::Here => (0..n).map(|i| (at + i) % n).find(|i| self.commit_matches(*i, query)),
            Step::Next => (1..=n).map(|i| (at + i) % n).find(|i| self.commit_matches(*i, query)),
            Step::Previous => (1..=n).map(|i| (at + n - i) % n).find(|i| self.commit_matches(*i, query)),
        };
        match found {
            Some(idx) => {
                self.select(idx);
                self.status = format!("\"{query}\": commit {} of {n} (n next, N previous)", idx + 1);
            }
            None => self.status = format!("\"{query}\" is in no title, hash, branch or tag of the list"),
        }
    }

    fn commit_matches(&mut self, idx: usize, query: &str) -> bool {
        let oid = self.commits[idx];
        let has = |text: &str| !matches(text, query).is_empty();
        (self.pending_of(oid).is_none() && is_hash(&oid.to_string(), query))
            || self.labels.get(&oid).is_some_and(|labels| labels.iter().any(|l| has(&l.name)))
            || self.info(idx).is_some_and(|info| has(&info.summary))
    }

    /// Scroll the conversation to a line that matches, as it is drawn.
    fn go_to_said(&mut self, query: &str, step: Step) {
        let oid = self.current_oid();
        let lines = self.chat_cache.as_ref().filter(|(key, _)| key.0 == oid).map_or(&[][..], |(_, lines)| lines);
        let has = |i: &usize| !matches(&lines[*i].to_string(), query).is_empty();
        let found: Vec<usize> = (0..lines.len()).filter(has).collect();
        if found.is_empty() {
            self.chat_match = None;
            self.status = format!("\"{query}\" is not in this conversation");
            return;
        }
        let view = &mut self.chat_view;
        let visible = view.top..view.top + view.height;
        // From the last match, unless the pane was scrolled away from it.
        let chosen = match self.chat_match.filter(|l| visible.contains(l)) {
            Some(last) => step.choose(&found, last),
            None if step == Step::Previous => step.choose(&found, view.top),
            None => Step::Here.choose(&found, view.top),
        };
        let line = found[chosen];
        if !visible.contains(&line) {
            view.top = line.saturating_sub(view.height / 2).min(view.max_top());
        }
        self.chat_match = Some(line);
        self.chat_follow = Follow::Off;
        self.status = format!("\"{query}\": line {} of {} (n next, N previous)", chosen + 1, found.len());
    }

    /// Put the cursor of the diff on a line that matches.
    fn go_to_line(&mut self, query: &str, step: Step) {
        let found = matching_lines(&self.diff, query);
        if found.is_empty() {
            let hidden = self.hidden_tests().is_some() && !matching_lines(self.whole_diff(), query).is_empty();
            let hint = if hidden { ", but in the hidden tests (t shows them)" } else { "" };
            self.status = format!("\"{query}\" is not in this diff{hint}");
            return;
        }
        let chosen = step.choose(&found, self.cursor);
        self.set_cursor(found[chosen]);
        self.status = format!("\"{query}\": line {} of {} (n next, N previous)", chosen + 1, found.len());
        // Off screen: in the middle of the pane, to be seen in its context.
        let view = &mut self.diff_view;
        if !(view.top..view.top + view.height).contains(&self.cursor) {
            view.top = self.cursor.saturating_sub(view.height / 2);
        }
        self.show_column_of(query);
    }

    /// Scroll sideways when the first match of the line under the cursor is
    /// out of the pane.
    fn show_column_of(&mut self, query: &str) {
        let Some(pane) = self.panes.iter().find(|p| p.0 == Focus::Diff) else { return };
        let width = usize::from(pane.1.width.saturating_sub(2));
        let text = expand_tabs(&self.diff.lines[self.cursor].text);
        let Some(at) = matches(&text, query).into_iter().next() else { return };
        // After the sign of the line.
        let (start, end) = (at.start + 1, at.end + 1);
        if end <= width {
            self.diff_x = 0;
        } else if start < self.diff_x || end > self.diff_x + width {
            self.diff_x = start.saturating_sub(width / 2);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::tests::NoAssistant;
    use crate::git::Repo;
    use crate::git::tests::commit;
    use crossterm::event::{KeyCode, KeyEvent};

    #[test]
    fn capitals_make_the_case_matter() {
        assert_eq!(matches("Foo foo", "foo"), [0..3, 4..7]);
        assert_eq!(matches("Foo foo", "Foo").len(), 1);
        assert_eq!(matches("é Été été", "été"), [2..5, 6..9]);
        assert!(matches("aaa", "").is_empty() && matches("a", "ab").is_empty());
        assert_eq!(matches("aaaa", "aa"), [0..2, 2..4]);
    }

    #[test]
    fn a_search_steps_through_the_diff_until_dropped() {
        let dir = tempfile::tempdir().unwrap();
        let git = git2::Repository::init(dir.path()).unwrap();
        let write = |name: &str, text: &str| std::fs::write(dir.path().join(name), text).unwrap();
        write("a.c", "old\n");
        commit(&git, "first\n");
        write("a.c", &format!("int needle;\nx\n{}Needle\n", " ".repeat(200)));
        write("test_a.py", "only_here\n");
        commit(&git, "second\n");
        let mut app = App::new(Repo::open(dir.path()).unwrap(), Vec::new(), Box::new(NoAssistant)).unwrap();
        let press = |app: &mut App, code| app.on_key(KeyEvent::from(code));
        let search = |app: &mut App, text: &str| {
            press(app, KeyCode::Char('/'));
            text.chars().for_each(|c| press(app, KeyCode::Char(c)));
            press(app, KeyCode::Enter);
        };
        let text = |app: &App| app.diff.lines[app.cursor].text.trim().to_string();

        app.focus = Focus::Diff;
        app.panes = vec![(Focus::Diff, ratatui::layout::Rect::new(0, 0, 82, 20))];
        search(&mut app, "needle");
        assert_eq!((text(&app).as_str(), app.diff_x), ("int needle;", 0));
        assert_eq!(app.status, "\"needle\": line 1 of 2 (n next, N previous)");
        press(&mut app, KeyCode::Char('n'));
        assert_eq!((text(&app).as_str(), app.diff_x), ("Needle", 161), "scrolled to the match");
        // Around the end, and back.
        press(&mut app, KeyCode::Char('n'));
        assert_eq!((text(&app).as_str(), app.diff_x), ("int needle;", 0));
        press(&mut app, KeyCode::Char('N'));
        assert_eq!(text(&app), "Needle");

        // Not found: the cursor stays.
        let before = app.cursor;
        press(&mut app, KeyCode::Char('t'));
        search(&mut app, "only_here");
        assert_eq!(app.status, "\"only_here\" is not in this diff, but in the hidden tests (t shows them)");
        search(&mut app, "nowhere");
        assert_eq!((app.status.as_str(), app.cursor), ("\"nowhere\" is not in this diff", before));

        // Dropped, n goes to the next commit again; so it does in other panes.
        app.focus = Focus::Commits;
        press(&mut app, KeyCode::Char('n'));
        assert_eq!(app.selected, 1);
        press(&mut app, KeyCode::Char('p'));
        app.focus = Focus::Diff;
        press(&mut app, KeyCode::Char('n'));
        assert_eq!(app.selected, 0);
        press(&mut app, KeyCode::Esc);
        assert!(app.searches.is_empty());
        press(&mut app, KeyCode::Char('n'));
        assert_eq!(app.selected, 1);
    }

    fn search(app: &mut App, text: &str) {
        app.on_key(KeyEvent::from(KeyCode::Char('/')));
        text.chars().for_each(|c| app.on_key(KeyEvent::from(KeyCode::Char(c))));
        app.on_key(KeyEvent::from(KeyCode::Enter));
    }

    #[test]
    fn commits_are_found_by_title_hash_and_branch() {
        let (dir, _repo, second) = crate::git::tests::sample();
        let git = git2::Repository::open(dir.path()).unwrap();
        for title in ["third: B again\n", "fourth\n"] {
            std::fs::write(dir.path().join("b.txt"), title).unwrap();
            commit(&git, title);
        }
        git.branch("topic", &git.find_commit(second).unwrap(), false).unwrap();
        let mut app = App::new(Repo::open(dir.path()).unwrap(), Vec::new(), Box::new(NoAssistant)).unwrap();
        let press = |app: &mut App, code| app.on_key(KeyEvent::from(code));

        search(&mut app, " b");
        assert_eq!((app.selected, app.status.as_str()), (1, "\" b\": commit 2 of 4 (n next, N previous)"));
        press(&mut app, KeyCode::Char('n'));
        assert_eq!(app.selected, 2);
        press(&mut app, KeyCode::Char('n'));
        assert_eq!(app.selected, 1, "around the end");
        press(&mut app, KeyCode::Char('N'));
        assert_eq!(app.selected, 2);
        press(&mut app, KeyCode::Char('J'));
        assert_eq!(app.selected, 3, "J is still the next commit");
        // The whole hash, or its beginning.
        search(&mut app, &second.to_string());
        assert_eq!(app.current_oid(), second);
        press(&mut app, KeyCode::Char('g'));
        search(&mut app, "topic");
        assert_eq!(app.current_oid(), second);
        search(&mut app, "nowhere");
        assert_eq!(app.current_oid(), second);
        assert_eq!(app.status, "\"nowhere\" is in no title, hash, branch or tag of the list");
        assert!(is_hash("abcdef", "ABCD") && !is_hash("abcdef", "abc") && !is_hash("abcdef", "bcde"));
        // The diff has a search of its own; the message has none.
        app.focus = Focus::Diff;
        assert!(!app.searching());
        app.focus = Focus::Message;
        press(&mut app, KeyCode::Char('/'));
        assert!(app.input.is_none() && app.status.starts_with("/ searches the commit list"), "{}", app.status);
    }

    #[test]
    fn the_conversation_scrolls_to_what_is_searched() {
        let (_dir, repo, _) = crate::git::tests::sample();
        let mut app = App::new(repo, Vec::new(), Box::new(NoAssistant)).unwrap();
        let lines = (0..50).map(|i| if i % 20 == 5 { "a Name here" } else { "-" }.into()).collect();
        app.chat_cache = Some(((app.current_oid(), 0, 0), lines));
        (app.chat_view.height, app.chat_view.total) = (10, 50);
        app.chat_visible = true;
        app.focus = Focus::Chat;
        search(&mut app, "name");
        assert_eq!((app.chat_match, app.chat_view.top, app.chat_follow), (Some(5), 0, Follow::Off));
        let press = |app: &mut App, c| app.on_key(KeyEvent::from(KeyCode::Char(c)));
        press(&mut app, 'n');
        assert_eq!((app.chat_match, app.chat_view.top), (Some(25), 20));
        press(&mut app, 'n');
        assert_eq!((app.chat_match, app.chat_view.top), (Some(45), 40));
        assert_eq!(app.status, "\"name\": line 3 of 3 (n next, N previous)");
        // Scrolled elsewhere: from there.
        press(&mut app, 'g');
        press(&mut app, 'n');
        assert_eq!(app.chat_match, Some(5));
        press(&mut app, 'N');
        assert_eq!(app.chat_match, Some(45));
        search(&mut app, "nowhere");
        assert_eq!((app.chat_match, app.status.as_str()), (None, "\"nowhere\" is not in this conversation"));
    }
}
