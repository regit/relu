// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Eric Leblond

//! Finding identifiers in a line of code, and their definitions by text
//! search. This is the zero-setup fallback for when no language server
//! answers; it works on any commit since it greps the commit's own tree.

use std::collections::HashMap;

use git2::Oid;

use crate::git::Repo;

/// Words that are never worth looking up.
const KEYWORDS: &[&str] = &[
    "NULL", "TRUE", "FALSE", "None", "Some", "Self", "auto", "bool", "break", "case", "char", "class", "const",
    "continue", "crate", "def", "default", "define", "defined", "double", "elif", "else", "endif", "enum", "extern",
    "false", "float", "for", "goto", "ifdef", "ifndef", "impl", "import", "include", "inline", "int", "let", "long",
    "loop", "match", "mod", "mut", "pub", "ref", "return", "self", "short", "signed", "sizeof", "static", "str",
    "struct", "super", "switch", "true", "typedef", "union", "unsafe", "unsigned", "use", "void", "volatile", "where",
    "while",
];

/// The identifiers of a line of code, in order of appearance and without
/// duplicates, each with the byte offset of its first occurrence.
pub fn identifiers(text: &str) -> Vec<(String, usize)> {
    let is_word = |c: char| c.is_ascii_alphanumeric() || c == '_';
    let mut out: Vec<(String, usize)> = Vec::new();
    let mut start = None;
    for (i, c) in text.char_indices().chain([(text.len(), ' ')]) {
        match (start, is_word(c)) {
            (None, true) => start = Some(i),
            (Some(s), false) => {
                start = None;
                let word = &text[s..i];
                let named = word.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_');
                if named && word.len() >= 3 && !KEYWORDS.contains(&word) && !out.iter().any(|(w, _)| w == word) {
                    out.push((word.to_string(), s));
                }
            }
            _ => {}
        }
    }
    out
}

/// A place where a symbol is defined, with the source around it.
#[derive(Clone, Debug)]
pub struct Definition {
    /// Path relative to the repository, or absolute when outside of it.
    pub path: String,
    /// 0-based line of the definition.
    pub line: usize,
    /// Commit the content was read from; None for the files on disk.
    pub rev: Option<Oid>,
    /// 0-based line where `snippet` starts.
    pub start: usize,
    /// The definition with its leading comment.
    pub snippet: Vec<String>,
    /// A prototype or forward declaration rather than the definition itself.
    pub declaration: bool,
}

impl Definition {
    /// Describe line `line` of `content`: extract the snippet around it.
    pub fn at(path: String, rev: Option<Oid>, line: usize, content: &str) -> Self {
        let lines: Vec<&str> = content.lines().collect();
        let line = line.min(lines.len().saturating_sub(1));
        let (start, end) = snippet_range(&lines, line);
        let snippet: Vec<String> = lines[start..end].iter().map(|l| l.to_string()).collect();
        let declaration = lines.get(line).is_some_and(|l| is_declaration(l));
        Self { path, line, rev, start, snippet, declaration }
    }
}

fn is_declaration(line: &str) -> bool {
    let line = line.trim();
    line.ends_with(';') && !line.starts_with('#') && !line.contains('=') && !line.starts_with('}')
}

const MAX_COMMENT: usize = 40;
const MAX_BODY: usize = 60;

/// Lines to show for a definition at `line`: the comment block right above
/// it, then the item up to its closing brace (or its end when it has none).
fn snippet_range(lines: &[&str], line: usize) -> (usize, usize) {
    if lines.is_empty() {
        return (0, 0);
    }
    let is_comment = |l: &str| {
        let l = l.trim_start();
        l.starts_with("/*") || l.starts_with('*') || l.starts_with("//") || l.starts_with("#[")
    };
    let mut start = line;
    while start > 0 && line - start < MAX_COMMENT && is_comment(lines[start - 1]) {
        start -= 1;
    }
    let mut depth = 0i32;
    let mut opened = false;
    let mut end = line;
    for (i, l) in lines.iter().enumerate().skip(line).take(MAX_BODY) {
        end = i;
        for c in l.chars() {
            match c {
                '{' => {
                    depth += 1;
                    opened = true;
                }
                '}' => depth -= 1,
                _ => {}
            }
        }
        let trimmed = l.trim_end();
        let closed = opened && depth <= 0;
        // Without a body: a statement, or a macro until its last continued line.
        let ended = !opened
            && (trimmed.ends_with(';') || (lines[line].trim_start().starts_with('#') && !trimmed.ends_with('\\')));
        if closed || ended {
            break;
        }
    }
    (start, end + 1)
}

