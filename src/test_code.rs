// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Eric Leblond

//! Telling the tests from the code they test: by the path of a file, and
//! inside the files of languages that keep both together. When in doubt the
//! code is taken as active, so that hiding tests never hides anything else.

use std::ops::RangeInclusive;
use std::path::Path;

/// Directories that hold tests and what they need.
const TEST_DIRS: &[&str] = &["test", "tests", "__tests__", "__mocks__", "__snapshots__", "testdata", "unittests"];
/// Languages where test classes are named `SomethingTest`.
const CAMEL_CASE: &[&str] = &["java", "kt", "scala", "groovy", "cs", "swift", "php"];
const SCRIPTS: &[&str] = &["js", "jsx", "mjs", "cjs", "ts", "tsx", "mts", "cts"];
/// Macros around the unit tests of C files.
const C_TEST_MACROS: &[&str] = &["UNITTESTS", "UNITTEST", "UNIT_TESTS", "UNIT_TEST"];

/// Whether the whole file at `path` is tests, going by its name.
pub fn is_test_path(path: &str) -> bool {
    let path = Path::new(path);
    let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("");
    let mut dirs = path.parent().into_iter().flat_map(Path::components).filter_map(|c| c.as_os_str().to_str());
    if dirs.any(|d| TEST_DIRS.contains(&d) || (d == "spec" && ext == "rb")) {
        return true;
    }
    let Some(stem) = path.file_stem().and_then(|s| s.to_str()) else {
        return false;
    };
    // test_app.py, app_test.go, app-tests.c, app.test.ts, tests.rs
    let is_test = |word: Option<&str>| matches!(word, Some("test" | "tests"));
    let mut words = stem.split(['_', '-', '.']);
    is_test(words.next())
        || is_test(words.next_back())
        || stem == "conftest"
        || (stem.ends_with(".spec") && SCRIPTS.contains(&ext))
        || (stem.ends_with("_spec") && ext == "rb")
        || (CAMEL_CASE.contains(&ext) && (stem.ends_with("Test") || stem.ends_with("Tests")))
}

/// The lines (from 1) of `content`, the file at `path`, that are tests in
/// the middle of other code.
pub fn test_ranges(path: &str, content: &str) -> Vec<RangeInclusive<u32>> {
    match Path::new(path).extension().and_then(|e| e.to_str()) {
        Some("rs") => rust_ranges(content),
        Some("c" | "h" | "cc" | "cpp" | "cxx" | "hpp") => c_ranges(content),
        _ => Vec::new(),
    }
}

/// What `#ifdef UNITTESTS` and the like enclose.
fn c_ranges(content: &str) -> Vec<RangeInclusive<u32>> {
    let mut out = Vec::new();
    // Where the tests started, and the conditionals open inside them.
    let mut open: Option<(u32, usize)> = None;
    for (line, no) in content.lines().zip(1..) {
        let Some(directive) = line.trim_start().strip_prefix('#').map(str::trim_start) else { continue };
        let mut words = directive
            .split("/*")
            .next()
            .unwrap_or("")
            .split(|c: char| !c.is_ascii_alphanumeric() && c != '_')
            .filter(|w| !w.is_empty() && *w != "defined");
        let name = words.next().unwrap_or("");
        match (&mut open, name) {
            (None, "if" | "ifdef") => {
                // Nothing else in the condition: with it, this may be more than tests.
                let tests = words.next().is_some_and(|w| C_TEST_MACROS.contains(&w)) && words.next().is_none();
                if tests && !directive.contains('!') {
                    open = Some((no, 0));
                }
            }
            (Some((_, depth)), "if" | "ifdef" | "ifndef") => *depth += 1,
            (Some((start, 0)), "endif") => {
                out.push(*start..=no);
                open = None;
            }
            (Some((start, 0)), "else" | "elif") => {
                out.push(*start..=no - 1);
                open = None;
            }
            (Some((_, depth)), "endif") => *depth -= 1,
            _ => {}
        }
    }
    out
}

