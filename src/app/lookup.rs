// SPDX-License-Identifieassert!(p.refs.as_ref().is_some_and(|r| r.len() == 2 && r.iter().all(|r| !r.confirmed)));: GPL-3.0-or-later
// Copyright (C) 2026 Eric Leblond

//! Looking up a symbol seen in the diff, in a file or in an answer: pick an
//! identifier, peek at its documentation and definition, open the file.

use std::path::Path;

use crossterm::event::{KeyCode, KeyEvent};
use git2::Oid;
use ratatui::text::Line;

use super::{App, Focus, Scroll, motion};
use crate::git::LineKind;
use crate::highlight::Styled;
use crate::lsp::{Answer, Document, Lsp, Query, Server};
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
    /// Where the symbol was seen.
    at: Option<Place>,
    /// The language server query whose answer belongs here.
    job: Option<u64>,

    /// Where the symbol is used, once asked for with `r`.
    pub refs: Option<Vec<Reference>>,
    /// The references are shown instead of the definition.
    pub show_refs: bool,
    /// The reference `Enter` opens.
    pub ref_chosen: usize,
    pub refs_source: String,
    pub refs_pending: Option<String>,
    refs_job: Option<u64>,
    /// The position references were asked from.
    refs_at: Option<Place>,
}

/// A place where a symbol is used.
#[derive(Clone, Debug)]
pub struct Reference {
    pub path: String,
    /// 0-based line.
    pub line: usize,
    /// Commit the line was read from; None for the file on disk.
    pub rev: Option<Oid>,
    pub text: String,
    /// A language server says this is the symbol, not just the same word.
    pub confirmed: bool,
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
    Peek(Box<Peek>),
    File(FileView),
}

/// Lookup screens are stacked over the panes: a peek, the file it leads
/// to, a peek from a symbol of that file, and so on. `q` goes back one.
#[derive(Default)]
pub struct Lookup {
    /// Identifiers to choose from, when a line has several.
    pub picker: Option<Vec<Candidate>>,
    pub stack: Vec<Screen>,
    /// None when language servers are turned off.
    lsp: Option<Lsp>,
    jobs: u64,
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
                if key.code == KeyCode::Char('r') {
                    self.toggle_references();
                    return true;
                }
                if peek.show_refs {
                    self.on_references_key(key, ctrl);
                    return true;
                }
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
                self.status = why.replace("Claude", self.assistant.name());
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
                    at: place.map(|(path, line, rev)| Place {
                        path: path.into(),
                        line,
                        col: utf16_col(text, byte),
                        rev,
                    }),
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

    /// Let language servers answer lookups. They are started on first use.
    pub fn enable_lsp(&mut self) {
        self.lookup.lsp = Some(Lsp::new(self.repo.workdir()));
    }

    /// True while a language server owes an answer to a peek on screen.
    pub fn lookup_pending(&self) -> bool {
        self.lookup
            .stack
            .iter()
            .any(|s| matches!(s, Screen::Peek(p) if p.pending.is_some() || p.refs_pending.is_some()))
    }

    /// The file whose language tells which server to ask about a symbol
    /// that was not seen at a position: the file being looked at.
    fn context_path(&self) -> Option<String> {
        let viewed = self.lookup.stack.iter().rev().find_map(|s| match s {
            Screen::File(file) => Some(file.path.clone()),
            Screen::Peek(_) => None,
        });
        viewed.or_else(|| Some(self.diff.files.get(self.diff.lines.get(self.cursor)?.file)?.path.clone()))
    }

