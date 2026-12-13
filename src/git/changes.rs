// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Eric Leblond

//! The changes not committed yet, as commits: what is staged, on top of
//! HEAD, and what is not, on top of that. Like `git stash create`, their
//! objects are written without any ref pointing at them, so nothing in
//! the repository changes and git eventually prunes them; being commits,
//! they are shown, diffed, searched and asked about like any other.

use std::path::Path;

use anyhow::Result;
use git2::{Delta, DiffOptions, FileMode, Index, IndexEntry, IndexTime, Oid, Signature};

use super::Repo;

/// Which changes a pending commit holds.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Pending {
    /// In the working tree, not in the index: `git diff`.
    Unstaged,
    /// In the index, not committed: `git diff --cached`.
    Staged,
}

impl Pending {
    pub fn title(self) -> &'static str {
        match self {
            Self::Unstaged => "Unstaged changes",
            Self::Staged => "Staged changes",
        }
    }

    fn message(self) -> String {
        let what = match self {
            Self::Unstaged => {
                "Changes to tracked files in the working tree that are not staged yet, \
                 as `git diff` shows them."
            }
            Self::Staged => "Changes staged in the index, not committed yet, as `git diff --cached` shows them.",
        };
        format!("{}\n\n{what}\n", self.title())
    }
}

impl Repo {
    /// Commits for the changes not committed yet, newest first: unstaged
    /// then staged, each only when there are some. None unless `tip` is
    /// HEAD (the history on screen ends where the changes start), nor
    /// during a merge conflict.
    ///
    /// The same changes give the same commits, so their ids tell whether
    /// anything changed since last time.
    pub fn pending_changes(&self, tip: Oid) -> Vec<(Pending, Oid)> {
        self.try_pending_changes(tip).unwrap_or_default()
    }

    fn try_pending_changes(&self, tip: Oid) -> Result<Vec<(Pending, Oid)>> {
        let head = self.repo.head()?.peel_to_commit()?;
        if head.id() != tip || self.repo.is_bare() {
            return Ok(Vec::new());
        }
        let mut index = self.repo.index()?;
        // Someone else may have staged something since it was last read.
        index.read(false)?;
        if index.has_conflicts() {
            return Ok(Vec::new());
        }
        let staged_tree = index.write_tree()?;

        let mut options = DiffOptions::new();
        options.include_untracked(false).ignore_submodules(true);
        let diff = self.repo.diff_index_to_workdir(Some(&index), Some(&mut options))?;
        let work_tree = match diff.deltas().len() {
            0 => staged_tree,
            _ => {
                // The index as it is, with the files of the working tree.
                let mut work = Index::new()?;
                work.read_tree(&self.repo.find_tree(staged_tree)?)?;
                for delta in diff.deltas() {
                    let file = delta.new_file();
                    let Some(path) = file.path().or_else(|| delta.old_file().path()) else { continue };
                    match delta.status() {
                        Delta::Deleted => work.remove_path(path)?,
                        _ => work.add(&self.entry_from_disk(path, file.mode())?)?,
                    }
                }
                work.write_tree_to(&self.repo)?
            }
        };

        // Same author and time each time: same changes, same commit ids.
        // Without a configured identity, HEAD's committer: git refuses an empty one.
        let you = self.repo.signature().unwrap_or_else(|_| head.committer().to_owned());
        let when = head.committer().when();
        let sig = Signature::new(you.name().unwrap_or("relu"), you.email().unwrap_or("relu"), &when)
            .or_else(|_| Signature::new("relu", "relu", &when))?;
        let commit = |kind: Pending, tree: Oid, parent: &git2::Commit| -> Result<Oid> {
            let tree = self.repo.find_tree(tree)?;
            Ok(self.repo.commit(None, &sig, &sig, &kind.message(), &tree, &[parent])?)
        };

        let mut pending = Vec::new();
        let mut below = head.clone();
        if staged_tree != head.tree_id() {
            let staged = commit(Pending::Staged, staged_tree, &head)?;
            pending.push((Pending::Staged, staged));
            below = self.repo.find_commit(staged)?;
        }
        if work_tree != staged_tree {
            pending.insert(0, (Pending::Unstaged, commit(Pending::Unstaged, work_tree, &below)?));
        }
        Ok(pending)
    }

