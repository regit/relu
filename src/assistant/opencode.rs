// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Eric Leblond

//! OpenCode (`opencode`), which also runs local models through Ollama.
//!
//! One `opencode serve` is started for the whole relu session, on the first
//! question: it keeps the conversations, and a local model stays loaded
//! between questions. Each question is then an `opencode run` attached to
//! it. The server gets two agents of relu's own, merged into the user's
//! configuration through `OPENCODE_CONFIG_CONTENT`: one that may only read,
//! one that may also edit. Neither is ever left to ask for a permission: no
//! one would answer.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::io::{BufRead, BufReader, Read};
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::mpsc;
use std::thread;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use serde_json::{Value, json};

use super::{Assistant, Event, Request, Running, describe_tool, drive};

const READ_AGENT: &str = "relu-read";
const EDIT_AGENT: &str = "relu-edit";
/// Shell commands allowed when reading, as OpenCode patterns.
const READ_COMMANDS: &[&str] =
    &["git show *", "git log *", "git blame *", "git diff *", "git grep *", "git ls-files *"];
/// How long the server may take to start.
const START_TIMEOUT: Duration = Duration::from_secs(60);

pub struct OpenCodeCli {
    pub program: String,
    /// As `provider/model`, e.g. `ollama/qwen3-coder`.
    pub model: Option<String>,
    /// Set in the environment of its processes.
    pub env: BTreeMap<String, String>,
    server: RefCell<Option<Server>>,
}

impl OpenCodeCli {
    pub fn new(program: String, model: Option<String>) -> Self {
        Self { program, model, env: BTreeMap::new(), server: RefCell::new(None) }
    }

    fn command(&self) -> Command {
        let mut cmd = Command::new(&self.program);
        cmd.envs(&self.env);
        cmd
    }

    /// The running server, started (again, if it died) when needed.
    fn server(&self, cwd: &Path) -> Result<(String, String)> {
        let mut server = self.server.borrow_mut();
        if server.as_mut().is_none_or(|s| !matches!(s.child.try_wait(), Ok(None))) {
            *server = None;
            *server = Some(Server::start(self.command(), &self.program, cwd)?);
        }
        let s = server.as_ref().unwrap();
        Ok((s.url.clone(), s.password.clone()))
    }
}

impl Assistant for OpenCodeCli {
    fn name(&self) -> &'static str {
        "OpenCode"
    }

    fn ask(&self, request: Request) -> Result<Running> {
        let (url, password) = self.server(&request.cwd)?;
        // relu names the sessions it creates, so it can interrupt one
        // before OpenCode said anything.
        let (session, prompt) = match request.resume {
            Some(id) => (id, request.prompt),
            // Instructions for the whole conversation: there is no system
            // prompt to give `opencode run`.
            None => (new_session_id(), format!("{}\n\n{}", request.system, request.prompt)),
        };
        let mut cmd = self.command();
        in_dir(&mut cmd, &request.cwd);
        cmd.env("OPENCODE_PASSWORD", &password)
            .args(["run", "--server", &url, "--format", "json", "--session", &session, "--archived"])
            .args(["--agent", if request.edit { EDIT_AGENT } else { READ_AGENT }]);
        if let Some(model) = &self.model {
            cmd.args(["--model", model]);
        }
        let child = spawn(&mut cmd, &self.program)?;

        let (program, env, id) = (self.program.clone(), self.env.clone(), session.clone());
        let interrupt = move || {
            // Stopping the client leaves the server answering.
            let path = format!("/api/session/{id}/interrupt");
            let mut cmd = Command::new(&program);
            cmd.envs(&env).env("OPENCODE_PASSWORD", &password).args(["api", "--server", &url, "POST", &path]);
            if let Ok(mut child) = cmd.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn() {
                thread::spawn(move || child.wait());
            }
        };
        let mut started = false;
        let parse = move |line: &str| {
            let mut events = Vec::new();
            if !started {
                started = true;
                events.push(Event::Session(session.clone()));
            }
            events.extend(parse_line(line, &session));
            events
        };
        Ok(drive(child, prompt, "opencode", parse, true, interrupt))
    }
}

