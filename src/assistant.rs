// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Eric Leblond

//! The assistant backend: ask a question, get a stream of events back.
//!
//! A backend drives a coding agent's CLI in headless mode from the reviewed
//! repository, so it can read the code around a change. Tools are
//! restricted to read-only ones, unless the assistant is asked to change the
//! code: it then edits a worktree of its own.

mod claude;
mod opencode;

pub use claude::ClaudeCli;
pub use opencode::OpenCodeCli;

use std::io::{BufRead, BufReader, Read, Write};
use std::path::PathBuf;
use std::process::Child;
use std::sync::mpsc::{self, Receiver};
use std::sync::{Arc, Mutex};
use std::thread;

use serde_json::Value;

#[derive(Clone, Debug, PartialEq)]
pub enum Event {
    /// Identifier to pass as `Request::resume` for follow-up questions.
    Session(String),
    /// A piece of the answer.
    Text(String),
    /// A new block of answer text starts (after tool use, typically).
    Break,
    /// The assistant is using a tool; short human-readable description.
    Tool(String),
    /// End of the answer. No more events follow.
    Done { error: Option<String> },
}

pub struct Request {
    pub prompt: String,
    pub system: String,
    /// Session to continue, if any.
    pub resume: Option<String>,
    /// Directory to run in: the repository under review, or a worktree to
    /// edit.
    pub cwd: PathBuf,
    /// Let the assistant edit files (in `cwd`), not only read them.
    pub edit: bool,
}

/// A request in flight.
pub struct Running {
    pub events: Receiver<Event>,
    cancel: Box<dyn Fn() + Send>,
}

impl Running {
    pub fn new(events: Receiver<Event>, cancel: impl Fn() + Send + 'static) -> Self {
        Self { events, cancel: Box::new(cancel) }
    }

    pub fn cancel(&self) {
        (self.cancel)();
    }
}

pub trait Assistant {
    fn ask(&self, request: Request) -> anyhow::Result<Running>;

    /// How relu calls it on screen.
    fn name(&self) -> &'static str {
        "Claude"
    }
}

/// Feed `prompt` to a spawned agent CLI through its stdin (it can be far too
/// long for argv) and turn its output lines into events with `parse`.
///
/// When the output has no end of its own, the answer ends with the process:
/// fine if `exit_ends` and it succeeded, an error (what it said on stderr)
/// otherwise. Cancelling kills it, then calls `on_cancel`.
fn drive(
    mut child: Child,
    prompt: String,
    name: &'static str,
    mut parse: impl FnMut(&str) -> Vec<Event> + Send + 'static,
    exit_ends: bool,
    on_cancel: impl Fn() + Send + 'static,
) -> Running {
    let mut stdin = child.stdin.take().expect("piped stdin");
    let stdout = child.stdout.take().expect("piped stdout");
    let mut stderr = child.stderr.take().expect("piped stderr");
    let child = Arc::new(Mutex::new(child));
    let (tx, events) = mpsc::channel();

    thread::spawn(move || {
        let _ = stdin.write_all(prompt.as_bytes());
    });
    let errors = thread::spawn(move || {
        let mut s = String::new();
        let _ = stderr.read_to_string(&mut s);
        s
    });
    let waiter = Arc::clone(&child);
    thread::spawn(move || {
        let mut done = false;
        for line in BufReader::new(stdout).lines().map_while(Result::ok) {
            for event in parse(&line) {
                done |= matches!(event, Event::Done { .. });
                // Keep draining after a cancel so the child gets reaped below.
                let _ = tx.send(event);
            }
        }
        let status = waiter.lock().unwrap().wait();
        if !done {
            let stderr = errors.join().unwrap_or_default();
            let error = match (stderr.trim(), &status) {
                (_, Ok(s)) if exit_ends && s.success() => None,
                ("", _) => Some(format!("{name} exited without an answer ({status:?})")),
                (s, _) => Some(s.to_string()),
            };
            let _ = tx.send(Event::Done { error });
        }
    });

    Running::new(events, move || {
        let _ = child.lock().map(|mut c| c.kill());
        on_cancel();
    })
}

/// Short human-readable description of a tool call.
fn describe_tool(name: &str, input: &Value) -> String {
    let arg = ["file_path", "command", "pattern", "path"].iter().find_map(|k| input[*k].as_str()).unwrap_or("");
    format!("{name} {arg}").trim().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A stand-in for an agent CLI: a shell script with this body, in `dir`.
    #[cfg(unix)]
    pub(super) fn fake_program(dir: &std::path::Path, name: &str, body: &str) -> String {
        use std::os::unix::fs::PermissionsExt;
        let program = dir.join(name);
        std::fs::write(&program, format!("#!/bin/sh\n{body}\n")).unwrap();
        std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).unwrap();
        program.to_string_lossy().into_owned()
    }

    pub(super) fn request(cwd: &std::path::Path, edit: bool, resume: Option<&str>) -> Request {
        Request {
            prompt: "What does it do?".into(),
            system: "Be brief.".into(),
            resume: resume.map(str::to_string),
            cwd: cwd.to_path_buf(),
            edit,
        }
    }

    /// Every event of a request, up to its end.
    pub(super) fn events(running: &Running) -> Vec<Event> {
        let mut all = Vec::new();
        while let Ok(event) = running.events.recv_timeout(std::time::Duration::from_secs(10)) {
            let done = matches!(event, Event::Done { .. });
            all.push(event);
            if done {
                break;
            }
        }
        all
    }

    #[test]
    fn tools_are_described_by_their_main_argument() {
        let read = serde_json::json!({"file_path": "src/a.c", "limit": 3});
        assert_eq!(describe_tool("Read", &read), "Read src/a.c");
        assert_eq!(describe_tool("shell", &serde_json::json!({"command": "git log"})), "shell git log");
        assert_eq!(describe_tool("todo", &serde_json::json!({})), "todo");
    }
}
