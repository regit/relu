// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Eric Leblond

//! Drawing. Reads the application state and writes back viewport sizes.

use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Paragraph};

use crate::app::search::{is_hash, matches};
use crate::app::{App, Focus, Follow, Purpose};
use crate::config::PaneLayout;
use crate::git::{FileDiff, LineKind, RefKind, RefLabel};
use crate::highlight::Highlighter;
use crate::markdown;
use crate::prompt::Scope;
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
        let message_rows = || MessageContent::new(app, Block::bordered().inner(main)).rows() + 2;
        let areas = pane_areas(app.layout, app.chat_visible, message_rows, main);
        for (pane, area) in areas {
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
///
/// The message gets the `message_rows` it needs, up to a quarter of the
/// screen, and the diff what it leaves.
fn stacked_areas(chat_visible: bool, message_rows: usize, main: Rect) -> Vec<(Focus, Rect)> {
    let message = Constraint::Length(message_rows.min(main.height as usize / 4) as u16);
    // Placed from the bottom, Claude does not move with the message.
    let chat = Constraint::Percentage(if chat_visible { 27 } else { 0 });
    let [commits, message, diff, chat] =
        Layout::vertical([Constraint::Percentage(12), message, Constraint::Min(1), chat]).areas(main);
    let mut panes = vec![(Focus::Commits, commits), (Focus::Message, message), (Focus::Diff, diff)];
    if chat_visible {
        panes.push((Focus::Chat, chat));
    }
    panes
}

/// Where each visible pane goes in `main`. `message_rows` tells how many rows
/// the message pane needs at full width; only the stacked layout asks.
fn pane_areas(
    layout: PaneLayout,
    chat_visible: bool,
    message_rows: impl FnOnce() -> usize,
    main: Rect,
) -> Vec<(Focus, Rect)> {
    if layout == PaneLayout::Stacked || (layout == PaneLayout::Auto && portrait(main)) {
        return stacked_areas(chat_visible, message_rows(), main);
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

    let query = app.searches.get(&Focus::Commits).cloned();
    let mut lines = Vec::with_capacity(height);
    for idx in top..(top + height).min(app.commits.len()) {
        let selected = idx == app.selected;
        let fresh = app.fresh.contains(&app.commits[idx]);
        let mut labels = label_spans(app.labels.get(&app.commits[idx]).map_or(&[], Vec::as_slice));
        let pending = app.pending_of(app.commits[idx]).is_some();
        let sha = app.commits[idx].to_string();
        let Some(info) = app.info(idx) else {
            lines.push(Line::raw("?"));
            continue;
        };
        let mut hash = Style::new().fg(if fresh { Color::Green } else { Color::Cyan });
        let summary = if pending { Style::new().fg(Color::Magenta).add_modifier(Modifier::BOLD) } else { Style::new() };
        let mut title = vec![Span::styled(info.summary.clone(), summary)];
        if let Some(query) = &query {
            if !pending && is_hash(&sha, query) {
                hash = hash.fg(Color::Black).bg(FOUND);
            }
            // Each on its own, as they are searched.
            labels = labels.into_iter().flat_map(|l| mark_spans(vec![l], query, FOUND)).collect();
            title = mark_spans(title, query, FOUND);
        }
        let marker = if fresh { "*" } else { " " };
        let mut spans = vec![
            Span::styled(marker, Style::new().fg(Color::Green).add_modifier(Modifier::BOLD)),
            Span::styled(info.short.clone(), hash),
            Span::raw(" "),
            Span::styled(info.date.clone(), Style::new().fg(Color::Blue)),
            Span::raw(" "),
        ];
        spans.extend(labels);
        spans.extend(title);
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

/// What the message pane shows, laid out for `inner`.
struct MessageContent {
    text: Vec<Line<'static>>,
    text_area: Rect,
    /// The changed files, when they have a column of their own.
    files: Option<(Rect, Vec<Line<'static>>)>,
}

impl MessageContent {
    fn new(app: &App, inner: Rect) -> Self {
        let changed = &app.whole_diff().files;
        if inner.width < FILES_BESIDE_FROM || changed.is_empty() {
            let mut text = message_text(app, inner.width as usize);
            if app.detail.is_some() && !changed.is_empty() {
                text.extend([Line::raw(""), files_summary(changed)]);
                text.extend(file_lines(changed, inner.width as usize));
            }
            return Self { text, text_area: inner, files: None };
        }
        let files_width = Constraint::Length(inner.width * 2 / 5 - 3);
        let [text_area, _, files_area] =
            Layout::horizontal([Constraint::Min(1), Constraint::Length(3), files_width]).areas(inner);
        let files = file_lines(changed, files_area.width as usize);
        Self { text: message_text(app, text_area.width as usize), text_area, files: Some((files_area, files)) }
    }

    fn rows(&self) -> usize {
        self.text.len().max(self.files.as_ref().map_or(0, |f| f.1.len()))
    }
}

/// The header and the message of the selected commit.
fn message_text(app: &App, width: usize) -> Vec<Line<'static>> {
    let Some(d) = &app.detail else {
        return Vec::new();
    };
    let label = Style::new().fg(Color::DarkGray);
    let mut lines = vec![
        Line::from(vec![Span::styled("commit ", label), Span::styled(d.sha.clone(), Style::new().fg(Color::Cyan))]),
        Line::from(vec![Span::styled("Author ", label), Span::raw(d.author.clone())]),
        Line::from(vec![Span::styled("Date   ", label), Span::raw(d.date.clone())]),
    ];
    if let Some(labels) = app.labels.get(&app.commits[app.selected]) {
        let mut spans = vec![Span::styled("Refs   ", label)];
        spans.extend(label_spans(labels));
        lines.push(Line::from(spans));
    }
    lines.push(Line::raw(""));
    for (i, l) in wrap(d.message.trim_end(), width).into_iter().enumerate() {
        let style = if i == 0 { Style::new().add_modifier(Modifier::BOLD) } else { Style::new() };
        lines.push(Line::styled(l, style));
    }
    lines
}

fn draw_message(f: &mut Frame, app: &mut App, area: Rect) {
    let block = block(" Message ", app.focus == Focus::Message);
    let inner = block.inner(area);
    let mut content = MessageContent::new(app, inner);
    // Side by side, both columns scroll together.
    app.message_view.height = inner.height as usize;
    app.message_view.total = content.rows();
    app.message_view.by(0);
    let top = app.message_view.top;
    f.render_widget(block, area);
    let text = content.text.split_off(top.min(content.text.len()));
    f.render_widget(Paragraph::new(text), content.text_area);
    if let Some((files_area, mut files)) = content.files {
        let rule = Rect { x: files_area.x - 2, width: 1, ..files_area };
        f.render_widget(Block::new().borders(Borders::LEFT).border_style(Color::DarkGray), rule);
        f.render_widget(Paragraph::new(files.split_off(top.min(files.len()))), files_area);
        // The totals are the title of the column, in the border of the pane.
        let mut title = files_summary(&app.whole_diff().files);
        title.spans.insert(0, Span::raw(" "));
        title.spans.push(Span::raw(" "));
        let width = (title.width() as u16).min(files_area.width);
        f.render_widget(title, Rect { x: files_area.x - 1, y: area.y, width, height: 1 });
    }
}

/// The totals over the changed files: `5 files +71 -8`.
fn files_summary(files: &[FileDiff]) -> Line<'static> {
    let added: usize = files.iter().map(|f| f.added).sum();
    let deleted: usize = files.iter().map(|f| f.deleted).sum();
    let bold = Style::new().add_modifier(Modifier::BOLD);
    Line::from(vec![
        Span::styled(format!("{} file{}", files.len(), if files.len() == 1 { "" } else { "s" }), bold),
        Span::styled(format!(" +{added}"), bold.fg(Color::Green)),
        Span::styled(format!(" -{deleted}"), bold.fg(Color::Red)),
    ])
}

/// From this many columns the files of a commit go beside its message, which
/// keeps room for lines of 76 columns.
const FILES_BESIDE_FROM: u16 = 130;

/// The changed files with their line counts, in aligned columns. A path too
/// long for `width` loses its beginning rather than the file name and the
/// counts.
fn file_lines(files: &[FileDiff], width: usize) -> Vec<Line<'static>> {
    let widest = |count: fn(&FileDiff) -> usize| files.iter().map(|f| count(f).to_string().len()).max().unwrap_or(0);
    let (added_width, deleted_width) = (widest(|f| f.added) + 1, widest(|f| f.deleted) + 1);
    // The status before the path, and a space before each count.
    let room = width.saturating_sub(2 + 1 + added_width + 1 + deleted_width);
    let path_width = files.iter().map(|f| f.path.width()).max().unwrap_or(0).min(room);
    files
        .iter()
        .map(|file| {
            let path = keep_end(&file.path, room);
            // Not a format width, which counts characters and not columns.
            let padding = " ".repeat(path_width.saturating_sub(path.width()));
            let (added, deleted) = (format!("+{}", file.added), format!("-{}", file.deleted));
            Line::from(vec![
                Span::styled(format!("{} ", file.status), Style::new().fg(Color::Yellow)),
                Span::raw(path + &padding),
                Span::styled(format!(" {added:>added_width$}"), Style::new().fg(Color::Green)),
                Span::styled(format!(" {deleted:>deleted_width$}"), Style::new().fg(Color::Red)),
            ])
        })
        .collect()
}

/// The end of `s` that fits in `width` columns, after a `…` if it was cut.
fn keep_end(s: &str, width: usize) -> String {
    if s.width() <= width {
        return s.to_string();
    }
    let start = s.char_indices().map(|(i, _)| i).find(|i| s[*i..].width() < width).unwrap_or(s.len());
    format!("…{}", &s[start..])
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

/// Matches of a search.
const FOUND: Color = Color::Yellow;
/// The one gone to, in a pane without a cursor to tell.
const FOUND_HERE: Color = Color::Green;

/// `pieces` of a line with the matches of `query` on the `colour` given. The
/// first `skip` characters are not searched.
fn mark(pieces: Vec<(Style, String)>, skip: usize, query: &str, colour: Color) -> Vec<(Style, String)> {
    let text: String = pieces.iter().flat_map(|p| p.1.chars()).skip(skip).collect();
    let ranges = matches(&text, query);
    if ranges.is_empty() {
        return pieces;
    }
    let found = |i: usize| i >= skip && ranges.iter().any(|m| m.contains(&(i - skip)));
    let mut out: Vec<(Style, String)> = Vec::with_capacity(pieces.len());
    let mut i = 0;
    for (style, text) in pieces {
        let mut last = None;
        for c in text.chars() {
            let hit = found(i);
            if last != Some(hit) {
                let style = if hit { style.fg(Color::Black).bg(colour) } else { style };
                out.push((style, String::new()));
                last = Some(hit);
            }
            out.last_mut().expect("one was just added").1.push(c);
            i += 1;
        }
    }
    out
}

/// The same for drawn text.
fn mark_spans(spans: Vec<Span<'static>>, query: &str, colour: Color) -> Vec<Span<'static>> {
    let pieces = spans.into_iter().map(|s| (s.style, s.content.into_owned())).collect();
    mark(pieces, 0, query, colour).into_iter().map(|(style, text)| Span::styled(text, style)).collect()
}

fn draw_diff(f: &mut Frame, app: &mut App, area: Rect) {
    let focused = app.focus == Focus::Diff;
    let title = match app.diff.lines.get(app.cursor) {
        Some(l) => format!(" Diff: {} ({}/{}) ", app.diff.files[l.file].path, l.file + 1, app.diff.files.len()),
        None => " Diff ".into(),
    };
    let mut title = Line::from(title);
    if !app.show_tests {
        // First, where a long path does not push it out of the pane.
        let badge = match app.hidden_tests() {
            Some((added, deleted)) => format!(" tests hidden +{added} -{deleted} "),
            None => " tests hidden: none here ".into(),
        };
        title.spans.insert(0, Span::styled(badge, Style::new().fg(Color::Black).bg(Color::Yellow)));
    }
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
        let pieces = match app.searches.get(&Focus::Diff) {
            Some(query) => {
                // The sign is not part of the code searched.
                let sign = usize::from(matches!(l.kind, LineKind::Add | LineKind::Del | LineKind::Context));
                mark(pieces, sign, query, FOUND)
            }
            None => pieces,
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
/// The conversation, and the line where its last question starts.
fn chat_lines(
    session: Option<&Session>,
    width: usize,
    highlighter: Option<&Highlighter>,
) -> (Vec<Line<'static>>, usize) {
    let dim = Style::new().fg(Color::DarkGray);
    let Some(session) = session.filter(|s| !s.turns.is_empty()) else {
        let lines =
            wrap("No conversation about this commit yet. Press e to have it explained, or a to ask a question.", width)
                .into_iter()
                .map(|l| Line::styled(l, dim))
                .collect();
        return (lines, 0);
    };
    let mut lines = Vec::new();
    let mut question_at = 0;
    for turn in &session.turns {
        question_at = lines.len();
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
    (lines, question_at)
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
        let (lines, question_at) = chat_lines(app.session(), width, app.highlighter.as_ref());
        app.chat_cache = Some((key, lines));
        app.chat_question = question_at;
    }
    let lines = &app.chat_cache.as_ref().unwrap().1;
    app.chat_view.height = height;
    app.chat_view.total = lines.len();
    match app.chat_follow {
        Follow::Question => app.chat_view.top = app.chat_view.max_top().min(app.chat_question),
        Follow::End => app.chat_view.top = app.chat_view.max_top(),
        Follow::Off => {}
    }
    app.chat_view.by(0);
    let below = app.chat_view.max_top() - app.chat_view.top;
    let block = match below {
        0 => block,
        1 => block.title_bottom(" 1 more line "),
        n => block.title_bottom(format!(" {n} more lines ")),
    };
    let mut visible: Vec<Line> = lines.iter().skip(app.chat_view.top).take(height).cloned().collect();
    if let Some(query) = app.searches.get(&Focus::Chat) {
        for (i, line) in visible.iter_mut().enumerate() {
            let here = app.chat_match == Some(app.chat_view.top + i);
            line.spans = mark_spans(std::mem::take(&mut line.spans), query, if here { FOUND_HERE } else { FOUND });
        }
    }
    f.render_widget(Paragraph::new(visible).block(block), area);
}

fn draw_bottom(f: &mut Frame, app: &mut App, area: Rect) {
    if let Some(input) = &app.input {
        let verb = match input.purpose {
            Purpose::Ask => "ask about",
            Purpose::Fix => "change",
            Purpose::Comment => "comment on",
            Purpose::Reply => "answer about",
            Purpose::Search => "search",
        };
        let prompt = match (input.purpose, input.scope) {
            (Purpose::Search, _) => "/".into(),
            (Purpose::Reply, Scope::Commit) => format!("answer {}> ", app.assistant_name()),
            _ => format!("{verb} {}> ", app.scope_label(input.scope)),
        };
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
            let panes = pane_areas(PaneLayout::DiffLeft, chat, || unreachable!("columns"), main);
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

    /// The rows of the screen, drawn with the stacked layout.
    fn stacked_rows(width: u16) -> Vec<String> {
        let (_dir, repo, _) = sample();
        let mut app = App::new(repo, Vec::new(), Box::new(NoAssistant)).unwrap();
        app.layout = PaneLayout::Stacked;
        let mut terminal = Terminal::new(TestBackend::new(width, 100)).unwrap();
        terminal.draw(|f| draw(f, &mut app)).unwrap();
        let stat = file_lines(&app.diff.files, 50)[0].to_string();
        let buffer = terminal.backend().buffer();
        let row = |y| (0..width).map(|x| buffer[(x, y)].symbol()).collect::<String>();
        let rows: Vec<String> = (0..100).map(row).collect();
        assert!(rows.iter().any(|r| r.contains(&stat)), "{stat}: {rows:#?}");
        rows.into_iter().map(|r| r.replace(&stat, "STAT")).collect()
    }

    #[test]
    fn the_stacked_message_takes_the_rows_it_needs() {
        let tall = Rect::new(0, 0, 151, 123);
        let at = |rows, chat, pane| {
            pane_areas(PaneLayout::Stacked, chat, || rows, tall).into_iter().find(|p| p.0 == pane).unwrap().1
        };
        assert_eq!(at(10, false, Focus::Message).height, 10);
        assert_eq!(at(500, false, Focus::Message).height, 30, "a long one scrolls");
        assert_eq!(at(10, false, Focus::Diff).height, at(20, false, Focus::Diff).height + 10);
        assert_eq!(at(10, true, Focus::Chat), at(20, true, Focus::Chat));
        // On screen: no blank row between the last line and the border.
        let rows = stacked_rows(151);
        let title = rows.iter().position(|r| r.contains(" Message ")).unwrap();
        assert!(rows[title].contains(" file"), "totals in the title: {}", rows[title]);
        let end = rows.iter().position(|r| r.contains(" Diff")).unwrap() - 1;
        let inside = rows[end - 1].replace(['│', ' '], "");
        assert!(!inside.is_empty(), "{rows:#?}");
    }

    #[test]
    fn the_diff_title_tells_that_tests_are_hidden() {
        let (dir, _repo, _) = sample();
        std::fs::write(dir.path().join("test_a.py"), "one\n").unwrap();
        crate::git::tests::commit(&git2::Repository::open(dir.path()).unwrap(), "only tests\n");
        let repo = crate::git::Repo::open(dir.path()).unwrap();
        let mut app = App::new(repo, Vec::new(), Box::new(NoAssistant)).unwrap();
        let mut terminal = Terminal::new(TestBackend::new(120, 30)).unwrap();
        let mut screen = |app: &mut App| -> String {
            terminal.draw(|f| draw(f, app)).unwrap();
            let buffer = terminal.backend().buffer();
            (0..30).flat_map(|y| (0..120).map(move |x| buffer[(x, y)].symbol())).collect()
        };
        assert!(!screen(&mut app).contains("tests hidden"));
        app.toggle_tests();
        app.status.clear();
        // Said for a commit without tests too: the setting still holds.
        app.select(1);
        assert!(screen(&mut app).contains(" tests hidden: none here  Diff: a.c "));
        app.select(0);
        let screen = screen(&mut app);
        assert!(screen.contains(" tests hidden +1 -0  Diff "), "{screen}");
        assert!(screen.contains("A test_a.py +1 -0"), "the list of files is complete: {screen}");
    }

    #[test]
    fn matches_are_highlighted_in_the_diff() {
        let (_dir, repo, _) = sample();
        let mut app = App::new(repo, Vec::new(), Box::new(NoAssistant)).unwrap();
        app.searches = [(Focus::Diff, "ong b".into()), (Focus::Commits, "CHANGE".to_lowercase())].into();
        let mut terminal = Terminal::new(TestBackend::new(120, 40)).unwrap();
        terminal.draw(|f| draw(f, &mut app)).unwrap();
        let buffer = terminal.backend().buffer();
        let marked: String = (0..40)
            .flat_map(|y| (0..120).map(move |x| (x, y)))
            .map(|at| &buffer[at])
            .filter(|c| (c.fg, c.bg) == (Color::Black, Color::Yellow))
            .map(|c| c.symbol())
            .collect();
        assert_eq!(marked, "changeong b", "in the list, then in the diff");
    }

    #[test]
    fn files_go_beside_the_message_when_it_is_wide() {
        let with_both = |rows: &[String]| rows.iter().any(|r| r.contains("commit ") && r.contains("│ STAT"));
        assert!(with_both(&stacked_rows(151)));
        assert!(!with_both(&stacked_rows(100)));
    }

    #[test]
    fn file_counts_are_aligned() {
        let (_dir, repo, _) = sample();
        let app = App::new(repo, Vec::new(), Box::new(NoAssistant)).unwrap();
        let file = |path: &str, added, deleted| {
            let mut file = app.diff.files[0].clone();
            (file.status, file.path, file.added, file.deleted) = ('M', path.into(), added, deleted);
            file
        };
        let files = [file("README.md", 5, 0), file("src/ui.rs", 154, 14), file("src/a/long.rs", 12, 3)];
        let lines = |width| file_lines(&files, width).iter().map(|l| l.to_string()).collect::<Vec<_>>();
        assert_eq!(lines(60), ["M README.md       +5  -0", "M src/ui.rs     +154 -14", "M src/a/long.rs  +12  -3"]);
        assert_eq!(lines(20), ["M README.md   +5  -0", "M src/ui.rs +154 -14", "M …/long.rs  +12  -3"]);
    }

    #[test]
    fn long_paths_keep_their_end() {
        assert_eq!(keep_end("src/ui.rs", 9), "src/ui.rs");
        assert_eq!(keep_end("src/ui.rs", 6), "…ui.rs");
        assert_eq!(keep_end("src/ui.rs", 0), "…");
    }

    #[test]
    fn a_portrait_screen_stacks_the_panes() {
        let tall = Rect::new(0, 0, 151, 123);
        for chat in [false, true] {
            let panes = pane_areas(PaneLayout::Auto, chat, || 20, tall);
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
        assert_ne!(
            pane_areas(PaneLayout::DiffRight, true, || 20, tall),
            pane_areas(PaneLayout::Auto, true, || 20, tall)
        );
        for (width, height) in [(80, 50), (120, 40), (200, 60), (260, 70)] {
            let main = Rect::new(0, 0, width, height);
            assert_eq!(
                pane_areas(PaneLayout::Auto, true, || unreachable!("columns"), main),
                pane_areas(PaneLayout::DiffRight, true, || unreachable!("columns"), main)
            );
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
