// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Eric Leblond

//! Drawing of the symbol lookup screens, over the panes.

use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Clear, Paragraph};
use unicode_width::UnicodeWidthStr;

use super::{block, follow, tints};
use crate::app::App;
use crate::app::lookup::{Candidate, FileView, Peek, Screen};
use crate::highlight::{Highlighter, Styled};
use crate::markdown;
use crate::text::{expand_tabs, wrap};

pub fn draw(f: &mut Frame, app: &mut App, area: Rect) {
    let light = app.light;
    let name = app.assistant_name();
    match app.lookup.stack.last_mut() {
        Some(Screen::File(file)) => draw_file(f, file, area, light),
        Some(Screen::Peek(peek)) => draw_peek(f, peek, centered(area, 90, 85), app.highlighter.as_ref(), name),
        None => {}
    }
    if let Some(candidates) = &app.lookup.picker {
        draw_picker(f, candidates, area);
    }
}

/// A rectangle taking the given percentages of `area`, in its middle.
fn centered(area: Rect, width: u16, height: u16) -> Rect {
    let w = (area.width * width / 100).max(area.width.min(40));
    let h = (area.height * height / 100).max(area.height.min(8));
    Rect::new(area.x + (area.width - w) / 2, area.y + (area.height - h) / 2, w, h)
}

fn draw_picker(f: &mut Frame, candidates: &[Candidate], area: Rect) {
    let width = candidates.iter().map(|c| c.name.width()).max().unwrap_or(0) as u16 + 8;
    let width = width.max(24).min(area.width);
    let height = (candidates.len() as u16 + 2).min(area.height);
    let popup = Rect::new(area.x + (area.width - width) / 2, area.y + (area.height - height) / 2, width, height);
    let lines: Vec<Line> = candidates
        .iter()
        .zip('a'..='z')
        .map(|(c, key)| {
            Line::from(vec![
                Span::styled(
                    format!(" {key} "),
                    Style::new().fg(Color::Black).bg(Color::Yellow).add_modifier(Modifier::BOLD),
                ),
                Span::raw(format!(" {}", c.name)),
            ])
        })
        .collect();
    f.render_widget(Clear, popup);
    f.render_widget(Paragraph::new(lines).block(block(" Look up ", true)), popup);
}

/// Styled pieces cut to the visible columns: `skip` columns scrolled off,
/// `width` columns shown, padded so a background fills the row.
fn clip(pieces: impl IntoIterator<Item = (Style, String)>, mut skip: usize, width: usize) -> Vec<Span<'static>> {
    let mut used = 0;
    let mut spans = Vec::new();
    for (style, text) in pieces {
        let shown: String = text.chars().skip(skip).take(width.saturating_sub(used)).collect();
        skip = skip.saturating_sub(text.chars().count());
        used += shown.width();
        if !shown.is_empty() {
            spans.push(Span::styled(shown, style));
        }
    }
    spans.push(Span::raw(" ".repeat(width.saturating_sub(used))));
    spans
}

/// A line of code as styled pieces: its syntax colours if any, else plain.
fn code(styles: Option<&Styled>, text: &str) -> Vec<(Style, String)> {
    match styles.filter(|s| !s.is_empty()) {
        Some(pieces) => pieces.clone(),
        None => vec![(Style::new(), expand_tabs(text))],
    }
}

