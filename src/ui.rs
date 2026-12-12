//! Drawing. Reads the application state and writes back viewport sizes.

use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Paragraph};

use crate::app::{App, Focus};
use crate::session::Session;
use crate::git::LineKind;
use crate::text::{expand_tabs, wrap};
use unicode_width::UnicodeWidthStr;

pub fn draw(f: &mut Frame, app: &mut App) {
    let [main, bottom] = Layout::vertical([Constraint::Min(1), Constraint::Length(1)]).areas(f.area());
    if app.zoom {
        draw_pane(f, app, app.focus, main);
    } else {
        // Wide enough for a 72-column commit message when the terminal allows it.
        let left_width = (main.width * 2 / 5).min(76);
        let [left, right] =
            Layout::horizontal([Constraint::Length(left_width), Constraint::Min(1)]).areas(main);
        let [commits, message] =
            Layout::vertical([Constraint::Percentage(45), Constraint::Percentage(55)]).areas(left);
        draw_pane(f, app, Focus::Commits, commits);
        draw_pane(f, app, Focus::Message, message);
        draw_right(f, app, right);
    }
    draw_bottom(f, app, bottom);
}

fn draw_right(f: &mut Frame, app: &mut App, area: Rect) {
    if !app.chat_visible {
        return draw_pane(f, app, Focus::Diff, area);
    }
    let [diff, chat] =
        Layout::vertical([Constraint::Percentage(55), Constraint::Percentage(45)]).areas(area);
    draw_pane(f, app, Focus::Diff, diff);
    draw_pane(f, app, Focus::Chat, chat);
}

fn draw_pane(f: &mut Frame, app: &mut App, pane: Focus, area: Rect) {
    match pane {
        Focus::Commits => draw_commits(f, app, area),
        Focus::Message => draw_message(f, app, area),
        Focus::Diff => draw_diff(f, app, area),
        Focus::Chat => draw_chat(f, app, area),
    }
}

