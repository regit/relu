// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Eric Leblond

//! Renders the markdown of an answer as styled, wrapped terminal lines.

use pulldown_cmark::{CodeBlockKind, Event, Options, Parser, Tag, TagEnd};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

use crate::highlight::Highlighter;
use crate::text::expand_tabs;

type Chars = Vec<(char, Style)>;

/// Colour of inline code spans.
pub const CODE_FG: Color = Color::Yellow;

/// Gutter drawn in front of code block lines.
const CODE_GUTTER: &str = "│ ";

pub fn render(text: &str, width: usize, highlighter: Option<&Highlighter>) -> Vec<Line<'static>> {
    let mut r = Renderer {
        width: width.max(10),
        highlighter,
        out: Vec::new(),
        inline: Vec::new(),
        styles: Vec::new(),
        lists: Vec::new(),
        marker: None,
        quotes: 0,
        code: None,
        link: None,
    };
    Parser::new_ext(text, Options::ENABLE_STRIKETHROUGH).for_each(|e| r.event(e));
    r.flush();
    r.out
}

struct List {
    /// Next number of an ordered list.
    next: Option<u64>,
    /// Indentation of the text of the current item.
    indent: usize,
}

struct Renderer<'a> {
    width: usize,
    highlighter: Option<&'a Highlighter>,
    out: Vec<Line<'static>>,
    /// Inline content of the block being read.
    inline: Chars,
    styles: Vec<Style>,
    lists: Vec<List>,
    /// List marker waiting for the first line of its item.
    marker: Option<String>,
    quotes: usize,
    /// Language and text of the code block being read.
    code: Option<(String, String)>,
    /// Destination of the link being read and where its text starts.
    link: Option<(String, usize)>,
}

