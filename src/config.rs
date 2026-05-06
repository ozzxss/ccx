use anyhow::{Context, Result};
use serde::Deserialize;
use std::path::PathBuf;

#[derive(Debug, Deserialize)]
pub struct Config {
    #[serde(default = "default_repo_roots")]
    pub repo_roots: Vec<String>,
    #[serde(default = "default_terminal")]
    pub terminal: String,
}

fn default_repo_roots() -> Vec<String> {
    vec!["~/aescape".to_string()]
}

fn default_terminal() -> String {
    "clipboard".to_string()
}

impl Default for Config {
    fn default() -> Self {
        Self {
            repo_roots: default_repo_roots(),
            terminal: default_terminal(),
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
