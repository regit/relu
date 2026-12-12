// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Eric Leblond

//! Small text helpers shared by the panes: tab expansion and word wrapping.

use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

const TAB_STOP: usize = 8;

/// Replace tabs by spaces up to the next tab stop.
pub fn expand_tabs(s: &str) -> String {
    if !s.contains('\t') {
        return s.to_string();
    }
    let mut out = String::with_capacity(s.len() + 16);
    let mut col = 0;
    for ch in s.chars() {
        if ch == '\t' {
            let n = TAB_STOP - col % TAB_STOP;
            out.extend(std::iter::repeat_n(' ', n));
            col += n;
        } else {
            out.push(ch);
            col += ch.width().unwrap_or(0);
        }
    }
    out
}

/// Word-wrap `text` to `width` columns. Lines that already fit are kept
/// untouched (so code blocks survive); longer lines keep their indentation.
pub fn wrap(text: &str, width: usize) -> Vec<String> {
    let width = width.max(1);
    let mut out = Vec::new();
    for raw in text.split('\n') {
        let line = expand_tabs(raw.trim_end());
        if line.width() <= width {
            out.push(line);
            continue;
        }
        let mut indent: String = line.chars().take_while(|c| *c == ' ').collect();
        if indent.len() >= width / 2 {
            indent.clear();
        }
        let mut cur = indent.clone();
        let mut cur_w = indent.len();
        let mut empty = true;
        for word in line.split_whitespace() {
            if !empty && cur_w + 1 + word.width() > width {
                out.push(std::mem::replace(&mut cur, indent.clone()));
                cur_w = indent.len();
                empty = true;
            }
            if !empty {
                cur.push(' ');
                cur_w += 1;
            }
            for ch in word.chars() {
                let cw = ch.width().unwrap_or(0);
                if cur_w + cw > width && cur_w > indent.len() {
                    out.push(std::mem::replace(&mut cur, indent.clone()));
                    cur_w = indent.len();
                }
                cur.push(ch);
                cur_w += cw;
            }
            empty = false;
        }
        if !empty {
            out.push(cur);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tabs_expand_to_stops() {
        assert_eq!(expand_tabs("a\tb"), "a       b");
        assert_eq!(expand_tabs("\tx"), "        x");
    }

    #[test]
    fn wraps_on_words_and_keeps_short_lines() {
        assert_eq!(wrap("one two three", 7), vec!["one two", "three"]);
        assert_eq!(wrap("a\n\nb", 10), vec!["a", "", "b"]);
    }

    #[test]
    fn keeps_indent_and_splits_long_words() {
        assert_eq!(wrap("  aaa bbb ccc", 9), vec!["  aaa bbb", "  ccc"]);
        assert_eq!(wrap("abcdefgh", 3), vec!["abc", "def", "gh"]);
    }
}
