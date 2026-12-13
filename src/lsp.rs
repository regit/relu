// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Eric Leblond

//! A minimal language server client: documentation and definition of a
//! symbol, from clangd or rust-analyzer.
//!
//! Each server runs behind a worker thread that owns the connection and
//! answers queries one at a time, so the user interface never waits on it.

use std::collections::HashMap;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use serde_json::{Value, json};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Server {
    Clangd,
    RustAnalyzer,
}

impl Server {
    /// The server that understands the file at `path`, if any.
    pub fn for_path(path: &str) -> Option<Self> {
        match Path::new(path).extension()?.to_str()? {
            "c" | "h" | "cc" | "cpp" | "cxx" | "hpp" | "hh" => Some(Self::Clangd),
            "rs" => Some(Self::RustAnalyzer),
            _ => None,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::Clangd => "clangd",
            Self::RustAnalyzer => "rust-analyzer",
        }
    }

    fn arguments(self) -> &'static [&'static str] {
        match self {
            Self::Clangd => &["--background-index", "--log=error"],
            Self::RustAnalyzer => &[],
        }
    }

    fn language_id(self, path: &Path) -> &'static str {
        match (self, path.extension().and_then(|e| e.to_str())) {
            (Self::RustAnalyzer, _) => "rust",
            (Self::Clangd, Some("c" | "h")) => "c",
            (Self::Clangd, _) => "cpp",
        }
    }
}

/// A position in a document whose content is given (it may differ from the
/// file on disk: it is the file as of the commit under review).
pub struct Document {
    pub path: PathBuf,
    pub text: String,
    pub line: usize,
    /// In UTF-16 units.
    pub col: usize,
}

pub struct Query {
    pub id: u64,
    pub name: String,
    /// Where the symbol was seen. Without it the symbol is searched by name.
    pub at: Option<Document>,
    /// Ask where the symbol is used rather than what it is. Needs `at`.
    pub references: bool,
}

#[derive(Debug, PartialEq)]
pub struct Location {
    pub path: PathBuf,
    pub line: usize,
    pub col: usize,
    /// The location is in the document of the query, whose content was given.
    pub in_document: bool,
}

pub struct Answer {
    pub id: u64,
    pub server: Server,
    /// Set on interim messages: what the server is busy with. The final
    /// answer has none.
    pub progress: Option<String>,
    /// Documentation, as markdown.
    pub hover: Option<String>,
    pub locations: Vec<Location>,
    pub error: Option<String>,
    /// The locations are uses of the symbol, not its definitions.
    pub references: bool,
}

pub struct Lsp {
    root: PathBuf,
    workers: HashMap<Server, Sender<Query>>,
    tx: Sender<Answer>,
    pub answers: Receiver<Answer>,
}

impl Lsp {
    /// Nothing is started until the first query.
    pub fn new(root: &Path) -> Self {
        let (tx, answers) = mpsc::channel();
        Self { root: root.to_path_buf(), workers: HashMap::new(), tx, answers }
    }

    /// Queue a query; its answer arrives on `answers`.
    pub fn ask(&mut self, server: Server, query: Query) {
        let worker = self.workers.entry(server).or_insert_with(|| {
            let (tx, queries) = mpsc::channel();
            let (root, answers) = (self.root.clone(), self.tx.clone());
            thread::spawn(move || work(server, &root, queries, answers));
            tx
        });
        let _ = worker.send(query);
    }
}

