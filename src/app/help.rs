// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Eric Leblond

//! The keys that do something right now, for the `?` help window.

use super::lookup::Screen;
use super::{App, Focus};

pub struct Section {
    pub title: String,
    pub keys: Vec<(&'static str, String)>,
}

fn section(title: &'static str, keys: &[(&'static str, &str)]) -> Section {
    Section { title: title.into(), keys: keys.iter().map(|(k, d)| (*k, d.to_string())).collect() }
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
        } else if self.searching() {
            Some("end the search: n is the next commit again")
        } else if self.running.is_some() {
            Some("cancel Claude's running answer")
        } else if self.awaiting_reply() {
            Some("drop the fix Claude waits for an answer about")
        } else if self.asked.is_some() {
            Some("clear the highlight of the lines last asked about (a then asks about the commit)")
        } else if self.zoom {
            Some("leave zoom")
        } else {
            None
        }
    }

    /// The shortcuts available in the current context, most specific first.
    /// The texts say Claude: they are given the name of the assistant in use.
    pub fn help(&self) -> Vec<Section> {
        let name = self.assistant.name();
        let mut sections = self.help_as_claude();
        for s in &mut sections {
            s.title = s.title.replace("Claude", name);
            s.keys.iter_mut().for_each(|(_, what)| *what = what.replace("Claude", name));
        }
        sections
    }

    fn help_as_claude(&self) -> Vec<Section> {
        if self.awaiting_confirmation() {
            let keys = [
                ("y", "keep the resolution shown in the Claude pane and go on"),
                ("n  Esc", "drop the fix: the branch stays as it was"),
            ];
            let mut sections = vec![section("Claude resolved a conflict", &keys)];
            sections.extend(self.help_without_confirmation());
            return sections;
        }
        self.help_without_confirmation()
    }

    fn help_without_confirmation(&self) -> Vec<Section> {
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

        let pane = match self.focus {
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
                    ("<", "show more lines around the hunk"),
                    (">", "hide the lines last shown with <"),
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
                    ("y", "copy the last answer to the clipboard"),
                ],
            ),
        };

        let question = match (self.selection(), self.asked) {
            (Some(_), _) => "the selected lines",
            (None, Some(_)) => "the highlighted lines, as last time",
            (None, None) => "the commit",
        };
        let mut claude = vec![("e", self.explain_target().to_string())];
        if self.explain_target() != "explain the commit" {
            claude.push(("E", "explain the whole commit".into()));
        }
        claude.push(("a", format!("ask a question about {question}")));
        if self.awaiting_reply() {
            claude.push(("f", "answer Claude about the fix, which changed nothing so far".into()));
        } else {
            claude.push(("f", format!("have Claude change {question}, in a new commit after this one")));
        }
        claude.push((
            "r",
            if self.focus == Focus::Chat {
                "have Claude write its review, copied to paste in another session".into()
            } else {
                format!("comment on {question}, copied to paste in another session")
            },
        ));
        claude.push(("c", if self.chat_visible { "hide the Claude pane" } else { "show the Claude pane" }.into()));
        if self.running.is_some() {
            claude.push(("", "Claude is answering: a new question must wait or Esc".into()));
        }

        let mut anywhere = Vec::new();
        if self.focus != Focus::Message {
            let what = match self.focus {
                Focus::Commits => "search the titles, hashes, branches and tags",
                Focus::Chat => "search the conversation",
                _ => "search the diff",
            };
            anywhere.push(("/", what.to_string()));
        }
        if self.searching() {
            anywhere.push(("n/N", "next / previous match".into()));
        }
        anywhere.extend([
            ("Tab / Shift-Tab", "next / previous pane".to_string()),
            (if self.searching() { "J/K" } else { "J/K  n/p" }, "next / previous commit".into()),
            ("B", "first commit after the base branch, to review a branch in order".into()),
            ("S", "squash this commit into the one before it (press twice)".into()),
            ("t", if self.show_tests { "hide the tests in the diff" } else { "show the tests in the diff" }.into()),
            ("z", if self.zoom { "leave zoom" } else { "zoom the focused pane" }.into()),
            (
                "M",
                if self.mouse {
                    "leave the mouse to the terminal, to select text"
                } else {
                    "take the mouse back from the terminal"
                }
                .into(),
            ),
        ]);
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

        vec![
            pane,
            Section { title: "Claude".into(), keys: claude },
            Section { title: "Anywhere".into(), keys: anywhere },
        ]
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

    /// An assistant called otherwise than Claude.
    struct OpenCode;

    impl crate::assistant::Assistant for OpenCode {
        fn ask(&self, _: crate::assistant::Request) -> anyhow::Result<crate::assistant::Running> {
            anyhow::bail!("no assistant in tests")
        }

        fn name(&self) -> &'static str {
            "OpenCode"
        }
    }

    #[test]
    fn texts_name_the_assistant_in_use() {
        let (_dir, repo, _) = sample();
        let mut app = App::new(repo, Vec::new(), Box::new(OpenCode)).unwrap();
        app.focus = Focus::Chat;
        let help = app.help();
        assert_eq!(help[0].title, "OpenCode pane");
        assert_eq!(help[1].title, "OpenCode");
        let texts = help.iter().flat_map(|s| s.keys.iter().map(|(_, what)| what.as_str()));
        assert!(texts.clone().any(|what| what == "show the OpenCode pane"));
        assert!(!texts.chain(help.iter().map(|s| s.title.as_str())).any(|t| t.contains("Claude")));
        assert_eq!(app.assistant_name(), "OpenCode");
    }

    #[test]
    fn help_covers_every_pane_and_state() {
        let (_dir, repo, _) = sample();
        let asked = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
        let mut app = App::new(repo, Vec::new(), Box::new(crate::app::tests::Recorder(asked))).unwrap();
        let press = |app: &mut App, c| app.on_key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE));

        app.focus = Focus::Message;
        assert_eq!(app.help()[0].title, "Commit message");
        app.focus = Focus::Chat;
        assert_eq!(app.help()[0].title, "Claude pane");
        assert_eq!(describe(&app, "y").unwrap(), "copy the last answer to the clipboard");

        // Zoomed: q and Esc leave the zoom.
        press(&mut app, 'z');
        assert_eq!(
            (describe(&app, "z").unwrap(), describe(&app, "q").unwrap()),
            ("leave zoom".into(), "leave zoom".into())
        );
        assert_eq!(describe(&app, "Esc").unwrap(), "leave zoom");
        press(&mut app, 'z');

        // The mouse given to the terminal, the Claude pane hidden or shown.
        press(&mut app, 'M');
        assert_eq!(describe(&app, "M").unwrap(), "take the mouse back from the terminal");
        press(&mut app, 'M');
        assert_eq!(describe(&app, "M").unwrap(), "leave the mouse to the terminal, to select text");
        app.chat_visible = false;
        assert_eq!(describe(&app, "c").unwrap(), "show the Claude pane");
        app.chat_visible = true;
        assert_eq!(describe(&app, "c").unwrap(), "hide the Claude pane");

        // After a question about some lines, Esc forgets them.
        app.focus = Focus::Diff;
        app.cursor = app.diff.files[0].hunks[0].start + 1;
        press(&mut app, 'v');
        press(&mut app, 'e');
        assert!(app.running.is_some());
        assert_eq!(describe(&app, "Esc").unwrap(), "cancel Claude's running answer");
        assert!(app.help()[1].keys.iter().any(|(_, d)| d.starts_with("Claude is answering")));
        app.poll_assistant();
        assert_eq!(
            describe(&app, "Esc").unwrap(),
            "clear the highlight of the lines last asked about (a then asks about the commit)"
        );
        assert_eq!(describe(&app, "a").unwrap(), "ask a question about the highlighted lines, as last time");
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
