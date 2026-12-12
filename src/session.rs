//! The conversation attached to one commit.

use crate::assistant::Event;

#[derive(Debug, Default)]
pub struct Turn {
    /// The question as shown in the chat pane.
    pub question: String,
    pub answer: String,
    /// What the assistant is doing right now (tool in use), while not done.
    pub activity: Option<String>,
    pub error: Option<String>,
    pub done: bool,
}

#[derive(Debug, Default)]
pub struct Session {
    /// Assistant-side identifier used to continue the conversation.
    pub id: Option<String>,
    pub turns: Vec<Turn>,
}

impl Session {
    /// Apply an assistant event to the turn in progress.
    pub fn apply(&mut self, event: Event) {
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
            Event::Tool(what) => turn.activity = Some(what),
            Event::Done { error } => {
                turn.done = true;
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
        s.turns.push(Turn { question: "q".into(), ..Turn::default() });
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
        assert!(t.done && t.activity.is_none() && t.error.is_none());
        assert_eq!(s.id.as_deref(), Some("id1"));
    }
}