fn work(server: Server, root: &Path, queries: Receiver<Query>, answers: Sender<Answer>) {
    let mut connection: Option<Connection> = None;
    // Why the server cannot be used, once known. It is not retried.
    let mut unusable: Option<String> = None;
    while let Ok(mut query) = queries.recv() {
        // Only the latest question matters.
        while let Ok(newer) = queries.try_recv() {
            query = newer;
        }
        let (id, references) = (query.id, query.references);
        let reply =
            |progress, hover, locations, error| Answer { id, server, progress, hover, locations, error, references };
        if connection.is_none() && unusable.is_none() {
            let _ = answers.send(reply(Some(format!("starting {}", server.name())), None, Vec::new(), None));
            match Connection::start(server, root) {
                Ok(c) => connection = Some(c),
                Err(e) => unusable = Some(format!("{e:#}")),
            }
        }
        let answer = match &mut connection {
            Some(c) => {
                let progress = |what: String| {
                    let _ = answers.send(reply(Some(what), None, Vec::new(), None));
                };
                match c.look_up(&query, &progress) {
                    Ok((hover, locations)) => reply(None, hover, locations, None),
                    Err(e) => {
                        // The connection is in an unknown state: start afresh next time.
                        connection = None;
                        reply(None, None, Vec::new(), Some(format!("{e:#}")))
                    }
                }
            }
            None => reply(None, None, Vec::new(), unusable.clone()),
        };
        if answers.send(answer).is_err() {
            break;
        }
    }
}

const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);
/// A server started less than this ago may still be loading the project:
/// empty answers are retried.
const WARM_UP: Duration = Duration::from_secs(180);
const RETRY_EVERY: Duration = Duration::from_secs(2);
const MAX_RETRIES: usize = 15;
const MAX_LOCATIONS: usize = 8;
const MAX_REFERENCES: usize = 500;

struct Connection {
    server: Server,
    child: Child,
    stdin: ChildStdin,
    messages: Receiver<Value>,
    next_id: i64,
    /// Open documents: version and digest of the content last sent.
    open: HashMap<String, (i64, u64)>,
    started: Instant,
}

impl Drop for Connection {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Connection {
    fn start(server: Server, root: &Path) -> Result<Self> {
        let mut child = Command::new(server.name())
            .args(server.arguments())
            .current_dir(root)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .with_context(|| format!("cannot run {}", server.name()))?;
        let stdin = child.stdin.take().expect("piped stdin");
        let mut stdout = BufReader::new(child.stdout.take().expect("piped stdout"));
        let (tx, messages) = mpsc::channel();
        thread::spawn(move || {
            while let Some(message) = read_message(&mut stdout) {
                if tx.send(message).is_err() {
                    break;
                }
            }
        });
        let mut c = Self { server, child, stdin, messages, next_id: 0, open: HashMap::new(), started: Instant::now() };
        let uri = to_uri(root);
        let reply = c.request(
            "initialize",
            json!({
                "processId": std::process::id(),
                "rootUri": uri,
                "workspaceFolders": [{ "uri": uri, "name": "repository" }],
                "capabilities": {
                    "textDocument": {
                        "hover": { "contentFormat": ["markdown", "plaintext"] },
                        "definition": { "linkSupport": false },
                    },
                    "workspace": { "symbol": {} },
                },
            }),
        )?;
        if reply["capabilities"].is_null() {
            bail!("{} refused to initialise", server.name());
        }
        c.notify("initialized", json!({}))?;
        Ok(c)
    }

    fn send(&mut self, message: &Value) -> Result<()> {
        let body = message.to_string();
        write!(self.stdin, "Content-Length: {}\r\n\r\n{body}", body.len())?;
        self.stdin.flush()?;
        Ok(())
    }

    fn notify(&mut self, method: &str, params: Value) -> Result<()> {
        self.send(&json!({ "jsonrpc": "2.0", "method": method, "params": params }))
    }

