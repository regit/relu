# relu

[![CI](https://github.com/regit/relu/actions/workflows/ci.yml/badge.svg)](https://github.com/regit/relu/actions/workflows/ci.yml)
[![Security](https://github.com/regit/relu/actions/workflows/security.yml/badge.svg)](https://github.com/regit/relu/actions/workflows/security.yml)
[![CodeQL](https://github.com/regit/relu/actions/workflows/codeql.yml/badge.svg)](https://github.com/regit/relu/actions/workflows/codeql.yml)
[![Coverage](https://codecov.io/gh/regit/relu/graph/badge.svg)](https://codecov.io/gh/regit/relu)
[![License: GPL-3.0-or-later](https://img.shields.io/badge/license-GPL--3.0--or--later-blue.svg)](LICENSE)
[![Release](https://img.shields.io/github/v/release/regit/relu)](https://github.com/regit/relu/releases/latest)
[![crates.io](https://img.shields.io/crates/v/relu-review.svg)](https://crates.io/crates/relu-review)

A tig-like terminal tool to review git history commit by commit, with Claude
at hand to explain a commit, a hunk, or any lines you select in the diff.
*Relu* is French for "proofread".

![relu reviewing a patch series, with Claude explaining selected lines](docs/screenshot.png)

On the left, the commits to review (`*` marks the ones that arrived while
relu was running, `[HEAD]` and `{origin/main}` where the branches are) and the
message of the selected one. On the right, its diff with lines selected, and
Claude explaining them.

Beyond explaining, Claude can change the code: the fix lands as a new commit
right after the one under review, ready to be reviewed and squashed in.

## Installation

relu needs `git` and a coding agent on the `PATH`: the
[Claude Code](https://claude.com/claude-code) `claude` command, or
[OpenCode](https://opencode.ai) `opencode` (see [Local models](#local-models)).

- **Prebuilt binary**, for Linux (x86_64, aarch64; static) and macOS (Intel,
  Apple Silicon): `cargo binstall relu-review`, or download the archive for
  your platform from the [latest release](https://github.com/regit/relu/releases/latest)
  and put `relu` on your `PATH`. Each archive has a `.sha256` checksum.
- **From crates.io**: `cargo install --locked relu-review` (Rust 1.89 or newer).
  The crate is named `relu-review`, the command is `relu`.
- **With Nix**: `nix run github:regit/relu`, or use the flake's package or
  overlay.
- **From source**: `cargo install --locked --path .` in a clone.

## Usage

```
relu [-C <repo>] [--assistant claude|opencode] [--model <model>] [<revisions and git rev-list options>]

relu                              # history of HEAD
relu origin/master..my-branch     # a patch series
relu HEAD -- src/detect-engine.c  # commits touching a path
```

Claude is reached through the [Claude Code](https://claude.com/claude-code)
`claude` command, which must be installed and logged in. It runs inside the
reviewed repository with read-only tools (file reading, search, `git show`,
`git log`, `git blame`…), so it can look at the code around a change but cannot
modify anything. Each commit has its own conversation: follow-up questions
keep their context for as long as relu runs.

The commit list shows where branches and tags are: `[branch]` (bold for the
checked-out one), `<tag>` and `{remote/branch}`.
When the branch on screen was forked from a mainline branch that moved on
since (so `origin/main` itself is not in its history), the fork commit is
marked `(base: origin/main)`: the commits above it are the ones to review.

relu watches the repository: when commits arrive (for example from a Claude
Code session working in the same tree) the list updates in place and the new
commits are flagged. Use `--no-refresh` or `--no-bell` to turn this off.

Work not committed yet heads the list, as in tig: *Unstaged changes* (what
`git diff` shows) and *Staged changes* (`git diff --cached`), each when there
are some and the list ends at HEAD. They are reviewed like commits, Claude
included, and follow your edits as you make them. Untracked files are not
shown, and `f` and `S` only work on commits.

Code in the diff and in answers is coloured by syntax with the terminal's own
16 colours, and answers are rendered as markdown. Added and removed lines get
a background tint: pass `--light` on a light terminal, or `--no-highlight` to
go back to plain green and red lines.

To read the active code alone, `t` hides the tests in the diff, for every
commit, until pressed again; `--no-tests` (or `tests = false` in the
configuration file) starts that way. This leaves out the test files, known by
their names (`tests/`, `test_*.py`, `*_test.go`, `*.spec.ts`…), and the tests
inside other files: Rust items under `#[cfg(test)]` or `#[test]`, C code under
`#ifdef UNITTESTS`. While they are hidden, the title of
the diff starts with a `tests hidden` mark and the number of lines left out.
The list of changed files stays complete, and so does what Claude is given
when asked about the whole commit.

On a wide terminal (about 240 columns or more), the Claude pane sits beside
the diff instead of under it.

With `--layout diff-left`, the diff takes the left side at full height, and
the commits, the message and the Claude pane share the right one. On a wide
terminal, Claude gets its own column between the two.

On a tall terminal, such as a portrait screen (60 rows or more, and higher
than wide), the panes are stacked instead, each at full width: commits,
message, diff, then Claude. `--layout stacked` asks for this at any size, and
`--layout diff-right` for the usual columns. The message takes the rows it
needs, up to a quarter of the screen, and leaves the others to the diff.

When the message pane is wide enough (about 130 columns), the changed files
and their line counts are shown beside the message instead of after it.

The mouse works too: a click focuses a pane, picks a commit in the list or
moves the cursor to a line of the diff, and the wheel scrolls the pane under
the pointer. To select text for copying, press `M` to leave the mouse to the
terminal (and `M` again to take it back), hold Shift while dragging (in most
terminals), or start relu with `--no-mouse`.

### Local models

To keep the code on your machine, run the model with [Ollama](https://ollama.com),
with a context window of 64k tokens or more
(`OLLAMA_CONTEXT_LENGTH=65536 ollama serve`), through either agent:

- **Claude Code**: Ollama speaks the Anthropic API, so pointing `claude` at it
  is enough:

  ```
  ANTHROPIC_BASE_URL=http://localhost:11434 ANTHROPIC_AUTH_TOKEN=ollama ANTHROPIC_API_KEY= \
    relu --model qwen3-coder
  ```

- **OpenCode**, which finds a local Ollama by itself:

  ```
  relu --assistant opencode --model ollama/qwen3-coder
  ```

  relu starts one `opencode serve` of its own on the first question and stops
  it on exit, so the model stays loaded between questions. It adds two agents
  to your OpenCode configuration for that server only: one that reads (files,
  search, `git show`, `git log`, `git blame`, `git diff`, `git grep`,
  `git ls-files`), one that may also edit, for `f`. Everything else is
  denied, and nothing is asked. Its sessions are archived, out of your
  session list. Without `--model`, OpenCode uses its configured one.

The pane, the help and the messages then name the assistant in use.
Small models answer, but read the code around a change less well.

### Configuration file

Options used every time can be kept in `~/.config/relu/config.toml`
(`$XDG_CONFIG_HOME/relu/config.toml`), or in a file given with `--config`.
The command line wins over it. Each assistant has its own settings, so
`--assistant` alone switches to the other one with its model:

```toml
assistant = "opencode"     # the default one: "claude" or "opencode"
# Display, as the matching options (on/off ones are all on but light by default):
# layout = "diff-left"
# light = true
# highlight = false
# lsp = false
# mouse = false
# tests = false
# refresh = false
# bell = false

[opencode]
model = "ollama/qwen3-coder"

[claude]
model = "opus"
# program = "/opt/claude/bin/claude"
# Environment of its processes, e.g. to run Claude Code on Ollama:
# env = { ANTHROPIC_BASE_URL = "http://localhost:11434", ANTHROPIC_AUTH_TOKEN = "ollama", ANTHROPIC_API_KEY = "" }
```

An unknown setting is an error, so a typo does not go unnoticed.

## Keys

Press `?` at any time for the keys available in the current context.

| Key | Action |
| --- | --- |
| `j`/`k`, arrows, `PgUp`/`PgDn`, `g`/`G` | move or scroll in the focused pane |
| `Tab` / `Shift-Tab` | focus next / previous pane: commits, diff, Claude, message |
| `Enter` | from the commit list, go to the diff |
| `J`/`K` (or `n`/`p`) | next / previous commit, from any pane |
| `B` | first commit after the base branch (where it forked from main, master or its upstream): review a pull request in order from there with `K`/`p` |
| `[` / `]` | previous / next hunk |
| `{` / `}` | previous / next file |
| `<` | show 10 more lines of context around the hunk under the cursor |
| `>` | hide the lines last shown with `<` |
| `/` | search in the focused pane: the diff, the conversation, or the commit list (titles, hashes, branches and tags); case matters only if you type capitals |
| `n`/`N` | in a pane being searched, next / previous match (`Esc` ends the search, `J`/`K` still change commit) |
| `h`/`l` | scroll the diff sideways |
| `e` | ask Claude to explain the selected lines if any, else the hunk under the cursor (in the diff pane), else the commit |
| `E` | ask Claude to explain the whole commit |
| `v` | start / stop selecting lines in the diff |
| `a` | ask a question: about the selected lines, else about the lines still highlighted from the last question (`Esc` clears them), else about the commit |
| `f` | have Claude change the code: the same lines as `a`, in a new commit right after the one on screen |
| `r` | write a review comment, about the same lines as `a`, and copy it for the session working on the code; in the Claude pane, have Claude write the review |
| `S` `S` | squash the commit on screen into the one before it |
| `d` | look up a symbol of the diff line under the cursor, or of the code quoted in the answer on screen |
| `c` | show / hide the Claude pane (it otherwise shows on the commits with a conversation) |
| `y` | in the Claude pane, copy the last answer to the clipboard (as Markdown, through the terminal: OSC 52) |
| `t` | hide / show the tests in the diff |
| `M` | leave the mouse to the terminal to select text, or take it back |
| `z` | zoom the focused pane |
| `Esc` | drop the selection, else cancel the running request, else clear the highlight of the lines last asked about |
| `q` | back to the commit list, then quit (`Q` quits at once) |
| `?` | show the keys available here |

### Typing a question

The question line edits like a shell: `←`/`→` (or `Ctrl-b`/`Ctrl-f`) move
the cursor, `Ctrl-←`/`Ctrl-→` (or `Alt-b`/`Alt-f`) by word, `Home`/`End` (or
`Ctrl-a`/`Ctrl-e`) to the ends. `Backspace` and `Delete` (or `Ctrl-d`) delete a
character, `Ctrl-w` or `Alt-Backspace` the word before the cursor, `Ctrl-u` and
`Ctrl-k` everything before or after it. `Enter` sends, `Esc` gives up.

### Commenting for another session

When the code comes from a Claude Code session (or any other agent) open in
the same repository, `r` hands it your review comments. Type the comment, and
relu copies a prompt to the clipboard with the commit, the file and lines, the
part of the diff and your text: paste it in that session, which knows why the
code is the way it is. Claude in relu is not involved.

In the Claude pane there is nothing to type: `r` has Claude write its review
of the commit, with what came out of your conversation, and relu copies it
when it is done. It shows in the pane like any answer, to be read before it is
pasted. Nothing is copied when it has nothing to raise.

Either way, relu's Claude does not see the other session, so its view of the
code stays independent. As with `y`, the terminal must support OSC 52, and
each copy replaces the one before on the clipboard.

### Changing the code

`f` asks Claude for a change instead of an answer, about the selected lines,
the highlighted ones or the whole commit. Claude makes it in a temporary
worktree checked out at the commit on screen, so it edits exactly the code
being reviewed. The change is committed as `fixup! <subject>` right after that
commit, and the rest of the branch is replayed on top of it with git
cherry-pick, still in the temporary worktree. Only then does the branch move,
with `git reset --keep`, which refuses rather than lose uncommitted changes.

Claude is given your conversation about the commit, so the request can refer to
it ("apply that renaming"). When it has a question instead of a change, press
`f` again on that commit to answer it: the fix goes on from there. `Esc` drops
it.

When a later commit conflicts with the change, Claude resolves the conflict
and the result is shown in the Claude pane: `y` keeps it and goes on, `n` (or
`Esc`) drops the fix and leaves the branch as it was. A dropped fix stays
reachable as `refs/relu/fix-<commit>`.

Review the new commit like any other, then press `S` twice on it to squash it
into the commit it fixes. Only commits of the checked-out branch, with no
merge after them, can be changed this way.

### Symbol lookup

`d` lists the identifiers of the current line; press the letter in front of one
(a single identifier is looked up at once). The peek window that opens shows
the definition and the comment above it.

Where the definition comes from:

- A text search in the tree of the commit on screen answers at once. It
  needs no setup and recognises C, Rust and Python definitions.
- If `clangd` (C, C++), `rust-analyzer` (Rust), `pyright-langserver` (Python,
  part of pyright), `gopls` (Go, needs `go` too) or `typescript-language-server`
  (JavaScript, TypeScript, JSX) is installed, it is started
  on first use and its answer replaces the text search: documentation with
  signature and types, and the exact definition. The first answer can take
  a while as the server loads the project; the peek shows what it is waiting
  for. Pass `--no-lsp` to turn this off.
- The server is given the file as it is in the commit under review. Other
  files are read by the server from the working tree, so for old commits
  their definitions are marked `working tree` and may have moved since.
- clangd works best with a `compile_commands.json` in the repository;
  without one it often knows only the declaration in a header, and the text
  search then supplies the definition.
- Uses (`r`) are every line of the commit's tree containing the word. Those
  the language server recognises as the same symbol are marked `✓`; without
  a project index it only knows the uses in the file being looked at.

| Key | In the peek window |
| --- | --- |
| `j`/`k` | scroll |
| `Tab` | choose the next definition when several were found |
| `Enter` | open the file at the chosen definition (`d` works there too) |
| `r` | list where the symbol is used; `j`/`k` choose a use, `Enter` opens it, `r` goes back |
| `e` | ask Claude to explain the symbol |
| `q` / `Esc` | back one step |

## Build

```
cargo build --release          # needs git at run time
nix build                      # or: nix run . -- <args>
```

On NixOS, add the flake as an input and either use its overlay
(`relu.overlays.default`, then `pkgs.relu`) or install
`relu.packages.${system}.default` directly.

## License

Copyright (C) 2026 Eric Leblond

relu is free software: you can redistribute it and/or modify it under the
terms of the GNU General Public License as published by the Free Software
Foundation, either version 3 of the License, or (at your option) any later
version.

It is distributed in the hope that it will be useful, but WITHOUT ANY
WARRANTY; without even the implied warranty of MERCHANTABILITY or FITNESS FOR
A PARTICULAR PURPOSE. See [LICENSE](LICENSE) for the full text.
