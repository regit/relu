// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Eric Leblond

//! The configuration file: what would otherwise be repeated on every
//! command line. Options given on the command line win over it.
//!
//! ```toml
//! assistant = "opencode"   # or "claude"
//! light = true
//!
//! [opencode]
//! model = "ollama/qwen3-coder"
//!
//! [claude]
//! model = "opus"
//! # Environment of the assistant's processes, e.g. to reach Ollama:
//! # env = { ANTHROPIC_BASE_URL = "http://localhost:11434", ANTHROPIC_AUTH_TOKEN = "ollama", ANTHROPIC_API_KEY = "" }
//! ```

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use serde::Deserialize;

/// The coding agent that answers and changes the code.
#[derive(Clone, Copy, Debug, PartialEq, clap::ValueEnum, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Backend {
    /// Claude Code (`claude`)
    Claude,
    /// OpenCode (`opencode`), which also runs local models through Ollama
    Opencode,
}

/// Where the panes go.
#[derive(Clone, Copy, Debug, Default, PartialEq, clap::ValueEnum, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum PaneLayout {
    /// Stacked on a tall (portrait) terminal, else diff-right
    #[default]
    Auto,
    /// Commits and message on the left, diff and assistant on the right
    DiffRight,
    /// Diff on the left at full height, everything else on the right
    DiffLeft,
    /// Commits, message, diff and assistant one above the other, at full width
    Stacked,
}

#[derive(Debug, Default, PartialEq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    pub assistant: Option<Backend>,
    pub claude: Agent,
    pub opencode: Agent,
    pub layout: Option<PaneLayout>,
    pub light: Option<bool>,
    pub highlight: Option<bool>,
    pub lsp: Option<bool>,
    pub mouse: Option<bool>,
    /// Show the changes to tests in the diffs.
    pub tests: Option<bool>,
    pub refresh: Option<bool>,
    pub bell: Option<bool>,
}

/// How to run one of the assistants.
#[derive(Debug, Default, PartialEq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Agent {
    /// Executable, if not the usual one on the `PATH`.
    pub program: Option<String>,
    pub model: Option<String>,
    /// Set in the environment of its processes.
    pub env: BTreeMap<String, String>,
}

impl Config {
    /// `$XDG_CONFIG_HOME/relu/config.toml`, by default in `~/.config`.
    pub fn default_path() -> Option<PathBuf> {
        let base = std::env::var_os("XDG_CONFIG_HOME")
            .filter(|d| !d.is_empty())
            .map(PathBuf::from)
            .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))?;
        Some(base.join("relu").join("config.toml"))
    }

    /// Read `path` if given (it must exist), else the default file if there
    /// is one.
    pub fn load(path: Option<&Path>) -> Result<Self> {
        let (path, required) = match path {
            Some(p) => (p.to_path_buf(), true),
            None => match Self::default_path() {
                Some(p) => (p, false),
                None => return Ok(Self::default()),
            },
        };
        let text = match std::fs::read_to_string(&path) {
            Ok(text) => text,
            Err(e) if !required && e.kind() == std::io::ErrorKind::NotFound => return Ok(Self::default()),
            Err(e) => return Err(e).with_context(|| format!("cannot read {}", path.display())),
        };
        Self::parse(&text).with_context(|| format!("in {}", path.display()))
    }

    pub fn parse(text: &str) -> Result<Self> {
        Ok(toml::from_str(text)?)
    }

    pub fn agent(&self, backend: Backend) -> &Agent {
        match backend {
            Backend::Claude => &self.claude,
            Backend::Opencode => &self.opencode,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_every_setting() {
        let config = Config::parse(
            r#"
assistant = "opencode"
layout = "diff-left"
light = true
mouse = false

[opencode]
model = "ollama/qwen3-coder"
program = "/opt/opencode/bin/opencode"

[claude]
model = "opus"
env = { ANTHROPIC_BASE_URL = "http://localhost:11434", ANTHROPIC_API_KEY = "" }
"#,
        )
        .unwrap();
        assert_eq!(config.assistant, Some(Backend::Opencode));
        assert_eq!((config.light, config.mouse, config.bell), (Some(true), Some(false), None));
        assert_eq!(config.layout, Some(PaneLayout::DiffLeft));
        let opencode = config.agent(Backend::Opencode);
        assert_eq!(opencode.model.as_deref(), Some("ollama/qwen3-coder"));
        assert_eq!(opencode.program.as_deref(), Some("/opt/opencode/bin/opencode"));
        let claude = config.agent(Backend::Claude);
        assert_eq!(claude.env["ANTHROPIC_BASE_URL"], "http://localhost:11434");
        assert_eq!(claude.env["ANTHROPIC_API_KEY"], "");
        assert_eq!(Config::parse("").unwrap(), Config::default());
    }

    #[test]
    fn the_readme_sample_is_right() {
        let readme = include_str!("../README.md");
        let sample = readme.split("```toml\n").nth(1).and_then(|s| s.split("```").next()).unwrap();
        let config = Config::parse(sample).unwrap();
        assert_eq!(config.agent(Backend::Opencode).model.as_deref(), Some("ollama/qwen3-coder"));
        // Every setting shown commented out works too.
        let all: String = sample
            .lines()
            .map(|l| match l.strip_prefix("# ") {
                Some(setting) if setting.contains(" = ") => setting,
                _ => l,
            })
            .map(|l| format!("{l}\n"))
            .collect();
        let config = Config::parse(&all).unwrap();
        assert_eq!((config.light, config.bell), (Some(true), Some(false)));
        assert_eq!(config.layout, Some(PaneLayout::DiffLeft));
        assert_eq!(config.claude.env["ANTHROPIC_AUTH_TOKEN"], "ollama");
        assert_eq!(config.claude.program.as_deref(), Some("/opt/claude/bin/claude"));
    }

    #[test]
    fn mistakes_are_errors() {
        let error = Config::parse("asistant = \"claude\"").unwrap_err();
        assert!(format!("{error:#}").contains("unknown field `asistant`"), "{error:#}");
        let error = Config::parse("assistant = \"gpt\"").unwrap_err();
        assert!(format!("{error:#}").contains("unknown variant `gpt`"), "{error:#}");
        let error = Config::parse("[claude]\nmodle = \"opus\"").unwrap_err();
        assert!(format!("{error:#}").contains("unknown field `modle`"), "{error:#}");
    }

    #[test]
    fn the_default_file_may_be_missing_a_given_one_not() {
        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("none.toml");
        let error = Config::load(Some(&missing)).unwrap_err();
        assert!(format!("{error:#}").starts_with(&format!("cannot read {}", missing.display())), "{error:#}");
        let given = dir.path().join("relu.toml");
        std::fs::write(&given, "bell = false\n").unwrap();
        assert_eq!(Config::load(Some(&given)).unwrap().bell, Some(false));
        std::fs::write(&given, "bell = 3\n").unwrap();
        let error = Config::load(Some(&given)).unwrap_err();
        assert!(format!("{error:#}").starts_with(&format!("in {}", given.display())), "{error:#}");
    }
}