    /// Send a request and wait for its result. A request the server answers
    /// with an error yields null; only a broken connection is an error.
    fn request(&mut self, method: &str, params: Value) -> Result<Value> {
        self.next_id += 1;
        let id = self.next_id;
        self.send(&json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params }))?;
        let deadline = Instant::now() + REQUEST_TIMEOUT;
        loop {
            let message = match self.messages.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
                Ok(m) => m,
                Err(RecvTimeoutError::Timeout) => bail!("{} did not answer in time", self.server.name()),
                Err(RecvTimeoutError::Disconnected) => bail!("{} exited", self.server.name()),
            };
            if let Some(asked) = message.get("method") {
                // The server asks us something: answer with nothing, so it does not wait.
                if let Some(their_id) = message.get("id") {
                    let result = match asked.as_str() {
                        Some("workspace/configuration") => {
                            json!(vec![Value::Null; message["params"]["items"].as_array().map_or(0, Vec::len)])
                        }
                        _ => Value::Null,
                    };
                    self.send(&json!({ "jsonrpc": "2.0", "id": their_id, "result": result }))?;
                }
            } else if message["id"] == json!(id) {
                return Ok(message.get("result").cloned().unwrap_or(Value::Null));
            }
        }
    }

    /// Make the server see `text` as the content of the file at `path`.
    fn open(&mut self, path: &Path, text: &str) -> Result<String> {
        let uri = to_uri(path);
        let mut hasher = DefaultHasher::new();
        text.hash(&mut hasher);
        let digest = hasher.finish();
        match self.open.get(&uri).copied() {
            Some((_, known)) if known == digest => {}
            Some((version, _)) => {
                self.notify(
                    "textDocument/didChange",
                    json!({ "textDocument": { "uri": uri, "version": version + 1 }, "contentChanges": [{ "text": text }] }),
                )?;
                self.open.insert(uri.clone(), (version + 1, digest));
            }
            None => {
                let language = self.server.language_id(path);
                self.notify(
                    "textDocument/didOpen",
                    json!({ "textDocument": { "uri": uri, "languageId": language, "version": 1, "text": text } }),
                )?;
                self.open.insert(uri.clone(), (1, digest));
            }
        }
        Ok(uri)
    }

    /// Ask again while the answer is empty and the server may still be loading.
    fn retrying<T>(
        &mut self,
        progress: &dyn Fn(String),
        mut ask: impl FnMut(&mut Self) -> Result<T>,
        empty: impl Fn(&T) -> bool,
    ) -> Result<T> {
        let mut tries = 0;
        loop {
            let answer = ask(self)?;
            if !empty(&answer) || self.started.elapsed() > WARM_UP || tries == MAX_RETRIES {
                return Ok(answer);
            }
            tries += 1;
            progress(format!("{} is loading the project", self.server.name()));
            thread::sleep(RETRY_EVERY);
        }
    }

    fn look_up(&mut self, query: &Query, progress: &dyn Fn(String)) -> Result<(Option<String>, Vec<Location>)> {
        if query.references {
            let Some(doc) = &query.at else {
                bail!("no position to find references from");
            };
            let uri = self.open(&doc.path, &doc.text)?;
            let params = json!({
                "textDocument": { "uri": uri },
                "position": { "line": doc.line, "character": doc.col },
                "context": { "includeDeclaration": false },
            });
            let mut found = self.retrying(
                progress,
                |c| Ok(locations_of(&c.request("textDocument/references", params.clone())?, Some(&uri))),
                Vec::is_empty,
            )?;
            found.truncate(MAX_REFERENCES);
            return Ok((None, found));
        }
        let mut hover = None;
        let mut locations = Vec::new();
        if let Some(doc) = &query.at {
            let uri = self.open(&doc.path, &doc.text)?;
            let at = json!({ "textDocument": { "uri": uri }, "position": { "line": doc.line, "character": doc.col } });
            (hover, locations) = self.retrying(
                progress,
                |c| {
                    let hover = hover_text(&c.request("textDocument/hover", at.clone())?);
                    let found = c.request("textDocument/definition", at.clone())?;
                    Ok((hover, locations_of(&found, Some(&uri))))
                },
                |(hover, locations)| hover.is_none() && locations.is_empty(),
            )?;
        }
        if locations.is_empty() {
            // No position, or nothing known at it: search the project by name.
            locations = self.retrying(
                progress,
                |c| Ok(symbol_locations(&c.request("workspace/symbol", json!({ "query": query.name }))?, &query.name)),
                Vec::is_empty,
            )?;
            if hover.is_none()
                && let Some(first) = locations.first()
                && let Ok(text) = std::fs::read_to_string(&first.path)
            {
                let uri = self.open(&first.path, &text)?;
                let at = json!({ "textDocument": { "uri": uri }, "position": { "line": first.line, "character": first.col } });
                hover = hover_text(&self.request("textDocument/hover", at)?);
            }
        }
        locations.truncate(MAX_LOCATIONS);
        Ok((hover, locations))
    }
}