    /// Open a peek on a symbol: what the text search finds is shown at once,
    /// and replaced by the answer of the language server when it comes.
    fn look_up(&mut self, candidate: Candidate) {
        let defs = symbols::search(&self.repo, self.current_oid(), &candidate.name);
        let mut peek = Peek {
            symbol: candidate.name.clone(),
            source: "text search".into(),
            hover: None,
            defs,
            chosen: 0,
            pending: None,
            view: Scroll::default(),
            rendered: None,
            at: candidate.at.clone(),
            job: None,
            refs: None,
            show_refs: false,
            ref_chosen: 0,
            refs_source: "text search".into(),
            refs_pending: None,
            refs_job: None,
            refs_at: None,
        };
        let path = candidate.at.as_ref().map(|p| p.path.clone()).or_else(|| self.context_path());
        if let Some(server) = path.as_deref().and_then(Server::for_path)
            && self.lookup.lsp.is_some()
        {
            // The server gets the file as it is in the commit, so that the
            // position means the same thing to it as on screen.
            let at = candidate.at.as_ref().and_then(|p| {
                let text = self.read_file(&p.path, p.rev)?;
                Some(Document { path: self.repo.workdir().join(&p.path), text, line: p.line, col: p.col })
            });
            self.lookup.jobs += 1;
            let id = self.lookup.jobs;
            if let Some(lsp) = &mut self.lookup.lsp {
                lsp.ask(server, Query { id, name: candidate.name, at, references: false });
            }
            peek.job = Some(id);
            peek.pending = Some(format!("asking {}", server.name()));
        }
        self.lookup.stack.push(Screen::Peek(Box::new(peek)));
    }

    /// Take in what language servers answered. Returns true if a peek changed.
    pub fn poll_lookup(&mut self) -> bool {
        let answers: Vec<Answer> = match &self.lookup.lsp {
            Some(lsp) => lsp.answers.try_iter().collect(),
            None => return false,
        };
        let mut changed = false;
        for answer in answers {
            changed |= self.apply_answer(answer);
        }
        changed
    }

    fn apply_answer(&mut self, answer: Answer) -> bool {
        if answer.references {
            return self.apply_references(answer);
        }
        let position = self.lookup.stack.iter().position(|s| matches!(s, Screen::Peek(p) if p.job == Some(answer.id)));
        let Some(position) = position else {
            return false;
        };
        let server = answer.server.name();
        // Definitions are read before the peek is borrowed for update.
        let at = match &self.lookup.stack[position] {
            Screen::Peek(peek) => peek.at.clone(),
            Screen::File(_) => None,
        };
        let workdir = self.repo.workdir().to_path_buf();
        let defs: Vec<Definition> = answer
            .locations
            .iter()
            .filter_map(|l| {
                let path = l.path.strip_prefix(&workdir).unwrap_or(&l.path).to_string_lossy().into_owned();
                // In the document of the query, lines are those of the commit;
                // anywhere else the server read the file on disk.
                let rev = at.as_ref().filter(|_| l.in_document).and_then(|p| p.rev);
                let content = self.read_file(&path, rev)?;
                Some(Definition::at(path, rev, l.line, &content))
            })
            .collect();
        let Screen::Peek(peek) = &mut self.lookup.stack[position] else {
            return false;
        };
        peek.rendered = None;
        if let Some(progress) = answer.progress {
            peek.pending = Some(progress);
            return true;
        }
        peek.pending = None;
        peek.job = None;
        match answer.error {
            Some(error) => peek.source = format!("text search; {server}: {error}"),
            None if answer.hover.is_none() && defs.is_empty() => {
                peek.source = format!("text search; {server} knows nothing about it");
            }
            None => {
                peek.source = server.into();
                peek.hover = answer.hover;
                if defs.iter().any(|d| !d.declaration) {
                    peek.defs = defs;
                } else if !defs.is_empty() {
                    // The server only knows declarations (typically a C
                    // prototype, when it has no index of the other files):
                    // keep what the text search found, definitions first.
                    let found = std::mem::replace(&mut peek.defs, defs);
                    for def in found {
                        if !peek.defs.iter().any(|d| d.path == def.path && d.line == def.line) {
                            peek.defs.push(def);
                        }
                    }
                    peek.defs.sort_by_key(|d| d.declaration);
                    if peek.defs.iter().any(|d| !d.declaration) {
                        peek.source = format!("{server} and text search");
                    }
                }
                peek.chosen = 0;
            }
        }
        true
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
        self.open_file(&def.path, def.rev, def.line);
    }

