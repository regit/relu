// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Eric Leblond

//! Searching for text in the diff on screen (`/`).

use std::ops::Range;

use super::{App, Focus};
use crate::git::CommitDiff;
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

fn matching_lines(diff: &CommitDiff, query: &str) -> Vec<usize> {
    let has = |i: &usize| !matches(&expand_tabs(&diff.lines[*i].text), query).is_empty();
    (0..diff.lines.len()).filter(has).collect()
}

impl App {
    /// Look for `query` from the line under the cursor on.
    pub(super) fn start_search(&mut self, query: &str) {
        self.search = Some(query.to_string());
        self.go_to_match(|found, cursor| found.iter().position(|l| *l >= cursor).unwrap_or(0));
    }

    /// Go to the next line that matches, or the previous one, around the
    /// ends of the diff.
    pub(super) fn search_again(&mut self, forward: bool) {
        self.go_to_match(|found, cursor| {
            if forward {
                found.iter().position(|l| *l > cursor).unwrap_or(0)
            } else {
                found.iter().rposition(|l| *l < cursor).unwrap_or(found.len() - 1)
            }
        });
    }

    /// Put the cursor on the matching line that `choose` picks among them,
    /// given the cursor. It is not called without any.
    fn go_to_match(&mut self, choose: impl Fn(&[usize], usize) -> usize) {
        let Some(query) = self.search.clone() else { return };
        let found = matching_lines(&self.diff, &query);
        if found.is_empty() {
            let hidden = self.hidden_tests().is_some() && !matching_lines(self.whole_diff(), &query).is_empty();
            let hint = if hidden { ", but in the hidden tests (t shows them)" } else { "" };
            self.status = format!("\"{query}\" is not in this diff{hint}");
            return;
        }
        let chosen = choose(&found, self.cursor);
        self.set_cursor(found[chosen]);
        self.status = format!("\"{query}\": line {} of {} (n next, N previous)", chosen + 1, found.len());
        // Off screen: in the middle of the pane, to be seen in its context.
        let view = &mut self.diff_view;
        if !(view.top..view.top + view.height).contains(&self.cursor) {
            view.top = self.cursor.saturating_sub(view.height / 2);
        }
        self.show_column_of(&query);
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
        assert_eq!(app.search, None);
        press(&mut app, KeyCode::Char('n'));
        assert_eq!(app.selected, 1);
    }
}