fn block(title: impl Into<Line<'static>>, focused: bool) -> Block<'static> {
    let style = if focused {
        Style::new().fg(Color::Yellow).add_modifier(Modifier::BOLD)
    } else {
        Style::new().fg(Color::DarkGray)
    };
    Block::bordered().title(title).border_style(style)
}

/// Keep `cursor` inside a window of `height` lines starting at `top`.
fn follow(top: usize, cursor: usize, height: usize) -> usize {
    if cursor < top {
        cursor
    } else if height > 0 && cursor >= top + height {
        cursor + 1 - height
    } else {
        top
    }
}

fn draw_commits(f: &mut Frame, app: &mut App, area: Rect) {
    let focused = app.focus == Focus::Commits;
    let mut title = vec![Span::raw(format!(" Commits {}/{} ", app.selected + 1, app.commits.len()))];
    if !app.fresh.is_empty() {
        let mut style = Style::new().fg(Color::Black).bg(Color::Green).add_modifier(Modifier::BOLD);
        if app.flashing() {
            style = style.add_modifier(Modifier::RAPID_BLINK);
        }
        title.push(Span::styled(format!(" {} new ", app.fresh.len()), style));
        title.push(Span::raw(" "));
    }
    let mut block = block(Line::from(title), focused);
    if app.flashing() {
        block = block.border_style(Style::new().fg(Color::Green).add_modifier(Modifier::BOLD));
    }
    let inner = block.inner(area);
    let height = inner.height as usize;
    app.commits_view.height = height;
    app.commits_view.total = app.commits.len();
    app.commits_view.top = follow(app.commits_view.top, app.selected, height);
    let top = app.commits_view.top;

    let mut lines = Vec::with_capacity(height);
    for idx in top..(top + height).min(app.commits.len()) {
        let selected = idx == app.selected;
        let fresh = app.fresh.contains(&app.commits[idx]);
        let Some(info) = app.info(idx) else {
            lines.push(Line::raw("?"));
            continue;
        };
        let marker = if fresh { "*" } else { " " };
        let mut line = Line::from(vec![
            Span::styled(marker, Style::new().fg(Color::Green).add_modifier(Modifier::BOLD)),
            Span::styled(info.short.clone(), Style::new().fg(if fresh { Color::Green } else { Color::Cyan })),
            Span::raw(" "),
            Span::styled(info.date.clone(), Style::new().fg(Color::Blue)),
            Span::raw(" "),
            Span::raw(info.summary.clone()),
        ]);
        if selected {
            let mut style = Style::new().add_modifier(Modifier::REVERSED);
            if focused {
                style = style.add_modifier(Modifier::BOLD);
            }
            line = line.style(style);
        }
        lines.push(line);
    }
    f.render_widget(Paragraph::new(lines).block(block), area);
}

fn draw_message(f: &mut Frame, app: &mut App, area: Rect) {
    let block = block(" Message ", app.focus == Focus::Message);
    let inner = block.inner(area);
    let width = inner.width as usize;
    let mut lines: Vec<Line> = Vec::new();
    if let Some(d) = &app.detail {
        let label = Style::new().fg(Color::DarkGray);
        lines.push(Line::from(vec![Span::styled("commit ", label), Span::styled(d.sha.clone(), Style::new().fg(Color::Cyan))]));
        lines.push(Line::from(vec![Span::styled("Author ", label), Span::raw(d.author.clone())]));
        lines.push(Line::from(vec![Span::styled("Date   ", label), Span::raw(d.date.clone())]));
        lines.push(Line::raw(""));
        let mut first = true;
        for l in wrap(&d.message, width) {
            let style = if first { Style::new().add_modifier(Modifier::BOLD) } else { Style::new() };
            first = false;
            lines.push(Line::styled(l, style));
        }
        lines.push(Line::raw(""));
        for file in &app.diff.files {
            lines.push(Line::from(vec![
                Span::styled(format!("{} ", file.status), Style::new().fg(Color::Yellow)),
                Span::raw(file.path.clone()),
                Span::styled(format!(" +{}", file.added), Style::new().fg(Color::Green)),
                Span::styled(format!(" -{}", file.deleted), Style::new().fg(Color::Red)),
            ]));
        }
    }
    app.message_view.height = inner.height as usize;
    app.message_view.total = lines.len();
    app.message_view.by(0);
    let visible: Vec<Line> = lines.into_iter().skip(app.message_view.top).take(inner.height as usize).collect();
    f.render_widget(Paragraph::new(visible).block(block), area);
}

fn draw_diff(f: &mut Frame, app: &mut App, area: Rect) {
    let focused = app.focus == Focus::Diff;
    let title = match app.diff.lines.get(app.cursor) {
        Some(l) => format!(" Diff: {} ({}/{}) ", app.diff.files[l.file].path, l.file + 1, app.diff.files.len()),
        None => " Diff ".into(),
    };
    let block = block(title, focused);
    let inner = block.inner(area);
    let height = inner.height as usize;
    app.diff_view.height = height;
    app.diff_view.total = app.diff.lines.len();
    app.diff_view.top = follow(app.diff_view.top, app.cursor, height);
    let top = app.diff_view.top;
    let selection = app.selection();

    let mut lines = Vec::with_capacity(height);
    for (idx, l) in app.diff.lines.iter().enumerate().skip(top).take(height) {
        let mut style = match l.kind {
            LineKind::FileHeader => Style::new().fg(Color::Yellow).add_modifier(Modifier::BOLD),
            LineKind::HunkHeader => Style::new().fg(Color::Cyan),
            LineKind::Add => Style::new().fg(Color::Green),
            LineKind::Del => Style::new().fg(Color::Red),
            LineKind::Meta => Style::new().fg(Color::DarkGray),
            LineKind::Context => Style::new(),
        };
        if selection.is_some_and(|(a, b)| (a..=b).contains(&idx)) {
            style = style.bg(Color::Indexed(24));
        }
        if focused && idx == app.cursor {
            style = style.bg(Color::Indexed(238)).add_modifier(Modifier::BOLD);
        }
        let text: String = expand_tabs(&l.patch_text()).chars().skip(app.diff_x).collect();
        // Pad so the background covers the whole row.
        lines.push(Line::styled(format!("{text:<w$}", w = inner.width as usize), style));
    }
    f.render_widget(Paragraph::new(lines).block(block), area);
}

/// The conversation as display lines, wrapped to `width`.
fn chat_lines(session: Option<&Session>, width: usize) -> Vec<Line<'static>> {
    let dim = Style::new().fg(Color::DarkGray);
    let Some(session) = session.filter(|s| !s.turns.is_empty()) else {
        return wrap("No conversation about this commit yet. Press e to have it explained, or a to ask a question.", width)
            .into_iter()
            .map(|l| Line::styled(l, dim))
            .collect();
    };
    let mut lines = Vec::new();
    for turn in &session.turns {
        let question = Style::new().fg(Color::Cyan).add_modifier(Modifier::BOLD);
        for (i, l) in wrap(&turn.question, width.saturating_sub(2)).into_iter().enumerate() {
            let prefix = if i == 0 { "> " } else { "  " };
            lines.push(Line::styled(format!("{prefix}{l}"), question));
        }
        if !turn.answer.is_empty() {
            let mut in_code = false;
            for l in wrap(turn.answer.trim_end(), width) {
                let fence = l.trim_start().starts_with("```");
                let style = if in_code || fence { Style::new().fg(Color::Green) } else { Style::new() };
                in_code ^= fence;
                lines.push(Line::styled(l, style));
            }
        }
        if !turn.done {
            let what = turn.activity.as_deref().unwrap_or("thinking");
            lines.push(Line::styled(format!("... {what}"), dim.add_modifier(Modifier::ITALIC)));
        }
        if let Some(error) = &turn.error {
            for l in wrap(error, width) {
                lines.push(Line::styled(l, Style::new().fg(Color::Red)));
            }
        }
        lines.push(Line::raw(""));
    }
    lines.pop();
    lines
}