/// Read one `Content-Length` framed message.
fn read_message(input: &mut impl BufRead) -> Option<Value> {
    let mut length = None;
    loop {
        let mut header = String::new();
        if input.read_line(&mut header).ok()? == 0 {
            return None;
        }
        let header = header.trim_end();
        if header.is_empty() {
            break;
        }
        if let Some((name, value)) = header.split_once(':')
            && name.eq_ignore_ascii_case("content-length")
        {
            length = value.trim().parse::<usize>().ok();
        }
    }
    let mut body = vec![0; length?];
    input.read_exact(&mut body).ok()?;
    // A message that is not JSON is skipped rather than ending the stream.
    Some(serde_json::from_slice(&body).unwrap_or(Value::Null))
}

fn to_uri(path: &Path) -> String {
    let mut uri = String::from("file://");
    for b in path.to_string_lossy().bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'/' | b'.' | b'_' | b'-' | b'~' => uri.push(b as char),
            _ => uri.push_str(&format!("%{b:02X}")),
        }
    }
    uri
}

fn from_uri(uri: &str) -> Option<PathBuf> {
    let raw = uri.strip_prefix("file://")?.as_bytes();
    let mut bytes = Vec::with_capacity(raw.len());
    let mut i = 0;
    while i < raw.len() {
        let hex = raw.get(i + 1..i + 3).and_then(|h| std::str::from_utf8(h).ok());
        match (raw[i], hex.and_then(|h| u8::from_str_radix(h, 16).ok())) {
            (b'%', Some(byte)) => {
                bytes.push(byte);
                i += 3;
            }
            (byte, _) => {
                bytes.push(byte);
                i += 1;
            }
        }
    }
    Some(PathBuf::from(String::from_utf8(bytes).ok()?))
}

/// The text of a hover result, as markdown.
fn hover_text(result: &Value) -> Option<String> {
    fn piece(v: &Value) -> Option<String> {
        match v {
            Value::String(s) => Some(s.clone()),
            Value::Object(o) => {
                let value = o.get("value")?.as_str()?;
                match o.get("language").and_then(Value::as_str) {
                    Some(language) => Some(format!("```{language}\n{value}\n```")),
                    None => Some(value.to_string()),
                }
            }
            Value::Array(items) => Some(items.iter().filter_map(piece).collect::<Vec<_>>().join("\n\n")),
            _ => None,
        }
    }
    piece(result.get("contents")?).map(|s| s.trim().to_string()).filter(|s| !s.is_empty())
}

fn location(uri: &Value, range: &Value, document: Option<&str>) -> Option<Location> {
    let uri = uri.as_str()?;
    let start = &range["start"];
    Some(Location {
        path: from_uri(uri)?,
        line: start["line"].as_u64()? as usize,
        col: start["character"].as_u64()? as usize,
        in_document: document == Some(uri),
    })
}

/// The locations of a definition result: one location, a list of them, or
/// a list of location links.
fn locations_of(result: &Value, document: Option<&str>) -> Vec<Location> {
    let one = |v: &Value| {
        location(&v["uri"], &v["range"], document).or_else(|| {
            let range =
                if v["targetSelectionRange"].is_null() { &v["targetRange"] } else { &v["targetSelectionRange"] };
            location(&v["targetUri"], range, document)
        })
    };
    match result {
        Value::Array(items) => items.iter().filter_map(one).collect(),
        other => one(other).into_iter().collect(),
    }
}

