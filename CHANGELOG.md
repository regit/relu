# Changelog

All notable changes to this project are documented here. The format follows
[Keep a Changelog](https://keepachangelog.com/), and the project adheres to
[Semantic Versioning](https://semver.org/).

## [0.1.0] - 2026-12-12

### Added

- Three-pane history browser: commit list, commit message with changed files,
  and coloured diff.
- Revision arguments passed to `git rev-list` (`relu origin/master..branch`,
  `relu HEAD -- src/`), `-C <path>` to open another repository.
- Navigation by line, page, hunk (`[`/`]`), file (`{`/`}`) and commit (`J`/`K`),
  pane focus with `Tab`, zoom with `z`.
- Nix flake with package, overlay and development shell.
