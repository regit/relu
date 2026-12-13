// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Eric Leblond

//! The assistant backend: ask a question, get a stream of events back.
//!
//! The only implementation drives the `claude` CLI in headless mode from the
//! reviewed repository, so Claude can read the code around a change. Tools
//! are restricted to read-only ones, unless Claude is asked to change the
//! code: it then edits a worktree of its own.

use std::io::{BufRead, BufReader, Read, Write};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{self, Receiver};
use std::sync::{Arc, Mutex};
use std::thread;

use anyhow::{Context, Result};
use serde_json::Value;

#[derive(Debug, PartialEq)]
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
    /// Let Claude edit files (in `cwd`), not only read them.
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
    fn ask(&self, request: Request) -> Result<Running>;
}

/// Tools Claude may use without asking: reading only.
const ALLOWED_TOOLS: &str = "Read,Grep,Glob,Bash(git show:*),Bash(git log:*),\
Bash(git blame:*),Bash(git diff:*),Bash(git grep:*),Bash(git ls-files:*)";
/// The only built-in tools made available at all.
const AVAILABLE_TOOLS: &str = "Read,Grep,Glob,Bash";
const DENIED_TOOLS: &str = "Edit,Write,NotebookEdit";
/// The same, when Claude is asked to change the code.
const EDIT_ALLOWED_TOOLS: &str = "Read,Grep,Glob,Edit,Write,Bash(git show:*),Bash(git log:*),\
Bash(git blame:*),Bash(git diff:*),Bash(git grep:*),Bash(git ls-files:*),Bash(git status:*)";
const EDIT_AVAILABLE_TOOLS: &str = "Read,Grep,Glob,Edit,Write,Bash";
const EDIT_DENIED_TOOLS: &str = "NotebookEdit";

pub struct ClaudeCli {
    pub program: String,
    pub model: Option<String>,
}

impl Assistant for ClaudeCli {
    fn ask(&self, request: Request) -> Result<Running> {
        let mut cmd = Command::new(&self.program);
        cmd.current_dir(&request.cwd)
            .args(["-p", "--output-format", "stream-json", "--verbose", "--include-partial-messages"])
            .args(["--tools", if request.edit { EDIT_AVAILABLE_TOOLS } else { AVAILABLE_TOOLS }])
            .args(["--allowedTools", if request.edit { EDIT_ALLOWED_TOOLS } else { ALLOWED_TOOLS }])
            .args(["--disallowedTools", if request.edit { EDIT_DENIED_TOOLS } else { DENIED_TOOLS }])
            .arg("--strict-mcp-config")
            .args(["--append-system-prompt", &request.system]);
        if let Some(model) = &self.model {
            cmd.args(["--model", model]);
        }
        if let Some(id) = &request.resume {
            cmd.args(["--resume", id]);
        }
        let mut child = cmd
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .with_context(|| format!("cannot run `{}` (is Claude Code installed?)", self.program))?;

        let mut stdin = child.stdin.take().expect("piped stdin");
        let stdout = child.stdout.take().expect("piped stdout");
        let mut stderr = child.stderr.take().expect("piped stderr");
        let child = Arc::new(Mutex::new(child));
        let (tx, events) = mpsc::channel();

        // The prompt goes through stdin: it can be far too long for argv.
        let prompt = request.prompt;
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
                for event in parse_line(&line) {
                    done |= matches!(event, Event::Done { .. });
                    // Keep draining after a cancel so the child gets reaped below.
                    let _ = tx.send(event);
                }
            }
            let status = waiter.lock().unwrap().wait();
            if !done {
                let stderr = errors.join().unwrap_or_default();
                let error = match stderr.trim() {
                    "" => format!("claude exited without an answer ({status:?})"),
                    s => s.to_string(),
                };
                let _ = tx.send(Event::Done { error: Some(error) });
            }
        });

        Ok(Running::new(events, move || {
            let _ = child.lock().map(|mut c: std::sync::MutexGuard<Child>| c.kill());
        }))
    }
}

