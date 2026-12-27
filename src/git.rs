// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Eric Leblond

//! Read-only access to the repository under review: commit list, commit
//! details and a flat, line-addressable diff model.

use std::collections::HashMap;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context, Result, bail};
use git2::{DiffFindOptions, DiffFormat, Oid, Repository};

mod changes;
mod rewrite;
mod without_tests;
pub use changes::Pending;
#[cfg(test)]
pub(crate) use rewrite::tests as rewrite_tests;
pub use rewrite::{Picked, Worktree};

pub struct Repo {
    repo: Repository,
    workdir: PathBuf,
}

#[derive(Clone, Debug)]
pub struct CommitInfo {
    pub short: String,
    pub summary: String,
    pub date: String,
}

#[derive(Clone, Debug)]
pub struct CommitDetail {
    pub sha: String,
    pub short: String,
    /// `Name <email>`
    pub author: String,
    pub date: String,
    pub message: String,
}

/// What kind of ref points at a commit. Ordered as they are displayed.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum RefKind {
    /// The checked-out branch, or `HEAD` itself when detached.
    Head,
    Branch,
    Tag,
    Remote,
    /// Not a ref on this commit: the commit where the history on screen
    /// forked from the named mainline branch.
    Base,
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct RefLabel {
    pub kind: RefKind,
    pub name: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LineKind {
    FileHeader,
    HunkHeader,
    Context,
    Add,
    Del,
    Meta,
}

#[derive(Clone, Debug)]
pub struct DiffLine {
    pub kind: LineKind,
    pub text: String,
    /// Index into `CommitDiff::files`.
    pub file: usize,
    /// Index into the file's `hunks`, when the line belongs to one.
    pub hunk: Option<usize>,
    pub old_no: Option<u32>,
    pub new_no: Option<u32>,
}

impl DiffLine {
    /// The line as it appears in a unified diff.
    pub fn patch_text(&self) -> String {
        match self.kind {
            LineKind::Add => format!("+{}", self.text),
            LineKind::Del => format!("-{}", self.text),
            LineKind::Context => format!(" {}", self.text),
            _ => self.text.clone(),
        }
    }
}

#[derive(Clone, Debug)]
pub struct Hunk {
    /// Index of the hunk header in `CommitDiff::lines`.
    pub start: usize,
    /// One past the last line of the hunk.
    pub end: usize,
    /// Lines of the old file the hunk covers.
    pub old: Span,
    /// Lines of the new file the hunk covers.
    pub new: Span,
    /// Context lines added by `CommitDiff::expand` above the hunk.
    pub added_above: u32,
    /// Context lines added by `CommitDiff::expand` below the hunk.
    pub added_below: u32,
}

impl Hunk {
    fn added_mut(&mut self, toward: Toward) -> &mut u32 {
        match toward {
            Toward::Above => &mut self.added_above,
            Toward::Below => &mut self.added_below,
        }
    }

    /// The end of the hunk nearer to diff line `line`: the header and the
    /// first half are its top, the second half its bottom.
    pub fn nearer_end(&self, line: usize) -> Toward {
        if line < (self.start + self.end) / 2 { Toward::Above } else { Toward::Below }
    }
}

/// A run of lines in one version of a file: `start` is 1-based, and an
/// empty run sits before line `start`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Span {
    pub start: u32,
    pub len: u32,
}

impl Span {
    /// From the numbers of a hunk header, where an empty run is given by the
    /// line before it.
    fn from_header(start: u32, len: u32) -> Self {
        Self { start: if len == 0 { start + 1 } else { start }, len }
    }

    fn header(self) -> String {
        let start = if self.len == 0 { self.start - 1 } else { self.start };
        format!("{start},{}", self.len)
    }

    fn end(self) -> u32 {
        self.start + self.len
    }
}

/// Which way to widen a hunk.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Toward {
    Above,
    Below,
}

#[derive(Clone, Debug)]
pub struct FileDiff {
    pub path: String,
    /// Where the file was before, `path` unless it was renamed.
    pub old_path: String,
    /// Single-letter status as in `git show --name-status`.
    pub status: char,
    /// Index of the first header line in `CommitDiff::lines`.
    pub start: usize,
    pub hunks: Vec<Hunk>,
    /// Lines of the old and the new file in changes left out of the diff.
    pub hidden: Vec<(Span, Span)>,
    pub added: usize,
    pub deleted: usize,
}

/// A commit's diff against its first parent, flattened into lines so that the
/// UI can address, scroll and select by line index.
#[derive(Clone, Debug, Default)]
pub struct CommitDiff {
    pub files: Vec<FileDiff>,
    pub lines: Vec<DiffLine>,
}

impl CommitDiff {
    /// The whole diff as unified patch text.
    pub fn patch_text(&self) -> String {
        self.range_text(0, self.lines.len())
    }

