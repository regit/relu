// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Eric Leblond

//! A minimal language server client: documentation and definition of a
//! symbol, from clangd, rust-analyzer, pyright, gopls or
//! typescript-language-server.
//!
//! Each server runs behind a worker thread that owns the connection and
//! answers queries one at a time, so the user interface never waits on it.

use std::collections::HashMap;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use serde_json::{Value, json};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Server {
    Clangd,
    RustAnalyzer,
    Pyright,
    Gopls,
    TypeScript,
}

impl Server {
    /// The server that understands the file at `path`, if any.
    pub fn for_path(path: &str) -> Option<Self> {
        match Path::new(path).extension()?.to_str()? {
            "c" | "h" | "cc" | "cpp" | "cxx" | "hpp" | "hh" => Some(Self::Clangd),
            "rs" => Some(Self::RustAnalyzer),
            "py" | "pyi" => Some(Self::Pyright),
            "go" => Some(Self::Gopls),
            "js" | "mjs" | "cjs" | "jsx" | "ts" | "mts" | "cts" | "tsx" => Some(Self::TypeScript),
            _ => None,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::Clangd => "clangd",
            Self::RustAnalyzer => "rust-analyzer",
            Self::Pyright => "pyright",
            Self::Gopls => "gopls",
            Self::TypeScript => "typescript-language-server",
        }
    }

