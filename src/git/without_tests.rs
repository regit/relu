// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Eric Leblond

//! The diff of a commit without its changes to tests.

use std::ops::RangeInclusive;

use git2::Oid;

use super::{CommitDiff, DiffLine, FileDiff, Hunk, LineKind, Repo, Span};
use crate::test_code::{is_test_path, test_ranges};

/// The lines of the two versions of a file that are tests.
struct Tests {
    old: Vec<RangeInclusive<u32>>,
    new: Vec<RangeInclusive<u32>>,
}

impl Tests {
    fn has(&self, line: &DiffLine) -> bool {
        let within = |ranges: &[RangeInclusive<u32>], no: Option<u32>| {
            no.is_some_and(|no| ranges.iter().any(|r| r.contains(&no)))
        };
        // Context is judged as it is now.
        within(&self.new, line.new_no) || (line.new_no.is_none() && within(&self.old, line.old_no))
    }
}

/// Consecutive lines of a hunk that are all tests, or all not.
struct Piece<'a> {
    tests: bool,
    lines: Vec<&'a DiffLine>,
    old: Span,
    new: Span,
}

impl Piece<'_> {
    /// Whether it changes something: next to tests taken out, the blank line
    /// that set them apart does not count.
    fn matters(&self, cut: bool) -> bool {
        let changes = |l: &&&DiffLine| matches!(l.kind, LineKind::Add | LineKind::Del);
        self.lines.iter().filter(changes).any(|l| !cut || !l.text.trim().is_empty())
    }
}

fn pieces<'a>(lines: &'a [DiffLine], hunk: &Hunk, tests: &Tests) -> Vec<Piece<'a>> {
    let mut out: Vec<Piece> = Vec::new();
    let (mut old, mut new) = (hunk.old.start, hunk.new.start);
    for line in &lines[hunk.start + 1..hunk.end] {
        let is_test = match (line.kind, out.last()) {
            // "No newline at end of file" goes with the line before it.
            (LineKind::Meta, Some(last)) => last.tests,
            _ => tests.has(line),
        };
        if out.last().is_none_or(|p| p.tests != is_test) {
            let (old, new) = (Span { start: old, len: 0 }, Span { start: new, len: 0 });
            out.push(Piece { tests: is_test, lines: Vec::new(), old, new });
        }
        let piece = out.last_mut().expect("one was just added");
        piece.lines.push(line);
        if matches!(line.kind, LineKind::Del | LineKind::Context) {
            piece.old.len += 1;
            old += 1;
        }
        if matches!(line.kind, LineKind::Add | LineKind::Context) {
            piece.new.len += 1;
            new += 1;
        }
    }
    out
}

impl Repo {
    /// `diff`, the diff of commit `oid` as `Repo::diff` gives it, without
    /// the test files and the tests inside other files.
    pub fn without_tests(&self, oid: Oid, diff: &CommitDiff) -> CommitDiff {
        let mut out = CommitDiff::default();
        for file in diff.files.iter().filter(|f| !is_test_path(&f.path)) {
            let ranges = |path: &str, content: Option<String>| content.map_or(Vec::new(), |c| test_ranges(path, &c));
            let tests = Tests {
                old: ranges(&file.old_path, self.file_before(oid, &file.old_path)),
                new: ranges(&file.path, self.file_at(oid, &file.path)),
            };
            out.push_without(diff, file, &tests);
        }
        out
    }
}