impl Renderer<'_> {
    fn style(&self) -> Style {
        self.styles.last().copied().unwrap_or_default()
    }

    fn push_style(&mut self, f: impl Fn(Style) -> Style) {
        self.styles.push(f(self.style()));
    }

    fn text(&mut self, text: &str, style: Style) {
        self.inline.extend(text.chars().map(|c| (if c == '\n' { ' ' } else { c }, style)));
    }

    /// Blank line before a block, except inside lists, which are kept compact.
    fn gap(&mut self) {
        if self.lists.is_empty() && self.out.last().is_some_and(|l| l.width() > 0) {
            self.out.push(Line::raw(""));
        }
    }

    /// Prefixes for the first and the following lines of the current block.
    fn prefixes(&mut self) -> (String, String) {
        let quote = "▌ ".repeat(self.quotes);
        let indent: usize = self.lists.iter().map(|l| l.indent).sum();
        let rest = format!("{quote}{}", " ".repeat(indent));
        let first = match self.marker.take() {
            Some(marker) => format!("{quote}{}{marker}", " ".repeat(indent.saturating_sub(marker.width()))),
            None => rest.clone(),
        };
        (first, rest)
    }

    /// Emit the inline content gathered so far as wrapped lines.
    fn flush(&mut self) {
        if self.inline.is_empty() {
            return;
        }
        let (first, rest) = self.prefixes();
        let chars = std::mem::take(&mut self.inline);
        self.out.extend(wrap(&chars, self.width, &first, &rest));
    }

    fn code_block(&mut self, lang: &str, code: &str) {
        let (_, indent) = self.prefixes();
        let prefix = format!("{indent}{CODE_GUTTER}");
        let room = self.width.saturating_sub(prefix.width()).max(10);
        let code: String = code.lines().map(|l| expand_tabs(l) + "\n").collect();
        let plain = Style::new().fg(Color::Green);
        let highlighted = self.highlighter.and_then(|h| h.code(lang, &code));
        for (i, raw) in code.lines().enumerate() {
            let chars: Chars = match highlighted.as_ref().map(|h| &h[i]).filter(|l| !l.is_empty()) {
                Some(pieces) => pieces.iter().flat_map(|(s, t)| t.chars().map(|c| (c, *s))).collect(),
                None => raw.chars().map(|c| (c, plain)).collect(),
            };
            // Code is cut at the pane edge, never re-flowed.
            let mut rows = vec![Chars::new()];
            let mut used = 0;
            for (c, s) in chars {
                let w = c.width().unwrap_or(0);
                if used + w > room {
                    rows.push(Chars::new());
                    used = 0;
                }
                rows.last_mut().unwrap().push((c, s));
                used += w;
            }
            self.out.extend(rows.iter().map(|row| line(&prefix, row)));
        }
    }

    fn event(&mut self, event: Event) {
        if let Some((_, code)) = &mut self.code {
            match event {
                Event::Text(t) => code.push_str(&t),
                Event::End(TagEnd::CodeBlock) => {
                    let (lang, code) = self.code.take().unwrap();
                    self.code_block(&lang, &code);
                }
                _ => {}
            }
            return;
        }
        match event {
            Event::Start(tag) => self.start(tag),
            Event::End(tag) => self.end(tag),
            Event::Text(t) | Event::Html(t) | Event::InlineHtml(t) => self.text(&t, self.style()),
            Event::Code(t) => self.text(&t, self.style().fg(CODE_FG)),
            Event::SoftBreak => self.text(" ", self.style()),
            Event::HardBreak => self.inline.push(('\n', Style::new())),
            Event::Rule => {
                self.flush();
                self.gap();
                self.out.push(Line::styled("─".repeat(self.width), Style::new().fg(Color::DarkGray)));
            }
            _ => {}
        }
    }

    fn start(&mut self, tag: Tag) {
        match tag {
            Tag::Paragraph => self.gap(),
            Tag::Heading { .. } => {
                self.gap();
                self.push_style(|s| s.add_modifier(Modifier::BOLD | Modifier::UNDERLINED));
            }
            Tag::BlockQuote(_) => {
                self.flush();
                self.gap();
                self.quotes += 1;
            }
            Tag::CodeBlock(kind) => {
                self.flush();
                self.gap();
                let lang = match &kind {
                    CodeBlockKind::Fenced(info) => info.split_whitespace().next().unwrap_or(""),
                    CodeBlockKind::Indented => "",
                };
                self.code = Some((lang.to_string(), String::new()));
            }
            Tag::List(next) => {
                self.flush();
                self.gap();
                self.lists.push(List { next, indent: 2 });
            }
            Tag::Item => {
                self.flush();
                if let Some(list) = self.lists.last_mut() {
                    let marker = match &mut list.next {
                        Some(n) => {
                            *n += 1;
                            format!("{}. ", *n - 1)
                        }
                        None => "• ".to_string(),
                    };
                    list.indent = marker.width();
                    self.marker = Some(marker);
                }
            }
            Tag::Emphasis => self.push_style(|s| s.add_modifier(Modifier::ITALIC)),
            Tag::Strong => self.push_style(|s| s.add_modifier(Modifier::BOLD)),
            Tag::Strikethrough => self.push_style(|s| s.add_modifier(Modifier::CROSSED_OUT)),
            Tag::Link { dest_url, .. } => {
                self.link = Some((dest_url.to_string(), self.inline.len()));
                self.push_style(|s| s.fg(Color::Blue).add_modifier(Modifier::UNDERLINED));
            }
            _ => {}
        }
    }

    fn end(&mut self, tag: TagEnd) {
        match tag {
            TagEnd::Paragraph | TagEnd::Item => self.flush(),
            TagEnd::Heading(_) => {
                self.flush();
                self.styles.pop();
            }
            TagEnd::BlockQuote(_) => {
                self.flush();
                self.quotes = self.quotes.saturating_sub(1);
            }
            TagEnd::List(_) => {
                self.flush();
                self.lists.pop();
            }
            TagEnd::Emphasis | TagEnd::Strong | TagEnd::Strikethrough => {
                self.styles.pop();
            }
            TagEnd::Link => {
                self.styles.pop();
                if let Some((url, from)) = self.link.take() {
                    // Show where a link goes unless its text already says so.
                    let shown: String = self.inline[from.min(self.inline.len())..].iter().map(|(c, _)| *c).collect();
                    if shown != url && !url.starts_with('#') {
                        self.text(&format!(" ({url})"), Style::new().fg(Color::DarkGray));
                    }
                }
            }
            _ => {}
        }
    }
}

fn width_of(chars: &[(char, Style)]) -> usize {
    chars.iter().map(|(c, _)| c.width().unwrap_or(0)).sum()
}

/// Build a line from a prefix and styled characters, merging equal styles.
fn line(prefix: &str, chars: &[(char, Style)]) -> Line<'static> {
    let mut spans = vec![Span::styled(prefix.to_string(), Style::new().fg(Color::DarkGray))];
    for chunk in chars.chunk_by(|a, b| a.1 == b.1) {
        spans.push(Span::styled(chunk.iter().map(|(c, _)| *c).collect::<String>(), chunk[0].1));
    }
    Line::from(spans)
}

