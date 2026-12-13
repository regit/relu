// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Eric Leblond

//! Builds what is sent to the assistant.

use crate::git::{CommitDetail, CommitDiff, LineKind};

/// Above this size the diff is not inlined; Claude reads it with `git show`.
const MAX_INLINE_DIFF: usize = 100_000;

pub const SYSTEM: &str = "You are helping a developer review git history, one commit at a time, \
from a terminal tool. Your working directory is the repository under review: read files and use \
git show, git log, git blame or git grep whenever the surrounding code helps you answer \
accurately. Never modify anything. Explain what the change does and why, point out anything a \
reviewer should check, and say so when you are unsure. Be direct and concise. Your answer is \
shown in a narrow text pane: use short paragraphs and simple lists, no tables, no headings.";

pub const SYSTEM_FIX: &str = "You are helping a developer review git history, one commit at a time, \
from a terminal tool, and they asked you to change the code. Your working directory is a checkout \
made for you alone: edit the files there to make the change. Keep the change to what was asked, \
in the style of the surrounding code. Do not commit and do not run commands that change git state: \
the tool commits your work itself. When you are done, sum up what you changed in a few lines. Your \
answer is shown in a narrow text pane: use short paragraphs and simple lists, no tables, no headings.";

/// The request to resolve the conflicts left in `files` by applying
/// `commit` (`subject`) on top of a fix made with `request`.
pub fn resolve(commit: &str, subject: &str, files: &[String], request: &str) -> String {
    format!(
        "A fix was just committed in your working directory, made for this request: {request}\n\n\
         The commits that came after it on the branch are being replayed on top of the fix, and \
         applying commit {commit} ({subject}) conflicts in: {}.\n\n\
         Resolve the conflicts by editing those files: keep what the fix does and what commit \
         {commit} intended, and remove every conflict marker. Use `git show {commit}` to see the \
         commit. Then explain briefly how you resolved each conflict.\n",
        files.join(", ")
    )
}

/// What a question is about.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Scope {
    /// The commit as a whole.
    Commit,
    /// Lines `start..=end` of the diff.
    Lines(usize, usize),
}

/// Human-readable location of a line range, e.g. `src/a.c:10-14`.
pub fn describe_lines(diff: &CommitDiff, start: usize, end: usize) -> String {
    let lines = &diff.lines[start..=end];
    let first = &lines[0];
    if lines.iter().any(|l| l.file != first.file) {
        return format!("{} lines across several files", lines.len());
    }
    let path = &diff.files[first.file].path;
    let code = || lines.iter().filter(|l| matches!(l.kind, LineKind::Add | LineKind::Del | LineKind::Context));
    let new: Vec<u32> = code().filter_map(|l| l.new_no).collect();
    let old: Vec<u32> = code().filter_map(|l| l.old_no).collect();
    match (new.first().zip(new.last()), old.first().zip(old.last())) {
        (Some((a, b)), _) if a == b => format!("{path}:{a}"),
        (Some((a, b)), _) => format!("{path}:{a}-{b}"),
        (None, Some((a, b))) => format!("{path}:{a}-{b} (removed lines, old numbering)"),
        (None, None) => path.clone(),
    }
}

/// The prompt for one question. `first` says whether this opens the
/// conversation about the commit, in which case the commit is introduced.
pub fn build(detail: &CommitDetail, diff: &CommitDiff, scope: Scope, question: &str, first: bool) -> String {
    let mut p = String::new();
    if first {
        p.push_str(&format!(
            "We are reviewing commit {} of this repository.\n\nAuthor: {}\nDate: {}\n\n{}\n\n",
            detail.sha, detail.author, detail.date, detail.message
        ));
        let patch = diff.patch_text();
        if scope == Scope::Commit && patch.len() <= MAX_INLINE_DIFF {
            p.push_str(&format!("Diff of the commit:\n\n```diff\n{patch}```\n\n"));
        } else {
            p.push_str(&format!("Run `git show {}` to read the full diff when you need it.\n\n", detail.short));
        }
    }
    if let Scope::Lines(start, end) = scope {
        p.push_str(&format!(
            "My question is about this part of the diff of commit {} ({}):\n\n```diff\n",
            detail.short,
            describe_lines(diff, start, end)
        ));
        // Give the hunk header for context when the selection starts inside a hunk.
        let line = &diff.lines[start];
        if let Some(h) = line.hunk.filter(|_| line.kind != LineKind::HunkHeader) {
            let header = diff.files[line.file].hunks[h].start;
            p.push_str(&diff.range_text(header, header + 1));
        }
        p.push_str(&diff.range_text(start, end + 1));
        p.push_str("```\n\n");
    }
    p.push_str(question);
    p.push('\n');
    p
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::git::tests::sample;

    #[test]
    fn first_commit_question_introduces_commit_and_diff() {
        let (_dir, repo, oid) = sample();
        let (detail, diff) = (repo.detail(oid).unwrap(), repo.diff(oid).unwrap());
        let p = build(&detail, &diff, Scope::Commit, "Explain.", true);
        assert!(p.starts_with(&format!("We are reviewing commit {}", detail.sha)));
        assert!(p.contains("second: change b\n\nBody text."));
        assert!(p.contains("```diff\ndiff --git a/a.c b/a.c\n"));
        assert!(p.contains("+long b;\n"));
        assert!(p.ends_with("```\n\nExplain.\n"));
    }

    #[test]
    fn follow_up_is_just_the_question() {
        let (_dir, repo, oid) = sample();
        let (detail, diff) = (repo.detail(oid).unwrap(), repo.diff(oid).unwrap());
        assert_eq!(build(&detail, &diff, Scope::Commit, "Why?", false), "Why?\n");
    }

    #[test]
    fn selection_carries_location_hunk_header_and_lines() {
        let (_dir, repo, oid) = sample();
        let (detail, diff) = (repo.detail(oid).unwrap(), repo.diff(oid).unwrap());
        let h = diff.files[0].hunks[0].start;
        // "-int b;" and "+long b;"
        let p = build(&detail, &diff, Scope::Lines(h + 2, h + 3), "Why long?", true);
        assert!(p.contains(&format!("Run `git show {}`", detail.short)));
        assert!(!p.contains("diff --git"));
        assert!(p.contains("(a.c:2):\n\n```diff\n@@ -1,3 +1,4 @@\n-int b;\n+long b;\n```\n\nWhy long?\n"));
        assert_eq!(describe_lines(&diff, h + 2, h + 2), "a.c:2-2 (removed lines, old numbering)");
        assert_eq!(describe_lines(&diff, h + 1, h + 4), "a.c:1-3");
        assert_eq!(
            describe_lines(&diff, 0, diff.lines.len() - 1),
            format!("{} lines across several files", diff.lines.len())
        );
    }
}