    /// Add up to `count` lines of context to hunk `h` of file `f`, above or
    /// below it, taken from `content`: the file as it is in the new version,
    /// or in the old one when `old` is set (a deleted file). The hunk does
    /// not grow past the file's ends nor into its neighbours. Returns where
    /// the lines were inserted in `lines` and how many, None if none were.
    pub fn expand(
        &mut self,
        f: usize,
        h: usize,
        toward: Toward,
        count: u32,
        content: &str,
        old: bool,
    ) -> Option<(usize, usize)> {
        let file = &self.files[f];
        let side = |hunk: &Hunk| if old { hunk.old } else { hunk.new };
        let hunk = &file.hunks[h];
        let this = side(hunk);
        // Nor into changes left out, which are not context.
        let hidden = file.hidden.iter().map(|(o, n)| if old { *o } else { *n });
        // Line numbers to read, in the version given, and where they go.
        let (from, to, at) = match toward {
            Toward::Above => {
                let floor = h.checked_sub(1).map_or(1, |p| side(&file.hunks[p]).end());
                let floor = hidden.map(Span::end).filter(|end| *end <= this.start).fold(floor, u32::max);
                (this.start.saturating_sub(count).max(floor), this.start, hunk.start + 1)
            }
            Toward::Below => {
                let lines = content.lines().count() as u32;
                let ceiling = file.hunks.get(h + 1).map_or(lines + 1, |n| side(n).start);
                let ceiling = hidden.map(|s| s.start).filter(|s| *s >= this.end()).fold(ceiling, u32::min);
                (this.end(), (this.end() + count).min(ceiling), hunk.end)
            }
        };
        if from >= to {
            return None;
        }
        let k = (to - from) as usize;
        // Context lines are the same in both versions, at a fixed offset
        // from each other on either side of the hunk.
        let (o, n) = (hunk.old, hunk.new);
        let (o_at, n_at) = match toward {
            Toward::Above => (i64::from(o.start), i64::from(n.start)),
            Toward::Below => (i64::from(o.end()), i64::from(n.end())),
        };
        let shift = if old { n_at - o_at } else { o_at - n_at };
        let other = |no: u32| u32::try_from(i64::from(no) + shift).ok();
        let added: Vec<DiffLine> = content
            .lines()
            .skip(from as usize - 1)
            .take(k)
            .zip(from..)
            .map(|(text, no)| DiffLine {
                kind: LineKind::Context,
                text: text.to_string(),
                file: f,
                hunk: Some(h),
                old_no: if old { Some(no) } else { other(no) },
                new_no: if old { other(no) } else { Some(no) },
            })
            .collect();
        if added.len() != k {
            return None;
        }
        self.lines.splice(at..at, added);
        self.shift_from(at, k as isize);
        let hunk = &mut self.files[f].hunks[h];
        for span in [&mut hunk.old, &mut hunk.new] {
            if toward == Toward::Above {
                span.start -= k as u32;
            }
            span.len += k as u32;
        }
        *hunk.added_mut(toward) += k as u32;
        self.rewrite_header(f, h);
        Some((at, k))
    }

    /// Take back up to `count` of the context lines `expand` added to hunk
    /// `h` of file `f` on one side. Returns where the lines were removed
    /// from in `lines` and how many, None if there were none.
    pub fn shrink(&mut self, f: usize, h: usize, toward: Toward, count: u32) -> Option<(usize, usize)> {
        let hunk = &mut self.files[f].hunks[h];
        let k = (*hunk.added_mut(toward)).min(count);
        if k == 0 {
            return None;
        }
        *hunk.added_mut(toward) -= k;
        for span in [&mut hunk.old, &mut hunk.new] {
            if toward == Toward::Above {
                span.start += k;
            }
            span.len -= k;
        }
        let k = k as usize;
        let at = match toward {
            Toward::Above => hunk.start + 1,
            Toward::Below => hunk.end - k,
        };
        self.lines.drain(at..at + k);
        self.shift_from(at + k, -(k as isize));
        self.rewrite_header(f, h);
        Some((at, k))
    }

    /// Move every line index at or past `at` by `by`, after lines were
    /// inserted or removed there.
    fn shift_from(&mut self, at: usize, by: isize) {
        let shift = |i: &mut usize| {
            if *i >= at {
                *i = i.saturating_add_signed(by);
            }
        };
        for file in &mut self.files {
            shift(&mut file.start);
            for hunk in &mut file.hunks {
                shift(&mut hunk.start);
                shift(&mut hunk.end);
            }
        }
    }

    /// Make the header of hunk `h` of file `f` give its current ranges,
    /// keeping what follows them: the enclosing function, if any.
    fn rewrite_header(&mut self, f: usize, h: usize) {
        let hunk = &self.files[f].hunks[h];
        let (old, new) = (hunk.old.header(), hunk.new.header());
        let header = &mut self.lines[hunk.start].text;
        let tail = header.get(2..).and_then(|t| t.find("@@")).map_or(String::new(), |i| header[i + 4..].to_string());
        *header = format!("@@ -{old} +{new} @@{tail}");
    }