/// Translate one line of `claude --output-format stream-json` output.
pub fn parse_line(line: &str) -> Vec<Event> {
    let Ok(v) = serde_json::from_str::<Value>(line) else {
        return Vec::new();
    };
    // Ignore what sub-agents say; only the main conversation is shown.
    if !v["parent_tool_use_id"].is_null() {
        return Vec::new();
    }
    match v["type"].as_str() {
        Some("system") if v["subtype"] == "init" => {
            v["session_id"].as_str().map(|id| Event::Session(id.into())).into_iter().collect()
        }
        Some("stream_event") => {
            let e = &v["event"];
            match e["type"].as_str() {
                Some("content_block_start") if e["content_block"]["type"] == "text" => vec![Event::Break],
                Some("content_block_delta") if e["delta"]["type"] == "text_delta" => {
                    vec![Event::Text(e["delta"]["text"].as_str().unwrap_or("").into())]
                }
                _ => Vec::new(),
            }
        }
        // Text already arrived through stream events; only tool calls are new here.
        Some("assistant") => v["message"]["content"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|b| b["type"] == "tool_use")
            .map(|b| Event::Tool(describe_tool(b)))
            .collect(),
        Some("result") => {
            let failed = v["is_error"].as_bool().unwrap_or(false) || v["subtype"] != "success";
            let error =
                failed.then(|| v["result"].as_str().or(v["subtype"].as_str()).unwrap_or("request failed").to_string());
            vec![Event::Done { error }]
        }
        _ => Vec::new(),
    }
}

