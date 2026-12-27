// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Eric Leblond

//! The conversation attached to one commit.

use git2::Oid;

use crate::assistant::Event;

#[derive(Debug, Default)]
pub struct Turn {
    /// The question as shown in the chat pane.
    pub question: String,
    pub answer: String,
    /// Where in `answer` the text after the last tool use starts: before it
    /// is what the assistant said while working.
    pub final_at: usize,
    /// What the assistant is doing right now (tool in use), while not done.
    pub activity: Option<String>,
    pub error: Option<String>,
    pub done: bool,
    /// Part of a fix: said in a conversation of its own, which the one
    /// about the commit does not know.
    pub aside: bool,
}

#[derive(Debug, Default)]
pub struct Session {
    /// Assistant-side identifier used to continue the conversation.
    pub id: Option<String>,
    pub turns: Vec<Turn>,
    /// The commit the assistant was last shown. The conversation may since
    /// have moved to another one: changes edited further, a squash.
    pub shown: Option<Oid>,
    /// Bumped on every change, so a rendering of the session can be cached.
    pub revision: u64,
}

impl Turn {
    /// The answer without what the assistant said while working, unless
    /// there is nothing else.
    pub fn final_answer(&self) -> &str {
        match self.answer[self.final_at..].trim() {
            "" => self.answer.trim(),
            text => text,
        }
    }
}

impl Session {
    /// Apply an assistant event to the turn in progress.
    /// Open a new turn for a question about to be answered.
    pub fn start_turn(&mut self, question: String) {
        self.turns.push(Turn { question, ..Turn::default() });
        self.revision += 1;
    }

    /// The turns the conversation about the commit was not told of: the
    /// fixes made since its last answer.
    pub fn untold(&self) -> &[Turn] {
        let told = self.turns.iter().rposition(|t| !t.aside).map_or(0, |i| i + 1);
        &self.turns[told..]
    }

    /// Add `text` to the last answer, as a paragraph of its own.
    pub fn note(&mut self, text: &str) {
        if let Some(turn) = self.turns.last_mut() {
            turn.answer.push_str(&format!("\n\n{text}\n"));
            self.revision += 1;
        }
    }

    pub fn apply(&mut self, event: Event) {
        self.revision += 1;
        if let Event::Session(id) = event {
            self.id = Some(id);
            return;
        }
        let Some(turn) = self.turns.last_mut() else {
            return;
        };
        match event {
            Event::Text(text) => {
                turn.answer.push_str(&text);
                turn.activity = None;
            }
            Event::Break => {
                // Separate text written before and after a tool call.
                if !turn.answer.is_empty() {
                    while !turn.answer.ends_with("\n\n") {
                        turn.answer.push('\n');
                    }
                }
            }
            Event::Tool(what) => {
                turn.activity = Some(what);
                turn.final_at = turn.answer.len();
            }
            Event::Done { error } => {
                turn.done = true;
                if error.is_some() {
                    // The question may not have reached the conversation.
                    self.shown = None;
                }
                turn.activity = None;
                turn.error = error;
            }
            Event::Session(_) => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn events_build_up_the_last_turn() {
        let mut s = Session::default();
        s.apply(Event::Text("ignored, no turn".into()));
        s.start_turn("q".into());
        s.apply(Event::Session("id1".into()));
        s.apply(Event::Break);
        s.apply(Event::Text("Let me look.".into()));
        s.apply(Event::Tool("Read a.c".into()));
        assert_eq!(s.turns[0].activity.as_deref(), Some("Read a.c"));
        s.apply(Event::Break);
        s.apply(Event::Text("It is fine.".into()));
        s.apply(Event::Done { error: None });
        let t = &s.turns[0];
        assert_eq!(t.answer, "Let me look.\n\nIt is fine.");
        assert_eq!(t.final_answer(), "It is fine.");
        assert!(t.done && t.activity.is_none() && t.error.is_none());
        assert_eq!(s.id.as_deref(), Some("id1"));
    }
}