fn draw_chat(f: &mut Frame, app: &mut App, area: Rect) {
    let answering = app.session().is_some_and(|s| s.turns.last().is_some_and(|t| !t.done));
    let title = if answering { " Claude (answering, Esc to cancel) " } else { " Claude " };
    let block = block(title, app.focus == Focus::Chat);
    let inner = block.inner(area);
    let lines = chat_lines(app.session(), inner.width as usize);
    app.chat_view.height = inner.height as usize;
    app.chat_view.total = lines.len();
    if app.chat_follow {
        app.chat_view.top = app.chat_view.max_top();
    }
    app.chat_view.by(0);
    let visible: Vec<Line> = lines.into_iter().skip(app.chat_view.top).take(inner.height as usize).collect();
    f.render_widget(Paragraph::new(visible).block(block), area);
}

fn draw_bottom(f: &mut Frame, app: &mut App, area: Rect) {
    if let Some(input) = &app.input {
        let prompt = format!("ask about {}> ", app.scope_label(input.scope));
        // Show the end of a question longer than the line.
        let room = (area.width as usize).saturating_sub(prompt.width() + 1);
        let chars: Vec<char> = input.text.chars().collect();
        let tail: String = chars[chars.len().saturating_sub(room)..].iter().collect();
        let x = area.x + (prompt.width() + tail.width()) as u16;
        let line = Line::from(vec![Span::styled(prompt, Style::new().fg(Color::Cyan)), Span::raw(tail)]);
        f.render_widget(Paragraph::new(line), area);
        f.set_cursor_position((x.min(area.right().saturating_sub(1)), area.y));
        return;
    }
    let line = if app.status.is_empty() {
        Line::styled(app.hints(), Style::new().fg(Color::DarkGray))
    } else if app.flashing() {
        let style = Style::new().fg(Color::Black).bg(Color::Green).add_modifier(Modifier::BOLD);
        Line::styled(format!("{:<w$}", app.status, w = area.width as usize), style)
    } else {
        Line::styled(app.status.clone(), Style::new().fg(Color::Yellow))
    };
    f.render_widget(Paragraph::new(line), area);
}