fn describe_tool(block: &Value) -> String {
    let name = block["name"].as_str().unwrap_or("tool");
    let input = &block["input"];
    let arg = ["file_path", "command", "pattern", "path"].iter().find_map(|k| input[*k].as_str()).unwrap_or("");
    format!("{name} {arg}").trim().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_a_conversation() {
        let lines = [
            r#"{"type":"system","subtype":"init","session_id":"abc","tools":[]}"#,
            r#"{"type":"stream_event","event":{"type":"message_start"},"parent_tool_use_id":null}"#,
            r#"{"type":"stream_event","event":{"type":"content_block_start","index":0,"content_block":{"type":"text","text":""}}}"#,
            r#"{"type":"stream_event","event":{"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"Hel"}}}"#,
            r#"{"type":"stream_event","event":{"type":"content_block_delta","index":0,"delta":{"type":"thinking_delta","thinking":"hm"}}}"#,
            r#"{"type":"assistant","message":{"content":[{"type":"text","text":"Hel"},{"type":"tool_use","name":"Read","input":{"file_path":"src/a.c"}}]}}"#,
            r#"{"type":"user","message":{"content":[{"type":"tool_result","content":"..."}]}}"#,
            r#"{"type":"result","subtype":"success","is_error":false,"result":"Hello","session_id":"abc"}"#,
            "not json",
        ];
        let events: Vec<Event> = lines.iter().flat_map(|l| parse_line(l)).collect();
        assert_eq!(
            events,
            [
                Event::Session("abc".into()),
                Event::Break,
                Event::Text("Hel".into()),
                Event::Tool("Read src/a.c".into()),
                Event::Done { error: None },
            ]
        );
    }

    /// A `claude` stand-in: a shell script with this body, in `dir`.
    #[cfg(unix)]
    fn fake_claude(dir: &std::path::Path, body: &str) -> ClaudeCli {
        use std::os::unix::fs::PermissionsExt;
        let program = dir.join("claude");
        std::fs::write(&program, format!("#!/bin/sh\n{body}\n")).unwrap();
        std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).unwrap();
        ClaudeCli { program: program.to_string_lossy().into_owned(), model: Some("opus".into()) }
    }

    fn request(cwd: &std::path::Path, edit: bool) -> Request {
        Request {
            prompt: "What does it do?".into(),
            system: "Be brief.".into(),
            resume: Some("s0".into()),
            cwd: cwd.to_path_buf(),
            edit,
        }
    }

    /// Every event of a request, up to its end.
    fn events(running: &Running) -> Vec<Event> {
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

    #[cfg(unix)]
    #[test]
    fn claude_is_run_with_the_prompt_on_stdin() {
        let dir = tempfile::tempdir().unwrap();
        let claude = fake_claude(
            dir.path(),
            r#"printf '%s\n' "$@" > args; cat > prompt
echo '{"type":"system","subtype":"init","session_id":"s1"}'
echo '{"type":"stream_event","event":{"type":"content_block_delta","delta":{"type":"text_delta","text":"It adds."}}}'
echo '{"type":"result","subtype":"success","is_error":false}'"#,
        );
        let work = tempfile::tempdir().unwrap();
        let running = claude.ask(request(work.path(), false)).unwrap();
        assert_eq!(
            events(&running),
            [Event::Session("s1".into()), Event::Text("It adds.".into()), Event::Done { error: None }]
        );
        // It ran in the requested directory, read-only, in the session to resume.
        assert_eq!(std::fs::read_to_string(work.path().join("prompt")).unwrap(), "What does it do?");
        let args = std::fs::read_to_string(work.path().join("args")).unwrap();
        let args: Vec<&str> = args.lines().collect();
        let after = |flag: &str| args[args.iter().position(|a| *a == flag).unwrap() + 1];
        assert_eq!((after("--tools"), after("--disallowedTools")), (AVAILABLE_TOOLS, DENIED_TOOLS));
        assert_eq!((after("--resume"), after("--model"), after("--append-system-prompt")), ("s0", "opus", "Be brief."));

        // Asked to change the code, it may edit.
        let running = claude.ask(request(work.path(), true)).unwrap();
        events(&running);
        let args = std::fs::read_to_string(work.path().join("args")).unwrap();
        assert!(args.contains(EDIT_ALLOWED_TOOLS) && args.contains(EDIT_DENIED_TOOLS), "{args}");
    }

    #[cfg(unix)]
    #[test]
    fn claude_failing_or_cancelled_ends_the_answer_with_an_error() {
        let dir = tempfile::tempdir().unwrap();
        let work = dir.path();
        // What it says on stderr is the error.
        let claude = fake_claude(dir.path(), "echo 'not logged in' >&2; exit 1");
        let running = claude.ask(request(work, false)).unwrap();
        assert_eq!(events(&running), [Event::Done { error: Some("not logged in".into()) }]);
        // Without a word.
        let claude = fake_claude(dir.path(), "exit 2");
        let running = claude.ask(request(work, false)).unwrap();
        let [Event::Done { error: Some(error) }] = &events(&running)[..] else { panic!("no error") };
        assert!(error.starts_with("claude exited without an answer"), "{error}");
        // Cancelled while it works.
        let claude = fake_claude(dir.path(), "exec sleep 30");
        let running = claude.ask(request(work, false)).unwrap();
        running.cancel();
        let [Event::Done { error: Some(error) }] = &events(&running)[..] else { panic!("no error") };
        assert!(error.starts_with("claude exited without an answer"), "{error}");
        // Not installed.
        let missing = ClaudeCli { program: "relu-test-no-claude".into(), model: None };
        let error = missing.ask(request(work, false)).err().unwrap();
        assert_eq!(error.to_string(), "cannot run `relu-test-no-claude` (is Claude Code installed?)");
    }
    #[test]
    fn reports_errors_and_skips_subagents() {
        let err = r#"{"type":"result","subtype":"error_during_execution","is_error":true,"result":"boom"}"#;
        assert_eq!(parse_line(err), [Event::Done { error: Some("boom".into()) }]);
        let max = r#"{"type":"result","subtype":"error_max_turns","is_error":false}"#;
        assert_eq!(parse_line(max), [Event::Done { error: Some("error_max_turns".into()) }]);
        let sub = r#"{"type":"stream_event","parent_tool_use_id":"t1","event":{"type":"content_block_delta","delta":{"type":"text_delta","text":"x"}}}"#;
        assert!(parse_line(sub).is_empty());
    }
}