    /// The executable to run. That of pyright is not named after it:
    /// `pyright` is the command line checker.
    fn program(self) -> &'static str {
        match self {
            Self::Pyright => "pyright-langserver",
            _ => self.name(),
        }
    }

    fn arguments(self) -> &'static [&'static str] {
        match self {
            Self::Clangd => &["--background-index", "--log=error"],
            Self::Pyright | Self::TypeScript => &["--stdio"],
            Self::RustAnalyzer | Self::Gopls => &[],
        }
    }

    /// Settings given to the server when it starts.
    fn options(self) -> Value {
        match self {
            // While the project loads, a second server that sees one file at a
            // time would answer, and take an import for the definition.
            Self::TypeScript => json!({ "tsserver": { "useSyntaxServer": "never" } }),
            _ => Value::Null,
        }
    }

    fn language_id(self, path: &Path) -> &'static str {
        match (self, path.extension().and_then(|e| e.to_str())) {
            (Self::RustAnalyzer, _) => "rust",
            (Self::Pyright, _) => "python",
            (Self::Gopls, _) => "go",
            (Self::TypeScript, Some("ts" | "mts" | "cts")) => "typescript",
            (Self::TypeScript, Some("tsx")) => "typescriptreact",
            (Self::TypeScript, Some("jsx")) => "javascriptreact",
            (Self::TypeScript, _) => "javascript",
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

/// How a connection to a server is made: by running it, or in tests by
/// talking to a fake one.
type Start = fn(Server, &Path) -> Result<Connection>;

pub struct Lsp {
    root: PathBuf,
    workers: HashMap<Server, Sender<Query>>,
    tx: Sender<Answer>,
    pub answers: Receiver<Answer>,
    start: Start,
}

impl Lsp {
    /// Nothing is started until the first query.
    pub fn new(root: &Path) -> Self {
        Self::with_start(root, Connection::start)
    }

    pub(crate) fn with_start(root: &Path, start: Start) -> Self {
        let (tx, answers) = mpsc::channel();
        Self { root: root.to_path_buf(), workers: HashMap::new(), tx, answers, start }
    }

    /// Queue a query; its answer arrives on `answers`.
    pub fn ask(&mut self, server: Server, query: Query) {
        let start = self.start;
        let worker = self.workers.entry(server).or_insert_with(|| {
            let (tx, queries) = mpsc::channel();
            let (root, answers) = (self.root.clone(), self.tx.clone());
            thread::spawn(move || work(server, &root, queries, answers, start));
            tx
        });
        let _ = worker.send(query);
    }
}

fn work(server: Server, root: &Path, queries: Receiver<Query>, answers: Sender<Answer>, start: Start) {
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
            match start(server, root) {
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

pub(crate) struct Connection {
    server: Server,
    /// The server's process; None for a server that is not one (in tests).
    child: Option<Child>,
    stdin: Box<dyn Write + Send>,
    messages: Receiver<Value>,
    next_id: i64,
    /// Open documents: version and digest of the content last sent.
    open: HashMap<String, (i64, u64)>,
    started: Instant,
    timeout: Duration,
    warm_up: Duration,
    retry_every: Duration,
}

impl Drop for Connection {
    fn drop(&mut self) {
        if let Some(child) = &mut self.child {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

impl Connection {
    fn start(server: Server, root: &Path) -> Result<Self> {
        Self::spawn(server, server.program(), root)
    }

    fn spawn(server: Server, program: &str, root: &Path) -> Result<Self> {
        let mut child = Command::new(program)
            .args(server.arguments())
            .current_dir(root)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .with_context(|| format!("cannot run {program}"))?;
        let stdin = child.stdin.take().expect("piped stdin");
        let stdout = BufReader::new(child.stdout.take().expect("piped stdout"));
        Self::initialize(server, root, Some(child), Box::new(stdin), stdout)
    }

    /// Set up the connection to a server that reads `stdin` and writes `stdout`.
    fn initialize(
        server: Server,
        root: &Path,
        child: Option<Child>,
        stdin: Box<dyn Write + Send>,
        mut stdout: impl BufRead + Send + 'static,
    ) -> Result<Self> {
        let (tx, messages) = mpsc::channel();
        thread::spawn(move || {
            while let Some(message) = read_message(&mut stdout) {
                if tx.send(message).is_err() {
                    break;
                }
            }
        });
        let mut c = Self {
            server,
            child,
            stdin,
            messages,
            next_id: 0,
            open: HashMap::new(),
            started: Instant::now(),
            timeout: REQUEST_TIMEOUT,
            warm_up: WARM_UP,
            retry_every: RETRY_EVERY,
        };
        let uri = to_uri(root);
        let reply = c.request(
            "initialize",
            json!({
                "processId": std::process::id(),
                "rootUri": uri,
                "workspaceFolders": [{ "uri": uri, "name": "repository" }],
                "initializationOptions": server.options(),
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
        let deadline = Instant::now() + self.timeout;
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
            if !empty(&answer) || self.started.elapsed() >= self.warm_up || tries == MAX_RETRIES {
                return Ok(answer);
            }
            tries += 1;
            progress(format!("{} is loading the project", self.server.name()));
            thread::sleep(self.retry_every);
        }
    }

    fn look_up(&mut self, query: &Query, progress: &dyn Fn(String)) -> Result<(Option<String>, Vec<Location>)> {
        if query.references {
            let Some(doc) = &query.at else {
                bail!("no position to find references from");
            };
            let uri = self.open(&doc.path, &doc.text)?;
            // Without the declaration, pyright leaves out the use it is asked from
            // instead. The caller drops the definitions it knows.
            let with_declaration = self.server == Server::Pyright;
            let params = json!({
                "textDocument": { "uri": uri },
                "position": { "line": doc.line, "character": doc.col },
                "context": { "includeDeclaration": with_declaration },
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

pub(crate) fn to_uri(path: &Path) -> String {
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

/// The locations of the symbols named exactly `name` in a workspace symbol
/// result. Names may be qualified: `module::name`, or `package.name` by gopls.
fn symbol_locations(result: &Value, name: &str) -> Vec<Location> {
    let matches = |symbol: &str| {
        let symbol = symbol.split('(').next().unwrap_or(symbol);
        symbol == name || symbol.ends_with(&format!("::{name}")) || symbol.ends_with(&format!(".{name}"))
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
pub(crate) mod tests {
    use super::*;

    use std::sync::{Arc, Mutex};

    /// What a fake server received.
    pub(crate) type Log = Arc<Mutex<Vec<Value>>>;

    /// A language server in a thread, over pipes. `answer` gives the result
    /// of each request, or None to hang up. Before answering `initialize`
    /// it asks the client for its configuration, as rust-analyzer does.
    pub(crate) fn fake(
        server: Server,
        root: &Path,
        answer: impl Fn(&str, &Value) -> Option<Value> + Send + 'static,
    ) -> (Result<Connection>, Log) {
        let (from_client, to_server) = std::io::pipe().unwrap();
        let (from_server, to_client) = std::io::pipe().unwrap();
        let log = Log::default();
        let seen = Arc::clone(&log);
        thread::spawn(move || {
            let mut input = BufReader::new(from_client);
            let mut output = to_client;
            let mut write = |m: Value| {
                let body = m.to_string();
                write!(output, "Content-Length: {}\r\n\r\n{body}", body.len()).is_ok()
            };
            while let Some(message) = read_message(&mut input) {
                seen.lock().unwrap().push(message.clone());
                let (Some(method), Some(id)) = (message["method"].as_str(), message.get("id")) else {
                    continue;
                };
                if method == "initialize" {
                    let ask =
                        |id: &str, method: &str| json!({ "id": id, "method": method, "params": { "items": [{}, {}] } });
                    write(ask("cfg", "workspace/configuration"));
                    write(ask("prg", "window/workDoneProgress/create"));
                    write(json!({ "method": "$/progress", "params": {} }));
                    // An answer to nothing asked is ignored.
                    write(json!({ "id": 999, "result": "stale" }));
                }
                let Some(result) = answer(method, &message["params"]) else { break };
                if !write(json!({ "jsonrpc": "2.0", "id": id, "result": result })) {
                    break;
                }
            }
        });
        let connection = Connection::initialize(server, root, None, Box::new(to_server), BufReader::new(from_server))
            .map(|mut c| {
                // No waiting for a server that does not load anything.
                c.warm_up = Duration::ZERO;
                c
            });
        (connection, log)
    }

    /// The messages of the log with this method.
    pub(crate) fn sent(log: &Log, method: &str) -> Vec<Value> {
        log.lock().unwrap().iter().filter(|m| m["method"] == method).cloned().collect()
    }

    pub(crate) fn range(line: u64, character: u64) -> Value {
        json!({ "start": { "line": line, "character": character }, "end": { "line": line, "character": character + 1 } })
    }

    /// A server that knows one symbol, defined at line 1 of the document
    /// it is asked about, and used at line 8.
    pub(crate) fn knowing(method: &str, params: &Value) -> Option<Value> {
        let uri = &params["textDocument"]["uri"];
        Some(match method {
            "initialize" => json!({ "capabilities": {} }),
            "textDocument/hover" => json!({ "contents": { "kind": "markdown", "value": "Adds one." } }),
            "textDocument/definition" => json!({ "uri": uri, "range": range(1, 4) }),
            "textDocument/references" => json!([{ "uri": uri, "range": range(8, 11) }]),
            _ => Value::Null,
        })
    }

    fn document(root: &Path, text: &str) -> Document {
        Document { path: root.join("a.c"), text: text.into(), line: 8, col: 11 }
    }

    fn query(at: Option<Document>, references: bool) -> Query {
        Query { id: 1, name: "AddOne".into(), at, references }
    }

    #[test]
    fn a_symbol_is_looked_up_at_its_position() {
        let root = Path::new("/r");
        let (connection, log) = fake(Server::Clangd, root, knowing);
        let mut c = connection.unwrap();
        let (hover, locations) = c.look_up(&query(Some(document(root, "v1")), false), &|_| {}).unwrap();
        // The server has read all that came before its answer: its own
        // questions were answered, one null per item asked.
        let answers: Vec<Value> = log.lock().unwrap().iter().filter(|m| m.get("method").is_none()).cloned().collect();
        assert_eq!(answers[0], json!({ "jsonrpc": "2.0", "id": "cfg", "result": [null, null] }));
        assert_eq!(answers[1]["result"], Value::Null);
        assert_eq!(sent(&log, "initialized").len(), 1);
        assert_eq!(hover.as_deref(), Some("Adds one."));
        assert_eq!(locations, [Location { path: "/r/a.c".into(), line: 1, col: 4, in_document: true }]);
        let (_, uses) = c.look_up(&query(Some(document(root, "v1")), true), &|_| {}).unwrap();
        assert_eq!((uses.len(), uses[0].line), (1, 8));

        // The document is opened once, then changed only when its text does.
        c.look_up(&query(Some(document(root, "v2")), false), &|_| {}).unwrap();
        let opened = sent(&log, "textDocument/didOpen");
        assert_eq!(opened.len(), 1);
        assert_eq!(opened[0]["params"]["textDocument"]["languageId"], "c");
        let changed = sent(&log, "textDocument/didChange");
        assert_eq!(changed.len(), 1);
        assert_eq!(changed[0]["params"]["textDocument"]["version"], 2);
        assert_eq!(changed[0]["params"]["contentChanges"][0]["text"], "v2");

        // References need a position.
        let error = c.look_up(&query(None, true), &|_| {}).err().unwrap();
        assert_eq!(error.to_string(), "no position to find references from");
    }

    #[test]
    fn pyright_is_asked_for_the_declaration_along_with_the_uses() {
        for (server, expected) in [(Server::Pyright, true), (Server::Gopls, false), (Server::Clangd, false)] {
            let root = Path::new("/r");
            let (connection, log) = fake(server, root, knowing);
            connection.unwrap().look_up(&query(Some(document(root, "v1")), true), &|_| {}).unwrap();
            let asked = sent(&log, "textDocument/references");
            assert_eq!(asked[0]["params"]["context"]["includeDeclaration"], expected, "{}", server.name());
        }
    }

    #[test]
    fn a_symbol_without_position_is_searched_by_name() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("lib.rs");
        std::fs::write(&path, "/// Adds one.\nfn add_one() {}\n").unwrap();
        let uri = to_uri(&path);
        let (connection, log) = fake(Server::RustAnalyzer, dir.path(), move |method, _| {
            Some(match method {
                "initialize" => json!({ "capabilities": {} }),
                "workspace/symbol" => json!([
                    { "name": "add_one", "location": { "uri": uri, "range": range(1, 3) } },
                    { "name": "add_one_more", "location": { "uri": uri, "range": range(9, 3) } },
                ]),
                "textDocument/hover" => json!({ "contents": "fn add_one()" }),
                _ => Value::Null,
            })
        });
        let mut c = connection.unwrap();
        let (hover, locations) =
            c.look_up(&Query { id: 1, name: "add_one".into(), at: None, references: false }, &|_| {}).unwrap();
        assert_eq!(hover.as_deref(), Some("fn add_one()"));
        assert_eq!(locations, [Location { path: path.clone(), line: 1, col: 3, in_document: false }]);
        // The documentation comes from the file on disk, opened for it.
        let opened = sent(&log, "textDocument/didOpen");
        assert_eq!(opened[0]["params"]["textDocument"]["languageId"], "rust");
        assert_eq!(opened[0]["params"]["textDocument"]["text"], "/// Adds one.\nfn add_one() {}\n");
        assert_eq!(sent(&log, "textDocument/hover")[0]["params"]["position"], json!({ "line": 1, "character": 3 }));
    }

    #[test]
    fn empty_answers_are_asked_again_while_the_server_loads() {
        let root = Path::new("/r");
        let asked = Arc::new(Mutex::new(0));
        let count = Arc::clone(&asked);
        let (connection, _) = fake(Server::Clangd, root, move |method, params| {
            if method != "textDocument/references" {
                return knowing(method, params);
            }
            let mut n = count.lock().unwrap();
            *n += 1;
            // Nothing known until the third time.
            Some(if *n < 3 { json!([]) } else { knowing(method, params).unwrap() })
        });
        let mut c = connection.unwrap();
        (c.warm_up, c.retry_every) = (Duration::from_secs(60), Duration::from_millis(1));
        let progress = Mutex::new(Vec::new());
        let (_, uses) =
            c.look_up(&query(Some(document(root, "v1")), true), &|p| progress.lock().unwrap().push(p)).unwrap();
        assert_eq!((uses.len(), *asked.lock().unwrap()), (1, 3));
        assert_eq!(progress.into_inner().unwrap(), ["clangd is loading the project", "clangd is loading the project"]);

        // It gives up after a while: an empty answer is an answer.
        *asked.lock().unwrap() = -100;
        let (_, uses) = c.look_up(&query(Some(document(root, "v1")), true), &|_| {}).unwrap();
        assert!(uses.is_empty());
        assert_eq!(*asked.lock().unwrap(), -100 + 1 + MAX_RETRIES as i32);
    }

    #[test]
    fn a_server_that_does_not_answer_is_an_error() {
        let root = Path::new("/r");
        // Refuses to initialise.
        let (connection, _) = fake(Server::Clangd, root, |_, _| Some(Value::Null));
        assert_eq!(connection.err().unwrap().to_string(), "clangd refused to initialise");
        // Exits on the first question.
        let (connection, _) =
            fake(
                Server::Clangd,
                root,
                |method, params| if method == "initialize" { knowing(method, params) } else { None },
            );
        let error = connection.unwrap().look_up(&query(Some(document(root, "v1")), false), &|_| {}).err().unwrap();
        assert_eq!(error.to_string(), "clangd exited");
        // Takes too long.
        let (connection, _) = fake(Server::Clangd, root, |method, params| {
            if method != "initialize" {
                thread::sleep(Duration::from_millis(500));
            }
            knowing(method, params)
        });
        let mut c = connection.unwrap();
        c.timeout = Duration::from_millis(20);
        let error = c.look_up(&query(Some(document(root, "v1")), false), &|_| {}).err().unwrap();
        assert_eq!(error.to_string(), "clangd did not answer in time");
        // Is not installed.
        let error = Connection::spawn(Server::Clangd, "relu-test-no-such-server", root).err().unwrap();
        assert_eq!(error.to_string(), "cannot run relu-test-no-such-server");
    }

    fn fake_clangd(server: Server, root: &Path) -> Result<Connection> {
        fake(server, root, knowing).0
    }

    fn missing(server: Server, _: &Path) -> Result<Connection> {
        bail!("cannot run {}", server.name())
    }

    /// The answers to one query, up to the final one.
    fn answers_to(lsp: &mut Lsp, query: Query) -> Vec<Answer> {
        lsp.ask(Server::Clangd, query);
        let mut answers = Vec::new();
        while let Ok(answer) = lsp.answers.recv_timeout(Duration::from_secs(10)) {
            let last = answer.progress.is_none();
            answers.push(answer);
            if last {
                break;
            }
        }
        answers
    }

    #[test]
    fn the_worker_starts_the_server_once_and_again_after_an_error() {
        let root = Path::new("/r");
        let mut lsp = Lsp::with_start(root, fake_clangd);
        let answers = answers_to(&mut lsp, query(Some(document(root, "v1")), false));
        assert_eq!(answers.len(), 2);
        assert_eq!(answers[0].progress.as_deref(), Some("starting clangd"));
        assert_eq!((answers[1].hover.as_deref(), answers[1].locations.len()), (Some("Adds one."), 1));
        assert_eq!((answers[1].server, answers[1].id), (Server::Clangd, 1));

        // Running: no new start.
        let answers = answers_to(&mut lsp, query(Some(document(root, "v1")), true));
        assert_eq!(answers.len(), 1);
        assert!(answers[0].references && answers[0].locations.len() == 1);

        // A failed query drops the connection; the next one starts afresh.
        let answers = answers_to(&mut lsp, query(None, true));
        assert_eq!(answers.last().unwrap().error.as_deref(), Some("no position to find references from"));
        let answers = answers_to(&mut lsp, query(Some(document(root, "v1")), false));
        assert_eq!(answers[0].progress.as_deref(), Some("starting clangd"));
    }

    #[test]
    fn a_server_that_cannot_start_is_not_tried_again() {
        let mut lsp = Lsp::with_start(Path::new("/r"), missing);
        let answers = answers_to(&mut lsp, query(None, false));
        assert_eq!(answers.len(), 2);
        assert_eq!(answers[1].error.as_deref(), Some("cannot run clangd"));
        let answers = answers_to(&mut lsp, query(None, false));
        assert_eq!(answers.len(), 1, "no new start");
        assert_eq!(answers[0].error.as_deref(), Some("cannot run clangd"));
    }

    #[test]
    fn servers_have_names_and_arguments() {
        assert_eq!((Server::Clangd.name(), Server::RustAnalyzer.name()), ("clangd", "rust-analyzer"));
        assert!(Server::Clangd.arguments().contains(&"--background-index"));
        assert!(Server::RustAnalyzer.arguments().is_empty());
        assert_eq!((Server::Pyright.name(), Server::Pyright.program()), ("pyright", "pyright-langserver"));
        assert_eq!(Server::Pyright.arguments(), ["--stdio"]);
        assert_eq!((Server::Gopls.name(), Server::Gopls.program()), ("gopls", "gopls"));
        assert!(Server::Gopls.arguments().is_empty());
        assert_eq!(Server::TypeScript.program(), "typescript-language-server");
        assert_eq!(Server::TypeScript.arguments(), ["--stdio"]);
        assert_eq!(Server::TypeScript.options()["tsserver"]["useSyntaxServer"], "never");
        assert_eq!(Server::Clangd.options(), Value::Null);
        assert_eq!(hover_text(&json!({ "contents": 3 })), None);
    }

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
            symbol("add_one()", 4),
            symbol("util.add_one", 5),
            symbol("util.not_add_one", 6)
        ]);
        let lines: Vec<usize> = symbol_locations(&result, "add_one").iter().map(|l| l.line).collect();
        assert_eq!(lines, [2, 3, 4, 5]);
    }

    #[test]
    fn servers_are_chosen_by_file_type() {
        assert_eq!(Server::for_path("src/a.c"), Some(Server::Clangd));
        assert_eq!(Server::for_path("src/a.h"), Some(Server::Clangd));
        assert_eq!(Server::for_path("rust/src/lib.rs"), Some(Server::RustAnalyzer));
        assert_eq!(Server::for_path("tools/a.py"), Some(Server::Pyright));
        assert_eq!(Server::for_path("tools/a.pyi"), Some(Server::Pyright));
        assert_eq!(Server::for_path("cmd/main.go"), Some(Server::Gopls));
        assert_eq!(Server::for_path("README.md"), None);
        assert_eq!(Server::Pyright.language_id(Path::new("a.py")), "python");
        assert_eq!(Server::Gopls.language_id(Path::new("a.go")), "go");
        for (file, language) in [
            ("a.js", "javascript"),
            ("a.mjs", "javascript"),
            ("a.cjs", "javascript"),
            ("a.jsx", "javascriptreact"),
            ("a.ts", "typescript"),
            ("a.mts", "typescript"),
            ("a.cts", "typescript"),
            ("a.tsx", "typescriptreact"),
        ] {
            assert_eq!(Server::for_path(file), Some(Server::TypeScript), "{file}");
            assert_eq!(Server::TypeScript.language_id(Path::new(file)), language, "{file}");
        }
        assert_eq!(Server::Clangd.language_id(Path::new("a.h")), "c");
        assert_eq!(Server::Clangd.language_id(Path::new("a.cc")), "cpp");
    }
}
