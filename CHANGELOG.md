# Changelog

All notable changes to this project are documented here. The format follows
[Keep a Changelog](https://keepachangelog.com/), and the project adheres to
[Semantic Versioning](https://semver.org/).

## [0.5.0] - 2026-12-12

### Changed

- `e` now explains the most specific thing at hand: the selected lines if
  there is a selection, else the hunk under the cursor when in the diff pane,
  else the commit. `E` (previously "explain hunk") always explains the whole
  commit.

## [0.4.0] - 2026-12-12

### Added

- The repository is watched (every 2 seconds): commits made while relu runs,
  for instance by a Claude Code session, appear in the list without moving
  the commit on screen.
- New commits are announced by a flashing status line, a green `N new` badge
  on the commit list, a `*` marker on each unvisited new commit, and a
  terminal bell. `--no-bell` and `--no-refresh` turn these off.

## [0.3.0] - 2026-12-12

### Added

- Line selection in the diff (`v`, then move): `a` asks Claude about exactly
  the selected lines, sent with their file, line numbers and hunk header.
- `E` explains the hunk under the cursor.

## [0.2.0] - 2026-12-12

### Added

- Claude pane (`c`): `e` explains the commit on screen, `a` asks a free
  question about it. Answers stream in; `Esc` cancels.
- One conversation per commit, so follow-up questions keep their context.
- Claude runs through the `claude` CLI inside the reviewed repository with
  read-only tools, so it can read the code around a change.
- `--model` and `--claude` options.

## [0.1.0] - 2026-12-12

### Added

- Three-pane history browser: commit list, commit message with changed files,
  and coloured diff.
- Revision arguments passed to `git rev-list` (`relu origin/master..branch`,
  `relu HEAD -- src/`), `-C <path>` to open another repository.
- Navigation by line, page, hunk (`[`/`]`), file (`{`/`}`) and commit (`J`/`K`),
  pane focus with `Tab`, zoom with `z`.
- Nix flake with package, overlay and development shell.