/// Lines of the references view. The row of reference `i` is line
/// `REFS_HEADER + i` when nothing is pending.
fn reference_lines(peek: &Peek, width: usize) -> Vec<Line<'static>> {
    let dim = Style::new().fg(Color::DarkGray);
    let refs = peek.refs.as_deref().unwrap_or(&[]);
    let confirmed = refs.iter().filter(|r| r.confirmed).count();
    let mut summary = match refs.len() {
        0 => format!("No use of {} found", peek.symbol),
        1 => "1 use".to_string(),
        n => format!("{n} uses"),
    };
    if confirmed > 0 && confirmed < refs.len() {
        summary.push_str(&format!(", {confirmed} confirmed by the language server (✓), the others match by name"));
    }
    if let Some(what) = &peek.refs_pending {
        summary.push_str(&format!("  ... {what}"));
    }
    let mut lines = vec![Line::styled(summary, dim), Line::raw("")];
    let place_width =
        refs.iter().map(|r| r.path.width() + r.line.to_string().len() + 1).max().unwrap_or(0).min(width / 2);
    for (i, r) in refs.iter().enumerate() {
        let chosen = i == peek.ref_chosen;
        let place = format!("{}:{}", r.path, r.line + 1);
        let mut spans = vec![
            Span::styled(if chosen { "▶" } else { " " }, Style::new().fg(Color::Yellow).add_modifier(Modifier::BOLD)),
            Span::styled(if r.confirmed { "✓ " } else { "  " }, Style::new().fg(Color::Green)),
            Span::styled(format!("{place:<place_width$}  "), Style::new().fg(Color::Cyan)),
        ];
        // The line of code, with the symbol standing out.
        let code = expand_tabs(r.text.trim());
        let mut rest = code.as_str();
        while let Some(at) = rest.find(&peek.symbol) {
            spans.push(Span::raw(rest[..at].to_string()));
            spans.push(Span::styled(peek.symbol.clone(), Style::new().fg(Color::Yellow).add_modifier(Modifier::BOLD)));
            rest = &rest[at + peek.symbol.len()..];
        }
        spans.push(Span::raw(rest.to_string()));
        let mut line = Line::from(spans);
        if chosen {
            line = line.style(Style::new().add_modifier(Modifier::REVERSED));
        }
        lines.push(line);
    }
    lines
}

const REFS_HEADER: usize = 2;

fn peek_lines(peek: &Peek, width: usize, highlighter: Option<&Highlighter>, assistant: &str) -> Vec<Line<'static>> {
    if peek.show_refs {
        return reference_lines(peek, width);
    }
    let dim = Style::new().fg(Color::DarkGray);
    let mut lines = Vec::new();
    if let Some(hover) = &peek.hover {
        lines.extend(markdown::render(hover, width, highlighter));
        lines.push(Line::raw(""));
    }
    if let Some(what) = &peek.pending {
        lines.push(Line::styled(format!("... {what}"), dim.add_modifier(Modifier::ITALIC)));
        lines.push(Line::raw(""));
    }
    if peek.defs.is_empty() && peek.pending.is_none() {
        let text = format!("No definition of {} found. Press e to ask {} about it.", peek.symbol, assistant);
        lines.extend(wrap(&text, width).into_iter().map(|l| Line::styled(l, dim)));
    }
    for (i, def) in peek.defs.iter().enumerate() {
        let chosen = i == peek.chosen;
        let mut header = vec![Span::styled(
            format!("{} {}:{}", if chosen { "▶" } else { " " }, def.path, def.line + 1),
            if chosen {
                Style::new().fg(Color::Yellow).add_modifier(Modifier::BOLD)
            } else {
                Style::new().fg(Color::Yellow)
            },
        )];
        let note = match (def.declaration, def.rev) {
            (true, _) => "  declaration",
            (false, None) => "  working tree",
            _ => "",
        };
        header.push(Span::styled(note, dim));
        lines.push(Line::from(header));

        let expanded: Vec<String> = def.snippet.iter().map(|l| expand_tabs(l)).collect();
        let styles = highlighter.and_then(|h| h.file(&def.path, &expanded));
        for (j, text) in expanded.iter().enumerate() {
            let number = def.start + j;
            let gutter =
                if number == def.line { Style::new().fg(Color::Yellow).add_modifier(Modifier::BOLD) } else { dim };
            let mut spans = vec![Span::styled(format!("{:>6} ", number + 1), gutter)];
            spans.extend(clip(code(styles.as_ref().map(|s| &s[j]), text), 0, width.saturating_sub(7)));
            lines.push(Line::from(spans));
        }
        lines.push(Line::raw(""));
    }
    // Drop the blank line left after the last block.
    if lines.last().is_some_and(|l| l.width() == 0) {
        lines.pop();
    }
    lines
}

