use anyhow::{Context, Result};
use serde::Deserialize;
use std::collections::HashMap;
use std::fs;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::time::SystemTime;
use walkdir::WalkDir;

#[derive(Debug, Clone)]
pub struct Session {
    pub id: String,
    pub path: PathBuf,
    pub cwd: Option<String>,
    pub git_branch: Option<String>,
    pub first_prompt: Option<String>,
    pub custom_title: Option<String>,
    pub size: u64,
    pub mtime: SystemTime,
}

#[derive(Deserialize)]
struct RawEvent {
    #[serde(rename = "type", default)]
    ty: Option<String>,
    #[serde(default)]
    cwd: Option<String>,
    #[serde(rename = "gitBranch", default)]
    git_branch: Option<String>,
    #[serde(rename = "isMeta", default)]
    is_meta: Option<bool>,
    #[serde(default)]
    message: Option<RawMessage>,
    #[serde(rename = "customTitle", default)]
    custom_title: Option<String>,
}

#[derive(Deserialize)]
struct RawMessage {
    #[serde(default)]
    content: Option<Content>,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum Content {
    Text(String),
    Parts(Vec<ContentPart>),
}

#[derive(Deserialize)]
struct ContentPart {
    #[serde(rename = "type", default)]
    ty: Option<String>,
    #[serde(default)]
    text: Option<String>,
}

const SKIP_PREFIXES: &[&str] = &[
    "<command-name>",
    "<command-message>",
    "<command-args>",
    "<local-command-",
];

const SCAN_LINE_BUDGET: usize = 500;

pub fn scan(projects_root: &Path) -> Result<Vec<Session>> {
    let mut out = Vec::new();
    if !projects_root.is_dir() {
        return Ok(out);
    }
    for entry in WalkDir::new(projects_root).max_depth(2).min_depth(2) {
        let entry = match entry {
            Ok(e) => e,
            Err(_) => continue,
        };
        let path = entry.path();
        if path.extension().and_then(|s| s.to_str()) != Some("jsonl") {
            continue;
        }
        let fallback_cwd = path
            .parent()
            .and_then(|p| p.file_name())
            .and_then(|n| n.to_str())
            .and_then(decode_project_dir);
        if let Ok(s) = read_session(path, fallback_cwd) {
            out.push(s);
        }
    }
    Ok(out)
}

fn decode_project_dir(name: &str) -> Option<PathBuf> {
    let stripped = name.strip_prefix('-')?;
    let decoded = format!("/{}", stripped.replace('-', "/"));
    let p = PathBuf::from(&decoded);
    if p.is_dir() { Some(p) } else { None }
}

fn read_session(path: &Path, fallback_cwd: Option<PathBuf>) -> Result<Session> {
    let id = path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("?")
        .to_string();
    let meta = fs::metadata(path).context("stat session")?;
    let size = meta.len();
    let mtime = meta.modified().unwrap_or(SystemTime::UNIX_EPOCH);

    let mut cwd: Option<String> = None;
    let mut git_branch: Option<String> = None;
    let mut first_prompt: Option<String> = None;

    {
        let f = fs::File::open(path).context("open session")?;
        let reader = BufReader::new(f);
        for (i, line) in reader.lines().enumerate() {
            if i >= SCAN_LINE_BUDGET {
                break;
            }
            let line = match line {
                Ok(l) => l,
                Err(_) => break,
            };
            if line.is_empty() {
                continue;
            }
            let ev: RawEvent = match serde_json::from_str(&line) {
                Ok(ev) => ev,
                Err(_) => continue,
            };
            if cwd.is_none() && ev.cwd.is_some() {
                cwd = ev.cwd.clone();
            }
            if git_branch.is_none() && ev.git_branch.is_some() {
                git_branch = ev.git_branch.clone();
            }
            if first_prompt.is_none() && is_real_user_prompt(&ev) {
                first_prompt = extract_prompt_text(&ev);
            }
            if cwd.is_some() && first_prompt.is_some() {
                break;
            }
        }
    }

    // A session can be renamed multiple times over its life, and the rename
    // can land anywhere in the file (not just the first SCAN_LINE_BUDGET
    // lines) — scan the whole file for customTitle events, keeping the last
    // one. Cheap substring pre-check avoids parsing JSON for most lines.
    let mut custom_title: Option<String> = None;
    {
        let f = fs::File::open(path).context("open session (title pass)")?;
        let reader = BufReader::new(f);
        for line in reader.lines() {
            let line = match line {
                Ok(l) => l,
                Err(_) => break,
            };
            if !line.contains("\"customTitle\"") {
                continue;
            }
            let ev: RawEvent = match serde_json::from_str(&line) {
                Ok(ev) => ev,
                Err(_) => continue,
            };
            if ev.ty.as_deref() == Some("custom-title") && ev.custom_title.is_some() {
                custom_title = ev.custom_title;
            }
        }
    }

    // If the recorded cwd no longer exists, fall back to the path decoded from the
    // Claude project directory name (handles repo moves/renames).
    let resolved_cwd = match &cwd {
        Some(c) if std::path::Path::new(c).is_dir() => cwd,
        _ => fallback_cwd
            .map(|p| p.to_string_lossy().to_string())
            .or(cwd),
    };

    Ok(Session {
        id,
        path: path.to_path_buf(),
        cwd: resolved_cwd,
        git_branch,
        first_prompt,
        custom_title,
        size,
        mtime,
    })
}

fn is_real_user_prompt(ev: &RawEvent) -> bool {
    if ev.ty.as_deref() != Some("user") {
        return false;
    }
    if ev.is_meta == Some(true) {
        return false;
    }
    let text = match extract_raw_text(ev) {
        Some(t) => t,
        None => return false,
    };
    let head = text.trim_start();
    !SKIP_PREFIXES.iter().any(|p| head.starts_with(p))
}

fn extract_raw_text(ev: &RawEvent) -> Option<String> {
    let msg = ev.message.as_ref()?;
    let content = msg.content.as_ref()?;
    match content {
        Content::Text(s) => Some(s.clone()),
        Content::Parts(parts) => parts
            .iter()
            .find(|p| p.ty.as_deref() == Some("text"))
            .and_then(|p| p.text.clone()),
    }
}

fn extract_prompt_text(ev: &RawEvent) -> Option<String> {
    let raw = extract_raw_text(ev)?;
    let collapsed: String = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    Some(collapsed)
}

impl Session {
    /// A human-friendly title: the Claude-generated custom title if present,
    /// otherwise a short snippet of the first user prompt, otherwise "(untitled)".
    pub fn display_title(&self) -> String {
        if let Some(t) = &self.custom_title {
            return t.clone();
        }
        if let Some(p) = &self.first_prompt {
            let snippet: String = p.chars().take(60).collect();
            if p.chars().count() > 60 {
                return format!("{snippet}…");
            }
            if !snippet.trim().is_empty() {
                return snippet;
            }
        }
        "(untitled)".to_string()
    }
}

pub fn group_by_cwd(sessions: Vec<Session>) -> HashMap<String, Vec<Session>> {
    let mut map: HashMap<String, Vec<Session>> = HashMap::new();
    for s in sessions {
        let key = s.cwd.clone().unwrap_or_else(|| "?".to_string());
        map.entry(key).or_default().push(s);
    }
    for v in map.values_mut() {
        v.sort_by(|a, b| b.mtime.cmp(&a.mtime));
    }
    map
}
