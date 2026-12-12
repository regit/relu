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
    match app.lookup.stack.last_mut() {
        Some(Screen::File(file)) => draw_file(f, file, area, light),
        Some(Screen::Peek(peek)) => draw_peek(f, peek, centered(area, 90, 85), app.highlighter.as_ref()),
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
                Span::styled(format!(" {key} "), Style::new().fg(Color::Black).bg(Color::Yellow).add_modifier(Modifier::BOLD)),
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

fn peek_lines(peek: &Peek, width: usize, highlighter: Option<&Highlighter>) -> Vec<Line<'static>> {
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
        let text = format!("No definition of {} found. Press e to ask Claude about it.", peek.symbol);
        lines.extend(wrap(&text, width).into_iter().map(|l| Line::styled(l, dim)));
    }
    for (i, def) in peek.defs.iter().enumerate() {
        let chosen = i == peek.chosen;
        let mut header = vec![Span::styled(
            format!("{} {}:{}", if chosen { "▶" } else { " " }, def.path, def.line + 1),
            if chosen { Style::new().fg(Color::Yellow).add_modifier(Modifier::BOLD) } else { Style::new().fg(Color::Yellow) },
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
            let gutter = if number == def.line { Style::new().fg(Color::Yellow).add_modifier(Modifier::BOLD) } else { dim };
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

fn draw_peek(f: &mut Frame, peek: &mut Peek, area: Rect, highlighter: Option<&Highlighter>) {
    let block = block(format!(" {} ({}) ", peek.symbol, peek.source), true);
    let inner = block.inner(area);
    let (width, height) = (inner.width as usize, inner.height as usize);
    if peek.rendered.as_ref().is_none_or(|(w, _)| *w != width) {
        peek.rendered = Some((width, peek_lines(peek, width, highlighter)));
    }
    let lines = &peek.rendered.as_ref().unwrap().1;
    peek.view.height = height;
    peek.view.total = lines.len();
    peek.view.by(0);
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
        let gutter = if current { Style::new().fg(Color::Yellow).add_modifier(Modifier::BOLD) } else { Style::new().fg(Color::DarkGray) };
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