    /// Whether hunk `h` of file `f` ends, on that side, where changes were
    /// left out of the diff.
    pub fn beside_hidden(&self, f: usize, h: usize, toward: Toward) -> bool {
        let file = &self.files[f];
        let this = file.hunks[h].new;
        file.hidden.iter().any(|(_, hidden)| match toward {
            Toward::Above => hidden.end() == this.start,
            Toward::Below => hidden.start == this.end(),
        })
    }

    /// Where line `i` of `other`, a diff of the same commit, is in this one.
    /// Only for lines of code, which their numbers identify.
    pub fn same_line(&self, other: &CommitDiff, i: usize) -> Option<usize> {
        let line = other.lines.get(i).filter(|l| l.old_no.or(l.new_no).is_some())?;
        let path = &other.files[line.file].path;
        let key = |l: &DiffLine| (l.kind, l.old_no, l.new_no);
        self.lines.iter().position(|l| key(l) == key(line) && self.files[l.file].path == *path)
    }

    /// The line of this diff nearest to line `i` of `other`, a diff of the
    /// same commit: the same one, else one of the same file, else the start
    /// of the next file.
    pub fn nearest_line(&self, other: &CommitDiff, i: usize) -> usize {
        // The header of a hunk is where its first line is.
        let i = i + usize::from(other.lines.get(i).is_some_and(|l| l.kind == LineKind::HunkHeader));
        let Some(line) = other.lines.get(i) else { return 0 };
        if let Some(same) = self.same_line(other, i) {
            return same;
        }
        // Files are in the order of their paths.
        let path = &other.files[line.file].path;
        let Some(file) = self.files.iter().position(|f| f.path >= *path) else {
            return self.lines.len().saturating_sub(1);
        };
        let start = self.files[file].start;
        let no = |l: &DiffLine| l.new_no.or(l.old_no);
        if self.files[file].path != *path || no(line).is_none() {
            return start;
        }
        let end = self.files.get(file + 1).map_or(self.lines.len(), |f| f.start);
        (start..end).find(|j| no(&self.lines[*j]) >= no(line)).unwrap_or(end - 1)
    }

    /// Patch text of lines `start..end`.
    pub fn range_text(&self, start: usize, end: usize) -> String {
        let mut out = String::new();
        for l in &self.lines[start.min(self.lines.len())..end.min(self.lines.len())] {
            out.push_str(&l.patch_text());
            out.push('\n');
        }
        out
    }
}

impl Repo {
    pub fn open(path: &Path) -> Result<Self> {
        let repo =
            Repository::discover(path).with_context(|| format!("no git repository found at {}", path.display()))?;
        let workdir = repo.workdir().unwrap_or_else(|| repo.path()).to_path_buf();
        Ok(Self { repo, workdir })
    }

    pub fn workdir(&self) -> &Path {
        &self.workdir
    }

    /// Cheap digest of HEAD and every ref: it changes when commits arrive or
    /// branches move, which tells when the commit list must be rebuilt.
    pub fn refs_fingerprint(&self) -> u64 {
        let mut h = DefaultHasher::new();
        if let Ok(head) = self.repo.head() {
            head.target().map(|o| o.as_bytes().to_vec()).hash(&mut h);
            // Switching to another branch at the same commit counts too.
            head.name_bytes().hash(&mut h);
        }
        if let Ok(refs) = self.repo.references() {
            for r in refs.flatten() {
                r.name_bytes().hash(&mut h);
                r.target().map(|o| o.as_bytes().to_vec()).hash(&mut h);
            }
        }
        h.finish()
    }

    /// The checked-out branch, or `detached at <commit>`.
    pub fn head_name(&self) -> String {
        let Ok(head) = self.repo.head() else { return "no commit yet".into() };
        match (head.is_branch(), head.shorthand().ok(), head.target()) {
            (true, Some(name), _) => name.to_string(),
            (_, _, Some(oid)) => format!("detached at {}", &oid.to_string()[..7]),
            _ => "HEAD".into(),
        }
    }

