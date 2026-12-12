mod app;
mod assistant;
mod prompt;
mod git;
mod text;
mod ui;

use std::path::PathBuf;
use std::time::Duration;

use anyhow::{Result, bail};
use clap::Parser;
use crossterm::event::{self, Event, KeyEventKind};
use ratatui::DefaultTerminal;

use app::App;

/// Review git history commit by commit, tig style.
#[derive(Parser)]
#[command(version, about)]
struct Cli {
    /// Repository to open (default: the current directory)
    #[arg(short = 'C', long, value_name = "PATH")]
    repo: Option<PathBuf>,

    /// Revisions and options, passed to `git rev-list`
    /// (e.g. `origin/master..my-branch`, `HEAD -- src/`). Default: HEAD
    #[arg(trailing_var_arg = true, allow_hyphen_values = true, value_name = "REVISIONS")]
    revs: Vec<String>,
}

fn main() -> Result<()> {
    let cli = Cli::parse();
    let repo = git::Repo::open(cli.repo.as_deref().unwrap_or(".".as_ref()))?;
    let commits = repo.list_commits(&cli.revs)?;
    if commits.is_empty() {
        bail!("no commits to show");
    }
    let mut app = App::new(repo, commits)?;

    let mut terminal = ratatui::init();
    let result = run(&mut terminal, &mut app);
    ratatui::restore();
    result
}

fn run(terminal: &mut DefaultTerminal, app: &mut App) -> Result<()> {
    while !app.quit {
        terminal.draw(|f| ui::draw(f, app))?;
        let mut wait = Duration::from_millis(250);
        // Handle every queued key before redrawing, so held keys stay responsive.
        while event::poll(wait)? {
            if let Event::Key(key) = event::read()?
                && key.kind == KeyEventKind::Press
            {
                app.on_key(key);
            }
            wait = Duration::ZERO;
        }
    }
    Ok(())
}
