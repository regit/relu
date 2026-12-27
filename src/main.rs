// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Eric Leblond

mod app;
mod assistant;
mod config;
mod git;
mod highlight;
mod lsp;
mod markdown;
mod prompt;
mod session;
mod symbols;
mod test_code;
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
use config::{Backend, Config, PaneLayout};

/// Review git history commit by commit, tig style, with Claude at hand to
/// explain a commit or the lines you select.
///
/// Defaults for the options can be kept in ~/.config/relu/config.toml (see
/// the README); the command line wins over them.
#[derive(Parser)]
#[command(name = "relu", version, about)]
struct Cli {
    /// Repository to open (default: the current directory)
    #[arg(short = 'C', long, value_name = "PATH")]
    repo: Option<PathBuf>,

    /// Configuration file (default: $XDG_CONFIG_HOME/relu/config.toml, if any)
    #[arg(long, value_name = "PATH")]
    config: Option<PathBuf>,

    /// Coding agent that answers and changes the code [default: claude]
    #[arg(long, value_enum)]
    assistant: Option<Backend>,

    /// Model used by the assistant (default: the one it is configured with).
    /// With OpenCode, as provider/model (e.g. ollama/qwen3-coder)
    #[arg(long, value_name = "MODEL")]
    model: Option<String>,

    /// Claude Code executable [default: claude]
    #[arg(long, value_name = "PROGRAM")]
    claude: Option<String>,

    /// OpenCode executable [default: opencode]
    #[arg(long, value_name = "PROGRAM")]
    opencode: Option<String>,

    /// Where the panes go [default: auto]
    #[arg(long, value_enum)]
    layout: Option<PaneLayout>,

    /// Do not watch the repository for new commits
    #[arg(long)]
    no_refresh: bool,

    /// Do not ring the terminal bell when new commits arrive
    #[arg(long)]
    no_bell: bool,

    /// Do not colour code by syntax
    #[arg(long)]
    no_highlight: bool,

    /// Do not use language servers (clangd, rust-analyzer, pyright, gopls,
    /// typescript-language-server) for symbol lookup
    #[arg(long)]
    no_lsp: bool,

    /// Leave the mouse to the terminal (for selecting text) instead of
    /// using it to focus panes and scroll
    #[arg(long)]
    no_mouse: bool,

    /// Leave tests out of the diffs (t shows them)
    #[arg(long)]
    no_tests: bool,

    /// Use background colours suited to a light terminal
    #[arg(long)]
    light: bool,

    /// Revisions and options, passed to `git rev-list`
    /// (e.g. `origin/master..my-branch`, `HEAD -- src/`). Default: HEAD
    #[arg(trailing_var_arg = true, allow_hyphen_values = true, value_name = "REVISIONS")]
    revs: Vec<String>,
}

/// The settings in effect: the command line over the configuration file.
struct Settings {
    backend: Backend,
    program: String,
    model: Option<String>,
    env: std::collections::BTreeMap<String, String>,
    refresh: bool,
    bell: bool,
    highlight: bool,
    lsp: bool,
    mouse: bool,
    tests: bool,
    light: bool,
    layout: PaneLayout,
}

impl Settings {
    fn new(cli: &Cli, config: Config) -> Self {
        let backend = cli.assistant.or(config.assistant).unwrap_or(Backend::Claude);
        let (program, default) = match backend {
            Backend::Claude => (&cli.claude, "claude"),
            Backend::Opencode => (&cli.opencode, "opencode"),
        };
        let agent = config.agent(backend);
        // A flag turns a feature off; the file may set it either way.
        let on = |off: bool, set: Option<bool>| !off && set.unwrap_or(true);
        Self {
            backend,
            program: program.clone().or(agent.program.clone()).unwrap_or_else(|| default.into()),
            model: cli.model.clone().or(agent.model.clone()),
            env: agent.env.clone(),
            refresh: on(cli.no_refresh, config.refresh),
            bell: on(cli.no_bell, config.bell),
            highlight: on(cli.no_highlight, config.highlight),
            lsp: on(cli.no_lsp, config.lsp),
            mouse: on(cli.no_mouse, config.mouse),
            tests: on(cli.no_tests, config.tests),
            light: cli.light || config.light.unwrap_or(false),
            layout: cli.layout.or(config.layout).unwrap_or_default(),
        }
    }

