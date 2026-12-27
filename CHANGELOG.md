# Changelog

All notable changes to this project are documented here. The format follows
[Keep a Changelog](https://keepachangelog.com/), and the project adheres to
[Semantic Versioning](https://semver.org/).

## [0.25.0] - 2026-12-28

### Added

- `/` searches for text in the focused pane: the diff, the conversation with
  the assistant, or the commit list (titles, hashes, branches and tags).
  Matches are highlighted, `n` and `N` go to the next and previous one, and
  `Esc` ends the search, giving `n` back to the next commit. Each pane has
  its own search. Case matters only when the text has capitals.

### Changed

- `Tab` goes from the commit list to the diff, then to the assistant's pane;
  the message comes last (`Shift-Tab` from the list).

### Fixed

- `f` gives the assistant the conversation about the commit, so a change can
  refer to what was discussed ("apply that renaming"). Resolving a conflict
  gets it too, and later questions are told of the fixes made in between.
- When the assistant asks something instead of making the change, `f` answers
  it and the fix goes on. It used to be dropped.

## [0.24.0] - 2026-12-27

### Added

- `t` hides the changes to tests in the diff, and shows them again:
  test files, and the tests inside Rust (`#[cfg(test)]`) and C
  (`#ifdef UNITTESTS`) files. `--no-tests` (`tests = false` in the
  configuration file) starts with them hidden. A mark in the title of the
  diff tells that they are, and how many lines that is.

## [0.23.0] - 2026-12-26

### Added

- `--layout diff-left` (`layout = "diff-left"` in the configuration file)
  puts the diff on the left at full height, and the commits, the message and
  the assistant on the right.
- `--layout stacked`: commits, message, diff and assistant one above the
  other, at full width. The default, `auto`, uses it on tall terminals such
  as a portrait screen, and `diff-right`, the layout used so far, on the
  others.
- The changed files are listed beside the commit message, instead of after
  it, when its pane is wide enough. A path too long for the pane loses its
  beginning rather than its end and the line counts.
- The list of changed files is headed by its totals (`5 files +71 -8`), and
  its line counts are aligned.
- `r` writes a review comment on the selected lines or the commit, and copies
  it with what it is about, to paste in the session working on the code. In
  the assistant's pane, the assistant writes the review.

### Changed

- A long answer is shown from its question on, instead of scrolling to its
  end as it comes in. The border of the pane tells how many lines are below;
  going to the end (`G`) follows the answer from there.
- The assistant's pane closes on commits without a conversation, leaving its
  room to the diff, and opens again on those with one. Hidden with `c`, it
  stays so until `c` or the next question.

### Fixed

- The list and the diff are not refreshed while a question or a comment is
  typed: it could end up about other lines, or crash relu.
- The assistant is shown the changes again when they were edited, or the
  commit squashed, since its last answer.
- A question asked while the resolution of a conflict awaits confirmation no
  longer drops the fix if it fails, nor is lost when the fix goes on.

## [0.22.0] - 2026-12-26

### Added

- Symbol lookup asks pyright for Python files, gopls for Go files and
  typescript-language-server for JavaScript and TypeScript files, when
  they are installed.

### Changed

- git2 0.22, with libgit2 2.0. The function RUSTSEC-2026-0706 is about was
  not used by relu. The Nix package now builds the libgit2 bundled with the
  crate, as nixpkgs does not have 2.0 yet.

## [0.21.0] - 2026-12-14

### Added

- Local models (#1). `--assistant opencode` asks
  [OpenCode](https://opencode.ai) instead of Claude Code, with any model it
  knows, such as `--model ollama/qwen3-coder` from a local Ollama. relu runs
  one `opencode serve` of its own for the session, so the model stays loaded
  between questions, with two agents of its own: one that may only read, one
  that may also edit, for `f`. The README also tells how to point Claude Code
  itself at Ollama.
- The pane, the help and the messages name the assistant in use.
- A configuration file, `~/.config/relu/config.toml` (or `--config`), keeps
  what would be repeated on every command line: the assistant, and for each
  one its model, executable and environment (to run Claude Code on Ollama,
  for instance), plus the display settings. The command line wins over it;
  an unknown setting is an error.

## [0.20.1] - 2026-12-14

### Fixed

- Unstaged and staged changes are listed when git has no identity
  configured (`user.name`, `user.email`), as in the nix build sandbox:
  they silently disappeared, as git refused the empty author.

## [0.20.0] - 2026-12-13

### Added

- Changes not committed yet head the commit list, as in tig: *Unstaged
  changes* and *Staged changes*, when there are some and the list ends at
  HEAD. Their diffs are reviewed like those of commits (context, symbol
  lookup, questions to Claude) and follow the working tree as it changes,
  conversation included. They are built like `git stash create` does, as
  commits no ref points to: the repository is not changed. Untracked files
  are not shown; `f` and `S` refuse them.

## [0.19.0] - 2026-12-13

### Added

- `B` selects the first commit after the base branch: where the branch on
  screen forked from main, master, a remote's default branch or its
  upstream, whether that branch moved on since or not. When the range
  leaves the base out (`origin/main..topic`), it selects the oldest listed
  commit. From there `K` or `p` walks the branch in the order it was
  written.

## [0.18.0] - 2026-12-13

### Added

- Prebuilt binaries for Linux (x86_64, aarch64, static) and macOS (Intel,
  Apple Silicon) are attached to each GitHub release, with SHA-256
  checksums; `cargo binstall relu-review` installs them.
- relu is published on crates.io as `relu-review` (the name `relu` is
  taken): `cargo install --locked relu-review`. The command is still `relu`.

### Changed

- The package is named `relu-review`. Releases, with their notes from this
  changelog, are made by the release workflow when a version tag is pushed.

## [0.17.0] - 2026-12-13

### Added

- `y` in the Claude pane copies the last answer to the clipboard, as the
  Markdown Claude wrote, through the terminal (OSC 52: kitty, foot,
  Alacritty, WezTerm, iTerm2, xterm, tmux with `set-clipboard on`; works
  over ssh).
- `M` leaves the mouse to the terminal so text can be selected with a plain
  drag, and takes it back. Zooming a pane with `z` first keeps the
  selection inside it.

## [0.16.0] - 2026-12-13

### Added

- The terminal title shows the repository, the checked-out branch (or
  `detached at <commit>`), the revisions given on the command line, and
  what needs attention: `Claude answering`, `y/n?` when a conflict
  resolution waits, or the number of new commits. For example
  `relu: suricata [topic] origin/main..topic · Claude answering`. The
  previous title is given back on exit where the terminal supports it.

### Fixed

- Checking out another branch at the same commit is noticed: the `[branch]`
  labels and the title follow.

## [0.15.1] - 2026-12-13

### Fixed

- Backspace works in the question line on terminals that send it as
  `Ctrl-h`.
- The question line has a cursor: text can be edited anywhere with the
  arrows, `Home`/`End` and the usual shell keys (`Ctrl-a`/`e`/`b`/`f`/`d`/`k`/`u`/`w`,
  `Alt-b`/`f`/`d`, `Alt-Backspace`), and a long question scrolls to keep the
  cursor in view.

## [0.15.0] - 2026-12-13

### Added

- `f` has Claude change the code instead of answering, about the same
  lines as `a`. Claude edits a temporary worktree at the commit on screen;
  the change is committed as `fixup! <subject>` right after that commit and
  the rest of the branch is replayed on top, before the branch moves with
  `git reset --keep`.
- When replaying conflicts, Claude resolves the conflict and shows the
  result: `y` keeps it, `n` drops the fix and leaves the branch untouched,
  keeping the fix as `refs/relu/fix-<commit>`.
- `S` twice squashes the commit on screen into the one before it, which
  keeps its message; its conversation with Claude carries over.

## [0.14.0] - 2026-12-13

### Added

- Mouse support: a click focuses a pane, selects a commit in the list or
  moves the diff cursor to a line, and the wheel scrolls the pane under
  the pointer, 3 lines a notch, without moving the focus. In a symbol peek
  or file view the wheel scrolls that screen.
- `--no-mouse` leaves the mouse to the terminal, for selecting text.

## [0.13.1] - 2026-12-13

### Fixed

- A follow-up question with `a` after asking about selected lines is about
  those lines again, as long as they are highlighted, instead of about the
  whole commit. `Esc` clears the highlight to ask about the commit.

## [0.13.0] - 2026-12-13

### Added

- `<` in the diff shows 10 more lines of context at the end of the hunk
  nearer the cursor: above it from the header or the hunk's first half,
  below it from its second half. The lines come from the file as it is in
  the commit, and a hunk stops at the file's ends and at its neighbours.
  The cursor lands on the farthest new line, so pressing again keeps
  widening the same end; the lines are part of the hunk for `e` and `a`.
- `>` takes back the lines `<` last added at that end, never shrinking a
  hunk below what git showed.
- On a wide terminal the Claude pane sits beside the diff instead of under
  it, once the two have 160 columns or more between them.

## [0.12.0] - 2026-12-12

### Added

- `r` in the symbol peek lists where the symbol is used. Every line of the
  commit's tree containing the word is shown at once; when a language
  server answers, the uses it knows are marked `✓` and the rest stay listed
  as matches by name. `Enter` opens the file at the chosen use, `r` goes
  back to the definition.

## [0.11.1] - 2026-12-12

### Changed

- relu is now licensed under the GNU General Public License, version 3 or
  (at your option) any later version.

## [0.11.0] - 2026-12-12

### Added

- `?` opens a window listing the keys available in the current context:
  the focused pane, an active selection, a symbol peek or a file view. It
  says what `e`, `a`, `q` and `Esc` would do right now. Any key closes it.

## [0.10.0] - 2026-12-12

### Added

- Symbol lookup asks a language server when one fits the file: clangd for
  C and C++, rust-analyzer for Rust. The peek window then shows the
  documentation of the symbol (signature, types, doc comment) above its
  definition. Servers are started on first use and are given the file as
  it is in the commit under review, so positions match the diff.
- The text search result is shown at once and replaced when the server
  answers; it is kept when the server only knows a declaration.
- `--no-lsp` to rely on the text search only.

### Fixed

- No `(base: …)` label on the newest commit when a path-limited list ends
  on a commit that the mainline already contains.

## [0.9.0] - 2026-12-12

### Added

- Symbol lookup with `d`, from a line of the diff or from the code quoted in
  an answer: pick an identifier, and a peek window shows its definition with
  the comment above it. Definitions are found by text search in the tree of
  the commit on screen (C, Rust and Python definitions are recognised).
- From the peek, `Enter` opens the whole file at the definition, as it is in
  that commit; `d` works there too, so lookups can be chained, and `q` goes
  back one step. `e` asks Claude to explain the symbol.

## [0.8.1] - 2026-12-12

### Fixed

- The lines a question was about (selection or hunk) stay highlighted in the
  diff after asking, so the answer can be read against them. `Esc`, a new
  selection or another commit clears the highlight.

## [0.8.0] - 2026-12-12

### Added

- `(base: origin/main)` label on the commit where the history on screen
  forked from a mainline branch that has since moved on (default branch of
  each remote, branches named main or master, upstream of the checked-out
  branch). The commits above it are the ones specific to the branch.

## [0.7.0] - 2026-12-12

### Added

- Branches, tags and HEAD are shown in the commit list, in front of the
  commit they point at: `[branch]` (bold for the checked-out one), `<tag>`,
  `{remote/branch}`. The message pane lists them on a `Refs` line. They
  follow the repository as refs move.

## [0.6.0] - 2026-12-12

### Added

- Answers are rendered as markdown: bold, italic, code spans, lists, quotes,
  headings, links and code blocks, instead of showing the raw markup.
- Syntax highlighting of the code in the diff, by file type, and of code
  blocks in answers. Colours come from the terminal's own palette; added and
  removed lines are told apart by their sign and a background tint.
- `--light` for background tints suited to a light terminal, `--no-highlight`
  to turn syntax colours off.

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
