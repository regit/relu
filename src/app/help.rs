// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Eric Leblond

//! The keys that do something right now, for the `?` help window.

use super::lookup::Screen;
use super::{App, EXPAND_BY, Focus, shrink_step};
use crate::git::Toward;

pub struct Section {
    pub title: &'static str,
    pub keys: Vec<(&'static str, String)>,
}

fn section(title: &'static str, keys: &[(&'static str, &str)]) -> Section {
    Section { title, keys: keys.iter().map(|(k, d)| (*k, d.to_string())).collect() }
}

const MOVE: (&str, &str) = ("j/k  ↓/↑", "one line down / up");
const PAGE: (&str, &str) = ("PgDn/PgUp  Space/b", "one page down / up");
const HALF: (&str, &str) = ("Ctrl-d/Ctrl-u", "half a page down / up");

impl App {
    /// What `e` would explain, given the selection, the pane and the cursor.
    fn explain_target(&self) -> &'static str {
        let in_hunk = self.diff.lines.get(self.cursor).is_some_and(|l| l.hunk.is_some());
        match (self.selection(), self.focus == Focus::Diff && in_hunk) {
            (Some(_), _) => "explain the selected lines",
            (None, true) => "explain the hunk under the cursor",
            (None, false) => "explain the commit",
        }
    }

    /// What `Esc` would do, if anything.
    fn escape_target(&self) -> Option<&'static str> {
        if self.anchor.is_some() {
            Some("drop the selection")
        } else if self.running.is_some() {
            Some("cancel Claude's running answer")
        } else if self.asked.is_some() {
            Some("clear the highlight of the lines last asked about")
        } else if self.zoom {
            Some("leave zoom")
        } else {
            None
        }
    }

    /// What `<` and `>` would do to the hunk under the cursor, if it is in
    /// one.
    fn hunk_keys(&self) -> Vec<(&'static str, String)> {
        let Some((f, h)) = self.hunk_at_cursor() else {
            return Vec::new();
        };
        let hunk = &self.diff.files[f].hunks[h];
        let toward = hunk.nearer_end(self.cursor);
        let side = if toward == Toward::Above { "above" } else { "below" };
        let lines = |n: u32| if n == 1 { "1 line".to_string() } else { format!("{n} lines") };

        // Lines that could still be shown; the end of the file needs its length.
        let room = self.hunk_source(f).map(|(content, old)| {
            let (from, to) = self.diff.gap(f, h, toward, content.lines().count() as u32, old);
            to.saturating_sub(from)
        });
        let grow = match room {
            Some(0) => format!("nothing more to show {side} this hunk: it reaches {}", self.bound(f, h, toward)),
            Some(n) => {
                let n = n.min(EXPAND_BY);
                format!("show {n} more {} {side} this hunk", if n == 1 { "line" } else { "lines" })
            }
            None => format!("show more lines {side} this hunk"),
        };
        let added = hunk.added(toward);
        let shrink = match added {
            0 => format!("nothing to hide {side} this hunk: only lines shown with < can be"),
            n => format!("hide the {} last shown {side} this hunk", lines(shrink_step(n))),
        };
        vec![("<", grow), (">", shrink)]
    }

    /// The shortcuts available in the current context, most specific first.
    pub fn help(&self) -> Vec<Section> {
        let quit = section("Always", &[("?", "this help"), ("Ctrl-c", "quit")]);
        if self.lookup.picker.is_some() {
            let keys = [("a … z", "look up the symbol with that letter"), ("any other key", "cancel")];
            return vec![section("Choosing a symbol", &keys), quit];
        }
        match self.lookup.stack.last() {
            Some(Screen::Peek(peek)) if peek.show_refs => {
                let keys = [
                    ("j/k  ↓/↑", "choose the next / previous use"),
                    PAGE,
                    ("g/G", "first / last use"),
                    ("Enter", "open the file at the chosen use"),
                    ("r", "back to the definition"),
                    ("q  Esc", "back one step"),
                ];
                return vec![section("Uses of a symbol", &keys), quit];
            }
            Some(Screen::Peek(peek)) => {
                let mut keys = vec![MOVE, PAGE, HALF, ("g/G", "top / bottom")];
                keys.push(("r", "show where the symbol is used"));
                if peek.defs.len() > 1 {
                    keys.push(("Tab", "choose the next definition"));
                }
                if !peek.defs.is_empty() {
                    keys.push(("Enter", "open the file at the chosen definition"));
                }
                keys.push(("e", "ask Claude to explain this symbol"));
                keys.push(("q  Esc", "back one step"));
                return vec![section("Symbol peek", &keys), quit];
            }
            Some(Screen::File(_)) => {
                let keys = [
                    MOVE,
                    PAGE,
                    HALF,
                    ("g/G", "first / last line"),
                    ("h/l  ←/→", "scroll sideways"),
                    ("d", "look up a symbol of the line under the cursor"),
                    ("q  Esc", "back one step"),
                ];
                return vec![section("File view", &keys), quit];
            }
            None => {}
        }

        let mut pane = match self.focus {
            Focus::Commits => section(
                "Commit list",
                &[MOVE, PAGE, HALF, ("g/G", "newest / oldest commit"), ("Enter", "go to the diff")],
            ),
            Focus::Message => section("Commit message", &[MOVE, PAGE, HALF, ("g/G", "top / bottom")]),
            Focus::Diff if self.anchor.is_some() => section(
                "Diff, selecting lines",
                &[
                    MOVE,
                    PAGE,
                    ("[ / ]  { / }", "extend to the previous / next hunk, file"),
                    ("v", "drop the selection"),
                ],
            ),
            Focus::Diff => section(
                "Diff",
                &[
                    MOVE,
                    PAGE,
                    HALF,
                    ("g/G", "top / bottom"),
                    ("[ / ]", "previous / next hunk"),
                    ("{ / }", "previous / next file"),
                    ("h/l  ←/→", "scroll sideways"),
                    ("v", "start selecting lines"),
                    ("d", "look up a symbol of the line under the cursor"),
                ],
            ),
            Focus::Chat => section(
                "Claude pane",
                &[
                    MOVE,
                    PAGE,
                    HALF,
                    ("g/G", "top / newest text (G follows the answer)"),
                    ("d", "look up a symbol quoted in the visible part of the answer"),
                ],
            ),
        };

        if self.focus == Focus::Diff {
            // After the moves between hunks and files, which come first.
            let at = pane.keys.iter().position(|(k, _)| k.starts_with("[ / ]")).map_or(pane.keys.len(), |i| i + 1);
            let at = if self.anchor.is_some() { at } else { at + 1 };
            pane.keys.splice(at..at, self.hunk_keys());
        }

        let question = if self.selection().is_some() { "the selected lines" } else { "the commit" };
        let mut claude = vec![("e", self.explain_target().to_string())];
        if self.explain_target() != "explain the commit" {
            claude.push(("E", "explain the whole commit".into()));
        }
        claude.push(("a", format!("ask a question about {question}")));
        claude.push(("c", if self.chat_visible { "hide the Claude pane" } else { "show the Claude pane" }.into()));
        if self.running.is_some() {
            claude.push(("", "Claude is answering: a new question must wait or Esc".into()));
        }

        let mut anywhere = vec![
            ("Tab / Shift-Tab", "next / previous pane".to_string()),
            ("J/K  n/p", "next / previous commit".into()),
            ("z", if self.zoom { "leave zoom" } else { "zoom the focused pane" }.into()),
        ];
        if let Some(what) = self.escape_target() {
            anywhere.push(("Esc", what.into()));
        }
        let back = match (self.zoom, self.focus) {
            (true, _) => "leave zoom",
            (false, Focus::Commits) => "quit",
            (false, _) => "back to the commit list",
        };
        anywhere.push(("q", back.into()));
        anywhere.push(("Q  Ctrl-c", "quit".into()));
        anywhere.push(("?", "this help".into()));

        vec![pane, Section { title: "Claude", keys: claude }, Section { title: "Anywhere", keys: anywhere }]
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::tests::NoAssistant;
    use crate::git::tests::sample;
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

    fn describe(app: &App, key: &str) -> Option<String> {
        app.help().into_iter().flat_map(|s| s.keys).find(|(k, _)| *k == key).map(|(_, d)| d)
    }

    #[test]
    fn help_follows_the_context() {
        let (_dir, repo, _) = sample();
        let mut app = App::new(repo, Vec::new(), Box::new(NoAssistant)).unwrap();
        let press = |app: &mut App, c| app.on_key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE));

        assert_eq!(app.help()[0].title, "Commit list");
        assert_eq!(describe(&app, "e").unwrap(), "explain the commit");
        assert_eq!(describe(&app, "q").unwrap(), "quit");
        assert_eq!(describe(&app, "E"), None, "E adds nothing when e already explains the commit");
        assert_eq!(describe(&app, "Esc"), None, "nothing to escape from");

        // In the diff, on a line of a hunk.
        app.focus = Focus::Diff;
        app.cursor = app.diff.files[0].hunks[0].start + 1;
        assert_eq!(app.help()[0].title, "Diff");
        assert_eq!(describe(&app, "e").unwrap(), "explain the hunk under the cursor");
        assert_eq!(describe(&app, "E").unwrap(), "explain the whole commit");
        assert_eq!(describe(&app, "q").unwrap(), "back to the commit list");

        press(&mut app, 'v');
        assert_eq!(app.help()[0].title, "Diff, selecting lines");
        assert_eq!(describe(&app, "a").unwrap(), "ask a question about the selected lines");
        assert_eq!(describe(&app, "Esc").unwrap(), "drop the selection");
    }


    #[test]
    fn help_says_what_angle_brackets_would_do_to_the_hunk() {
        let dir = tempfile::tempdir().unwrap();
        let git = git2::Repository::init(dir.path()).unwrap();
        let old: Vec<String> = (1..=14).map(|i| format!("line {i}")).collect();
        std::fs::write(dir.path().join("f.txt"), old.join("\n") + "\n").unwrap();
        crate::git::tests::commit(&git, "first\n");
        let mut new = old.clone();
        new[11] = "changed".into();
        std::fs::write(dir.path().join("f.txt"), new.join("\n") + "\n").unwrap();
        crate::git::tests::commit(&git, "second\n");
        let repo = crate::git::Repo::open(dir.path()).unwrap();
        let mut app = App::new(repo, Vec::new(), Box::new(NoAssistant)).unwrap();
        let press = |app: &mut App, c| app.on_key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE));
        app.focus = Focus::Diff;

        // The hunk shows lines 9 to 14 out of 14.
        app.cursor = 0;
        assert_eq!(describe(&app, "<"), None, "not in a hunk");
        app.cursor = app.diff.files[0].hunks[0].start;
        assert_eq!(describe(&app, "<").unwrap(), "show 8 more lines above this hunk");
        assert_eq!(describe(&app, ">").unwrap(), "nothing to hide above this hunk: only lines shown with < can be");
        press(&mut app, '<');
        assert_eq!(describe(&app, "<").unwrap(), "nothing more to show above this hunk: it reaches the start of the file");
        assert_eq!(describe(&app, ">").unwrap(), "hide the 8 lines last shown above this hunk");

        app.cursor = app.diff.files[0].hunks[0].end - 1;
        assert_eq!(describe(&app, "<").unwrap(), "nothing more to show below this hunk: it reaches the end of the file");

        // While selecting too.
        press(&mut app, 'v');
        assert!(describe(&app, ">").unwrap().starts_with("nothing to hide below"));
    }
    #[test]
    fn question_mark_opens_help_and_the_next_key_only_closes_it() {
        let (_dir, repo, _) = sample();
        let mut app = App::new(repo, Vec::new(), Box::new(NoAssistant)).unwrap();
        let press = |app: &mut App, c| app.on_key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE));
        press(&mut app, '?');
        assert!(app.help_open);
        press(&mut app, 'q');
        assert!(!app.help_open && !app.quit, "q closed the help instead of quitting");
        press(&mut app, 'q');
        assert!(app.quit);
    }
}
