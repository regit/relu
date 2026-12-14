// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Eric Leblond

//! The `?` window: shortcuts available in the current context.

use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Clear, Paragraph};
use unicode_width::UnicodeWidthStr;

use super::block;
use crate::app::App;

pub fn draw(f: &mut Frame, app: &App, area: Rect) {
    let sections = app.help();
    let key_width = sections.iter().flat_map(|s| &s.keys).map(|(k, _)| k.width()).max().unwrap_or(0) + 3;
    let mut lines: Vec<Line> = Vec::new();
    for section in &sections {
        if !lines.is_empty() {
            lines.push(Line::raw(""));
        }
        lines.push(Line::styled(section.title.as_str(), Style::new().fg(Color::Yellow).add_modifier(Modifier::BOLD)));
        for (key, what) in &section.keys {
            lines.push(Line::from(vec![
                Span::styled(format!(" {key:<key_width$}"), Style::new().fg(Color::Cyan).add_modifier(Modifier::BOLD)),
                Span::raw(what.clone()),
            ]));
        }
    }
    let width = lines.iter().map(Line::width).max().unwrap_or(0) as u16 + 4;
    let width = width.min(area.width);
    let height = (lines.len() as u16 + 2).min(area.height);
    let popup = Rect::new(area.x + (area.width - width) / 2, area.y + (area.height - height) / 2, width, height);
    let block = block(" Keys available here ", true).title_bottom(Line::raw(" any key closes ").right_aligned());
    f.render_widget(Clear, popup);
    f.render_widget(Paragraph::new(lines).block(block), popup);
}