/// A private `opencode serve`, stopped with relu.
struct Server {
    child: Child,
    url: String,
    password: String,
}

impl Server {
    fn start(mut cmd: Command, program: &str, cwd: &Path) -> Result<Self> {
        let password = uuid::Uuid::new_v4().simple().to_string();
        in_dir(&mut cmd, cwd);
        cmd.env("OPENCODE_SERVER_PASSWORD", &password).env("OPENCODE_CONFIG_CONTENT", config().to_string()).args([
            "serve",
            "--hostname",
            "127.0.0.1",
            "--port",
            "0",
        ]);
        let mut child = spawn(&mut cmd, program)?;
        let stdout = child.stdout.take().expect("piped stdout");
        let mut stderr = child.stderr.take().expect("piped stderr");
        let (tx, rx) = mpsc::channel();
        // Read on as long as it runs, or it would block on a full pipe.
        thread::spawn(move || {
            for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                if let Some(url) = line.split_whitespace().find(|w| w.starts_with("http://")) {
                    let _ = tx.send(url.to_string());
                }
            }
        });
        let errors = thread::spawn(move || {
            let mut s = String::new();
            let _ = stderr.read_to_string(&mut s);
            s
        });
        let mut server = Self { child, url: String::new(), password };
        match rx.recv_timeout(START_TIMEOUT) {
            Ok(url) => server.url = url,
            Err(mpsc::RecvTimeoutError::Timeout) => bail!("`{program} serve` did not start"),
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                let _ = server.child.wait();
                let stderr = errors.join().unwrap_or_default();
                bail!("`{program} serve` failed: {}", stderr.trim());
            }
        }
        Ok(server)
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// Run `cmd` in `dir`. OpenCode works in the directory `$PWD` names, not in
/// the one it runs in: both must be `dir`, or its tools would read and edit
/// relu's own directory.
fn in_dir(cmd: &mut Command, dir: &Path) {
    let dir = std::path::absolute(dir).unwrap_or_else(|_| dir.to_path_buf());
    cmd.current_dir(&dir).env("PWD", &dir);
}

fn spawn(cmd: &mut Command, program: &str) -> Result<Child> {
    cmd.stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .with_context(|| format!("cannot run `{program}` (is OpenCode installed?)"))
}

fn new_session_id() -> String {
    format!("ses_relu{}", uuid::Uuid::new_v4().simple())
}

/// relu's agents. The last matching rule wins: everything is denied, then
/// what the agent needs is allowed. Outside the repository (or worktree),
/// nothing is.
fn config() -> Value {
    let mut read = vec![
        json!({"action": "*", "resource": "*", "effect": "deny"}),
        json!({"action": "read", "resource": "*", "effect": "allow"}),
        json!({"action": "grep", "resource": "*", "effect": "allow"}),
        json!({"action": "glob", "resource": "*", "effect": "allow"}),
    ];
    read.extend(READ_COMMANDS.iter().map(|c| json!({"action": "shell", "resource": c, "effect": "allow"})));
    let mut edit = read.clone();
    edit.push(json!({"action": "edit", "resource": "*", "effect": "allow"}));
    edit.push(json!({"action": "shell", "resource": "git status *", "effect": "allow"}));
    let agent = |description: &str, permissions| json!({"description": description, "mode": "primary", "hidden": true, "permissions": permissions});
    json!({"agents": {
        READ_AGENT: agent("relu: reads the code to answer about a commit", read),
        EDIT_AGENT: agent("relu: changes the code of a worktree", edit),
    }})
}