    /// Show a whole file, at a line.
    fn open_file(&mut self, path: &str, rev: Option<Oid>, line: usize) {
        let Some(content) = self.read_file(path, rev) else {
            self.status = format!("cannot read {path}");
            return;
        };
        let lines: Vec<String> = content.lines().map(str::to_string).collect();
        let styles = self.highlighter.as_ref().filter(|_| lines.len() <= MAX_HIGHLIGHTED_FILE).and_then(|h| {
            let expanded: Vec<String> = lines.iter().map(|l| expand_tabs(l)).collect();
            h.file(path, &expanded)
        });
        self.lookup.stack.push(Screen::File(FileView {
            path: path.to_string(),
            rev,
            cursor: line.min(lines.len().saturating_sub(1)),
            // Leave some context above the line.
            view: Scroll { top: line.saturating_sub(5), ..Scroll::default() },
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
            Screen::Peek(peek) if peek.show_refs => {
                "j/k choose  Enter open file  r back to the definition  q/Esc back".into()
            }
            Screen::Peek(_) => {
                format!(
                    "j/k scroll  r references  Tab next definition  Enter open file  e ask {}  q/Esc back",
                    self.assistant.name()
                )
            }
            Screen::File(_) => "j/k move  h/l scroll  d look up a symbol of this line  q/Esc back".into(),
        })
    }
}

const MAX_REFERENCES: usize = 500;

impl App {
    /// Switch the peek between the definition and the places where the
    /// symbol is used, looking those up the first time.
    fn toggle_references(&mut self) {
        let oid = self.current_oid();
        let Some(Screen::Peek(peek)) = self.lookup.stack.last_mut() else {
            return;
        };
        peek.rendered = None;
        peek.show_refs = !peek.show_refs;
        peek.view.top = 0;
        if !peek.show_refs || peek.refs.is_some() {
            return;
        }
        // Every line with the word, at once; definitions are not uses.
        let symbol = peek.symbol.clone();
        let is_def = |path: &str, line: usize| peek.defs.iter().any(|d| d.path == path && d.line == line);
        let mut refs: Vec<Reference> = self
            .repo
            .grep_word(oid, &symbol)
            .into_iter()
            .filter(|(path, line, _)| !is_def(path, *line))
            .map(|(path, line, text)| Reference { path, line, rev: Some(oid), text, confirmed: false })
            .collect();
        refs.truncate(MAX_REFERENCES);
        peek.refs = Some(refs);

        // Then the language server, from where the symbol was seen or else
        // from its definition.
        let from = peek.at.clone().or_else(|| {
            let def = peek.defs.get(peek.chosen)?;
            let text = def.snippet.get(def.line.checked_sub(def.start)?)?;
            let col = utf16_col(text, text.find(&symbol)?);
            Some(Place { path: def.path.clone(), line: def.line, col, rev: def.rev })
        });
        let Some(place) = from else {
            return;
        };
        let Some(server) = Server::for_path(&place.path).filter(|_| self.lookup.lsp.is_some()) else {
            return;
        };
        let Some(text) = self.read_file(&place.path, place.rev) else {
            return;
        };
        let document = Document { path: self.repo.workdir().join(&place.path), text, line: place.line, col: place.col };
        self.lookup.jobs += 1;
        let id = self.lookup.jobs;
        if let Some(lsp) = &mut self.lookup.lsp {
            lsp.ask(server, Query { id, name: symbol, at: Some(document), references: true });
        }
        if let Some(Screen::Peek(peek)) = self.lookup.stack.last_mut() {
            peek.refs_job = Some(id);
            peek.refs_pending = Some(format!("asking {}", server.name()));
            peek.refs_at = Some(place);
        }
    }