fn draw_peek(f: &mut Frame, peek: &mut Peek, area: Rect, highlighter: Option<&Highlighter>, assistant: &str) {
    let title = match peek.show_refs {
        true => format!(" Uses of {} ({}) ", peek.symbol, peek.refs_source),
        false => format!(" {} ({}) ", peek.symbol, peek.source),
    };
    let block = block(title, true);
    let inner = block.inner(area);
    let (width, height) = (inner.width as usize, inner.height as usize);
    if peek.rendered.as_ref().is_none_or(|(w, _)| *w != width) {
        peek.rendered = Some((width, peek_lines(peek, width, highlighter, assistant)));
    }
    let lines = &peek.rendered.as_ref().unwrap().1;
    peek.view.height = height;
    peek.view.total = lines.len();
    peek.view.by(0);
    if peek.show_refs {
        // Keep the chosen reference in view, and the summary with the first ones.
        let row = REFS_HEADER + peek.ref_chosen;
        peek.view.top = if row < height { 0 } else { follow(peek.view.top, row, height) };
    }
    let visible: Vec<Line> = lines.iter().skip(peek.view.top).take(height).cloned().collect();
    f.render_widget(Clear, area);
    f.render_widget(Paragraph::new(visible).block(block), area);
}

fn draw_file(f: &mut Frame, file: &mut FileView, area: Rect, light: bool) {
    let origin = match file.rev {
        Some(oid) => format!("at {}", &oid.to_string()[..10]),
        None => "working tree".into(),
    };
    let block = block(format!(" {}:{} ({origin}) ", file.path, file.cursor + 1), true);
    let inner = block.inner(area);
    let (width, height) = (inner.width as usize, inner.height as usize);
    file.view.height = height;
    file.view.total = file.lines.len();
    file.view.top = follow(file.view.top.min(file.view.max_top()), file.cursor, height);
    let tints = tints(light);
    let digits = file.lines.len().to_string().len().max(4);

    let mut lines = Vec::with_capacity(height);
    for (idx, text) in file.lines.iter().enumerate().skip(file.view.top).take(height) {
        let current = idx == file.cursor;
        let gutter = if current {
            Style::new().fg(Color::Yellow).add_modifier(Modifier::BOLD)
        } else {
            Style::new().fg(Color::DarkGray)
        };
        let mut spans = vec![Span::styled(format!("{:>digits$} ", idx + 1), gutter)];
        let styles = file.styles.as_ref().map(|s| &s[idx]);
        spans.extend(clip(code(styles, text), file.x, width.saturating_sub(digits + 1)));
        let mut line = Line::from(spans);
        if current {
            line = line.style(Style::new().bg(tints.cursor));
        }
        lines.push(line);
    }
    f.render_widget(Clear, area);
    f.render_widget(Paragraph::new(lines).block(block), area);
}

#[cfg(test)]
mod tests {
    use crossterm::event::KeyCode;
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use ratatui::style::Style;
    use ratatui::text::Span;

    use crate::app::lookup::tests::{add_one, declaring, knowing, press, settle, use_server};
    use crate::app::tests::NoAssistant;
    use crate::app::{App, Focus};
    use crate::markdown;

    /// The screen as text, one row per line.
    fn screen(app: &mut App) -> String {
        let mut terminal = Terminal::new(TestBackend::new(110, 30)).unwrap();
        terminal.draw(|f| crate::ui::draw(f, app)).unwrap();
        let buffer = terminal.backend().buffer();
        (0..30).map(|y| (0..110).map(|x| buffer[(x, y)].symbol()).collect::<String>() + "\n").collect()
    }

    fn titles(app: &App) -> Vec<String> {
        app.help().into_iter().map(|s| s.title).collect()
    }

