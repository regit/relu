// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Eric Leblond

//! Syntax highlighting of diff hunks and of code quoted in answers.

use std::path::Path;

use ratatui::style::{Color, Modifier, Style};
use syntect::easy::HighlightLines;
use syntect::highlighting::{FontStyle, Theme};
use syntect::parsing::{SyntaxReference, SyntaxSet};

use crate::git::{DiffLine, LineKind};

/// One line as styled pieces. Empty means "not highlighted".
pub type Styled = Vec<(Style, String)>;

pub struct Highlighter {
    syntaxes: SyntaxSet,
    theme: Theme,
}

impl Highlighter {
    pub fn new() -> Self {
        Self {
            syntaxes: two_face::syntax::extra_newlines(),
            // The "ansi" theme uses the terminal's own 16 colours, so it
            // suits light and dark terminals alike.
            theme: two_face::theme::extra().get(two_face::theme::EmbeddedThemeName::Ansi).clone(),
        }
    }

    fn syntax_for_path(&self, path: &str) -> Option<&SyntaxReference> {
        let path = Path::new(path);
        let name = path.file_name()?.to_str()?;
        // Whole file names are known too ("Makefile", "Dockerfile").
        self.syntaxes
            .find_syntax_by_extension(name)
            .or_else(|| self.syntaxes.find_syntax_by_extension(path.extension()?.to_str()?))
            // Templates such as "Makefile.am" or "config.h.in".
            .or_else(|| self.syntax_for_path(name.strip_suffix(".in").or(name.strip_suffix(".am"))?))
    }

    fn line(&self, state: &mut HighlightLines, text: &str) -> Styled {
        let text = format!("{text}\n");
        let Ok(ranges) = state.highlight_line(&text, &self.syntaxes) else {
            return Styled::new();
        };
        ranges
            .into_iter()
            .map(|(style, piece)| (convert(style), piece.trim_end_matches('\n').to_string()))
            .filter(|(_, piece)| !piece.is_empty())
            .collect()
    }

    /// Highlight the lines of a whole file, or of a piece of it. None if
    /// the file type is unknown.
    pub fn file(&self, path: &str, lines: &[String]) -> Option<Vec<Styled>> {
        let syntax = self.syntax_for_path(path)?;
        let mut state = HighlightLines::new(syntax, &self.theme);
        Some(lines.iter().map(|l| self.line(&mut state, l)).collect())
    }

    /// Highlight a block of code in the language named `lang` (as written
    /// after a markdown code fence). None if the language is unknown.
    pub fn code(&self, lang: &str, code: &str) -> Option<Vec<Styled>> {
        let syntax = self.syntaxes.find_syntax_by_token(lang)?;
        let mut state = HighlightLines::new(syntax, &self.theme);
        Some(code.lines().map(|l| self.line(&mut state, l)).collect())
    }

    /// Highlight the lines of one hunk of the file at `path`; one entry per
    /// line, empty for headers. None if the file type is unknown.
    ///
    /// The old and new versions of the code are followed separately, so that
    /// a removed line opening a comment does not affect the added lines.
    pub fn hunk(&self, path: &str, lines: &[DiffLine], text: impl Fn(&DiffLine) -> String) -> Option<Vec<Styled>> {
        let syntax = self.syntax_for_path(path)?;
        let mut new = HighlightLines::new(syntax, &self.theme);
        let mut old = HighlightLines::new(syntax, &self.theme);
        Some(
            lines
                .iter()
                .map(|l| match l.kind {
                    LineKind::Add => self.line(&mut new, &text(l)),
                    LineKind::Del => self.line(&mut old, &text(l)),
                    LineKind::Context => {
                        self.line(&mut old, &text(l));
                        self.line(&mut new, &text(l))
                    }
                    _ => Styled::new(),
                })
                .collect(),
        )
    }
}

/// Map a theme style to a terminal style. The ansi theme encodes palette
/// colours in the alpha channel: 0 means "palette entry `r`", 1 means "the
/// terminal's default colour".
fn convert(style: syntect::highlighting::Style) -> Style {
    let c = style.foreground;
    let mut out = match c.a {
        0 => Style::new().fg(Color::Indexed(c.r)),
        1 => Style::new(),
        _ => Style::new().fg(Color::Rgb(c.r, c.g, c.b)),
    };
    if style.font_style.contains(FontStyle::BOLD) {
        out = out.add_modifier(Modifier::BOLD);
    }
    if style.font_style.contains(FontStyle::ITALIC) {
        out = out.add_modifier(Modifier::ITALIC);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(line: &Styled) -> String {
        line.iter().map(|(_, s)| s.as_str()).collect()
    }

    fn style_of<'a>(line: &'a Styled, piece: &str) -> &'a Style {
        &line.iter().find(|(_, s)| s == piece).unwrap_or_else(|| panic!("no piece {piece:?} in {line:?}")).0
    }

    fn line(kind: LineKind, text: &str) -> DiffLine {
        DiffLine { kind, text: text.into(), file: 0, hunk: Some(0), old_no: None, new_no: None }
    }

    #[test]
    fn code_is_split_into_coloured_pieces_without_losing_text() {
        let h = Highlighter::new();
        let lines = h.code("c", "static int x = 42; /* answer */\nreturn x;").unwrap();
        assert_eq!(text(&lines[0]), "static int x = 42; /* answer */");
        assert_eq!(text(&lines[1]), "return x;");
        assert_ne!(style_of(&lines[0], "static"), style_of(&lines[0], "42"));
        assert!(h.code("rust", "fn main() {}").is_some());
        assert!(h.code("toml", "a = 1").is_some());
        assert!(h.code("no-such-language", "x").is_none());
    }

    #[test]
    fn hunk_follows_old_and_new_code_separately() {
        let h = Highlighter::new();
        let lines = [
            line(LineKind::HunkHeader, "@@ -1,3 +1,3 @@"),
            line(LineKind::Del, "/* an old comment left open"),
            line(LineKind::Add, "int value = 1;"),
            line(LineKind::Context, "int other = 2;"),
        ];
        let out = h.hunk("src/a.c", &lines, |l| l.text.clone()).unwrap();
        assert_eq!(out.len(), 4);
        assert!(out[0].is_empty());
        assert_eq!(text(&out[2]), "int value = 1;");
        // The added line is code, not part of the removed line's comment.
        assert_ne!(style_of(&out[2], "int"), style_of(&out[2], "1"));
        assert_eq!(text(&out[3]), "int other = 2;");
    }

    #[test]
    fn file_types_are_found_by_extension_name_or_template_suffix() {
        let h = Highlighter::new();
        for path in
            ["src/a.c", "rust/src/lib.rs", "Cargo.toml", "Makefile", "Makefile.am", "flake.nix", "a.yaml", "x.py"]
        {
            assert!(h.syntax_for_path(path).is_some(), "{path}");
        }
        assert!(h.syntax_for_path("LICENSE.unknown-ext").is_none());
    }
}
