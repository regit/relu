// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Eric Leblond

//! A one-line text editor with the usual terminal keys, for questions.

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

#[derive(Debug, Default)]
pub struct LineEdit {
    chars: Vec<char>,
    /// Position of the cursor, in characters: 0 is before the first one.
    cursor: usize,
}

impl LineEdit {
    pub fn text(&self) -> String {
        self.chars.iter().collect()
    }

    pub fn chars(&self) -> &[char] {
        &self.chars
    }

    pub fn cursor(&self) -> usize {
        self.cursor
    }

    /// Where the word before the cursor starts.
    fn word_start(&self) -> usize {
        let mut at = self.cursor;
        while at > 0 && self.chars[at - 1].is_whitespace() {
            at -= 1;
        }
        while at > 0 && !self.chars[at - 1].is_whitespace() {
            at -= 1;
        }
        at
    }

    /// Where the word after the cursor ends.
    fn word_end(&self) -> usize {
        let mut at = self.cursor;
        while at < self.chars.len() && self.chars[at].is_whitespace() {
            at += 1;
        }
        while at < self.chars.len() && !self.chars[at].is_whitespace() {
            at += 1;
        }
        at
    }

    /// Remove the characters between the cursor and `to`, on either side.
    fn delete_to(&mut self, to: usize) {
        let (from, to) = (self.cursor.min(to), self.cursor.max(to));
        self.chars.drain(from..to);
        self.cursor = from;
    }

    /// Apply an editing key. Returns false for a key that does not edit,
    /// such as Enter or Esc, left to the caller.
    pub fn key(&mut self, key: KeyEvent) -> bool {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let alt = key.modifiers.contains(KeyModifiers::ALT);
        let len = self.chars.len();
        match key.code {
            KeyCode::Backspace if ctrl || alt => self.delete_to(self.word_start()),
            KeyCode::Backspace => self.delete_to(self.cursor.saturating_sub(1)),
            // Many terminals send Ctrl-h for Backspace.
            KeyCode::Char('h') if ctrl => self.delete_to(self.cursor.saturating_sub(1)),
            KeyCode::Delete => self.delete_to((self.cursor + 1).min(len)),
            KeyCode::Char('d') if ctrl => self.delete_to((self.cursor + 1).min(len)),
            KeyCode::Char('d') if alt => self.delete_to(self.word_end()),
            KeyCode::Char('w') if ctrl => self.delete_to(self.word_start()),
            KeyCode::Char('u') if ctrl => self.delete_to(0),
            KeyCode::Char('k') if ctrl => self.delete_to(len),
            KeyCode::Left if ctrl || alt => self.cursor = self.word_start(),
            KeyCode::Right if ctrl || alt => self.cursor = self.word_end(),
            KeyCode::Char('b') if alt => self.cursor = self.word_start(),
            KeyCode::Char('f') if alt => self.cursor = self.word_end(),
            KeyCode::Left => self.cursor = self.cursor.saturating_sub(1),
            KeyCode::Char('b') if ctrl => self.cursor = self.cursor.saturating_sub(1),
            KeyCode::Right => self.cursor = (self.cursor + 1).min(len),
            KeyCode::Char('f') if ctrl => self.cursor = (self.cursor + 1).min(len),
            KeyCode::Home => self.cursor = 0,
            KeyCode::Char('a') if ctrl => self.cursor = 0,
            KeyCode::End => self.cursor = len,
            KeyCode::Char('e') if ctrl => self.cursor = len,
            KeyCode::Char(c) if !ctrl && !alt => {
                self.chars.insert(self.cursor, c);
                self.cursor += 1;
            }
            _ => return false,
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn edit(keys: &[(KeyCode, KeyModifiers)]) -> LineEdit {
        let mut line = LineEdit::default();
        for (code, modifiers) in keys {
            line.key(KeyEvent::new(*code, *modifiers));
        }
        line
    }

    fn typed(s: &str) -> Vec<(KeyCode, KeyModifiers)> {
        s.chars().map(|c| (KeyCode::Char(c), KeyModifiers::NONE)).collect()
    }

    const NONE: KeyModifiers = KeyModifiers::NONE;
    const CTRL: KeyModifiers = KeyModifiers::CONTROL;
    const ALT: KeyModifiers = KeyModifiers::ALT;

    #[test]
    fn backspace_whichever_way_the_terminal_sends_it() {
        let mut keys = typed("why so");
        keys.push((KeyCode::Backspace, NONE));
        keys.push((KeyCode::Char('h'), CTRL));
        assert_eq!(edit(&keys).text(), "why ");
        keys.push((KeyCode::Backspace, ALT));
        assert_eq!(edit(&keys).text(), "");
    }

    #[test]
    fn the_cursor_moves_and_edits_in_the_middle() {
        let mut keys = typed("why is it");
        keys.extend([(KeyCode::Left, CTRL), (KeyCode::Left, CTRL), (KeyCode::Left, NONE)]);
        keys.extend(typed(" not"));
        assert_eq!(edit(&keys).text(), "why not is it");
        keys.extend([(KeyCode::Home, NONE), (KeyCode::Delete, NONE), (KeyCode::Char('W'), NONE)]);
        let line = edit(&keys);
        assert_eq!((line.text().as_str(), line.cursor()), ("Why not is it", 1));
        keys.extend([(KeyCode::Char('f'), ALT), (KeyCode::Char('k'), CTRL)]);
        assert_eq!(edit(&keys).text(), "Why");
        keys.extend([(KeyCode::Char('a'), CTRL), (KeyCode::Char('d'), CTRL), (KeyCode::Char('e'), CTRL)]);
        keys.extend(typed("?"));
        assert_eq!(edit(&keys).text(), "hy?");
        keys.extend([(KeyCode::Char('w'), CTRL)]);
        assert_eq!(edit(&keys).text(), "");
    }

    #[test]
    fn ctrl_u_deletes_up_to_the_cursor_only() {
        let mut keys = typed("one two");
        keys.extend([(KeyCode::Left, NONE), (KeyCode::Left, NONE), (KeyCode::Left, NONE), (KeyCode::Char('u'), CTRL)]);
        let line = edit(&keys);
        assert_eq!((line.text().as_str(), line.cursor()), ("two", 0));
        assert!(!LineEdit::default().key(KeyEvent::new(KeyCode::Enter, NONE)));
    }
}