    #[test]
    fn a_peek_shows_documentation_definitions_then_uses() {
        let (_dir, mut app, second) = add_one(Box::new(NoAssistant));
        use_server(&mut app, declaring);
        press(&mut app, KeyCode::Char('d'));
        assert!(screen(&mut app).contains("... asking clangd"));
        settle(&mut app);

        let shown = screen(&mut app);
        assert!(shown.contains(" AddOne (clangd and text search) "), "{shown}");
        assert!(shown.contains("Adds one."), "{shown}");
        assert!(shown.contains("▶ a.c:2") && shown.contains("  a.h:1  declaration"), "{shown}");
        assert!(shown.contains("     2 int AddOne(int v)"), "{shown}");
        assert_eq!(titles(&app), ["Symbol peek", "Always"]);
        let keys: Vec<&str> = app.help()[0].keys.iter().map(|(k, _)| *k).collect();
        assert!(keys.contains(&"Tab") && keys.contains(&"Enter"), "{keys:?}");

        press(&mut app, KeyCode::Char('r'));
        settle(&mut app);
        let shown = screen(&mut app);
        // The declaration the server gave is not a use.
        assert!(shown.contains(" Uses of AddOne (clangd) ") && shown.contains("│1 use "), "{shown}");
        assert!(shown.contains("▶✓ a.c:9  return AddOne(AddOne(v));"), "{shown}");
        assert_eq!(titles(&app), ["Uses of a symbol", "Always"]);

        // The file of a use, as in the commit; then the header, from disk.
        press(&mut app, KeyCode::Enter);
        let shown = screen(&mut app);
        let origin = format!(" a.c:9 (at {}) ", &second.to_string()[..10]);
        assert!(shown.contains(&origin), "{shown}");
        assert!(shown.contains("   9     return AddOne(AddOne(v));"), "{shown}");
        assert_eq!(titles(&app), ["File view", "Always"]);
        press(&mut app, KeyCode::Char('l'));
        assert!(screen(&mut app).contains("   9 rn AddOne(AddOne(v));"), "scrolled 8 columns");
        press(&mut app, KeyCode::Char('q'));
        press(&mut app, KeyCode::Char('r'));
        press(&mut app, KeyCode::Tab);
        press(&mut app, KeyCode::Enter);
        assert!(screen(&mut app).contains(" a.h:1 (working tree) "));

        // Uses the server does not confirm are told apart.
        let (_dir, mut other, _) = add_one(Box::new(NoAssistant));
        use_server(&mut other, knowing);
        press(&mut other, KeyCode::Char('d'));
        settle(&mut other);
        press(&mut other, KeyCode::Char('r'));
        settle(&mut other);
        let shown = screen(&mut other);
        assert!(shown.contains("2 uses, 1 confirmed by the language server (✓), the others match by name"), "{shown}");
        assert!(shown.contains("   a.h:1  int AddOne(int v);"), "{shown}");

        // Help on top of it all.
        press(&mut app, KeyCode::Char('?'));
        let shown = screen(&mut app);
        assert!(shown.contains(" Keys available here ") && shown.contains(" any key closes "), "{shown}");
        assert!(shown.contains("File view") && shown.contains("scroll sideways"), "{shown}");
    }

    #[test]
    fn symbols_without_definition_and_the_picker() {
        let (_dir, mut app, second) = add_one(Box::new(NoAssistant));
        app.focus = Focus::Chat;
        let code = Style::new().fg(markdown::CODE_FG);
        let quoted = ratatui::text::Line::from(vec![Span::styled("Unknown", code), Span::styled("Twice", code)]);
        app.chat_cache = Some(((second, 0, 0), vec![quoted]));
        app.chat_view.height = 10;

        press(&mut app, KeyCode::Char('d'));
        let shown = screen(&mut app);
        assert!(shown.contains(" Look up ") && shown.contains(" a  Unknown") && shown.contains(" b  Twice"), "{shown}");
        assert_eq!(titles(&app), ["Choosing a symbol", "Always"]);

        press(&mut app, KeyCode::Char('a'));
        let shown = screen(&mut app);
        assert!(shown.contains(" Unknown (text search) "), "{shown}");
        assert!(shown.contains("No definition of Unknown found. Press e to ask Claude about it."), "{shown}");
        let keys: Vec<&str> = app.help()[0].keys.iter().map(|(k, _)| *k).collect();
        assert!(!keys.contains(&"Tab") && !keys.contains(&"Enter"), "{keys:?}");
        press(&mut app, KeyCode::Char('r'));
        assert!(screen(&mut app).contains("No use of Unknown found"));
    }
}
