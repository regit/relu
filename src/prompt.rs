// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Eric Leblond

//! Builds what is sent to the assistant.

use crate::git::{CommitDetail, CommitDiff, LineKind, Pending};
use crate::session::Turn;

/// Above this size the diff is not inlined; Claude reads it with `git show`.
const MAX_INLINE_DIFF: usize = 100_000;
/// Of a conversation handed over to another one, the end is kept up to this size.
const MAX_CONVERSATION: usize = 50_000;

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
the tool commits your work itself. If you cannot tell what is wanted, change nothing and ask: the \
user can reply. When you are done, sum up what you changed in a few lines. Your \
answer is shown in a narrow text pane: use short paragraphs and simple lists, no tables, no headings.";

/// `turns` as text, for a conversation that did not see them; empty when
/// there are none. The oldest are left out of a long one.
pub fn conversation(turns: &[Turn]) -> String {
    let mut kept = Vec::new();
    let mut size = 0;
    for turn in turns.iter().rev() {
        let text = format!("User: {}\n\nAssistant: {}\n\n", turn.question, turn.final_answer());
        size += text.len();
        if size > MAX_CONVERSATION && !kept.is_empty() {
            kept.push("(earlier exchanges left out)\n\n".into());
            break;
        }
        kept.push(text);
    }
    kept.reverse();
    kept.concat()
}

/// A request for a change, after the discussion of the commit it may refer to.
pub fn fix_request(request: &str, turns: &[Turn]) -> String {
    match conversation(turns).as_str() {
        "" => request.to_string(),
        said => format!(
            "This is what the user and you said about this commit so far. The request may refer to it.\n\n\
             <conversation>\n{said}</conversation>\n\nThe change to make now: {request}"
        ),
    }
}

/// A question, after the fixes `turns` that its conversation did not see.
pub fn after_fixes(question: &str, turns: &[Turn]) -> String {
    match conversation(turns).as_str() {
        "" => question.to_string(),
        said => format!(
            "Since your last answer the user asked for changes to the code, in a conversation apart:\n\n\
             <conversation>\n{said}</conversation>\n\n{question}"
        ),
    }
}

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

/// What the assistant knows of the commit when a question is asked.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Known {
    /// Nothing: this opens the conversation.
    Nothing,
    /// An earlier version of it: the changes were edited or the commit
    /// rewritten since.
    Outdated,
    Current,
}

/// The prompt for one question. The commit is introduced unless the
/// assistant knows it as it is.
pub fn build(detail: &CommitDetail, diff: &CommitDiff, scope: Scope, question: &str, known: Known) -> String {
    let mut p = String::new();
    if known != Known::Current {
        p.push_str(&match known {
            Known::Outdated => format!(
                "The code under review changed since your last answer: it is now commit {} of this repository, \
                 which replaces what we discussed. What was said before may no longer hold: check it against \
                 this version.",
                detail.sha
            ),
            _ => format!("We are reviewing commit {} of this repository.", detail.sha),
        });
        p.push_str(&format!("\n\nAuthor: {}\nDate: {}\n\n{}\n\n", detail.author, detail.date, detail.message));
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
        p.push_str(&excerpt(diff, start, end));
        p.push_str("```\n\n");
    }
    p.push_str(question);
    p.push('\n');
    p
}

/// Lines `start..=end` of the diff, after the header of their hunk for
/// context when they start inside one.
fn excerpt(diff: &CommitDiff, start: usize, end: usize) -> String {
    let mut p = String::new();
    let line = &diff.lines[start];
    if let Some(h) = line.hunk.filter(|_| line.kind != LineKind::HunkHeader) {
        let header = diff.files[line.file].hunks[h].start;
        p.push_str(&diff.range_text(header, header + 1));
    }
    p.push_str(&diff.range_text(start, end + 1));
    p
}

/// Asks for a review to hand to the session that works on the code.
pub const REVIEW: &str = "Write your review of this commit for the coding agent that works on this \
code, to be pasted in its session. It has not seen our conversation: include what we found so far that \
still holds, and what else you find. Keep only what calls for a change or an answer, the most important \
first. For each point give the file and line, what is wrong and why, and what you expect; say so when you \
are unsure. Do not explain what the commit does, and write nothing before or after the points. If there is \
nothing to raise, answer only: No comments.";

/// Whether the answer to `REVIEW` raises nothing.
pub fn nothing_raised(review: &str) -> bool {
    review.trim().trim_matches(['.', '*']).eq_ignore_ascii_case("no comments")
}

/// The review of `what` (see `subject`), for a session that knows nothing of relu.
pub fn review(what: &str, review: &str) -> String {
    format!("Review of {what}. Check each point against the code before acting on it.\n\n{review}\n")
}