/// Word-wrap styled characters. `\n` forces a line break.
fn wrap(chars: &[(char, Style)], width: usize, first: &str, rest: &str) -> Vec<Line<'static>> {
    let mut lines = Vec::new();
    let mut prefix = first;
    for segment in chars.split(|(c, _)| *c == '\n') {
        let mut cur = Chars::new();
        for word in segment.split(|(c, _)| *c == ' ').filter(|w| !w.is_empty()) {
            let room = width.saturating_sub(prefix.width()).max(8);
            if !cur.is_empty() && width_of(&cur) + 1 + width_of(word) > room {
                lines.push(line(prefix, &cur));
                prefix = rest;
                cur.clear();
            }
            if let Some(last) = cur.last() {
                // A space inside a styled run keeps the style (underlines, code).
                let style = if last.1 == word[0].1 { last.1 } else { Style::new() };
                cur.push((' ', style));
            }
            for &(c, s) in word {
                let room = width.saturating_sub(prefix.width()).max(8);
                if !cur.is_empty() && width_of(&cur) + c.width().unwrap_or(0) > room {
                    lines.push(line(prefix, &cur));
                    prefix = rest;
                    cur.clear();
                }
                cur.push((c, s));
            }
        }
        lines.push(line(prefix, &cur));
        prefix = rest;
    }
    lines
}

#[cfg(test)]
mod tests {
    use super::*;

    fn plain(lines: &[Line]) -> Vec<String> {
        lines.iter().map(|l| l.spans.iter().map(|s| s.content.as_ref()).collect()).collect()
    }

    fn span<'a>(lines: &'a [Line], content: &str) -> &'a Span<'a> {
        lines
            .iter()
            .flat_map(|l| &l.spans)
            .find(|s| s.content == content)
            .unwrap_or_else(|| panic!("no span {content:?}"))
    }

    #[test]
    fn inline_markup_becomes_style_not_characters() {
        let lines = render("This is **bold**, *italic* and `code()`.", 60, None);
        assert_eq!(plain(&lines), ["This is bold, italic and code()."]);
        assert!(span(&lines, "bold").style.add_modifier.contains(Modifier::BOLD));
        assert!(span(&lines, "italic").style.add_modifier.contains(Modifier::ITALIC));
        assert_eq!(span(&lines, "code()").style.fg, Some(Color::Yellow));
    }

    #[test]
    fn paragraphs_wrap_and_are_separated() {
        let lines = render("one two three four five\n\nnext", 10, None);
        assert_eq!(plain(&lines), ["one two", "three four", "five", "", "next"]);
    }

    #[test]
    fn lists_are_compact_with_hanging_indent() {
        let md = "Intro:\n\n- first item is long\n- **second**\n  - nested\n\n1. one\n2. two";
        let lines = render(md, 14, None);
        assert_eq!(
            plain(&lines),
            ["Intro:", "", "• first item", "  is long", "• second", "  • nested", "", "1. one", "2. two"]
        );
    }

    #[test]
    fn code_blocks_keep_layout_and_get_highlighted() {
        let md = "Before\n\n```c\nint  x = 1;\n\treturn;\n```\nafter";
        let plain_lines = plain(&render(md, 40, None));
        assert_eq!(plain_lines, ["Before", "", "│ int  x = 1;", "│         return;", "", "after"]);

        let h = Highlighter::new();
        let lines = render(md, 40, Some(&h));
        assert_eq!(plain(&lines), plain_lines);
        assert_ne!(span(&lines, "int").style, span(&lines, "1").style);
        // Long code lines are cut, not re-flowed.
        assert_eq!(plain(&render("```\nabcdefghijklmnop\n```", 12, None)), ["│ abcdefghij", "│ klmnop"]);
    }

    #[test]
    fn headings_links_quotes_and_unfinished_markup() {
        let lines = render("## Title\n\n> quoted\n\nsee [docs](https://x.org) and **unclosed", 60, None);
        assert_eq!(plain(&lines), ["Title", "", "▌ quoted", "", "see docs (https://x.org) and **unclosed"]);
        assert!(span(&lines, "Title").style.add_modifier.contains(Modifier::UNDERLINED));
        // A code fence still being streamed renders as code.
        assert_eq!(plain(&render("```rust\nlet a = 1;", 30, None)), ["│ let a = 1;"]);
    }
}