/// Translate one line of `opencode run --format json` output, in `session`.
/// Text comes in whole parts; the answer ends when the process does.
pub fn parse_line(line: &str, session: &str) -> Vec<Event> {
    let Ok(v) = serde_json::from_str::<Value>(line) else {
        return Vec::new();
    };
    // Sub-agents work in sessions of their own: only the main one is shown.
    if v["sessionID"].as_str().is_some_and(|s| !s.is_empty() && s != session) {
        return Vec::new();
    }
    let part = &v["part"];
    match v["type"].as_str() {
        Some("text") => match part["text"].as_str() {
            Some(text) if !text.is_empty() => vec![Event::Break, Event::Text(text.into())],
            _ => Vec::new(),
        },
        Some("tool_use") => {
            vec![Event::Tool(describe_tool(part["tool"].as_str().unwrap_or("tool"), &part["state"]["input"]))]
        }
        Some("error") => {
            let error = &v["error"];
            let message = error["message"].as_str().or(error["type"].as_str()).unwrap_or("request failed");
            vec![Event::Done { error: Some(message.into()) }]
        }
        _ => Vec::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::assistant::tests::{events, fake_program, request};

    /// What `opencode run --format json` printed for two questions in a
    /// session (OpenCode 2.3.0, a local model through Ollama), trimmed.
    const RUN: &[&str] = &[
        r#"{"type":"step_start","timestamp":1,"sessionID":"ses_1","part":{"id":"prt_1","sessionID":"ses_1","messageID":"msg_1","type":"step-start"}}"#,
        r#"{"type":"tool_use","timestamp":2,"sessionID":"ses_1","part":{"sessionID":"ses_1","type":"tool","tool":"read","state":{"status":"completed","input":{"path":"a.c"},"output":"1: int add(int a, int b) { return a + b; }","title":"read"}}}"#,
        r#"{"type":"step_finish","timestamp":3,"sessionID":"ses_1","part":{"type":"step-finish","reason":"tool-calls","cost":0}}"#,
        r#"{"type":"step_start","timestamp":4,"sessionID":"ses_1","part":{"type":"step-start"}}"#,
        r#"{"type":"text","timestamp":5,"sessionID":"ses_1","part":{"sessionID":"ses_1","type":"text","text":"The add function returns the sum of two integers."}}"#,
        r#"{"type":"step_finish","timestamp":6,"sessionID":"ses_1","part":{"type":"step-finish","reason":"stop","cost":0}}"#,
    ];

    #[test]
    fn parses_a_run() {
        let events: Vec<Event> = RUN.iter().flat_map(|l| parse_line(l, "ses_1")).collect();
        assert_eq!(
            events,
            [
                Event::Tool("read a.c".into()),
                Event::Break,
                Event::Text("The add function returns the sum of two integers.".into()),
            ]
        );
    }

    #[test]
    fn reports_errors_and_skips_subagents() {
        let error = r#"{"type":"error","timestamp":1,"sessionID":"ses_1","error":{"type":"provider.no-route","message":"Model unavailable: ollama/nope"}}"#;
        assert_eq!(parse_line(error, "ses_1"), [Event::Done { error: Some("Model unavailable: ollama/nope".into()) }]);
        // Before any session: the server cannot be reached.
        let error = r#"{"type":"error","sessionID":"","error":{"type":"unknown","message":"Could not reach server"}}"#;
        assert_eq!(parse_line(error, "ses_1"), [Event::Done { error: Some("Could not reach server".into()) }]);
        let sub = r#"{"type":"text","sessionID":"ses_2","part":{"type":"text","text":"x"}}"#;
        assert!(parse_line(sub, "ses_1").is_empty());
        assert!(parse_line("not json", "ses_1").is_empty());
    }

    #[test]
    fn opencode_works_where_pwd_says() {
        let mut cmd = Command::new("opencode");
        in_dir(&mut cmd, Path::new("/src/project"));
        assert_eq!(cmd.get_current_dir(), Some(Path::new("/src/project")));
        let pwd = cmd.get_envs().find(|(k, _)| *k == "PWD").and_then(|(_, v)| v);
        assert_eq!(pwd, Some("/src/project".as_ref()));
    }

    #[test]
    fn agents_read_or_edit_and_never_ask() {
        let config = config();
        let rules = |agent: &str| -> Vec<(String, String, String)> {
            let rules = config["agents"][agent]["permissions"].as_array().unwrap();
            rules
                .iter()
                .map(|r| [&r["action"], &r["resource"], &r["effect"]].map(|v| v.as_str().unwrap().to_string()).into())
                .collect()
        };
        // The effect of the last matching rule, as OpenCode decides.
        let effect = |agent: &str, action: &str, resource: &str| {
            let matches = |pattern: &str, s: &str| match pattern.strip_suffix(" *") {
                Some(prefix) => s == prefix || s.starts_with(&format!("{prefix} ")),
                None => pattern == "*" || pattern == s,
            };
            rules(agent)
                .into_iter()
                .rev()
                .find(|(a, r, _)| (a == "*" || a == action) && matches(r, resource))
                .map(|(_, _, e)| e)
                .unwrap()
        };
        assert!(rules(READ_AGENT).iter().chain(&rules(EDIT_AGENT)).all(|(_, _, e)| e != "ask"));
        for agent in [READ_AGENT, EDIT_AGENT] {
            assert_eq!(effect(agent, "read", "src/a.c"), "allow");
            assert_eq!(effect(agent, "shell", "git log --oneline"), "allow");
            assert_eq!(effect(agent, "shell", "rm -rf src"), "deny");
            assert_eq!(effect(agent, "external_directory", "/etc"), "deny");
            assert_eq!(effect(agent, "webfetch", "https://example.com"), "deny");
        }
        assert_eq!(effect(READ_AGENT, "edit", "src/a.c"), "deny");
        assert_eq!(effect(READ_AGENT, "shell", "git status"), "deny");
        assert_eq!(effect(EDIT_AGENT, "edit", "src/a.c"), "allow");
        assert_eq!(effect(EDIT_AGENT, "shell", "git status"), "allow");
    }

    /// An `opencode` stand-in: `serve` prints where it listens and stays
    /// (its pid in `serve.pid`, one line per start in `starts`), `run`
    /// answers from `$RUN_BODY`, `api` records the request.
    #[cfg(unix)]
    fn fake_opencode(dir: &Path, run_body: &str) -> OpenCodeCli {
        let body = format!(
            r#"log={log}
case "$1" in
serve) echo "$OPENCODE_SERVER_PASSWORD $OPENCODE_CONFIG_CONTENT" >> $log/starts; echo "$RELU_TEST" > $log/serve.env; echo $$ > $log/serve.pid
  echo 'Server listening on http://127.0.0.1:4096'; exec sleep 30 ;;
run) printf '%s\n' "$@" > args; echo "$OPENCODE_PASSWORD $RELU_TEST" > password; cat > prompt
{run_body} ;;
api) echo "$RELU_TEST $OPENCODE_PASSWORD $*" >> $log/api ;;
esac"#,
            log = dir.display()
        );
        let mut opencode = OpenCodeCli::new(fake_program(dir, "opencode", &body), Some("ollama/qwen3".into()));
        opencode.env = [("RELU_TEST".into(), "1".into())].into();
        opencode
    }

    #[cfg(unix)]
    fn alive(pid: &str) -> bool {
        Command::new("kill").args(["-0", pid.trim()]).status().unwrap().success()
    }

    #[cfg(unix)]
    #[test]
    fn one_server_answers_every_question() {
        let dir = tempfile::tempdir().unwrap();
        let lines: String = RUN.iter().map(|l| format!("echo '{l}'\n")).collect();
        let opencode = fake_opencode(dir.path(), &lines);
        let work = tempfile::tempdir().unwrap();
        let read = |name: &str| std::fs::read_to_string(work.path().join(name)).unwrap();
        let args = |name: &str| -> Vec<String> { read(name).lines().map(str::to_string).collect() };
        let after = |args: &[String], flag: &str| args[args.iter().position(|a| a == flag).unwrap() + 1].clone();

        // A new conversation: relu names it, with the instructions first.
        let running = opencode.ask(request(work.path(), false, None)).unwrap();
        let first_events = events(&running);
        let Event::Session(session) = &first_events[0] else { panic!("no session: {first_events:?}") };
        assert!(session.starts_with("ses_relu"), "{session}");
        assert_eq!(first_events[1..], [Event::Done { error: None }], "the fake's own session is not relu's");
        assert_eq!(read("prompt"), "Be brief.\n\nWhat does it do?");
        let first = args("args");
        assert_eq!(after(&first, "--session"), *session);
        assert_eq!((after(&first, "--agent"), after(&first, "--model")), (READ_AGENT.into(), "ollama/qwen3".into()));
        assert_eq!(after(&first, "--server"), "http://127.0.0.1:4096");
        let starts = std::fs::read_to_string(dir.path().join("starts")).unwrap();
        let (password, config) = starts.trim().split_once(' ').unwrap();
        assert_eq!(read("password").trim(), format!("{password} 1"), "with the configured environment");
        assert_eq!(std::fs::read_to_string(dir.path().join("serve.env")).unwrap(), "1\n");
        assert_eq!(serde_json::from_str::<Value>(config).unwrap(), super::config());

        // A follow-up, and a change: the same server.
        let running = opencode.ask(request(work.path(), true, Some("ses_1"))).unwrap();
        let follow = events(&running);
        assert_eq!(follow[0], Event::Session("ses_1".into()));
        assert!(follow.contains(&Event::Text("The add function returns the sum of two integers.".into())));
        assert_eq!(read("prompt"), "What does it do?");
        assert_eq!(after(&args("args"), "--agent"), EDIT_AGENT);
        let starts = || std::fs::read_to_string(dir.path().join("starts")).unwrap().lines().count();
        assert_eq!(starts(), 1);

        // Started again if it died, stopped with relu.
        let pid = std::fs::read_to_string(dir.path().join("serve.pid")).unwrap();
        Command::new("kill").arg(pid.trim()).status().unwrap();
        // Reaped, or `kill -0` would still find it.
        opencode.server.borrow_mut().as_mut().unwrap().child.wait().unwrap();
        events(&opencode.ask(request(work.path(), false, Some("ses_1"))).unwrap());
        assert_eq!(starts(), 2);
        let pid = std::fs::read_to_string(dir.path().join("serve.pid")).unwrap();
        assert!(alive(&pid));
        drop(opencode);
        assert!(!alive(&pid));
    }

    #[cfg(unix)]
    #[test]
    fn failing_or_cancelled_ends_the_answer_with_an_error() {
        let dir = tempfile::tempdir().unwrap();
        let work = tempfile::tempdir().unwrap();
        let error = r#"{"type":"error","sessionID":"","error":{"type":"unknown","message":"Model unavailable"}}"#;
        let opencode = fake_opencode(dir.path(), &format!("echo '{error}'; exit 1"));
        let running = opencode.ask(request(work.path(), false, Some("ses_1"))).unwrap();
        assert_eq!(events(&running)[1..], [Event::Done { error: Some("Model unavailable".into()) }]);
        // Without a word.
        let opencode = fake_opencode(dir.path(), "echo 'no provider' >&2; exit 1");
        let running = opencode.ask(request(work.path(), false, Some("ses_1"))).unwrap();
        assert_eq!(events(&running), [Event::Done { error: Some("no provider".into()) }]);
        // Cancelled while it works: the server is told to stop too.
        let opencode = fake_opencode(dir.path(), "exec sleep 30");
        let running = opencode.ask(request(work.path(), false, Some("ses_9"))).unwrap();
        running.cancel();
        let [Event::Done { error: Some(error) }] = &events(&running)[..] else { panic!("no error") };
        assert!(error.starts_with("opencode exited without an answer"), "{error}");
        let api = dir.path().join("api");
        let mut wait = 0;
        while !api.exists() && wait < 500 {
            thread::sleep(Duration::from_millis(10));
            wait += 1;
        }
        let api = std::fs::read_to_string(api).unwrap();
        assert!(
            api.starts_with("1 ")
                && api.ends_with("api --server http://127.0.0.1:4096 POST /api/session/ses_9/interrupt\n"),
            "{api}"
        );
        // Not installed.
        let missing = OpenCodeCli::new("relu-test-no-opencode".into(), None);
        let error = missing.ask(request(work.path(), false, None)).err().unwrap();
        assert_eq!(error.to_string(), "cannot run `relu-test-no-opencode` (is OpenCode installed?)");
        // A server that does not start.
        let broken = OpenCodeCli::new(fake_program(dir.path(), "broken", "echo 'bad config' >&2; exit 1"), None);
        let error = broken.ask(request(work.path(), false, None)).err().unwrap();
        assert_eq!(error.to_string(), format!("`{} serve` failed: bad config", broken.program));
    }
}