    /// Branches, tags and HEAD, by the commit they point at.
    pub fn ref_labels(&self) -> HashMap<Oid, Vec<RefLabel>> {
        let mut labels: HashMap<Oid, Vec<RefLabel>> = HashMap::new();
        let head = self.repo.head().ok();
        let current = head.as_ref().map(|h| h.name_bytes().to_vec());
        if self.repo.head_detached().unwrap_or(false)
            && let Some(commit) = head.as_ref().and_then(|h| h.peel_to_commit().ok())
        {
            labels.entry(commit.id()).or_default().push(RefLabel { kind: RefKind::Head, name: "HEAD".into() });
        }
        for r in self.repo.references().into_iter().flatten().flatten() {
            let full = String::from_utf8_lossy(r.name_bytes()).into_owned();
            let (kind, name) = if let Some(name) = full.strip_prefix("refs/heads/") {
                let checked_out = current.as_deref() == Some(r.name_bytes());
                (if checked_out { RefKind::Head } else { RefKind::Branch }, name)
            } else if let Some(name) = full.strip_prefix("refs/tags/") {
                (RefKind::Tag, name)
            } else if let Some(name) = full.strip_prefix("refs/remotes/").filter(|n| !n.ends_with("/HEAD")) {
                (RefKind::Remote, name)
            } else {
                continue;
            };
            // Annotated tags are followed to the commit they tag.
            if let Ok(commit) = r.peel_to_commit() {
                labels.entry(commit.id()).or_default().push(RefLabel { kind, name: name.to_string() });
            }
        }
        labels.values_mut().for_each(|l| l.sort());
        labels
    }

    /// The mainline branches the history ending at `tip` may have forked
    /// from: the default branch of each remote, branches named main or
    /// master, and the upstream of the checked-out branch. For each one
    /// that does not contain `tip`: where they forked, where the branch is
    /// now, and its short name.
    fn mainline_forks(&self, tip: Oid) -> Vec<(Oid, Oid, String)> {
        let mut candidates = vec!["refs/heads/main".to_string(), "refs/heads/master".to_string()];
        for remote in
            self.repo.remotes().iter().flat_map(|r| r.iter().flatten().map(str::to_string).collect::<Vec<_>>())
        {
            for branch in ["HEAD", "main", "master"] {
                candidates.push(format!("refs/remotes/{remote}/{branch}"));
            }
        }
        let upstream =
            self.repo.head().ok().filter(|h| h.is_branch()).and_then(|h| git2::Branch::wrap(h).upstream().ok());
        candidates.extend(upstream.map(|u| String::from_utf8_lossy(u.get().name_bytes()).into_owned()));

        let mut forks = Vec::new();
        for candidate in candidates {
            // `origin/HEAD` is symbolic: name the branch it stands for.
            let Some(r) = self.repo.find_reference(&candidate).ok().and_then(|r| r.resolve().ok()) else {
                continue;
            };
            let Ok(commit) = r.peel_to_commit() else { continue };
            let Ok(base) = self.repo.merge_base(tip, commit.id()) else { continue };
            // A branch that contains the whole history on screen says nothing.
            if base == tip {
                continue;
            }
            let full = String::from_utf8_lossy(r.name_bytes()).into_owned();
            let name =
                full.strip_prefix("refs/remotes/").or(full.strip_prefix("refs/heads/")).unwrap_or(&full).to_string();
            forks.push((base, commit.id(), name));
        }
        forks
    }

    /// Where the history ending at `tip` forked from the mainline branches,
    /// whether they moved on since or not.
    pub fn fork_points(&self, tip: Oid) -> Vec<Oid> {
        let mut points: Vec<Oid> = self.mainline_forks(tip).into_iter().map(|(base, _, _)| base).collect();
        points.sort();
        points.dedup();
        points
    }

    /// Where the history ending at `tip` forked from the mainline branches
    /// it has diverged from. Returns one label per fork commit, naming the
    /// branches concerned.
    pub fn base_labels(&self, tip: Oid) -> HashMap<Oid, RefLabel> {
        let mut names: HashMap<Oid, Vec<String>> = HashMap::new();
        for (base, branch, name) in self.mainline_forks(tip) {
            // A branch that did not move on is labelled on its own commit.
            if base == branch {
                continue;
            }
            let list = names.entry(base).or_default();
            if !list.contains(&name) {
                list.push(name);
            }
        }
        names
            .into_iter()
            .map(|(oid, mut list)| {
                list.sort();
                (oid, RefLabel { kind: RefKind::Base, name: list.join(", ") })
            })
            .collect()
    }

    /// Content of the file at `path` as of the first parent of commit `oid`.
    pub fn file_before(&self, oid: Oid, path: &str) -> Option<String> {
        self.file_at(self.repo.find_commit(oid).ok()?.parent_id(0).ok()?, path)
    }

    /// Content of the file at `path` as of commit `oid`.
    pub fn file_at(&self, oid: Oid, path: &str) -> Option<String> {
        let tree = self.repo.find_commit(oid).ok()?.tree().ok()?;
        let entry = tree.get_path(Path::new(path)).ok()?;
        let blob = self.repo.find_blob(entry.id()).ok()?;
        Some(String::from_utf8_lossy(blob.content()).into_owned())
    }

    /// Search the tree of commit `oid` for lines matching any of the extended
    /// regular expressions. Returns (path, 0-based line, text).
    pub fn grep(&self, oid: Oid, patterns: &[String]) -> Vec<(String, usize, String)> {
        self.run_grep(oid, &["-E"], patterns)
    }

