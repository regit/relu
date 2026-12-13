// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Eric Leblond

//! Changing the history of the checked-out branch: commits are made and
//! replayed in a separate worktree, so the user's files are only touched at
//! the end, when the branch moves to its new tip.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use anyhow::{Context, Result, bail};
use git2::Oid;

use super::{Repo, short};

fn git(dir: &Path, args: &[&str]) -> Result<Output> {
    Command::new("git").arg("-C").arg(dir).args(args).output().context("failed to run git")
}

/// Run git and return its trimmed output, or fail with what it said.
fn git_ok(dir: &Path, args: &[&str]) -> Result<String> {
    let out = git(dir, args)?;
    if !out.status.success() {
        bail!("git {}: {}", args.first().unwrap_or(&""), String::from_utf8_lossy(&out.stderr).trim());
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

/// What happened to a commit replayed in a worktree.
#[derive(Debug, PartialEq, Eq)]
pub enum Picked {
    /// It applied: its new identity.
    Clean(Oid),
    /// It conflicts in these files, left with conflict markers.
    Conflict(Vec<String>),
}

/// A worktree outside the repository, detached at some commit. It is
/// removed when dropped.
pub struct Worktree {
    repo_dir: PathBuf,
    pub path: PathBuf,
}

impl Drop for Worktree {
    fn drop(&mut self) {
        let path = self.path.to_string_lossy().into_owned();
        let _ = git(&self.repo_dir, &["worktree", "remove", "--force", &path]);
        let _ = git(&self.repo_dir, &["worktree", "prune"]);
    }
}

impl Worktree {
    fn git(&self, args: &[&str]) -> Result<String> {
        git_ok(&self.path, args)
    }

    pub fn head(&self) -> Result<Oid> {
        Ok(Oid::from_str(&self.git(&["rev-parse", "HEAD"])?)?)
    }

    /// Commit every change made in the worktree, on top of what it has
    /// checked out. None if nothing changed.
    pub fn commit_all(&self, message: &str) -> Result<Option<Oid>> {
        self.git(&["add", "-A"])?;
        if git(&self.path, &["diff", "--cached", "--quiet"])?.status.success() {
            return Ok(None);
        }
        self.git(&["commit", "--no-verify", "-q", "-m", message])?;
        Ok(Some(self.head()?))
    }

    /// Apply `commit` on top of the worktree's HEAD, as `git cherry-pick`
    /// does. A commit that the changes before it made empty is kept.
    pub fn pick(&self, commit: Oid) -> Result<Picked> {
        let out = git(&self.path, &["cherry-pick", "--keep-redundant-commits", &commit.to_string()])?;
        if out.status.success() {
            return Ok(Picked::Clean(self.head()?));
        }
        let files: Vec<String> =
            self.git(&["diff", "--name-only", "--diff-filter=U"])?.lines().map(str::to_string).collect();
        if files.is_empty() {
            bail!("cannot apply {}: {}", short(commit), String::from_utf8_lossy(&out.stderr).trim());
        }
        Ok(Picked::Conflict(files))
    }

    /// Once the conflicts of `pick(commit)` are resolved in `files`, commit
    /// the result with the message and author of `commit`.
    pub fn conclude_pick(&self, commit: Oid, files: &[String]) -> Result<Oid> {
        for file in files {
            let text = std::fs::read_to_string(self.path.join(file)).unwrap_or_default();
            if text.lines().any(|l| l.starts_with("<<<<<<< ") || l.starts_with(">>>>>>> ")) {
                bail!("conflict markers are left in {file}");
            }
        }
        self.git(&["add", "-A"])?;
        self.git(&["commit", "--no-verify", "-q", "--allow-empty", "-C", &commit.to_string()])?;
        self.head()
    }

    /// The patch of `commit` limited to `files`.
    pub fn patch(&self, commit: Oid, files: &[String]) -> String {
        let mut args = vec!["show".to_string(), "--format=".into(), commit.to_string(), "--".into()];
        args.extend(files.iter().cloned());
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        self.git(&args).unwrap_or_default()
    }
}

impl Repo {
    /// The first parent of `oid`, if it has one.
    pub fn parent_of(&self, oid: Oid) -> Option<Oid> {
        self.repo.find_commit(oid).ok()?.parent_id(0).ok()
    }

    pub fn head_oid(&self) -> Result<Oid> {
        Ok(self.repo.head()?.peel_to_commit()?.id())
    }

    /// The commits after `base` up to HEAD, oldest first. Fails unless
    /// `base` is on the first-parent line of HEAD with no merge after it.
    pub fn commits_after(&self, base: Oid) -> Result<Vec<Oid>> {
        let mut chain = Vec::new();
        let mut at = self.head_oid()?;
        while at != base {
            let commit = self.repo.find_commit(at)?;
            match commit.parent_count() {
                1 => {}
                0 => bail!("{} is not in the history of the checked-out branch", short(base)),
                _ => bail!("{} is a merge: history after it cannot be rewritten", short(at)),
            }
            chain.push(at);
            at = commit.parent_id(0)?;
        }
        chain.reverse();
        Ok(chain)
    }

    /// A new worktree detached at `oid`, out of the repository.
    pub fn worktree_at(&self, oid: Oid) -> Result<Worktree> {
        let path = std::env::temp_dir().join(format!("relu-{}-{}", short(oid), uuid::Uuid::new_v4().simple()));
        let name = path.to_string_lossy().into_owned();
        git_ok(&self.workdir, &["worktree", "add", "--quiet", "--detach", &name, &oid.to_string()])?;
        Ok(Worktree { repo_dir: self.workdir.clone(), path })
    }

    /// Move the checked-out branch from `from` to `to`, updating the files
    /// that differ. Refuses if the branch is no longer at `from`, or if
    /// uncommitted changes would be lost.
    pub fn move_head(&self, from: Oid, to: Oid) -> Result<()> {
        if self.head_oid()? != from {
            bail!("the branch moved meanwhile");
        }
        git_ok(&self.workdir, &["reset", "--quiet", "--keep", &to.to_string()]).map(drop)
    }

    /// Keep `oid` reachable under `name`, a full ref name.
    pub fn keep_ref(&self, name: &str, oid: Oid) -> Result<()> {
        self.repo.reference(name, oid, true, "relu: keep a dropped fix")?;
        Ok(())
    }

    /// Fold `oid` into its parent, which keeps its message and author, and
    /// re-create the commits after it. Their content does not change, so
    /// nothing can conflict. Returns the new tip and the folded commit.
    pub fn squash_into_parent(&self, oid: Oid) -> Result<(Oid, Oid)> {
        let commit = self.repo.find_commit(oid)?;
        if commit.parent_count() != 1 {
            bail!("{} has no single parent to be squashed into", short(oid));
        }
        let parent = commit.parent(0)?;
        let after = self.commits_after(parent.id())?;
        let sig = self.repo.signature().context("no git identity (user.name, user.email)")?;
        let grandparents: Vec<_> = parent.parents().collect();
        let message = String::from_utf8_lossy(parent.message_raw_bytes()).into_owned();
        let folded = self.repo.commit(
            None,
            &parent.author(),
            &sig,
            &message,
            &commit.tree()?,
            &grandparents.iter().collect::<Vec<_>>(),
        )?;
        let mut tip = folded;
        for id in after.iter().skip(1) {
            let c = self.repo.find_commit(*id)?;
            let message = String::from_utf8_lossy(c.message_raw_bytes()).into_owned();
            let onto = self.repo.find_commit(tip)?;
            tip = self.repo.commit(None, &c.author(), &sig, &message, &c.tree()?, &[&onto])?;
        }
        Ok((tip, folded))
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::git::tests::commit;
    use git2::Repository;
    use std::fs;

    /// A branch of three commits editing `f.txt`: lines a, b and c two lines
    /// apart, then b → B, then
    /// c → C. Returns the commits oldest first.
    pub(crate) fn branch() -> (tempfile::TempDir, Repo, Vec<Oid>) {
        let dir = tempfile::tempdir().unwrap();
        let git = Repository::init(dir.path()).unwrap();
        let mut config = git.config().unwrap();
        config.set_str("user.name", "Ada").unwrap();
        config.set_str("user.email", "ada@example.org").unwrap();
        let mut ids = Vec::new();
        for (text, msg) in [
            ("a\n1\n2\nb\n3\n4\nc\n", "one\n"),
            ("a\n1\n2\nB\n3\n4\nc\n", "two\n"),
            ("a\n1\n2\nB\n3\n4\nC\n", "three\n"),
        ] {
            fs::write(dir.path().join("f.txt"), text).unwrap();
            ids.push(commit(&git, msg));
        }
        // A file the user is working on, which must survive.
        fs::write(dir.path().join("notes.txt"), "mine\n").unwrap();
        let repo = Repo::open(dir.path()).unwrap();
        (dir, repo, ids)
    }

    fn content(repo: &Repo, oid: Oid) -> String {
        repo.file_at(oid, "f.txt").unwrap()
    }

    #[test]
    fn a_fix_after_a_commit_is_replayed_under_the_rest_of_the_branch() {
        let (dir, repo, ids) = branch();
        assert_eq!(repo.commits_after(ids[0]).unwrap(), &ids[1..]);
        let wt = repo.worktree_at(ids[0]).unwrap();
        assert_eq!(wt.commit_all("nothing").unwrap(), None);
        fs::write(wt.path.join("f.txt"), "A\n1\n2\nb\n3\n4\nc\n").unwrap();
        let fix = wt.commit_all("fixup! one").unwrap().unwrap();
        let mut picked = Vec::new();
        for id in &ids[1..] {
            match wt.pick(*id).unwrap() {
                Picked::Clean(new) => picked.push(new),
                other => panic!("{other:?}"),
            }
        }
        let tip = wt.head().unwrap();
        repo.move_head(ids[2], tip).unwrap();
        assert_eq!(repo.commits_after(ids[0]).unwrap(), [fix, picked[0], picked[1]]);
        assert_eq!(content(&repo, tip), "A\n1\n2\nB\n3\n4\nC\n");
        assert_eq!(fs::read_to_string(dir.path().join("f.txt")).unwrap(), "A\n1\n2\nB\n3\n4\nC\n");
        assert_eq!(fs::read_to_string(dir.path().join("notes.txt")).unwrap(), "mine\n");
        assert_eq!(repo.info(picked[1]).unwrap().summary, "three");

        let path = wt.path.clone();
        drop(wt);
        assert!(!path.exists(), "the worktree is removed");
        assert!(repo.move_head(ids[2], tip).is_err(), "the branch is no longer where it was");
    }

    #[test]
    fn conflicts_are_left_for_resolution_and_must_be_cleared() {
        let (_dir, repo, ids) = branch();
        let wt = repo.worktree_at(ids[0]).unwrap();
        fs::write(wt.path.join("f.txt"), "a\n1\n2\nbee\n3\n4\nc\n").unwrap();
        wt.commit_all("fixup! one").unwrap().unwrap();
        assert_eq!(wt.pick(ids[1]).unwrap(), Picked::Conflict(vec!["f.txt".into()]));
        let files = ["f.txt".to_string()];
        assert!(wt.conclude_pick(ids[1], &files).is_err(), "markers are still there");
        fs::write(wt.path.join("f.txt"), "a\n1\n2\nBee\n3\n4\nc\n").unwrap();
        let resolved = wt.conclude_pick(ids[1], &files).unwrap();
        assert_eq!(repo.info(resolved).unwrap().summary, "two");
        assert!(wt.patch(resolved, &files).contains("+Bee"));
        assert!(matches!(wt.pick(ids[2]).unwrap(), Picked::Clean(_)));
        assert_eq!(content(&repo, wt.head().unwrap()), "a\n1\n2\nBee\n3\n4\nC\n");
    }

    #[test]
    fn squashing_folds_a_commit_into_its_parent() {
        let (_dir, repo, ids) = branch();
        let (tip, folded) = repo.squash_into_parent(ids[1]).unwrap();
        repo.move_head(ids[2], tip).unwrap();
        assert_eq!(repo.info(folded).unwrap().summary, "one");
        assert_eq!(content(&repo, folded), "a\n1\n2\nB\n3\n4\nc\n");
        assert_eq!(repo.commits_after(folded).unwrap(), [tip]);
        assert_eq!(content(&repo, tip), "a\n1\n2\nB\n3\n4\nC\n");
        assert!(repo.squash_into_parent(folded).is_err(), "the root has no parent");
    }
}
