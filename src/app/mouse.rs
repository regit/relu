// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Eric Leblond

//! Mouse: a click focuses a pane (and picks a commit or a diff line), the
//! wheel scrolls the pane under the pointer.

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use ratatui::layout::{Position, Rect};

use super::{App, Focus};

/// Lines one notch of the wheel scrolls.
const WHEEL_LINES: usize = 3;

impl App {
    /// The pane drawn at a screen position, and the row within its text
    /// (None on its border).
    fn pane_at(&self, column: u16, row: u16) -> Option<(Focus, Option<usize>)> {
        let at = Position::new(column, row);
        let (pane, area) = self.panes.iter().find(|(_, area)| area.contains(at))?;
        let inner = Rect::new(area.x + 1, area.y + 1, area.width.saturating_sub(2), area.height.saturating_sub(2));
        Some((*pane, inner.contains(at).then(|| usize::from(row - inner.y))))
    }

    pub fn on_mouse(&mut self, event: MouseEvent) {
        // The question line and the symbol picker wait for keys.
        if self.input.is_some() || self.lookup.picker.is_some() {
            return;
        }
        let down = match event.kind {
            MouseEventKind::ScrollDown => true,
            MouseEventKind::ScrollUp => false,
            MouseEventKind::Down(MouseButton::Left) => return self.on_click(event.column, event.row),
            _ => return,
        };
        if self.help_open {
            return;
        }
        // A lookup screen covers the panes: it gets the wheel.
        if !self.lookup.stack.is_empty() {
            let key = KeyEvent::new(if down { KeyCode::Down } else { KeyCode::Up }, KeyModifiers::NONE);
            for _ in 0..WHEEL_LINES {
                self.on_lookup_key(key, false);
            }
            return;
        }
        if let Some((pane, _)) = self.pane_at(event.column, event.row) {
            self.scroll_pane(pane, if down { WHEEL_LINES as isize } else { -(WHEEL_LINES as isize) });
        }
    }

    fn on_click(&mut self, column: u16, row: u16) {
        self.status.clear();
        // Like a key, a click only closes the help.
        if std::mem::take(&mut self.help_open) || !self.lookup.stack.is_empty() {
            return;
        }
        let Some((pane, row)) = self.pane_at(column, row) else { return };
        self.focus = pane;
        let Some(row) = row else { return };
        match pane {
            Focus::Commits if self.commits_view.top + row < self.commits.len() => {
                self.select(self.commits_view.top + row)
            }
            Focus::Diff if self.diff_view.top + row < self.diff.lines.len() => self.cursor = self.diff_view.top + row,
            _ => {}
        }
    }

    /// Scroll a pane without focusing it. Where a pane has a cursor, it is
    /// pulled along only as far as needed to stay in view.
    fn scroll_pane(&mut self, pane: Focus, delta: isize) {
        match pane {
            Focus::Commits => {
                let view = &mut self.commits_view;
                view.by(delta);
                let (top, bottom) = (view.top, (view.top + view.height).saturating_sub(1));
                self.select(self.selected.clamp(top, bottom.max(top)));
            }
            Focus::Diff => {
                let view = &mut self.diff_view;
                view.by(delta);
                let (top, bottom) = (view.top, (view.top + view.height).saturating_sub(1));
                self.cursor = self.cursor.clamp(top, bottom.max(top)).min(self.diff.lines.len().saturating_sub(1));
            }
            Focus::Message => self.message_view.by(delta),
            Focus::Chat => {
                self.chat_view.by(delta);
                self.chat_follow = self.chat_view.top >= self.chat_view.max_top();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::tests::NoAssistant;
    use crate::git::tests::sample;
    use crate::ui;
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;

    fn mouse(kind: MouseEventKind, column: u16, row: u16) -> MouseEvent {
        MouseEvent { kind, column, row, modifiers: KeyModifiers::NONE }
    }

    #[test]
    fn clicks_focus_panes_and_pick_lines_and_the_wheel_scrolls_under_the_pointer() {
        let (_dir, repo, _) = sample();
        let mut app = App::new(repo, Vec::new(), Box::new(NoAssistant)).unwrap();
        let mut terminal = Terminal::new(TestBackend::new(120, 30)).unwrap();
        terminal.draw(|f| ui::draw(f, &mut app)).unwrap();
        let area = |app: &App, pane| app.panes.iter().find(|(p, _)| *p == pane).unwrap().1;

        // Second commit of the list, on its text row.
        let commits = area(&app, Focus::Commits);
        app.on_mouse(mouse(MouseEventKind::Down(MouseButton::Left), commits.x + 5, commits.y + 2));
        assert_eq!((app.focus, app.selected), (Focus::Commits, 1));

        // Fourth line of the diff: focus moves there, with the cursor.
        app.select(0);
        terminal.draw(|f| ui::draw(f, &mut app)).unwrap();
        let diff = area(&app, Focus::Diff);
        app.on_mouse(mouse(MouseEventKind::Down(MouseButton::Left), diff.x + 5, diff.y + 4));
        assert_eq!((app.focus, app.cursor), (Focus::Diff, 3));
        // On a border: focus only.
        app.on_mouse(mouse(MouseEventKind::Down(MouseButton::Left), commits.x, commits.y + 2));
        assert_eq!((app.focus, app.selected, app.cursor), (Focus::Commits, 0, 3));

        // The wheel over the diff scrolls it, focus stays where it was.
        app.diff_view.height = 2;
        app.on_mouse(mouse(MouseEventKind::ScrollDown, diff.x + 5, diff.y + 4));
        assert_eq!((app.focus, app.diff_view.top, app.cursor), (Focus::Commits, 3, 3));
        app.on_mouse(mouse(MouseEventKind::ScrollDown, diff.x + 5, diff.y + 4));
        assert_eq!((app.diff_view.top, app.cursor), (6, 6), "the cursor is pulled along");
        app.on_mouse(mouse(MouseEventKind::ScrollUp, diff.x + 5, diff.y + 4));
        assert_eq!((app.diff_view.top, app.cursor), (3, 4));

        // A click while the help is open only closes it.
        app.help_open = true;
        app.on_mouse(mouse(MouseEventKind::Down(MouseButton::Left), diff.x + 5, diff.y + 4));
        assert!(!app.help_open);
        assert_eq!(app.focus, Focus::Commits);
    }
}