    /// Search the tree of commit `oid` for the lines where `word` appears
    /// as a whole word.
    pub fn grep_word(&self, oid: Oid, word: &str) -> Vec<(String, usize, String)> {
        self.run_grep(oid, &["-w", "-F"], &[word.to_string()])
    }

    fn run_grep(&self, oid: Oid, flags: &[&str], patterns: &[String]) -> Vec<(String, usize, String)> {
        let mut cmd = Command::new("git");
        cmd.arg("-C").arg(&self.workdir).args(["grep", "-n", "-I"]).args(flags);
        for p in patterns {
            cmd.arg("-e").arg(p);
        }
        let Ok(out) = cmd.arg(oid.to_string()).output() else {
            return Vec::new();
        };
        let prefix = format!("{oid}:");
        String::from_utf8_lossy(&out.stdout)
            .lines()
            .filter_map(|l| {
                let mut parts = l.strip_prefix(&prefix)?.splitn(3, ':');
                let (path, line, text) = (parts.next()?, parts.next()?, parts.next()?);
                Some((path.to_string(), line.parse::<usize>().ok()?.checked_sub(1)?, text.to_string()))
            })
            .collect()
    }

    /// List commits by delegating to `git rev-list`, so every revision syntax
    /// and option git understands (ranges, `--author`, `-- paths`…) works.
    pub fn list_commits(&self, args: &[String]) -> Result<Vec<Oid>> {
        let mut cmd = Command::new("git");
        cmd.arg("-C").arg(&self.workdir).arg("rev-list");
        if args.first().is_none_or(|a| a == "--") {
            cmd.arg("HEAD");
        }
        let out = cmd.args(args).output().context("failed to run git rev-list")?;
        if !out.status.success() {
            bail!("git rev-list: {}", String::from_utf8_lossy(&out.stderr).trim());
        }
        String::from_utf8_lossy(&out.stdout)
            .lines()
            .map(|l| Oid::from_str(l.trim()).context("unexpected git rev-list output"))
            .collect()
    }

    pub fn info(&self, oid: Oid) -> Result<CommitInfo> {
        let c = self.repo.find_commit(oid)?;
        let t = c.author().when();
        Ok(CommitInfo {
            short: short(oid),
            summary: c.summary().ok().flatten().unwrap_or("").to_string(),
            date: format_time(t.seconds(), t.offset_minutes())[..10].to_string(),
        })
    }

    pub fn detail(&self, oid: Oid) -> Result<CommitDetail> {
        let c = self.repo.find_commit(oid)?;
        let a = c.author();
        let t = a.when();
        Ok(CommitDetail {
            sha: oid.to_string(),
            short: short(oid),
            author: format!("{} <{}>", a.name().unwrap_or(""), a.email().unwrap_or("")),
            date: format_time(t.seconds(), t.offset_minutes()),
            message: c.message().unwrap_or("").trim_end().to_string(),
        })
    }

    /// Diff of a commit against its first parent (or the empty tree).
    pub fn diff(&self, oid: Oid) -> Result<CommitDiff> {
        let commit = self.repo.find_commit(oid)?;
        let tree = commit.tree()?;
        let parent = match commit.parent_count() {
            0 => None,
            _ => Some(commit.parent(0)?.tree()?),
        };
        let mut diff = self.repo.diff_tree_to_tree(parent.as_ref(), Some(&tree), None)?;
        diff.find_similar(Some(DiffFindOptions::new().renames(true)))?;

        let mut out = CommitDiff::default();
        diff.print(DiffFormat::Patch, |delta, diff_hunk, line| {
            let text = String::from_utf8_lossy(line.content());
            let origin = line.origin();
            if origin == 'F' {
                let name = |p: &Path| p.to_string_lossy().into_owned();
                let (old, new) = (delta.old_file().path().map(name), delta.new_file().path().map(name));
                let path = new.or_else(|| old.clone()).unwrap_or_default();
                out.files.push(FileDiff {
                    old_path: old.unwrap_or_else(|| path.clone()),
                    path,
                    status: status_letter(delta.status()),
                    start: out.lines.len(),
                    hunks: Vec::new(),
                    hidden: Vec::new(),
                    added: 0,
                    deleted: 0,
                });
            }
            let Some(file) = out.files.len().checked_sub(1) else {
                return true;
            };
            let at = out.lines.len();
            let f = &mut out.files[file];
            let (kind, hunk) = match origin {
                'F' => (LineKind::FileHeader, None),
                'H' => {
                    let (old, new) = diff_hunk.map_or_else(Default::default, |h| {
                        (
                            Span::from_header(h.old_start(), h.old_lines()),
                            Span::from_header(h.new_start(), h.new_lines()),
                        )
                    });
                    f.hunks.push(Hunk { start: at, end: at, old, new, added_above: 0, added_below: 0 });
                    (LineKind::HunkHeader, Some(f.hunks.len() - 1))
                }
                '+' => (LineKind::Add, f.hunks.len().checked_sub(1)),
                '-' => (LineKind::Del, f.hunks.len().checked_sub(1)),
                ' ' => (LineKind::Context, f.hunks.len().checked_sub(1)),
                _ => (LineKind::Meta, f.hunks.len().checked_sub(1)),
            };
            match kind {
                LineKind::Add => f.added += 1,
                LineKind::Del => f.deleted += 1,
                _ => {}
            }
            // File headers and "no newline" markers span several lines.
            for part in text.lines().filter(|p| !p.is_empty() || origin != 'F') {
                if kind == LineKind::Meta && part.is_empty() {
                    continue;
                }
                out.lines.push(DiffLine {
                    kind,
                    text: part.to_string(),
                    file,
                    hunk,
                    old_no: line.old_lineno(),
                    new_no: line.new_lineno(),
                });
            }
            // An added/removed/context line that is empty yields no `lines()` item.
            if text.lines().next().is_none() && matches!(origin, '+' | '-' | ' ') {
                out.lines.push(DiffLine {
                    kind,
                    text: String::new(),
                    file,
                    hunk,
                    old_no: line.old_lineno(),
                    new_no: line.new_lineno(),
                });
            }
            if let Some(h) = out.files[file].hunks.last_mut() {
                h.end = out.lines.len();
            }
            true
        })?;
        Ok(out)
    }
}

