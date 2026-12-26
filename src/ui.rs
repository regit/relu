// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Eric Leblond

//! Drawing. Reads the application state and writes back viewport sizes.

use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Paragraph};

use crate::app::{App, Focus};
use crate::config::PaneLayout;
use crate::git::{LineKind, RefKind, RefLabel};
use crate::highlight::Highlighter;
use crate::markdown;
use crate::session::Session;
use crate::text::{expand_tabs, wrap};
use unicode_width::UnicodeWidthStr;

mod help;
mod lookup;

pub fn draw(f: &mut Frame, app: &mut App) {
    let [main, bottom] = Layout::vertical([Constraint::Min(1), Constraint::Length(1)]).areas(f.area());
    app.panes.clear();
    if app.zoom {
        draw_pane(f, app, app.focus, main);
    } else {
        for (pane, area) in pane_areas(app.layout, app.chat_visible, main) {
            draw_pane(f, app, pane, area);
        }
    }
    lookup::draw(f, app, main);
    if app.help_open {
        help::draw(f, app, main);
    }
    draw_bottom(f, app, bottom);
}

/// From this many columns for the diff and Claude panes together, Claude
/// gets a column of its own beside the diff.
const SIDE_BY_SIDE_FROM: u16 = 160;

/// From this many rows a terminal higher than wide gets the stacked layout.
const STACKED_FROM: u16 = 60;

/// Whether `area` is a portrait screen, cells being about twice as high as wide.
fn portrait(area: Rect) -> bool {
    area.height >= STACKED_FROM && u32::from(area.height) * 2 > u32::from(area.width)
}

/// Every pane at full width, so that neither the titles in the commit list
/// nor the lines of the message are cut or wrapped.
fn stacked_areas(chat_visible: bool, main: Rect) -> Vec<(Focus, Rect)> {
    let [commits, message, rest] =
        Layout::vertical([Constraint::Percentage(12), Constraint::Percentage(20), Constraint::Min(1)]).areas(main);
    let mut panes = vec![(Focus::Commits, commits), (Focus::Message, message)];
    if chat_visible {
        let [diff, chat] = Layout::vertical([Constraint::Percentage(60), Constraint::Percentage(40)]).areas(rest);
        panes.extend([(Focus::Diff, diff), (Focus::Chat, chat)]);
    } else {
        panes.push((Focus::Diff, rest));
    }
    panes
}

/// Where each visible pane goes in `main`.
fn pane_areas(layout: PaneLayout, chat_visible: bool, main: Rect) -> Vec<(Focus, Rect)> {
    if layout == PaneLayout::Stacked || (layout == PaneLayout::Auto && portrait(main)) {
        return stacked_areas(chat_visible, main);
    }
    // Wide enough for a 72-column commit message when the terminal allows it.
    let side = Constraint::Length((main.width * 2 / 5).min(76));
    let (side, rest) = match layout {
        PaneLayout::DiffLeft => {
            let [rest, side] = Layout::horizontal([Constraint::Min(1), side]).areas(main);
            (side, rest)
        }
        _ => {
            let [side, rest] = Layout::horizontal([side, Constraint::Min(1)]).areas(main);
            (side, rest)
        }
    };
    if chat_visible && layout == PaneLayout::DiffLeft && rest.width < SIDE_BY_SIDE_FROM {
        // Three panes in one column: most of it for the answers.
        let commits = Constraint::Length((side.height / 4).min(10));
        let [commits, message, chat] =
            Layout::vertical([commits, Constraint::Percentage(25), Constraint::Min(1)]).areas(side);
        return vec![(Focus::Commits, commits), (Focus::Message, message), (Focus::Diff, rest), (Focus::Chat, chat)];
    }
    let [commits, message] = Layout::vertical([Constraint::Percentage(45), Constraint::Percentage(55)]).areas(side);
    let mut panes = vec![(Focus::Commits, commits), (Focus::Message, message)];
    if chat_visible {
        let split = if rest.width >= SIDE_BY_SIDE_FROM { Layout::horizontal } else { Layout::vertical };
        let [diff, chat] = split([Constraint::Percentage(55), Constraint::Percentage(45)]).areas(rest);
        panes.extend([(Focus::Diff, diff), (Focus::Chat, chat)]);
    } else {
        panes.push((Focus::Diff, rest));
    }
    panes
}

