// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Eric Leblond

mod app;
mod assistant;
mod git;
mod highlight;
mod lsp;
mod markdown;
mod prompt;
mod session;
mod symbols;
mod text;
mod ui;

use std::io::Write;
use std::path::PathBuf;
use std::time::Duration;

use anyhow::Result;
use clap::Parser;
use crossterm::event::{self, DisableMouseCapture, EnableMouseCapture, Event, KeyEventKind};
use crossterm::execute;
use crossterm::terminal::SetTitle;
use ratatui::DefaultTerminal;

use app::App;
use assistant::{Assistant, ClaudeCli, OpenCodeCli};

/// Review git history commit by commit, tig style, with Claude at hand to
/// explain a commit or the lines you select.
#[derive(Parser)]
#[command(name = "relu", version, about)]
struct Cli {
    /// Repository to open (default: the current directory)
    #[arg(short = 'C', long, value_name = "PATH")]
    repo: Option<PathBuf>,

    /// Coding agent that answers and changes the code
    #[arg(long, value_enum, default_value_t = Backend::Claude)]
    assistant: Backend,

    /// Model used by the assistant (default: the one it is configured with).
    /// With OpenCode, as provider/model (e.g. ollama/qwen3-coder)
    #[arg(long, value_name = "MODEL")]
    model: Option<String>,

    /// Claude Code executable
    #[arg(long, value_name = "PROGRAM", default_value = "claude")]
    claude: String,

    /// OpenCode executable
    #[arg(long, value_name = "PROGRAM", default_value = "opencode")]
    opencode: String,

    /// Do not watch the repository for new commits
    #[arg(long)]
    no_refresh: bool,

    /// Do not ring the terminal bell when new commits arrive
    #[arg(long)]
    no_bell: bool,

    /// Do not colour code by syntax
    #[arg(long)]
    no_highlight: bool,

    /// Do not use language servers (clangd, rust-analyzer) for symbol lookup
    #[arg(long)]
    no_lsp: bool,

    /// Leave the mouse to the terminal (for selecting text) instead of
    /// using it to focus panes and scroll
    #[arg(long)]
    no_mouse: bool,

    /// Use background colours suited to a light terminal
    #[arg(long)]
    light: bool,

    /// Revisions and options, passed to `git rev-list`
    /// (e.g. `origin/master..my-branch`, `HEAD -- src/`). Default: HEAD
    #[arg(trailing_var_arg = true, allow_hyphen_values = true, value_name = "REVISIONS")]
    revs: Vec<String>,
}

#[derive(Clone, Copy, clap::ValueEnum)]
enum Backend {
    /// Claude Code (`claude`)
    Claude,
    /// OpenCode (`opencode`), which also runs local models through Ollama
    Opencode,
}

fn main() -> Result<()> {
    let cli = Cli::parse();
    let repo = git::Repo::open(cli.repo.as_deref().unwrap_or(".".as_ref()))?;
    let assistant: Box<dyn Assistant> = match cli.assistant {
        Backend::Claude => Box::new(ClaudeCli { program: cli.claude, model: cli.model }),
        Backend::Opencode => Box::new(OpenCodeCli::new(cli.opencode, cli.model)),
    };
    let mut app = App::new(repo, cli.revs, assistant)?;
    if cli.no_highlight {
        app.highlighter = None;
    }
    app.light = cli.light;
    if !cli.no_lsp {
        app.enable_lsp();
    }

    let mut terminal = ratatui::init();
    app.mouse = !cli.no_mouse;
    // Save the terminal's title (where it keeps a stack of them) to give it
    // back on exit; relu's own is set as it changes.
    print!("\x1b[22;0t");
    let result = run(&mut terminal, &mut app, cli.no_refresh, cli.no_bell);
    // Whatever was toggled with M, leave the mouse to the terminal.
    let _ = execute!(std::io::stdout(), DisableMouseCapture);
    print!("\x1b[23;0t");
    ratatui::restore();
    result
}

fn run(terminal: &mut DefaultTerminal, app: &mut App, no_refresh: bool, no_bell: bool) -> Result<()> {
    let mut title = String::new();
    let mut captured = false;
    while !app.quit {
        terminal.draw(|f| ui::draw(f, app))?;
        if app.mouse != captured {
            captured = app.mouse;
            if captured {
                execute!(std::io::stdout(), EnableMouseCapture)?;
            } else {
                execute!(std::io::stdout(), DisableMouseCapture)?;
            }
        }
        if let Some(text) = app.take_clipboard() {
            // OSC 52: the terminal puts the text on the system clipboard.
            print!("\x1b]52;c;{}\x07", text::base64(text.as_bytes()));
            std::io::stdout().flush()?;
        }
        if app.title() != title {
            title = app.title();
            execute!(std::io::stdout(), SetTitle(&title))?;
        }
        // Wake up often while an answer is streaming in.
        let mut wait =
            Duration::from_millis(if app.busy() || app.flashing() || app.lookup_pending() { 40 } else { 250 });
        // Handle every queued key before redrawing, so held keys stay responsive.
        while event::poll(wait)? {
            match event::read()? {
                Event::Key(key) if key.kind == KeyEventKind::Press => app.on_key(key),
                Event::Mouse(mouse) => app.on_mouse(mouse),
                _ => {}
            }
            wait = Duration::ZERO;
        }
        app.poll_assistant();
        app.poll_lookup();
        if !no_refresh {
            app.refresh();
        }
        if app.take_bell() && !no_bell {
            // Lets the terminal or window manager flag the window.
            print!("\x07");
            std::io::stdout().flush()?;
        }
    }
    Ok(())
}
