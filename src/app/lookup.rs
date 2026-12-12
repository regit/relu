//! Looking up a symbol seen in the diff, in a file or in an answer: pick an
//! identifier, peek at its documentation and definition, open the file.

use std::path::Path;

use crossterm::event::{KeyCode, KeyEvent};
use git2::Oid;
use ratatui::text::Line;

use super::{App, Focus, Scroll, motion};
use crate::git::LineKind;
use crate::highlight::Styled;
use crate::markdown;
use crate::prompt::Scope;
use crate::symbols::{self, Definition};
use crate::text::expand_tabs;

/// A position in a file, as a language server wants it.
#[derive(Clone, Debug, PartialEq)]
pub struct Place {
    pub path: String,
    /// 0-based line.
    pub line: usize,
    /// 0-based column, in UTF-16 units.
    pub col: usize,
    /// Commit the file content is taken from; None for the file on disk.
    pub rev: Option<Oid>,
}

/// An identifier offered for lookup.
#[derive(Clone, Debug, PartialEq)]
pub struct Candidate {
    pub name: String,
    /// Where it was seen, when that is a position in a file.
    pub at: Option<Place>,
}

/// What is known about a symbol.
pub struct Peek {
    pub symbol: String,
    /// Who answered: a language server or the text search.
    pub source: String,
    /// Documentation, as markdown.
    pub hover: Option<String>,
    pub defs: Vec<Definition>,
    /// The definition `Enter` opens.
    pub chosen: usize,
    /// What is still being waited for, if anything.
    pub pending: Option<String>,
    pub view: Scroll,
    /// The content as drawn last time, with the width it was drawn for.
    pub rendered: Option<(usize, Vec<Line<'static>>)>,
}

/// A file opened at a definition.
pub struct FileView {
    pub path: String,
    pub rev: Option<Oid>,
    pub lines: Vec<String>,
    /// Syntax colours of the (tab-expanded) lines.
    pub styles: Option<Vec<Styled>>,
    pub cursor: usize,
    pub view: Scroll,
    /// Horizontal scroll, in columns.
    pub x: usize,
}

pub enum Screen {
    Peek(Peek),
    File(FileView),
}

/// Lookup screens are stacked over the panes: a peek, the file it leads
/// to, a peek from a symbol of that file, and so on. `q` goes back one.
#[derive(Default)]
pub struct Lookup {
    /// Identifiers to choose from, when a line has several.
    pub picker: Option<Vec<Candidate>>,
    pub stack: Vec<Screen>,
}

/// Files longer than this are shown without syntax colours.
const MAX_HIGHLIGHTED_FILE: usize = 20_000;
/// One letter per candidate.
const MAX_CANDIDATES: usize = 26;

fn utf16_col(text: &str, byte: usize) -> usize {
    text[..byte].encode_utf16().count()
}

impl App {
    /// Handle a key if it concerns symbol lookup. Returns true when it did.
    pub(super) fn on_lookup_key(&mut self, key: KeyEvent, ctrl: bool) -> bool {
        if let Some(candidates) = self.lookup.picker.take() {
            if let KeyCode::Char(c @ 'a'..='z') = key.code
                && let Some(candidate) = candidates.get(c as usize - 'a' as usize)
            {
                self.look_up(candidate.clone());
            }
            return true;
        }
        let closing = matches!(key.code, KeyCode::Esc | KeyCode::Char('q'));
        match self.lookup.stack.last_mut() {
            None => {
                if key.code == KeyCode::Char('d') && !ctrl {
                    self.start_lookup();
                    return true;
                }
                return false;
            }
            Some(_) if closing => {
                self.lookup.stack.pop();
            }
            Some(Screen::Peek(peek)) => {
                if let Some(delta) = motion(key, ctrl, peek.view.height) {
                    peek.view.by(delta);
                    return true;
                }
                match key.code {
                    KeyCode::Tab if !peek.defs.is_empty() => {
                        peek.chosen = (peek.chosen + 1) % peek.defs.len();
                        peek.rendered = None;
                    }
                    KeyCode::Enter => {
                        if let Some(def) = peek.defs.get(peek.chosen).cloned() {
                            self.open_definition(&def);
                        }
                    }
                    KeyCode::Char('e') => {
                        let name = peek.symbol.clone();
                        self.lookup.stack.clear();
                        let question = format!(
                            "Explain `{name}`: what it does, what its parameters and return value mean, and how this commit uses it."
                        );
                        self.ask(Scope::Commit, format!("Explain `{name}`"), &question);
                    }
                    _ => {}
                }
            }
            Some(Screen::File(file)) => {
                if let Some(delta) = motion(key, ctrl, file.view.height) {
                    file.cursor = file.cursor.saturating_add_signed(delta).min(file.lines.len().saturating_sub(1));
                    return true;
                }
                match key.code {
                    KeyCode::Char('l') | KeyCode::Right => file.x += 8,
                    KeyCode::Char('h') | KeyCode::Left => file.x = file.x.saturating_sub(8),
                    KeyCode::Char('d') => self.start_lookup(),
                    _ => {}
                }
            }
        }
        true
    }