/// Whether the attribute `#[attr]` is for something only tests have.
fn is_test_attribute(attr: &str) -> bool {
    let attr: String = attr.chars().filter(|c| !c.is_whitespace()).collect();
    let name = attr.split('(').next().unwrap_or("");
    // #[test], #[tokio::test(...)]
    attr == "cfg(test)" || attr.starts_with("cfg(all(test,") || name == "test" || name.ends_with("::test")
}

/// The items under `#[cfg(test)]` or `#[test]`.
fn rust_ranges(content: &str) -> Vec<RangeInclusive<u32>> {
    let tokens = rust_tokens(content);
    let mut out = Vec::new();
    // Only attributes of the file itself so far.
    let mut leading = true;
    let mut i = 0;
    while i < tokens.len() {
        let inner = tokens.get(i + 1).is_some_and(|t| t.1 == '!');
        let bracket = i + 1 + usize::from(inner);
        if tokens[i].1 != '#' || tokens.get(bracket).is_none_or(|t| t.1 != '[') {
            leading = false;
            i += 1;
            continue;
        }
        leading &= inner;
        let Some(close) = closing(&tokens, bracket) else { break };
        let attr: String = tokens[bracket + 1..close].iter().map(|t| t.1).collect();
        if !is_test_attribute(&attr) || (inner && !leading) {
            i = close + 1;
            continue;
        }
        if inner {
            out.push(1..=content.lines().count() as u32);
            return out;
        }
        let Some(end) = item_end(&tokens, close + 1) else { break };
        out.push(tokens[i].0..=tokens[end].0);
        i = end + 1;
    }
    out
}

/// The token closing the bracket at `open`.
fn closing(tokens: &[(u32, char)], open: usize) -> Option<usize> {
    let mut depth = 0;
    for (i, (_, c)) in tokens.iter().enumerate().skip(open) {
        match c {
            '(' | '[' | '{' => depth += 1,
            ')' | ']' | '}' => depth -= 1,
            _ => {}
        }
        if depth == 0 {
            return Some(i);
        }
    }
    None
}

/// The last token of the item starting at `from`: its closing brace, or the
/// semicolon or comma after it. None when the code makes no sense.
fn item_end(tokens: &[(u32, char)], from: usize) -> Option<usize> {
    let mut i = from;
    while let Some((line, c)) = tokens.get(i) {
        match c {
            '{' => {
                let end = closing(tokens, i)?;
                // use a::{b, c};
                return Some(if tokens.get(end + 1).is_some_and(|t| t.1 == ';') { end + 1 } else { end });
            }
            '(' | '[' => i = closing(tokens, i)?,
            ';' => return Some(i),
            // A field or a variant, unlike the comma inside `<A, B>`.
            ',' if tokens.get(i + 1).is_none_or(|t| t.0 != *line) => return Some(i),
            // The end of what the last field or variant is in.
            ')' | ']' | '}' => return i.checked_sub(1),
            _ => {}
        }
        i += 1;
    }
    None
}