    fn on_references_key(&mut self, key: KeyEvent, ctrl: bool) {
        let Some(Screen::Peek(peek)) = self.lookup.stack.last_mut() else {
            return;
        };
        let count = peek.refs.as_ref().map_or(0, Vec::len);
        if let Some(delta) = motion(key, ctrl, peek.view.height) {
            peek.ref_chosen = peek.ref_chosen.saturating_add_signed(delta).min(count.saturating_sub(1));
            peek.rendered = None;
        } else if key.code == KeyCode::Enter
            && let Some(reference) = peek.refs.as_ref().and_then(|r| r.get(peek.ref_chosen)).cloned()
        {
            self.open_file(&reference.path, reference.rev, reference.line);
        }
    }

    /// Merge the uses a language server knows into the references of a peek.
    fn apply_references(&mut self, answer: Answer) -> bool {
        let position =
            self.lookup.stack.iter().position(|s| matches!(s, Screen::Peek(p) if p.refs_job == Some(answer.id)));
        let Some(position) = position else {
            return false;
        };
        let server = answer.server.name();
        let (at, defs): (Option<Place>, Vec<(String, usize)>) = match &self.lookup.stack[position] {
            Screen::Peek(peek) => (peek.refs_at.clone(), peek.defs.iter().map(|d| (d.path.clone(), d.line)).collect()),
            Screen::File(_) => return false,
        };
        let workdir = self.repo.workdir().to_path_buf();
        let mut contents: std::collections::HashMap<(String, Option<Oid>), Option<String>> = Default::default();
        let mut confirmed: Vec<Reference> = Vec::new();
        for l in &answer.locations {
            let path = l.path.strip_prefix(&workdir).unwrap_or(&l.path).to_string_lossy().into_owned();
            // As for definitions: commit lines in the queried document, disk elsewhere.
            let rev = at.as_ref().filter(|_| l.in_document).and_then(|p| p.rev);
            if defs.contains(&(path.clone(), l.line)) {
                continue;
            }
            let content = contents.entry((path.clone(), rev)).or_insert_with(|| self.read_file(&path, rev));
            let text = content.as_deref().and_then(|c| c.lines().nth(l.line)).unwrap_or("").to_string();
            confirmed.push(Reference { path, line: l.line, rev, text, confirmed: true });
        }
        let Screen::Peek(peek) = &mut self.lookup.stack[position] else {
            return false;
        };
        peek.rendered = None;
        if let Some(progress) = answer.progress {
            peek.refs_pending = Some(progress);
            return true;
        }
        peek.refs_pending = None;
        peek.refs_job = None;
        match answer.error {
            Some(error) => peek.refs_source = format!("text search; {server}: {error}"),
            None if confirmed.is_empty() => peek.refs_source = format!("text search; {server} knows no use of it"),
            None => {
                // Keep the lines only the text search saw: the server may not
                // have indexed every file. They stay marked as unconfirmed.
                let found = peek.refs.take().unwrap_or_default();
                let extra: Vec<Reference> = found
                    .into_iter()
                    .filter(|r| !confirmed.iter().any(|c| c.path == r.path && c.line == r.line))
                    .collect();
                peek.refs_source = if extra.is_empty() { server.into() } else { format!("{server} and text search") };
                confirmed.extend(extra);
                confirmed.sort_by(|a, b| (&a.path, a.line).cmp(&(&b.path, b.line)));
                confirmed.dedup_by(|a, b| a.path == b.path && a.line == b.line);
                peek.refs = Some(confirmed);
                peek.ref_chosen = 0;
            }
        }
        true
    }
}

#[cfg(test)]
pub(crate) mod tests {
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

        // r lists where the symbol is used; the definition is not a use.
        press(&mut app, KeyCode::Char('r'));
        let Some(Screen::Peek(peek)) = app.lookup.stack.last() else { panic!("no peek") };
        let uses: Vec<(&str, usize, &str)> =
            peek.refs.as_ref().unwrap().iter().map(|r| (r.path.as_str(), r.line, r.text.trim())).collect();
        assert!(peek.show_refs);
        assert_eq!(uses, [("a.c", 8, "return AddOne(AddOne(v));")]);
        // Enter opens the use; q comes back to the list, r to the definition.
        press(&mut app, KeyCode::Enter);
        let Some(Screen::File(view)) = app.lookup.stack.last() else { panic!("no file view") };
        assert_eq!((view.path.as_str(), view.cursor), ("a.c", 8));
        press(&mut app, KeyCode::Char('q'));
        press(&mut app, KeyCode::Char('r'));
        let Some(Screen::Peek(peek)) = app.lookup.stack.last() else { panic!("no peek") };
        assert!(!peek.show_refs);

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