impl CommitDiff {
    /// Append `file` of `diff`, leaving `tests` out: a hunk is cut where they
    /// are. The file is left out too if nothing else changed in it.
    fn push_without(&mut self, diff: &CommitDiff, file: &FileDiff, tests: &Tests) {
        let (index, start) = (self.files.len(), self.lines.len());
        let headers = file.hunks.first().map(|h| h.start).unwrap_or_else(|| {
            let len = diff.lines[file.start..].iter().take_while(|l| l.file == diff.lines[file.start].file).count();
            file.start + len
        });
        self.lines.extend(diff.lines[file.start..headers].iter().map(|l| DiffLine { file: index, ..l.clone() }));
        self.files.push(FileDiff {
            start,
            hunks: Vec::new(),
            hidden: Vec::new(),
            added: 0,
            deleted: 0,
            ..file.clone()
        });
        for hunk in &file.hunks {
            let pieces = pieces(&diff.lines, hunk, tests);
            let cut = pieces.iter().any(|p| p.tests);
            for (i, piece) in pieces.into_iter().enumerate() {
                if piece.tests || !piece.matters(cut) {
                    self.files[index].hidden.push((piece.old, piece.new));
                    continue;
                }
                let (at, h) = (self.lines.len(), self.files[index].hunks.len());
                let header = &diff.lines[hunk.start];
                // The enclosing function is that of the start of the hunk.
                let text = if i == 0 { header.text.clone() } else { "@@ @@".into() };
                self.lines.push(DiffLine { text, file: index, hunk: Some(h), ..header.clone() });
                self.lines.extend(piece.lines.iter().map(|l| DiffLine { file: index, hunk: Some(h), ..(*l).clone() }));
                let count = |kind| piece.lines.iter().filter(|l| l.kind == kind).count();
                let end = self.lines.len();
                let file = &mut self.files[index];
                file.added += count(LineKind::Add);
                file.deleted += count(LineKind::Del);
                file.hunks.push(Hunk {
                    start: at,
                    end,
                    old: piece.old,
                    new: piece.new,
                    added_above: 0,
                    added_below: 0,
                });
                if cut {
                    self.rewrite_header(index, h);
                }
            }
        }
        // A file added, renamed or without text to compare still is a change.
        if file.status == 'M' && !file.hunks.is_empty() && self.files[index].hunks.is_empty() {
            self.files.pop();
            self.lines.truncate(start);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::Toward;
    use super::super::tests::commit;
    use super::*;
    use std::fs;

    fn texts(diff: &CommitDiff) -> Vec<String> {
        diff.lines.iter().filter(|l| l.kind != LineKind::FileHeader).map(DiffLine::patch_text).collect()
    }

    #[test]
    fn hunks_are_cut_around_the_tests() {
        let dir = tempfile::tempdir().unwrap();
        let git = git2::Repository::init(dir.path()).unwrap();
        let write = |name: &str, text: &str| fs::write(dir.path().join(name), text).unwrap();
        write("a.rs", "fn a() {}\n#[cfg(test)]\nmod t {\n}\nfn z() {}\n");
        write("only.rs", "fn a() {}\n");
        write("test_x.py", "a\n");
        write("z.txt", "a\n");
        commit(&git, "first\n");
        write("a.rs", "fn b() {}\n#[cfg(test)]\nmod t {\n    fn t() {}\n}\nfn y() {}\nfn z() {}\n");
        write("only.rs", "fn a() {}\n\n#[cfg(test)]\nmod t {}\n");
        write("test_x.py", "b\n");
        write("z.txt", "b\n");
        let oid = commit(&git, "second\n");
        let repo = Repo::open(dir.path()).unwrap();
        let whole = repo.diff(oid).unwrap();
        let mut diff = repo.without_tests(oid, &whole);

        let files: Vec<_> = diff.files.iter().map(|f| (f.path.as_str(), f.added, f.deleted)).collect();
        assert_eq!(files, [("a.rs", 2, 1), ("z.txt", 1, 1)]);
        assert_eq!(
            texts(&diff),
            [
                "@@ -1,1 +1,1 @@",
                "-fn a() {}",
                "+fn b() {}",
                "@@ -5,1 +6,2 @@",
                "+fn y() {}",
                " fn z() {}",
                "@@ -1 +1 @@",
                "-a",
                "+b"
            ]
        );
        // Every index holds, as the UI relies on them.
        for (f, file) in diff.files.iter().enumerate() {
            assert_eq!(diff.lines[file.start].kind, LineKind::FileHeader);
            for (h, hunk) in file.hunks.iter().enumerate() {
                assert_eq!(diff.lines[hunk.start].kind, LineKind::HunkHeader);
                assert!(diff.lines[hunk.start..hunk.end].iter().all(|l| (l.file, l.hunk) == (f, Some(h))));
            }
        }
        // Widening a hunk does not show changed tests as if they were context.
        let content = repo.file_at(oid, "a.rs").unwrap();
        assert_eq!(diff.expand(0, 0, Toward::Below, 10, &content, false), None);
        assert_eq!(diff.expand(0, 1, Toward::Above, 10, &content, false), None);
    }

    #[test]
    fn a_diff_without_tests_is_unchanged() {
        let (_dir, repo, oid) = super::super::tests::sample();
        let whole = repo.diff(oid).unwrap();
        assert_eq!(repo.without_tests(oid, &whole).patch_text(), whole.patch_text());
    }

    #[test]
    fn tests_removed_from_a_renamed_file_are_hidden() {
        let dir = tempfile::tempdir().unwrap();
        let git = git2::Repository::init(dir.path()).unwrap();
        let code: String = (0..30).map(|i| format!("fn f{i}() {{}}\n")).collect();
        fs::write(dir.path().join("a.rs"), format!("{code}#[cfg(test)]\nmod t {{}}\n")).unwrap();
        commit(&git, "first\n");
        fs::remove_file(dir.path().join("a.rs")).unwrap();
        fs::write(dir.path().join("b.rs"), code).unwrap();
        // `commit` only adds files.
        git.index().unwrap().remove_path(std::path::Path::new("a.rs")).unwrap();
        let mut index = git.index().unwrap();
        index.remove_path(std::path::Path::new("a.rs")).ok();
        index.write().unwrap();
        let oid = commit(&git, "second\n");
        let repo = Repo::open(dir.path()).unwrap();
        let whole = repo.diff(oid).unwrap();
        assert_eq!((whole.files.len(), whole.files[0].status, whole.files[0].deleted), (1, 'R', 2));
        let diff = repo.without_tests(oid, &whole);
        assert_eq!((diff.files.len(), diff.files[0].deleted, diff.files[0].hunks.len()), (1, 0, 0));
    }
}