/// Regular expressions (POSIX extended) matching a definition of `name` in
/// C, Rust or Python.
fn patterns(name: &str) -> Vec<String> {
    let s = "[[:space:]]";
    let end = "([^A-Za-z0-9_]|$)";
    vec![
        // C function: something that looks like a type, from the first column.
        format!(r"^[A-Za-z_][A-Za-z0-9_ \t\*]*[ \t\*]{name}{s}*\("),
        format!(r"#{s}*define{s}+{name}{end}"),
        format!(r"(struct|enum|union){s}+{name}{s}*(\{{|\(|<|;|$)"),
        format!(r"^\}}{s}*{name}{s}*;"),
        format!(r"fn{s}+{name}{s}*(\(|<)"),
        format!(r"(const|static){s}+(mut{s}+)?{name}{s}*:"),
        format!(r"type{s}+{name}{s}*(=|<|;)"),
        format!(r"(trait|mod|macro_rules!){s}+{name}{end}"),
        format!(r"(def|class){s}+{name}{s}*(\(|:)"),
    ]
}

const MAX_RESULTS: usize = 12;

/// Look for definitions of `name` in the tree of commit `oid`. Definitions
/// come before declarations.
pub fn search(repo: &Repo, oid: Oid, name: &str) -> Vec<Definition> {
    if name.is_empty() || !name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
        return Vec::new();
    }
    let mut contents: HashMap<String, Option<String>> = HashMap::new();
    let mut found = Vec::new();
    for (path, line, text) in repo.grep(oid, &patterns(name)) {
        let code = text.trim_start();
        if code.starts_with('*') || code.starts_with("//") || code.starts_with("/*") {
            continue;
        }
        let content = contents.entry(path.clone()).or_insert_with(|| repo.file_at(oid, &path));
        if let Some(content) = content {
            found.push(Definition::at(path, Some(oid), line, content));
        }
        if found.len() == MAX_RESULTS {
            break;
        }
    }
    found.sort_by_key(|d| d.declaration);
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn identifiers_skip_keywords_numbers_and_duplicates() {
        let found = identifiers("    if (SCFoo(ctx, 42) == NULL) return SCFoo(my_var->x2, 0x1f);");
        let names: Vec<&str> = found.iter().map(|(n, _)| n.as_str()).collect();
        assert_eq!(names, ["SCFoo", "ctx", "my_var"]);
        assert_eq!(found[0].1, 8);
        assert!(identifiers("x = 1;").is_empty());
    }

    #[test]
    fn snippet_takes_the_comment_and_the_whole_body() {
        let src = "int other;\n\n/** Adds one.\n *  \\param v value */\nstatic int AddOne(int v)\n{\n    if (v) {\n        v++;\n    }\n    return v;\n}\n\nint next;\n";
        let d = Definition::at("a.c".into(), None, 4, src);
        assert_eq!((d.start, d.snippet.len(), d.declaration), (2, 9, false));
        assert_eq!(d.snippet[0], "/** Adds one.");
        assert_eq!(d.snippet.last().unwrap(), "}");
    }

    #[test]
    fn snippet_of_prototypes_and_macros_stops_at_their_end() {
        let src = "int AddOne(int v);\nint x;\n#define TWICE(a) \\\n    ((a) * 2)\nint y;\n";
        let proto = Definition::at("a.h".into(), None, 0, src);
        assert_eq!((proto.snippet.len(), proto.declaration), (1, true));
        let mac = Definition::at("a.h".into(), None, 2, src);
        assert_eq!((mac.snippet.len(), mac.declaration), (2, false));
    }

    #[test]
    fn search_finds_c_and_rust_definitions_in_a_commit() {
        use crate::git::tests::commit;
        let dir = tempfile::tempdir().unwrap();
        let git = git2::Repository::init(dir.path()).unwrap();
        let w = |name: &str, text: &str| std::fs::write(dir.path().join(name), text).unwrap();
        w("a.h", "int AddOne(int v);\n#define LIMIT 3\ntypedef struct Ctx_ {\n    int n;\n} Ctx;\n");
        w("a.c", "/* AddOne is documented here */\nint AddOne(int v)\n{\n    return AddOne(v) + LIMIT;\n}\n");
        w(
            "lib.rs",
            "pub fn add_one(v: u32) -> u32 {\n    v + 1\n}\npub struct Ctx {\n    n: u32,\n}\nconst LIMIT: u32 = 3;\n",
        );
        let oid = commit(&git, "code\n");
        let repo = Repo::open(dir.path()).unwrap();
        let places = |name: &str| -> Vec<(String, usize, bool)> {
            search(&repo, oid, name).into_iter().map(|d| (d.path, d.line, d.declaration)).collect()
        };

        // The definition first, then the prototype; the call and the comment are ignored.
        assert_eq!(places("AddOne"), [("a.c".into(), 1, false), ("a.h".into(), 0, true)]);
        assert_eq!(places("add_one"), [("lib.rs".into(), 0, false)]);
        assert_eq!(places("LIMIT"), [("a.h".into(), 1, false), ("lib.rs".into(), 6, false)]);
        assert_eq!(places("Ctx"), [("a.h".into(), 4, false), ("lib.rs".into(), 3, false)]);
        assert_eq!(places("Ctx_"), [("a.h".into(), 2, false)]);
        assert!(places("Missing").is_empty());
        assert_eq!(search(&repo, oid, "AddOne")[0].snippet[0], "/* AddOne is documented here */");
    }
}