    /// Offer the identifiers of the line under the cursor (or of the code
    /// quoted in the answer on screen) for lookup.
    fn start_lookup(&mut self) {
        let mut candidates = match self.candidates() {
            Ok(candidates) => candidates,
            Err(why) => {
                self.status = why.into();
                return;
            }
        };
        candidates.truncate(MAX_CANDIDATES);
        match candidates.len() {
            0 => self.status = "no identifier to look up here".into(),
            1 => self.look_up(candidates.remove(0)),
            _ => self.lookup.picker = Some(candidates),
        }
    }

    pub(super) fn candidates(&self) -> Result<Vec<Candidate>, &'static str> {
        let in_line = |text: &str, place: Option<(&str, usize, Option<Oid>)>| -> Vec<Candidate> {
            symbols::identifiers(text)
                .into_iter()
                .map(|(name, byte)| Candidate {
                    name,
                    at: place.map(|(path, line, rev)| Place { path: path.into(), line, col: utf16_col(text, byte), rev }),
                })
                .collect()
        };
        if let Some(Screen::File(file)) = self.lookup.stack.last() {
            let text = file.lines.get(file.cursor).map_or("", String::as_str);
            return Ok(in_line(text, Some((&file.path, file.cursor, file.rev))));
        }
        match self.focus {
            Focus::Diff => {
                let Some(l) = self.diff.lines.get(self.cursor) else {
                    return Ok(Vec::new());
                };
                // A removed line is not in the commit's file: no position for it.
                let line = l.new_no.filter(|_| matches!(l.kind, LineKind::Add | LineKind::Context));
                let path = self.diff.files[l.file].path.as_str();
                Ok(in_line(&l.text, line.map(|n| (path, n as usize - 1, Some(self.current_oid())))))
            }
            Focus::Chat => {
                // Identifiers in the code quoted by the part of the answer on screen.
                let lines = self.chat_cache.as_ref().map_or(&[][..], |(_, lines)| lines);
                let mut names: Vec<Candidate> = Vec::new();
                for line in lines.iter().skip(self.chat_view.top).take(self.chat_view.height) {
                    for span in line.spans.iter().filter(|s| s.style.fg == Some(markdown::CODE_FG)) {
                        for candidate in in_line(&span.content, None) {
                            if !names.contains(&candidate) {
                                names.push(candidate);
                            }
                        }
                    }
                }
                Ok(names)
            }
            _ => Err("d looks up a symbol: use it in the diff or in the Claude pane"),
        }
    }

    /// Open a peek on a symbol.
    fn look_up(&mut self, candidate: Candidate) {
        let defs = symbols::search(&self.repo, self.current_oid(), &candidate.name);
        self.lookup.stack.push(Screen::Peek(Peek {
            symbol: candidate.name,
            source: "text search".into(),
            hover: None,
            defs,
            chosen: 0,
            pending: None,
            view: Scroll::default(),
            rendered: None,
        }));
    }

    fn read_file(&self, path: &str, rev: Option<Oid>) -> Option<String> {
        match rev {
            Some(oid) => self.repo.file_at(oid, path),
            None if Path::new(path).is_absolute() => std::fs::read_to_string(path).ok(),
            None => std::fs::read_to_string(self.repo.workdir().join(path)).ok(),
        }
    }

    /// Show the whole file of a definition, at the definition.
    fn open_definition(&mut self, def: &Definition) {
        let Some(content) = self.read_file(&def.path, def.rev) else {
            self.status = format!("cannot read {}", def.path);
            return;
        };
        let lines: Vec<String> = content.lines().map(str::to_string).collect();
        let styles = self.highlighter.as_ref().filter(|_| lines.len() <= MAX_HIGHLIGHTED_FILE).and_then(|h| {
            let expanded: Vec<String> = lines.iter().map(|l| expand_tabs(l)).collect();
            h.file(&def.path, &expanded)
        });
        self.lookup.stack.push(Screen::File(FileView {
            path: def.path.clone(),
            rev: def.rev,
            cursor: def.line.min(lines.len().saturating_sub(1)),
            // Leave some context above the definition.
            view: Scroll { top: def.line.saturating_sub(5), ..Scroll::default() },
            lines,
            styles,
            x: 0,
        }));
    }

