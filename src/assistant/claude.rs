// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Eric Leblond

//! The `claude` CLI (Claude Code) in headless mode, one process per question.

use std::collections::BTreeMap;
use std::process::{Command, Stdio};

use anyhow::{Context, Result};
use serde_json::Value;

use super::{Assistant, Event, Request, Running, describe_tool, drive};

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
    /// Set in the environment of its processes.
    pub env: BTreeMap<String, String>,
}

impl Assistant for ClaudeCli {
    fn ask(&self, request: Request) -> Result<Running> {
        let mut cmd = Command::new(&self.program);
        cmd.envs(&self.env)
            .current_dir(&request.cwd)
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
        let child = cmd
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .with_context(|| format!("cannot run `{}` (is Claude Code installed?)", self.program))?;
        Ok(drive(child, request.prompt, "claude", parse_line, false, || {}))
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
            .map(|b| Event::Tool(describe_tool(b["name"].as_str().unwrap_or("tool"), &b["input"])))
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::assistant::tests::{events, fake_program, request as request_resuming};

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

    #[cfg(unix)]
    fn fake_claude(dir: &std::path::Path, body: &str) -> ClaudeCli {
        ClaudeCli {
            program: fake_program(dir, "claude", body),
            model: Some("opus".into()),
            env: [("RELU_TEST".into(), "1".into())].into(),
        }
    }

    fn request(cwd: &std::path::Path, edit: bool) -> Request {
        request_resuming(cwd, edit, Some("s0"))
    }

    #[cfg(unix)]
    #[test]
    fn claude_is_run_with_the_prompt_on_stdin() {
        let dir = tempfile::tempdir().unwrap();
        let claude = fake_claude(
            dir.path(),
            r#"printf '%s\n' "$@" > args; echo "$RELU_TEST" > env; cat > prompt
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
        assert_eq!(std::fs::read_to_string(work.path().join("env")).unwrap(), "1\n", "the configured environment");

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
        let missing = ClaudeCli { program: "relu-test-no-claude".into(), model: None, env: BTreeMap::new() };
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