    fn assistant(self) -> Box<dyn Assistant> {
        match self.backend {
            Backend::Claude => Box::new(ClaudeCli { program: self.program, model: self.model, env: self.env }),
            Backend::Opencode => {
                let mut opencode = OpenCodeCli::new(self.program, self.model);
                opencode.env = self.env;
                Box::new(opencode)
            }
        }
    }
}

fn main() -> Result<()> {
    let cli = Cli::parse();
    let settings = Settings::new(&cli, Config::load(cli.config.as_deref())?);
    let repo = git::Repo::open(cli.repo.as_deref().unwrap_or(".".as_ref()))?;
    let (refresh, bell, highlight, lsp, mouse, light) =
        (settings.refresh, settings.bell, settings.highlight, settings.lsp, settings.mouse, settings.light);
    let (layout, tests) = (settings.layout, settings.tests);
    let mut app = App::new(repo, cli.revs, settings.assistant())?;
    if !highlight {
        app.highlighter = None;
    }
    app.light = light;
    app.layout = layout;
    if !tests {
        app.toggle_tests();
        app.status.clear();
    }
    if lsp {
        app.enable_lsp();
    }

    let mut terminal = ratatui::init();
    app.mouse = mouse;
    // Save the terminal's title (where it keeps a stack of them) to give it
    // back on exit; relu's own is set as it changes.
    print!("\x1b[22;0t");
    let result = run(&mut terminal, &mut app, !refresh, !bell);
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

#[cfg(test)]
mod tests {
    use super::*;

    fn settings(args: &[&str], config: &str) -> Settings {
        let cli = Cli::parse_from(std::iter::once("relu").chain(args.iter().copied()));
        Settings::new(&cli, Config::parse(config).unwrap())
    }

    #[test]
    fn the_command_line_wins_over_the_file() {
        // Nothing anywhere.
        let s = settings(&[], "");
        assert_eq!((s.backend, s.program.as_str(), s.model), (Backend::Claude, "claude", None));
        assert!(s.refresh && s.bell && s.highlight && s.lsp && s.mouse && s.tests && !s.light);
        assert_eq!(s.layout, PaneLayout::Auto);

        let file = r#"
assistant = "opencode"
light = true
layout = "diff-left"
mouse = false
tests = false
[opencode]
model = "ollama/qwen3-coder"
env = { OLLAMA_HOST = "box:11434" }
[claude]
model = "opus"
program = "/opt/claude"
"#;
        // The file alone.
        let s = settings(&[], file);
        assert_eq!((s.backend, s.program.as_str()), (Backend::Opencode, "opencode"));
        assert_eq!(s.model.as_deref(), Some("ollama/qwen3-coder"));
        assert_eq!(s.env["OLLAMA_HOST"], "box:11434");
        assert!(s.light && !s.mouse && !s.tests && s.bell);
        assert_eq!(s.layout, PaneLayout::DiffLeft);
        assert_eq!(settings(&["--layout", "diff-right"], file).layout, PaneLayout::DiffRight);
        // Another assistant: its own settings from the file.
        let s = settings(&["--assistant", "claude"], file);
        assert_eq!((s.backend, s.program.as_str()), (Backend::Claude, "/opt/claude"));
        assert_eq!(s.model.as_deref(), Some("opus"));
        assert!(s.env.is_empty());
        // Options given win.
        let s = settings(&["--model", "qwen3:8b", "--opencode", "/bin/oc", "--no-bell", "origin/main.."], file);
        assert_eq!((s.program.as_str(), s.model.as_deref()), ("/bin/oc", Some("qwen3:8b")));
        assert!(!s.bell);
        assert!(!settings(&["--no-tests"], "tests = true").tests);
    }
}