    /// Key reminder while a lookup screen is open.
    pub(super) fn lookup_hints(&self) -> Option<String> {
        if self.lookup.picker.is_some() {
            return Some("press the letter of the symbol to look up, any other key to cancel".into());
        }
        Some(match self.lookup.stack.last()? {
            Screen::Peek(_) => "j/k scroll  Tab next definition  Enter open file  e ask Claude about it  q/Esc back".into(),
            Screen::File(_) => "j/k move  h/l scroll  d look up a symbol of this line  q/Esc back".into(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::tests::NoAssistant;
    use crate::git::Repo;
    use crate::git::tests::commit;
    use crossterm::event::KeyModifiers;

    #[test]
    fn a_symbol_of_the_diff_leads_to_its_definition_and_back() {
        let dir = tempfile::tempdir().unwrap();
        let git = git2::Repository::init(dir.path()).unwrap();
        let file = dir.path().join("a.c");
        std::fs::write(&file, "/* Adds one. */\nint AddOne(int v)\n{\n    return v + 1;\n}\n").unwrap();
        commit(&git, "add AddOne\n");
        let more = "\nint Twice(int v)\n{\n    return AddOne(AddOne(v));\n}\n";
        std::fs::write(&file, std::fs::read_to_string(&file).unwrap() + more).unwrap();
        let second = commit(&git, "add Twice\n");

        let mut app = App::new(Repo::open(dir.path()).unwrap(), Vec::new(), Box::new(NoAssistant)).unwrap();
        let press = |app: &mut App, code| app.on_key(KeyEvent::new(code, KeyModifiers::NONE));
        app.highlighter = None;

        // Outside the diff and the answers there is nothing to look up.
        press(&mut app, KeyCode::Char('d'));
        assert!(app.lookup.stack.is_empty() && app.status.starts_with("d looks up"));

        app.focus = Focus::Diff;
        app.cursor = app.diff.lines.iter().position(|l| l.text.contains("return AddOne")).unwrap();
        let expected = Place { path: "a.c".into(), line: 8, col: 11, rev: Some(second) };
        assert_eq!(app.candidates().unwrap(), [Candidate { name: "AddOne".into(), at: Some(expected) }]);

        // A single candidate is looked up at once.
        press(&mut app, KeyCode::Char('d'));
        let Some(Screen::Peek(peek)) = app.lookup.stack.last() else { panic!("no peek") };
        assert_eq!((peek.symbol.as_str(), peek.defs.len()), ("AddOne", 1));
        assert_eq!((peek.defs[0].line, peek.defs[0].snippet[0].as_str()), (1, "/* Adds one. */"));

        // Enter opens the file at the definition, as it is in the commit.
        press(&mut app, KeyCode::Enter);
        let Some(Screen::File(view)) = app.lookup.stack.last() else { panic!("no file view") };
        assert_eq!((view.path.as_str(), view.cursor, view.rev, view.lines.len()), ("a.c", 1, Some(second), 10));

        // Lookups nest from the file view; q unwinds one screen at a time.
        press(&mut app, KeyCode::Char('d'));
        assert_eq!(app.lookup.stack.len(), 3);
        for left in [2, 1, 0] {
            press(&mut app, KeyCode::Char('q'));
            assert_eq!(app.lookup.stack.len(), left);
        }
        assert!(!app.quit && app.focus == Focus::Diff, "q closed lookups, not the pane");
    }

    #[test]
    fn several_candidates_are_picked_by_letter() {
        let dir = tempfile::tempdir().unwrap();
        let git = git2::Repository::init(dir.path()).unwrap();
        std::fs::write(dir.path().join("a.c"), "int Use(void)\n{\n    return First(second_arg, Third());\n}\n").unwrap();
        commit(&git, "code\n");
        let mut app = App::new(Repo::open(dir.path()).unwrap(), Vec::new(), Box::new(NoAssistant)).unwrap();
        let press = |app: &mut App, c| app.on_key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE));
        app.focus = Focus::Diff;
        app.cursor = app.diff.lines.iter().position(|l| l.text.contains("First")).unwrap();

        press(&mut app, 'd');
        let names: Vec<&str> = app.lookup.picker.as_ref().unwrap().iter().map(|c| c.name.as_str()).collect();
        assert_eq!(names, ["First", "second_arg", "Third"]);
        // Any key that is not a listed letter cancels.
        press(&mut app, 'z');
        assert!(app.lookup.picker.is_none() && app.lookup.stack.is_empty());

        press(&mut app, 'd');
        press(&mut app, 'c');
        let Some(Screen::Peek(peek)) = app.lookup.stack.last() else { panic!("no peek") };
        assert_eq!((peek.symbol.as_str(), peek.defs.len()), ("Third", 0));
    }
}