    /// A repository with a.c: AddOne defined at line 1, used at line 8 by
    /// Twice, and a.h declaring it. The cursor is on the use.
    pub(crate) fn add_one(assistant: Box<dyn crate::assistant::Assistant>) -> (tempfile::TempDir, App, Oid) {
        let dir = tempfile::tempdir().unwrap();
        let git = git2::Repository::init(dir.path()).unwrap();
        std::fs::write(dir.path().join("a.h"), "int AddOne(int v);\n").unwrap();
        let file = dir.path().join("a.c");
        std::fs::write(&file, "/* Adds one. */\nint AddOne(int v)\n{\n    return v + 1;\n}\n").unwrap();
        commit(&git, "add AddOne\n");
        let more = "\nint Twice(int v)\n{\n    return AddOne(AddOne(v));\n}\n";
        std::fs::write(&file, std::fs::read_to_string(&file).unwrap() + more).unwrap();
        let second = commit(&git, "add Twice\n");
        let mut app = App::new(Repo::open(dir.path()).unwrap(), Vec::new(), assistant).unwrap();
        app.highlighter = None;
        app.focus = Focus::Diff;
        app.cursor = app.diff.lines.iter().position(|l| l.text.contains("return AddOne")).unwrap();
        (dir, app, second)
    }

    #[test]
    fn the_picker_says_how_to_choose() {
        let (_dir, mut app, _) = add_one(Box::new(NoAssistant));
        app.lookup.picker = Some(vec![Candidate { name: "AddOne".into(), at: None }]);
        assert_eq!(app.lookup_hints().unwrap(), "press the letter of the symbol to look up, any other key to cancel");
    }

    pub(crate) fn press(app: &mut App, code: KeyCode) {
        app.on_key(KeyEvent::new(code, KeyModifiers::NONE));
    }