/// The characters of Rust code with their lines, without blanks, comments,
/// strings and character literals: their brackets do not count.
fn rust_tokens(content: &str) -> Vec<(u32, char)> {
    let chars: Vec<char> = content.chars().collect();
    let at = |i: usize| chars.get(i).copied().unwrap_or('\0');
    let is_word = |c: char| c.is_alphanumeric() || c == '_';
    let mut out = Vec::new();
    let (mut i, mut line) = (0, 1);
    while i < chars.len() {
        let start = i;
        match at(i) {
            '/' if at(i + 1) == '/' => {
                while i < chars.len() && at(i) != '\n' {
                    i += 1;
                }
            }
            '/' if at(i + 1) == '*' => {
                let mut depth = 1;
                i += 2;
                while i < chars.len() && depth > 0 {
                    match (at(i), at(i + 1)) {
                        ('/', '*') => (depth, i) = (depth + 1, i + 2),
                        ('*', '/') => (depth, i) = (depth - 1, i + 2),
                        _ => i += 1,
                    }
                }
            }
            '"' => {
                i += 1;
                while i < chars.len() && at(i) != '"' {
                    i += if at(i) == '\\' { 2 } else { 1 };
                }
                i += 1;
            }
            '\'' if at(i + 1) == '\\' => {
                i += 3;
                while i < chars.len() && at(i) != '\'' {
                    i += 1;
                }
                i += 1;
            }
            '\'' if at(i + 2) == '\'' => i += 3,
            c if is_word(c) => {
                while is_word(at(i)) {
                    i += 1;
                }
                let hashes = (i..).take_while(|j| at(*j) == '#').count();
                let raw = matches!(chars[start..i], ['r'] | ['b' | 'c', 'r']) && at(i + hashes) == '"';
                if raw {
                    i += hashes + 1;
                    while i < chars.len() && !(at(i) == '"' && (1..=hashes).all(|h| at(i + h) == '#')) {
                        i += 1;
                    }
                    i += 1 + hashes;
                } else {
                    out.extend(chars[start..i].iter().map(|c| (line, *c)));
                }
            }
            c => {
                if !c.is_whitespace() {
                    out.push((line, c));
                }
                i += 1;
            }
        }
        i = i.min(chars.len());
        line += chars[start..i].iter().filter(|c| **c == '\n').count() as u32;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_files_are_known_by_their_path() {
        for path in [
            "tests/cli.rs",
            "src/app/tests.rs",
            "pkg/server_test.go",
            "test_app.py",
            "conftest.py",
            "src/tests/detect-http.c",
            "web/__tests__/app.js",
            "web/app.test.tsx",
            "web/app.spec.ts",
            "spec/models/user.rb",
            "src/UserServiceTest.java",
        ] {
            assert!(is_test_path(path), "{path}");
        }
        for path in [
            "src/app.rs",
            "src/latest.rs",
            "src/attestation.c",
            "src/contest_test_utils.py",
            "relu.spec",
            "docs/api-spec.yaml",
            "src/Latest.java",
            "spec/format.md",
        ] {
            assert!(!is_test_path(path), "{path}");
        }
    }

    #[test]
    fn rust_tests_are_found_among_the_code() {
        let code = r##"use a::b;
#[cfg(test)]
pub use a::{
    c,
};
struct S<'a> {
    x: &'a str,
    #[cfg(test)]
    seen: Vec<u8>,
    y: char,
}
#[cfg(any(test, feature = "x"))]
fn active() {}
// #[cfg(test)]
const T: &str = "#[cfg(test)]";
#[cfg(test)]
#[allow(dead_code)]
mod tests {
    const A: &str = r#"
}"}
"#;
    const B: [char; 3] = ['}', '\'', '"'];
    /* } /* } */ } */
    #[test]
    fn t() { assert_eq!("}\"}", "{"); }
}
fn after() {}
#[tokio::test(flavor = "x")]
async fn alone() {
}
"##;
        assert_eq!(test_ranges("a.rs", code), [2..=5, 8..=9, 16..=26, 28..=30]);
        assert_eq!(test_ranges("a.rs", "#![allow(x)]\n#![cfg(test)]\nfn a() {}\n").first(), Some(&(1..=3)));
        assert_eq!(test_ranges("a.rs", "fn a() {}\nmod t {\n#![cfg(test)]\n}\n"), []);
        assert_eq!(test_ranges("a.py", code), []);
        // Code cut short is active code.
        assert_eq!(test_ranges("a.rs", "#[cfg(test)]\nmod tests {\n"), []);
    }

    #[test]
    fn c_tests_are_what_the_macro_encloses() {
        let code = "int a;\n#ifdef UNITTESTS /* tests */\n#if X\nint t;\n#else\n#endif\n#endif /* UNITTESTS */\nint b;\n\
                    #if defined(UNITTESTS)\nint u;\n#else\nint c;\n#endif\n#ifndef UNITTESTS\nint d;\n#endif\n\
                    #if !defined(UNITTESTS)\nint e;\n#endif\n#if defined(UNITTESTS) || defined(FUZZ)\n#endif\n";
        assert_eq!(test_ranges("a.c", code), [2..=7, 9..=10]);
    }
}