/// The locations of the symbols named exactly `name` in a workspace symbol result.
fn symbol_locations(result: &Value, name: &str) -> Vec<Location> {
    let matches = |symbol: &str| {
        let symbol = symbol.split('(').next().unwrap_or(symbol);
        symbol == name || symbol.ends_with(&format!("::{name}"))
    };
    result
        .as_array()
        .into_iter()
        .flatten()
        .filter(|s| s["name"].as_str().is_some_and(matches))
        .filter_map(|s| location(&s["location"]["uri"], &s["location"]["range"], None))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn messages_are_read_from_their_framing() {
        let stream = "Content-Length: 17\r\n\r\n{\"id\":1,\"a\":\"é\"}content-length: 2\r\nContent-Type: x\r\n\r\n{}";
        let mut input = stream.as_bytes();
        assert_eq!(read_message(&mut input), Some(json!({ "id": 1, "a": "é" })));
        assert_eq!(read_message(&mut input), Some(json!({})));
        assert_eq!(read_message(&mut input), None);
    }

    #[test]
    fn paths_survive_the_trip_through_a_uri() {
        let path = Path::new("/home/me/my repo/src/a+b é.c");
        let uri = to_uri(path);
        assert_eq!(uri, "file:///home/me/my%20repo/src/a%2Bb%20%C3%A9.c");
        assert_eq!(from_uri(&uri).as_deref(), Some(path));
        assert_eq!(from_uri("untitled:x"), None);
    }

    #[test]
    fn hover_comes_in_several_shapes() {
        let markup = json!({ "contents": { "kind": "markdown", "value": "### f\n\ndoc" } });
        assert_eq!(hover_text(&markup).as_deref(), Some("### f\n\ndoc"));
        let marked = json!({ "contents": [{ "language": "c", "value": "int f(void)" }, "doc"] });
        assert_eq!(hover_text(&marked).as_deref(), Some("```c\nint f(void)\n```\n\ndoc"));
        assert_eq!(hover_text(&Value::Null), None);
        assert_eq!(hover_text(&json!({ "contents": "" })), None);
    }

    #[test]
    fn definitions_come_as_locations_or_links() {
        let range = json!({ "start": { "line": 4, "character": 2 }, "end": { "line": 4, "character": 8 } });
        let here = Location { path: "/r/a.c".into(), line: 4, col: 2, in_document: true };
        let single = json!({ "uri": "file:///r/a.c", "range": range });
        assert_eq!(locations_of(&single, Some("file:///r/a.c")), [here]);
        let links = json!([{ "targetUri": "file:///r/b.h", "targetRange": range, "targetSelectionRange": range }]);
        let there = Location { path: "/r/b.h".into(), line: 4, col: 2, in_document: false };
        assert_eq!(locations_of(&links, Some("file:///r/a.c")), [there]);
        assert!(locations_of(&Value::Null, None).is_empty());
    }

    #[test]
    fn workspace_symbols_are_matched_by_exact_name() {
        let symbol = |name: &str, line: u64| json!({ "name": name, "kind": 12, "location": { "uri": "file:///r/a.rs", "range": { "start": { "line": line, "character": 0 } } } });
        let result = json!([
            symbol("add_one_more", 1),
            symbol("add_one", 2),
            symbol("util::add_one", 3),
            symbol("add_one()", 4)
        ]);
        let lines: Vec<usize> = symbol_locations(&result, "add_one").iter().map(|l| l.line).collect();
        assert_eq!(lines, [2, 3, 4]);
    }

    #[test]
    fn servers_are_chosen_by_file_type() {
        assert_eq!(Server::for_path("src/a.c"), Some(Server::Clangd));
        assert_eq!(Server::for_path("src/a.h"), Some(Server::Clangd));
        assert_eq!(Server::for_path("rust/src/lib.rs"), Some(Server::RustAnalyzer));
        assert_eq!(Server::for_path("README.md"), None);
        assert_eq!(Server::Clangd.language_id(Path::new("a.h")), "c");
        assert_eq!(Server::Clangd.language_id(Path::new("a.cc")), "cpp");
    }
}