/// The commit or the changes under review, as a session outside relu can find them.
pub fn subject(detail: &CommitDetail, pending: Option<Pending>) -> String {
    match pending {
        Some(Pending::Unstaged) => "the unstaged changes (`git diff`)".into(),
        Some(Pending::Staged) => "the staged changes (`git diff --cached`)".into(),
        None => format!("commit {} ({})", detail.short, detail.message.lines().next().unwrap_or_default()),
    }
}

/// A review comment to hand to a session that knows nothing of relu, but
/// works in the same repository: it says what the comment is about.
pub fn comment(
    detail: &CommitDetail,
    diff: &CommitDiff,
    pending: Option<Pending>,
    scope: Scope,
    comment: &str,
) -> String {
    let what = subject(detail, pending);
    match scope {
        Scope::Commit => format!("Review comment on {what}:\n\n{comment}\n"),
        Scope::Lines(start, end) => {
            // Later commits may have moved the lines.
            let numbering = if pending.is_none() { ", line numbers as of that commit" } else { "" };
            format!(
                "Review comment on {what}, at {}{numbering}:\n\n```diff\n{}```\n\n{comment}\n",
                describe_lines(diff, start, end),
                excerpt(diff, start, end)
            )
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::git::tests::sample;

    #[test]
    fn first_commit_question_introduces_commit_and_diff() {
        let (_dir, repo, oid) = sample();
        let (detail, diff) = (repo.detail(oid).unwrap(), repo.diff(oid).unwrap());
        let p = build(&detail, &diff, Scope::Commit, "Explain.", Known::Nothing);
        assert!(p.starts_with(&format!("We are reviewing commit {}", detail.sha)));
        assert!(p.contains("second: change b\n\nBody text."));
        assert!(p.contains("```diff\ndiff --git a/a.c b/a.c\n"));
        assert!(p.contains("+long b;\n"));
        assert!(p.ends_with("```\n\nExplain.\n"));
    }

    #[test]
    fn a_long_conversation_loses_its_beginning() {
        let turn = |q: &str, answer: String| Turn { question: q.into(), answer, ..Turn::default() };
        assert_eq!(fix_request("Do it", &[]), "Do it");
        let turns = [turn("first", "x".repeat(40_000)), turn("second", "y".repeat(40_000)), turn("third", "z".into())];
        let said = conversation(&turns);
        assert!(said.starts_with("(earlier exchanges left out)\n\nUser: second\n"), "{}", &said[..80]);
        assert!(said.ends_with("User: third\n\nAssistant: z\n\n"));
        // The last exchange is there whatever its size.
        assert!(conversation(&[turn("big", "x".repeat(60_000))]).starts_with("User: big"));
    }

    #[test]
    fn follow_up_is_just_the_question() {
        let (_dir, repo, oid) = sample();
        let (detail, diff) = (repo.detail(oid).unwrap(), repo.diff(oid).unwrap());
        assert_eq!(build(&detail, &diff, Scope::Commit, "Why?", Known::Current), "Why?\n");
        // Unless what it follows up on is not what is reviewed any more.
        let p = build(&detail, &diff, Scope::Commit, "Why?", Known::Outdated);
        assert!(p.starts_with("The code under review changed") && p.contains(&detail.sha), "{p}");
        assert!(p.contains("+long b;\n") && p.ends_with("Why?\n"), "{p}");
    }

    #[test]
    fn a_comment_says_what_it_is_about() {
        let (_dir, repo, oid) = sample();
        let (detail, diff) = (repo.detail(oid).unwrap(), repo.diff(oid).unwrap());
        let short = &detail.short;
        assert_eq!(
            comment(&detail, &diff, None, Scope::Commit, "Split it."),
            format!("Review comment on commit {short} (second: change b):\n\nSplit it.\n")
        );
        let h = diff.files[0].hunks[0].start;
        let lines = Scope::Lines(h + 2, h + 3);
        assert_eq!(
            comment(&detail, &diff, None, lines, "Why long?"),
            format!(
                "Review comment on commit {short} (second: change b), at a.c:2, line numbers as of that commit:\n\n\
                 ```diff\n@@ -1,3 +1,4 @@\n-int b;\n+long b;\n```\n\nWhy long?\n"
            )
        );
        // The identifier relu gives to uncommitted changes means nothing outside.
        let p = comment(&detail, &diff, Some(Pending::Unstaged), lines, "Why long?");
        assert!(p.starts_with("Review comment on the unstaged changes (`git diff`), at a.c:2:\n"), "{p}");
        assert!(!p.contains(short.as_str()));
    }

    #[test]
    fn selection_carries_location_hunk_header_and_lines() {
        let (_dir, repo, oid) = sample();
        let (detail, diff) = (repo.detail(oid).unwrap(), repo.diff(oid).unwrap());
        let h = diff.files[0].hunks[0].start;
        // "-int b;" and "+long b;"
        let p = build(&detail, &diff, Scope::Lines(h + 2, h + 3), "Why long?", Known::Nothing);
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
