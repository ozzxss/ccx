use anyhow::{Context, Result};
use serde::Deserialize;
use std::path::PathBuf;

#[derive(Debug, Deserialize)]
pub struct Config {
    #[serde(default = "default_repo_roots")]
    pub repo_roots: Vec<String>,
    #[serde(default = "default_terminal")]
    pub terminal: String,
    /// Where handoffs, topics and the root chat open. Same values as `terminal`.
    #[serde(default = "default_handoff_terminal")]
    pub handoff_terminal: String,
    /// Home for non-repo topics (`<home>/<slug>/`) and the root chat (`<home>/_root/`).
    #[serde(default = "default_topics_home")]
    pub topics_home: String,
    /// Model used for the background "where I left off" / resolution summaries.
    #[serde(default = "default_summary_model")]
    pub summary_model: String,
    /// Prefix for new worktree dirs and branches: `<prefix>-<KEY>` / `<prefix>/<KEY>`.
    #[serde(default = "default_branch_prefix")]
    pub branch_prefix: String,
}

fn default_repo_roots() -> Vec<String> {
    vec!["~/aescape".to_string()]
}

fn default_terminal() -> String {
    "clipboard".to_string()
}

fn default_handoff_terminal() -> String {
    "warp".to_string()
}

fn default_topics_home() -> String {
    "~/aescape/topics".to_string()
}

fn default_summary_model() -> String {
    "haiku".to_string()
}

fn default_branch_prefix() -> String {
    "om".to_string()
}

impl Default for Config {
    fn default() -> Self {
        Self {
            repo_roots: default_repo_roots(),
            terminal: default_terminal(),
            handoff_terminal: default_handoff_terminal(),
            topics_home: default_topics_home(),
            summary_model: default_summary_model(),
            branch_prefix: default_branch_prefix(),
        }
    }
}

impl Config {
    pub fn load() -> Result<Self> {
        let path = config_path();
        if !path.is_file() {
            return Ok(Self::default());
        }
        let text = std::fs::read_to_string(&path).context("read config")?;
        let cfg: Config = toml::from_str(&text).context("parse config")?;
        Ok(cfg)
    }

    pub fn expanded_repo_roots(&self) -> Vec<PathBuf> {
        self.repo_roots.iter().map(|s| expand_tilde(s)).collect()
    }

    pub fn topics_home(&self) -> PathBuf {
        expand_tilde(&self.topics_home)
    }
}

fn config_path() -> PathBuf {
    dirs::config_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join("ccx")
        .join("config.toml")
}

pub fn expand_tilde(s: &str) -> PathBuf {
    if let Some(rest) = s.strip_prefix("~/") {
        if let Some(home) = dirs::home_dir() {
            return home.join(rest);
        }
    }
    if s == "~" {
        return dirs::home_dir().unwrap_or_else(|| PathBuf::from("."));
    }
    PathBuf::from(s)
}