    /// An index entry for the file at `path` as it is on disk.
    fn entry_from_disk(&self, path: &Path, mode: FileMode) -> Result<IndexEntry> {
        let full = self.workdir.join(path);
        let id = match mode {
            FileMode::Link => {
                let target = std::fs::read_link(&full)?;
                self.repo.blob(target.to_string_lossy().as_bytes())?
            }
            _ => self.repo.blob_path(&full)?,
        };
        let path = path.to_string_lossy().into_owned().into_bytes();
        let zero = IndexTime::new(0, 0);
        Ok(IndexEntry {
            ctime: zero,
            mtime: zero,
            dev: 0,
            ino: 0,
            mode: u32::from(mode),
            uid: 0,
            gid: 0,
            file_size: 0,
            id,
            flags: path.len().min(0xfff) as u16,
            flags_extended: 0,
            path,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::git::tests::sample;
    use std::fs;

    fn stage(dir: &Path, path: &str) {
        let repo = git2::Repository::open(dir).unwrap();
        let mut index = repo.index().unwrap();
        index.add_path(Path::new(path)).unwrap();
        index.write().unwrap();
    }

    #[test]
    fn staged_and_unstaged_changes_become_commits() {
        let (dir, repo, head) = sample();
        assert!(repo.pending_changes(head).is_empty(), "a clean tree has none");

        // Unstaged only: on top of HEAD.
        fs::write(dir.path().join("a.c"), "int a;\nlong b;\n\nint c;\nint d;\n").unwrap();
        let pending = repo.pending_changes(head);
        assert_eq!(pending.iter().map(|p| p.0).collect::<Vec<_>>(), [Pending::Unstaged]);
        let unstaged = pending[0].1;
        assert_eq!(repo.parent_of(unstaged), Some(head));
        assert_eq!(
            (repo.diff(unstaged).unwrap().files[0].added, repo.diff(unstaged).unwrap().files[0].deleted),
            (1, 0)
        );
        // The same changes, the same commit.
        assert_eq!(repo.pending_changes(head), pending);

        // Staged, then changed again: staged on HEAD, unstaged on top of it.
        stage(dir.path(), "a.c");
        let pending = repo.pending_changes(head);
        assert_eq!(pending.iter().map(|p| p.0).collect::<Vec<_>>(), [Pending::Staged]);
        fs::write(dir.path().join("a.c"), "int a;\nlong b;\n\nint c;\nint d;\nint e;\n").unwrap();
        fs::remove_file(dir.path().join("b.txt")).unwrap();
        fs::write(dir.path().join("new.txt"), "untracked\n").unwrap();
        let pending = repo.pending_changes(head);
        let kinds: Vec<Pending> = pending.iter().map(|p| p.0).collect();
        assert_eq!(kinds, [Pending::Unstaged, Pending::Staged]);
        let (unstaged, staged) = (pending[0].1, pending[1].1);
        assert_eq!((repo.parent_of(unstaged), repo.parent_of(staged)), (Some(staged), Some(head)));
        assert_eq!(repo.file_at(staged, "a.c").unwrap(), "int a;\nlong b;\n\nint c;\nint d;\n");
        assert_eq!(repo.file_at(unstaged, "a.c").unwrap(), "int a;\nlong b;\n\nint c;\nint d;\nint e;\n");
        // A deleted file is gone; an untracked one is not shown.
        let files: Vec<(char, String)> =
            repo.diff(unstaged).unwrap().files.iter().map(|f| (f.status, f.path.clone())).collect();
        assert_eq!(files, [('M', "a.c".to_string()), ('D', "b.txt".to_string())]);
        assert_eq!(repo.detail(staged).unwrap().message.lines().next(), Some("Staged changes"));

        // Only for the history that ends at HEAD.
        let first = repo.parent_of(head).unwrap();
        assert!(repo.pending_changes(first).is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn modes_and_links_are_kept() {
        use std::os::unix::fs::PermissionsExt;
        let (dir, repo, head) = sample();
        let script = dir.path().join("b.txt");
        fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();
        let pending = repo.pending_changes(head);
        let git = git2::Repository::open(dir.path()).unwrap();
        let tree = git.find_commit(pending[0].1).unwrap().tree().unwrap();
        assert_eq!(tree.get_name("b.txt").unwrap().filemode(), 0o100755);

        fs::remove_file(dir.path().join("a.c")).unwrap();
        std::os::unix::fs::symlink("b.txt", dir.path().join("a.c")).unwrap();
        let pending = repo.pending_changes(head);
        let tree = git.find_commit(pending[0].1).unwrap().tree().unwrap();
        let link = tree.get_name("a.c").unwrap();
        assert_eq!(link.filemode(), 0o120000);
        assert_eq!(git.find_blob(link.id()).unwrap().content(), b"b.txt");
    }
}