fn draw_pane(f: &mut Frame, app: &mut App, pane: Focus, area: Rect) {
    app.panes.push((pane, area));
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

/// Branch and tag names as coloured spans: `[branch]`, `<tag>`, `{remote}`.
/// The checked-out branch is bold.
fn label_spans(labels: &[RefLabel]) -> Vec<Span<'static>> {
    let mut spans = Vec::with_capacity(labels.len() * 2);
    for l in labels {
        let (text, style) = match l.kind {
            RefKind::Head => (format!("[{}]", l.name), Style::new().fg(Color::Green).add_modifier(Modifier::BOLD)),
            RefKind::Branch => (format!("[{}]", l.name), Style::new().fg(Color::Green)),
            RefKind::Tag => (format!("<{}>", l.name), Style::new().fg(Color::Yellow).add_modifier(Modifier::BOLD)),
            RefKind::Remote => (format!("{{{}}}", l.name), Style::new().fg(Color::Magenta)),
            RefKind::Base => (
                format!("(base: {})", l.name),
                Style::new().fg(Color::Black).bg(Color::Magenta).add_modifier(Modifier::BOLD),
            ),
        };
        spans.push(Span::styled(text, style));
        spans.push(Span::raw(" "));
    }
    spans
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
        let labels = label_spans(app.labels.get(&app.commits[idx]).map_or(&[], Vec::as_slice));
        let pending = app.pending_of(app.commits[idx]).is_some();
        let Some(info) = app.info(idx) else {
            lines.push(Line::raw("?"));
            continue;
        };
        let marker = if fresh { "*" } else { " " };
        let mut spans = vec![
            Span::styled(marker, Style::new().fg(Color::Green).add_modifier(Modifier::BOLD)),
            Span::styled(info.short.clone(), Style::new().fg(if fresh { Color::Green } else { Color::Cyan })),
            Span::raw(" "),
            Span::styled(info.date.clone(), Style::new().fg(Color::Blue)),
            Span::raw(" "),
        ];
        spans.extend(labels);
        let summary = if pending { Style::new().fg(Color::Magenta).add_modifier(Modifier::BOLD) } else { Style::new() };
        spans.push(Span::styled(info.summary.clone(), summary));
        let mut line = Line::from(spans);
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
        lines.push(Line::from(vec![
            Span::styled("commit ", label),
            Span::styled(d.sha.clone(), Style::new().fg(Color::Cyan)),
        ]));
        lines.push(Line::from(vec![Span::styled("Author ", label), Span::raw(d.author.clone())]));
        lines.push(Line::from(vec![Span::styled("Date   ", label), Span::raw(d.date.clone())]));
        if let Some(labels) = app.labels.get(&app.commits[app.selected]) {
            let mut spans = vec![Span::styled("Refs   ", label)];
            spans.extend(label_spans(labels));
            lines.push(Line::from(spans));
        }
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

/// Background colours, for dark or light terminals.
struct Tints {
    added: Color,
    removed: Color,
    selected: Color,
    cursor: Color,
}

fn tints(light: bool) -> Tints {
    if light {
        Tints {
            added: Color::Indexed(194),
            removed: Color::Indexed(224),
            selected: Color::Indexed(153),
            cursor: Color::Indexed(252),
        }
    } else {
        Tints {
            added: Color::Indexed(22),
            removed: Color::Indexed(52),
            selected: Color::Indexed(24),
            cursor: Color::Indexed(238),
        }
    }
}

/// Hunks longer than this are shown without syntax colours.
const MAX_HIGHLIGHTED_HUNK: usize = 5000;

/// Highlight the hunks of lines `top..top + height` that were not seen yet.
fn highlight_visible(app: &mut App, top: usize, height: usize) {
    let Some(highlighter) = &app.highlighter else {
        return;
    };
    for l in app.diff.lines.iter().skip(top).take(height) {
        let Some(h) = l.hunk else { continue };
        let file = &app.diff.files[l.file];
        let hunk = &file.hunks[h];
        app.hunk_styles.entry((l.file, h)).or_insert_with(|| {
            let lines = &app.diff.lines[hunk.start..hunk.end];
            (lines.len() <= MAX_HIGHLIGHTED_HUNK)
                .then(|| highlighter.hunk(&file.path, lines, |l| expand_tabs(&l.text)))
                .flatten()
        });
    }
}

fn draw_diff(f: &mut Frame, app: &mut App, area: Rect) {
    let focused = app.focus == Focus::Diff;
    let title = match app.diff.lines.get(app.cursor) {
        Some(l) => format!(" Diff: {} ({}/{}) ", app.diff.files[l.file].path, l.file + 1, app.diff.files.len()),
        None => " Diff ".into(),
    };
    let block = block(title, focused);
    let inner = block.inner(area);
    let (width, height) = (inner.width as usize, inner.height as usize);
    app.diff_view.height = height;
    app.diff_view.total = app.diff.lines.len();
    app.diff_view.top = follow(app.diff_view.top, app.cursor, height);
    let top = app.diff_view.top;
    highlight_visible(app, top, height);
    let selection = app.selection();
    let tints = tints(app.light);

    let mut lines = Vec::with_capacity(height);
    for (idx, l) in app.diff.lines.iter().enumerate().skip(top).take(height) {
        // Syntax colours for this line, if its hunk could be highlighted.
        let code = l
            .hunk
            .and_then(|h| app.hunk_styles.get(&(l.file, h))?.as_ref())
            .map(|hunk| &hunk[idx - app.diff.files[l.file].hunks[l.hunk.unwrap()].start])
            .filter(|pieces| !pieces.is_empty());

        let mut base = match l.kind {
            LineKind::FileHeader => Style::new().fg(Color::Yellow).add_modifier(Modifier::BOLD),
            LineKind::HunkHeader => Style::new().fg(Color::Cyan),
            LineKind::Meta => Style::new().fg(Color::DarkGray),
            LineKind::Add if code.is_none() => Style::new().fg(Color::Green),
            LineKind::Del if code.is_none() => Style::new().fg(Color::Red),
            _ => Style::new(),
        };
        if code.is_some() {
            match l.kind {
                LineKind::Add => base = base.bg(tints.added),
                LineKind::Del => base = base.bg(tints.removed),
                _ => {}
            }
        }
        if [selection, app.asked].iter().flatten().any(|(a, b)| (*a..=*b).contains(&idx)) {
            base = base.bg(tints.selected);
        }
        if focused && idx == app.cursor {
            base = base.bg(tints.cursor).add_modifier(Modifier::BOLD);
        }

        let pieces: Vec<(Style, String)> = match code {
            Some(code) => {
                let (sign, colour) = match l.kind {
                    LineKind::Add => ("+", Color::Green),
                    LineKind::Del => ("-", Color::Red),
                    _ => (" ", Color::Reset),
                };
                let sign = (Style::new().fg(colour).add_modifier(Modifier::BOLD), sign.to_string());
                std::iter::once(sign).chain(code.iter().cloned()).collect()
            }
            None => vec![(Style::new(), expand_tabs(&l.patch_text()))],
        };
        // Apply the horizontal scroll, then pad so the background fills the row.
        let mut skip = app.diff_x;
        let mut used = 0;
        let mut spans = Vec::with_capacity(pieces.len() + 1);
        for (style, text) in pieces {
            let shown: String = text.chars().skip(skip).take(width - used.min(width)).collect();
            skip = skip.saturating_sub(text.chars().count());
            used += shown.width();
            if !shown.is_empty() {
                spans.push(Span::styled(shown, style));
            }
        }
        spans.push(Span::raw(" ".repeat(width.saturating_sub(used))));
        lines.push(Line::from(spans).style(base));
    }
    f.render_widget(Paragraph::new(lines).block(block), area);
}

/// The conversation as display lines, wrapped to `width`.
fn chat_lines(session: Option<&Session>, width: usize, highlighter: Option<&Highlighter>) -> Vec<Line<'static>> {
    let dim = Style::new().fg(Color::DarkGray);
    let Some(session) = session.filter(|s| !s.turns.is_empty()) else {
        return wrap(
            "No conversation about this commit yet. Press e to have it explained, or a to ask a question.",
            width,
        )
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
        lines.extend(markdown::render(&turn.answer, width, highlighter));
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
    let name = app.assistant_name();
    let title = if answering { format!(" {name} (answering, Esc to cancel) ") } else { format!(" {name} ") };
    let block = block(title, app.focus == Focus::Chat);
    let inner = block.inner(area);
    let (width, height) = (inner.width as usize, inner.height as usize);

    // Rendering markdown and code is not free: redo it only when the
    // conversation or the pane width changed.
    let key = (app.current_oid(), width, app.session().map_or(0, |s| s.revision));
    if app.chat_cache.as_ref().is_none_or(|(k, _)| *k != key) {
        let lines = chat_lines(app.session(), width, app.highlighter.as_ref());
        app.chat_cache = Some((key, lines));
    }
    let lines = &app.chat_cache.as_ref().unwrap().1;
    app.chat_view.height = height;
    app.chat_view.total = lines.len();
    if app.chat_follow {
        app.chat_view.top = app.chat_view.max_top();
    }
    app.chat_view.by(0);
    let visible: Vec<Line> = lines.iter().skip(app.chat_view.top).take(height).cloned().collect();
    f.render_widget(Paragraph::new(visible).block(block), area);
}

fn draw_bottom(f: &mut Frame, app: &mut App, area: Rect) {
    if let Some(input) = &app.input {
        let verb = if input.fix { "change" } else { "ask about" };
        let prompt = format!("{verb} {}> ", app.scope_label(input.scope));
        // Keep the cursor in view when the question is longer than the line.
        let room = (area.width as usize).saturating_sub(prompt.width() + 1).max(1);
        let (chars, cursor) = (input.line.chars(), input.line.cursor());
        let width = |cs: &[char]| cs.iter().collect::<String>().width();
        let mut start = 0;
        while width(&chars[start..cursor]) >= room {
            start += 1;
        }
        let mut end = cursor;
        while end < chars.len() && width(&chars[start..=end]) <= room {
            end += 1;
        }
        let shown: String = chars[start..end].iter().collect();
        let x = area.x + (prompt.width() + width(&chars[start..cursor])) as u16;
        let line = Line::from(vec![Span::styled(prompt, Style::new().fg(Color::Cyan)), Span::raw(shown)]);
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::tests::NoAssistant;
    use crate::git::tests::sample;
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;

    /// Where the title of the Claude pane is drawn, as (column, row).
    fn claude_title_at(width: u16, height: u16) -> (u16, u16) {
        let (_dir, repo, _) = sample();
        let mut app = App::new(repo, Vec::new(), Box::new(NoAssistant)).unwrap();
        app.chat_visible = true;
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        terminal.draw(|f| draw(f, &mut app)).unwrap();
        let buffer = terminal.backend().buffer();
        for y in 0..height {
            let row: String = (0..width).map(|x| buffer[(x, y)].symbol()).collect();
            if let Some(i) = row.find(" Claude ") {
                return (row[..i].chars().count() as u16, y);
            }
        }
        panic!("no Claude pane drawn");
    }

    #[test]
    fn claude_pane_goes_beside_the_diff_on_wide_screens() {
        let (x, y) = claude_title_at(120, 40);
        assert!(x < 76 && y > 10, "under the diff on a narrow screen: {x},{y}");
        let (x, y) = claude_title_at(260, 40);
        assert!(x > 76 + 90 && y == 0, "beside the diff on a wide screen: {x},{y}");
    }

    #[test]
    fn diff_left_keeps_the_diff_at_full_height_on_the_left() {
        for (width, chat) in [(120, false), (120, true), (260, false), (260, true)] {
            let main = Rect::new(0, 0, width, 40);
            let panes = pane_areas(PaneLayout::DiffLeft, chat, main);
            let area = |pane| panes.iter().find(|p| p.0 == pane).map(|p| p.1);
            let diff = area(Focus::Diff).unwrap();
            assert_eq!((diff.x, diff.y, diff.height), (0, 0, 40), "{width} {chat}");
            let commits = area(Focus::Commits).unwrap();
            assert_eq!(commits.right(), width);
            assert_eq!(area(Focus::Chat).is_some(), chat);
            // The panes tile the screen.
            assert_eq!(panes.iter().map(|p| p.1.area()).sum::<u32>(), main.area());
            if let Some(claude) = area(Focus::Chat) {
                if width == 120 {
                    assert_eq!(claude.x, commits.x, "under the message");
                    assert!(claude.height >= 20, "{claude}");
                } else {
                    assert_eq!((claude.x, claude.right()), (diff.right(), commits.x), "between the two");
                }
            }
        }
    }

    #[test]
    fn a_portrait_screen_stacks_the_panes() {
        let tall = Rect::new(0, 0, 151, 123);
        for chat in [false, true] {
            let panes = pane_areas(PaneLayout::Auto, chat, tall);
            let mut order = vec![Focus::Commits, Focus::Message, Focus::Diff];
            if chat {
                order.push(Focus::Chat);
            }
            assert_eq!(panes.iter().map(|p| p.0).collect::<Vec<_>>(), order);
            assert!(panes.iter().all(|p| p.1.width == 151), "{panes:?}");
            assert!(panes.windows(2).all(|w| w[0].1.bottom() == w[1].1.y), "{panes:?}");
            let largest = panes.iter().max_by_key(|p| p.1.height).unwrap();
            assert_eq!(largest.0, Focus::Diff);
            assert_eq!(panes.iter().map(|p| p.1.area()).sum::<u32>(), tall.area());
        }
        // A layout asked for is kept, and other shapes are laid out as before.
        assert_ne!(pane_areas(PaneLayout::DiffRight, true, tall), pane_areas(PaneLayout::Auto, true, tall));
        for (width, height) in [(80, 50), (120, 40), (200, 60), (260, 70)] {
            let main = Rect::new(0, 0, width, height);
            assert_eq!(pane_areas(PaneLayout::Auto, true, main), pane_areas(PaneLayout::DiffRight, true, main));
        }
    }

    #[test]
    fn uncommitted_changes_head_the_commit_list() {
        let (dir, _repo, _) = sample();
        std::fs::write(dir.path().join("b.txt"), "hello again\n").unwrap();
        let repo = crate::git::Repo::open(dir.path()).unwrap();
        let mut app = App::new(repo, Vec::new(), Box::new(NoAssistant)).unwrap();
        let mut terminal = Terminal::new(TestBackend::new(120, 30)).unwrap();
        terminal.draw(|f| draw(f, &mut app)).unwrap();
        let buffer = terminal.backend().buffer();
        let row = |y: u16| (0..120).map(|x| buffer[(x, y)].symbol()).collect::<String>();
        assert!(row(0).contains(" Commits 1/3 "), "{}", row(0));
        assert!(row(1).starts_with("│                       Unstaged changes"), "{}", row(1));
        assert_eq!(buffer[(24, 1)].fg, Color::Magenta);
        let screen: String = (0..30).map(row).collect();
        assert!(screen.contains("Date   not committed yet") && screen.contains("M b.txt +1 -1"), "{screen}");
    }
    #[test]
    fn a_long_question_scrolls_to_keep_the_cursor_in_view() {
        use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
        let (_dir, repo, _) = sample();
        let mut app = App::new(repo, Vec::new(), Box::new(NoAssistant)).unwrap();
        let press = |app: &mut App, code| app.on_key(KeyEvent::new(code, KeyModifiers::NONE));
        press(&mut app, KeyCode::Char('a'));
        let words: String = (0..30).map(|i| format!("w{i:02} ")).collect();
        words.chars().for_each(|c| press(&mut app, KeyCode::Char(c)));
        (0..40).for_each(|_| press(&mut app, KeyCode::Left));
        let mut terminal = Terminal::new(TestBackend::new(60, 10)).unwrap();
        terminal.draw(|f| draw(f, &mut app)).unwrap();
        let row: String = (0..60).map(|x| terminal.backend().buffer()[(x, 9)].symbol().to_string()).collect();
        let cursor = terminal.get_cursor_position().unwrap();
        assert_eq!(cursor.y, 9);
        // The character under the cursor is the one 40 from the end.
        let under: char = words.chars().nth(words.chars().count() - 40).unwrap();
        assert_eq!(row.chars().nth(usize::from(cursor.x)), Some(under), "{row}");
        assert!(row.starts_with("ask about commit> ") && !row.contains("w00"), "{row}");
    }
}