fn short(oid: Oid) -> String {
    oid.to_string()[..10].to_string()
}

fn status_letter(s: git2::Delta) -> char {
    match s {
        git2::Delta::Added => 'A',
        git2::Delta::Deleted => 'D',
        git2::Delta::Renamed => 'R',
        git2::Delta::Copied => 'C',
        git2::Delta::Typechange => 'T',
        _ => 'M',
    }
}

/// `YYYY-MM-DD HH:MM +ZZZZ` in the commit's own time zone.
fn format_time(secs: i64, offset_min: i32) -> String {
    let local = secs + i64::from(offset_min) * 60;
    let (days, rem) = (local.div_euclid(86400), local.rem_euclid(86400));
    // Civil-from-days (Howard Hinnant's algorithm).
    let z = days + 719_468;
    let (era, doe) = (z.div_euclid(146_097), z.rem_euclid(146_097));
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    let sign = if offset_min < 0 { '-' } else { '+' };
    let off = offset_min.abs();
    format!("{y:04}-{m:02}-{d:02} {:02}:{:02} {sign}{:02}{:02}", rem / 3600, rem % 3600 / 60, off / 60, off % 60)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use git2::{Signature, Time};
    use std::fs;

    pub(crate) fn commit(repo: &Repository, msg: &str) -> Oid {
        let mut index = repo.index().unwrap();
        index.add_all(["*"], git2::IndexAddOption::DEFAULT, None).unwrap();
        index.write().unwrap();
        let tree = repo.find_tree(index.write_tree().unwrap()).unwrap();
        let sig = Signature::new("Ada", "ada@example.org", &Time::new(1_700_000_000, 60)).unwrap();
        let parents: Vec<_> = repo.head().ok().map(|h| h.peel_to_commit().unwrap()).into_iter().collect();
        let refs: Vec<_> = parents.iter().collect();
        repo.commit(Some("HEAD"), &sig, &sig, msg, &tree, &refs).unwrap()
    }

    /// A repository with two commits: the second edits `a.c` and adds `b.txt`.
    pub(crate) fn sample() -> (tempfile::TempDir, Repo, Oid) {
        let dir = tempfile::tempdir().unwrap();
        let repo = Repository::init(dir.path()).unwrap();
        fs::write(dir.path().join("a.c"), "int a;\nint b;\nint c;\n").unwrap();
        commit(&repo, "first\n");
        fs::write(dir.path().join("a.c"), "int a;\nlong b;\n\nint c;\n").unwrap();
        fs::write(dir.path().join("b.txt"), "hello\n").unwrap();
        let second = commit(&repo, "second: change b\n\nBody text.\n");
        drop(repo);
        let r = Repo::open(dir.path()).unwrap();
        (dir, r, second)
    }

    #[test]
    fn lists_commits_newest_first() {
        let (_dir, repo, second) = sample();
        let list = repo.list_commits(&[]).unwrap();
        assert_eq!(list.len(), 2);
        assert_eq!(list[0], second);
        assert_eq!(repo.list_commits(&["HEAD~1..HEAD".into()]).unwrap(), vec![second]);
        assert_eq!(repo.list_commits(&["--".into(), "b.txt".into()]).unwrap(), vec![second]);
    }

    #[test]
    fn refs_are_labelled_by_commit() {
        let (dir, repo, second) = sample();
        let first = repo.list_commits(&[]).unwrap()[1];
        let git = Repository::open(dir.path()).unwrap();
        let sig = Signature::new("Ada", "ada@example.org", &Time::new(1_700_000_000, 0)).unwrap();
        git.tag("v1.0", &git.find_object(first, None).unwrap(), &sig, "annotated", false).unwrap();
        git.tag_lightweight("wip", &git.find_object(second, None).unwrap(), false).unwrap();
        git.branch("topic", &git.find_commit(second).unwrap(), false).unwrap();
        git.reference("refs/remotes/origin/main", first, false, "").unwrap();
        git.reference("refs/remotes/origin/HEAD", first, false, "").unwrap();

        let head = git.head().unwrap().shorthand().unwrap().to_string();
        let labels = repo.ref_labels();
        let of = |oid| -> Vec<(RefKind, &str)> { labels[&oid].iter().map(|l| (l.kind, l.name.as_str())).collect() };
        assert_eq!(of(second), [(RefKind::Head, head.as_str()), (RefKind::Branch, "topic"), (RefKind::Tag, "wip")]);
        assert_eq!(of(first), [(RefKind::Tag, "v1.0"), (RefKind::Remote, "origin/main")]);

        git.set_head_detached(first).unwrap();
        let labels = repo.ref_labels();
        assert_eq!(labels[&first][0], RefLabel { kind: RefKind::Head, name: "HEAD".into() });
        assert_eq!(labels[&second][0].kind, RefKind::Branch);
    }

    #[test]
    fn fork_point_of_a_diverged_mainline_is_labelled() {
        let (dir, repo, second) = sample();
        let first = repo.list_commits(&[]).unwrap()[1];
        assert!(repo.base_labels(second).is_empty());

        // origin/main moved on from the first commit, on its own.
        let git = Repository::open(dir.path()).unwrap();
        let sig = Signature::new("Ada", "ada@example.org", &Time::new(1_700_000_000, 0)).unwrap();
        let parent = git.find_commit(first).unwrap();
        let upstream = git.commit(None, &sig, &sig, "upstream work", &parent.tree().unwrap(), &[&parent]).unwrap();
        git.reference("refs/remotes/origin/main", upstream, false, "").unwrap();
        git.remote("origin", "https://example.org/x.git").unwrap();

        let labels = repo.base_labels(second);
        assert_eq!(labels.len(), 1);
        assert_eq!(labels[&first], RefLabel { kind: RefKind::Base, name: "origin/main".into() });

        // Once it is part of the history on screen, the ordinary label is enough.
        assert!(repo.base_labels(upstream).values().all(|l| !l.name.contains("origin/main")));
    }

    #[test]
    fn detail_has_message_author_and_date() {
        let (_dir, repo, second) = sample();
        let d = repo.detail(second).unwrap();
        assert_eq!(d.message, "second: change b\n\nBody text.");
        assert_eq!(d.author, "Ada <ada@example.org>");
        assert_eq!(d.date, "2023-11-14 23:13 +0100");
        assert_eq!(repo.info(second).unwrap().date, "2023-11-14");
    }

    #[test]
    fn diff_is_flat_and_addressable() {
        let (_dir, repo, second) = sample();
        let d = repo.diff(second).unwrap();
        assert_eq!(d.files.len(), 2);
        let a = &d.files[0];
        assert_eq!((a.path.as_str(), a.status, a.added, a.deleted), ("a.c", 'M', 2, 1));
        assert_eq!(d.files[1].status, 'A');
        assert_eq!(a.hunks.len(), 1);
        let h = &a.hunks[0];
        assert_eq!(d.lines[h.start].kind, LineKind::HunkHeader);
        let body: Vec<String> = d.lines[h.start + 1..h.end].iter().map(DiffLine::patch_text).collect();
        assert_eq!(body, [" int a;", "-int b;", "+long b;", "+", " int c;"]);
        let added = &d.lines[h.start + 3];
        assert_eq!((added.new_no, added.old_no, added.hunk), (Some(2), None, Some(0)));
        assert_eq!(d.lines[a.start].text, "diff --git a/a.c b/a.c");
        assert_eq!(d.files[1].start, h.end);
    }

    #[test]
    fn hunks_widen_up_to_the_file_ends_and_their_neighbours() {
        let dir = tempfile::tempdir().unwrap();
        let git = Repository::init(dir.path()).unwrap();
        let old: Vec<String> = (1..=40).map(|i| format!("line {i}")).collect();
        fs::write(dir.path().join("f.txt"), old.join("\n") + "\n").unwrap();
        commit(&git, "first\n");
        // Line 15 becomes two lines; line 35 changes.
        let mut new = old.clone();
        new[34] = "changed 35".into();
        new.splice(14..15, ["new 15a".to_string(), "new 15b".to_string()]);
        fs::write(dir.path().join("f.txt"), new.join("\n") + "\n").unwrap();
        let oid = commit(&git, "second\n");
        let repo = Repo::open(dir.path()).unwrap();
        let mut d = repo.diff(oid).unwrap();
        let content = repo.file_at(oid, "f.txt").unwrap();
        let hunks = |d: &CommitDiff| d.files[0].hunks.iter().map(|h| (h.old, h.new)).collect::<Vec<_>>();
        let span = |start, len| Span { start, len };
        assert_eq!(hunks(&d), [(span(12, 7), span(12, 8)), (span(32, 7), span(33, 7))]);

        // Above the first hunk: 10 lines, then the last one to the top.
        let header = d.files[0].hunks[0].start;
        assert_eq!(d.expand(0, 0, Toward::Above, 10, &content, false), Some((header + 1, 10)));
        assert_eq!(d.lines[header + 1].text, "line 2");
        assert_eq!((d.lines[header + 1].old_no, d.lines[header + 1].new_no), (Some(2), Some(2)));
        assert_eq!(d.lines[header].text, "@@ -2,17 +2,18 @@ line 11", "the function context is kept");
        assert_eq!(d.expand(0, 0, Toward::Above, 10, &content, false), Some((header + 1, 1)));
        assert_eq!(d.expand(0, 0, Toward::Above, 10, &content, false), None);

        // Below the first hunk, the gap to the second one closes.
        let end = d.files[0].hunks[0].end;
        assert_eq!(d.expand(0, 0, Toward::Below, 10, &content, false), Some((end, 10)));
        assert_eq!(
            (d.lines[end].text.as_str(), d.lines[end].old_no, d.lines[end].new_no),
            ("line 19", Some(19), Some(20))
        );
        assert_eq!(d.expand(0, 0, Toward::Below, 10, &content, false), Some((end + 10, 3)));
        assert_eq!(d.expand(0, 0, Toward::Below, 10, &content, false), None);
        assert_eq!(d.expand(0, 1, Toward::Above, 10, &content, false), None);
        assert_eq!(hunks(&d), [(span(1, 31), span(1, 32)), (span(32, 7), span(33, 7))]);
        // The second hunk moved along, and stops at the end of the file.
        let second = d.files[0].hunks[1].clone();
        assert_eq!(d.lines[second.start].kind, LineKind::HunkHeader);
        assert_eq!(d.expand(0, 1, Toward::Below, 10, &content, false), Some((second.end, 2)));
        assert_eq!(d.lines[second.end + 1].text, "line 40");
        assert!(d.lines[second.start].text.starts_with("@@ -32,9 +33,9 @@"));
        assert_eq!(d.expand(0, 1, Toward::Below, 10, &content, false), None);

        // Shrinking gives back exactly what was there before.
        let end = d.files[0].hunks[1].end;
        assert_eq!(d.shrink(0, 1, Toward::Below, 10), Some((end - 2, 2)));
        assert_eq!(d.shrink(0, 1, Toward::Below, 10), None, "never below what git showed");
        let fresh = repo.diff(oid).unwrap();
        let first = d.files[0].hunks[0].clone();
        assert_eq!(d.shrink(0, 0, Toward::Below, 13), Some((first.end - 13, 13)));
        assert_eq!(d.shrink(0, 0, Toward::Above, 11), Some((first.start + 1, 11)));
        assert_eq!(
            d.lines.iter().map(DiffLine::patch_text).collect::<Vec<_>>(),
            fresh.lines.iter().map(DiffLine::patch_text).collect::<Vec<_>>()
        );
        assert_eq!(hunks(&d), hunks(&fresh));
        assert_eq!(
            (d.files[0].hunks[1].start, d.files[0].hunks[1].end),
            (fresh.files[0].hunks[1].start, fresh.files[0].hunks[1].end)
        );
    }

    #[test]
    fn deleted_files_widen_from_the_old_version() {
        let dir = tempfile::tempdir().unwrap();
        let git = Repository::init(dir.path()).unwrap();
        fs::write(dir.path().join("f.txt"), "a\nb\n").unwrap();
        commit(&git, "first\n");
        fs::remove_file(dir.path().join("f.txt")).unwrap();
        let oid = commit(&git, "second\n");
        let repo = Repo::open(dir.path()).unwrap();
        let mut d = repo.diff(oid).unwrap();
        let content = repo.file_before(oid, "f.txt").unwrap();
        assert_eq!(d.files[0].hunks[0].new, Span { start: 1, len: 0 });
        assert_eq!(d.expand(0, 0, Toward::Below, 10, &content, true), None, "the whole file is in the hunk");
    }

    #[test]
    fn root_commit_diffs_against_empty_tree() {
        let (_dir, repo, _) = sample();
        let first = repo.list_commits(&[]).unwrap()[1];
        let d = repo.diff(first).unwrap();
        assert_eq!(d.files.len(), 1);
        assert_eq!(d.files[0].added, 3);
    }
}
