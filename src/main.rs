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
use crossterm::event::{self, Event, KeyEventKind};
use ratatui::DefaultTerminal;

use app::App;
use assistant::ClaudeCli;

/// Review git history commit by commit, tig style, with Claude at hand to
/// explain a commit or the lines you select.
#[derive(Parser)]
#[command(version, about)]
struct Cli {
    /// Repository to open (default: the current directory)
    #[arg(short = 'C', long, value_name = "PATH")]
    repo: Option<PathBuf>,

    /// Model used by Claude (default: the one Claude Code is configured with)
    #[arg(long, value_name = "MODEL")]
    model: Option<String>,

    /// Claude Code executable
    #[arg(long, value_name = "PROGRAM", default_value = "claude")]
    claude: String,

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

    /// Use background colours suited to a light terminal
    #[arg(long)]
    light: bool,

    /// Revisions and options, passed to `git rev-list`
    /// (e.g. `origin/master..my-branch`, `HEAD -- src/`). Default: HEAD
    #[arg(trailing_var_arg = true, allow_hyphen_values = true, value_name = "REVISIONS")]
    revs: Vec<String>,
}

fn main() -> Result<()> {
    let cli = Cli::parse();
    let repo = git::Repo::open(cli.repo.as_deref().unwrap_or(".".as_ref()))?;
    let assistant = ClaudeCli { program: cli.claude, model: cli.model };
    let mut app = App::new(repo, cli.revs, Box::new(assistant))?;
    if cli.no_highlight {
        app.highlighter = None;
    }
    app.light = cli.light;
    if !cli.no_lsp {
        app.enable_lsp();
    }

    let mut terminal = ratatui::init();
    let result = run(&mut terminal, &mut app, cli.no_refresh, cli.no_bell);
    ratatui::restore();
    result
}

fn run(terminal: &mut DefaultTerminal, app: &mut App, no_refresh: bool, no_bell: bool) -> Result<()> {
    while !app.quit {
        terminal.draw(|f| ui::draw(f, app))?;
        // Wake up often while an answer is streaming in.
        let mut wait = Duration::from_millis(if app.busy() || app.flashing() || app.lookup_pending() { 40 } else { 250 });
        // Handle every queued key before redrawing, so held keys stay responsive.
        while event::poll(wait)? {
            if let Event::Key(key) = event::read()?
                && key.kind == KeyEventKind::Press
            {
                app.on_key(key);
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
