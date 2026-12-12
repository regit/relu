mod app;
mod assistant;
mod git;
mod prompt;
mod session;
mod text;
mod ui;

use std::path::PathBuf;
use std::time::Duration;

use anyhow::{Result, bail};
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
    let assistant = ClaudeCli { program: cli.claude, model: cli.model };
    let mut app = App::new(repo, commits, Box::new(assistant))?;

    let mut terminal = ratatui::init();
    let result = run(&mut terminal, &mut app);
    ratatui::restore();
    result
}

fn run(terminal: &mut DefaultTerminal, app: &mut App) -> Result<()> {
    while !app.quit {
        terminal.draw(|f| ui::draw(f, app))?;
        // Wake up often while an answer is streaming in.
        let mut wait = Duration::from_millis(if app.busy() { 40 } else { 250 });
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
    }
    Ok(())
}