    /// Take in answers until no language server owes one.
    pub(crate) fn settle(app: &mut App) {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while app.lookup_pending() {
            app.poll_lookup();
            assert!(std::time::Instant::now() < deadline, "the language server did not answer");
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
    }

    fn peek(app: &App) -> &Peek {
        match app.lookup.stack.last() {
            Some(Screen::Peek(peek)) => peek,
            _ => panic!("no peek"),
        }
    }

    pub(crate) fn use_server(app: &mut App, start: fn(Server, &Path) -> anyhow::Result<crate::lsp::Connection>) {
        app.lookup.lsp = Some(Lsp::with_start(app.repo.workdir(), start));
    }

    pub(crate) fn knowing(server: Server, root: &Path) -> anyhow::Result<crate::lsp::Connection> {
        crate::lsp::tests::fake(server, root, crate::lsp::tests::knowing).0
    }

    #[test]
    fn a_language_server_answer_replaces_the_text_search() {
        let (_dir, mut app, second) = add_one(Box::new(NoAssistant));
        use_server(&mut app, knowing);
        press(&mut app, KeyCode::Char('d'));
        assert_eq!(peek(&app).pending.as_deref(), Some("asking clangd"));
        assert!(app.lookup_pending());
        settle(&mut app);

        let p = peek(&app);
        assert_eq!((p.source.as_str(), p.hover.as_deref()), ("clangd", Some("Adds one.")));
        let defs: Vec<(&str, usize, Option<Oid>)> = p.defs.iter().map(|d| (d.path.as_str(), d.line, d.rev)).collect();
        assert_eq!(defs, [("a.c", 1, Some(second))], "the server read the file of the commit");

        // The uses it knows are confirmed.
        press(&mut app, KeyCode::Char('r'));
        assert_eq!(peek(&app).refs_pending.as_deref(), Some("asking clangd"));
        settle(&mut app);
        let p = peek(&app);
        let refs = p.refs.as_ref().unwrap();
        // The prototype in a.h only matches by name: the server did not confirm it.
        assert_eq!(p.refs_source, "clangd and text search");
        let uses: Vec<(&str, usize, bool)> = refs.iter().map(|r| (r.path.as_str(), r.line, r.confirmed)).collect();
        assert_eq!(uses, [("a.c", 8, true), ("a.h", 0, false)]);
        assert_eq!(refs[0].text.trim(), "return AddOne(AddOne(v));");
        // Asked once: r again only switches views.
        press(&mut app, KeyCode::Char('r'));
        press(&mut app, KeyCode::Char('r'));
        assert!(!app.lookup_pending() && peek(&app).show_refs);
    }

    pub(crate) fn declaring(server: Server, root: &Path) -> anyhow::Result<crate::lsp::Connection> {
        let header = crate::lsp::to_uri(&root.join("a.h"));
        crate::lsp::tests::fake(server, root, move |method, params| match method {
            "textDocument/definition" => {
                Some(serde_json::json!({ "uri": header, "range": crate::lsp::tests::range(0, 4) }))
            }
            _ => crate::lsp::tests::knowing(method, params),
        })
        .0
    }

    #[test]
    fn a_declaration_from_the_server_keeps_the_definition_found_by_text() {
        let (_dir, mut app, second) = add_one(Box::new(NoAssistant));
        use_server(&mut app, declaring);
        press(&mut app, KeyCode::Char('d'));
        settle(&mut app);
        let p = peek(&app);
        assert_eq!(p.source, "clangd and text search");
        let defs: Vec<(&str, usize, Option<Oid>, bool)> =
            p.defs.iter().map(|d| (d.path.as_str(), d.line, d.rev, d.declaration)).collect();
        assert_eq!(defs, [("a.c", 1, Some(second), false), ("a.h", 0, None, true)], "definitions first");

        // Tab chooses the next definition, Enter opens it: a.h on disk.
        press(&mut app, KeyCode::Tab);
        assert_eq!(peek(&app).chosen, 1);
        press(&mut app, KeyCode::Tab);
        press(&mut app, KeyCode::Tab);
        press(&mut app, KeyCode::Char('j'));
        assert_eq!(peek(&app).chosen, 1);
        press(&mut app, KeyCode::Enter);
        let Some(Screen::File(file)) = app.lookup.stack.last() else { panic!("no file view") };
        assert_eq!((file.path.as_str(), file.rev, file.cursor), ("a.h", None, 0));
        assert_eq!(app.lookup_hints().unwrap(), "j/k move  h/l scroll  d look up a symbol of this line  q/Esc back");
    }

    fn missing(server: Server, _: &Path) -> anyhow::Result<crate::lsp::Connection> {
        anyhow::bail!("cannot run {}", server.name())
    }

    fn ignorant(server: Server, root: &Path) -> anyhow::Result<crate::lsp::Connection> {
        crate::lsp::tests::fake(server, root, |method, params| match method {
            "initialize" => crate::lsp::tests::knowing(method, params),
            _ => Some(serde_json::Value::Null),
        })
        .0
    }

    #[test]
    fn the_text_search_stays_when_the_server_fails_or_knows_nothing() {
        for (start, says, about_uses) in [
            (
                missing as fn(Server, &Path) -> anyhow::Result<crate::lsp::Connection>,
                "text search; clangd: cannot run clangd",
                "text search; clangd: cannot run clangd",
            ),
            (ignorant, "text search; clangd knows nothing about it", "text search; clangd knows no use of it"),
        ] {
            let (_dir, mut app, _) = add_one(Box::new(NoAssistant));
            use_server(&mut app, start);
            press(&mut app, KeyCode::Char('d'));
            settle(&mut app);
            assert_eq!((peek(&app).source.as_str(), peek(&app).defs.len()), (says, 2));
            press(&mut app, KeyCode::Char('r'));
            settle(&mut app);
            let p = peek(&app);
            assert_eq!(p.refs_source, about_uses);
            assert_eq!(p.refs.as_ref().map(|r| (r.len(), r[0].confirmed)), Some((1, false)));
        }
    }

    #[test]
    fn screens_answer_their_keys() {
        let asked = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
        let (_dir, mut app, _) = add_one(Box::new(crate::app::tests::Recorder(asked.clone())));
        press(&mut app, KeyCode::Char('d'));
        assert_eq!(
            app.lookup_hints().unwrap(),
            "j/k scroll  r references  Tab next definition  Enter open file  e ask Claude  q/Esc back"
        );
        // Uses: j/k choose among them.
        press(&mut app, KeyCode::Char('r'));
        assert_eq!(app.lookup_hints().unwrap(), "j/k choose  Enter open file  r back to the definition  q/Esc back");
        press(&mut app, KeyCode::Char('j'));
        assert_eq!(peek(&app).ref_chosen, 0, "there is one use only");
        press(&mut app, KeyCode::Char('r'));

        // The file view moves its cursor and scrolls sideways.
        press(&mut app, KeyCode::Enter);
        for (code, cursor, x) in [
            (KeyCode::Char('j'), 2, 0),
            (KeyCode::Char('G'), 9, 0),
            (KeyCode::Char('l'), 9, 8),
            (KeyCode::Right, 9, 16),
            (KeyCode::Char('h'), 9, 8),
            (KeyCode::Left, 9, 0),
            (KeyCode::Left, 9, 0),
        ] {
            press(&mut app, code);
            let Some(Screen::File(file)) = app.lookup.stack.last() else { panic!("no file view") };
            assert_eq!((file.cursor, file.x), (cursor, x), "after {code:?}");
        }
        // Nothing to look up on the last line.
        press(&mut app, KeyCode::Char('d'));
        assert_eq!(app.status, "no identifier to look up here");
        press(&mut app, KeyCode::Esc);

        // e asks Claude about the symbol and closes the lookup.
        press(&mut app, KeyCode::Char('e'));
        app.poll_assistant();
        assert!(app.lookup.stack.is_empty());
        assert!(asked.borrow()[0].contains("Explain `AddOne`"), "{}", asked.borrow()[0]);
    }

    #[test]
    fn symbols_quoted_in_the_answer_can_be_looked_up() {
        use ratatui::style::Style;
        use ratatui::text::Span;
        let (_dir, mut app, second) = add_one(Box::new(NoAssistant));
        app.focus = Focus::Chat;
        let code = Style::new().fg(markdown::CODE_FG);
        let lines = vec![
            Line::from(vec![Span::raw("It calls "), Span::styled("AddOne(v)", code), Span::raw(" twice.")]),
            Line::from(vec![Span::styled("AddOne", code), Span::raw(" and "), Span::styled("Twice", code)]),
        ];
        app.chat_cache = Some(((second, 0, 0), lines));
        app.chat_view.height = 10;
        let names: Vec<String> = app.candidates().unwrap().into_iter().map(|c| c.name).collect();
        // Once each; one-letter names are not offered.
        assert_eq!(names, ["AddOne", "Twice"]);
        // Without a position, the peek finds the definition by text.
        press(&mut app, KeyCode::Char('d'));
        press(&mut app, KeyCode::Char('a'));
        assert_eq!((peek(&app).symbol.as_str(), peek(&app).defs.len()), ("AddOne", 2));
    }
    #[test]
    fn several_candidates_are_picked_by_letter() {
        let dir = tempfile::tempdir().unwrap();
        let git = git2::Repository::init(dir.path()).unwrap();
        std::fs::write(dir.path().join("a.c"), "int Use(void)\n{\n    return First(second_arg, Third());\n}\n")
            .unwrap();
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
