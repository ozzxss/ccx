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
    pub ai_title: Option<String>,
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
    #[serde(rename = "aiTitle", default)]
    ai_title: Option<String>,
    #[serde(rename = "isSidechain", default)]
    is_sidechain: Option<bool>,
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
        let dir_name = path
            .parent()
            .and_then(|p| p.file_name())
            .and_then(|n| n.to_str())
            .unwrap_or("");
        let fallback_cwd = decode_project_dir(dir_name);
        if let Ok(s) = read_session(path, dir_name, fallback_cwd) {
            out.push(s);
        }
    }
    Ok(out)
}

/// Claude names a project directory after the session's cwd with every
/// non-alphanumeric character replaced by `-`. `claude --resume` only finds a
/// session when run from a cwd that encodes to the directory the file lives in.
pub fn encode_path(p: &str) -> String {
    p.chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect()
}

fn decode_project_dir(name: &str) -> Option<PathBuf> {
    let stripped = name.strip_prefix('-')?;
    let decoded = format!("/{}", stripped.replace('-', "/"));
    let p = PathBuf::from(&decoded);
    if p.is_dir() { Some(p) } else { None }
}

fn read_session(path: &Path, dir_name: &str, fallback_cwd: Option<PathBuf>) -> Result<Session> {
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
    let mut command_prompt: Option<String> = None;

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
            if command_prompt.is_none() {
                command_prompt = extract_command_prompt(&ev);
            }
            if cwd.is_some() && first_prompt.is_some() {
                break;
            }
        }
    }
    // Sessions opened with a slash command (e.g. `/rca DVT-069`) have no plain
    // user prompt; show the command itself rather than nothing.
    let first_prompt = first_prompt.or(command_prompt);

    // The cwd whose encoding names the project dir this file lives in is the
    // only one `claude --resume` can find the session from. It is usually the
    // first recorded cwd, but not when a session was forked/renamed across
    // worktrees — then look for it elsewhere in the file.
    let mut dir_cwd: Option<String> = cwd
        .as_deref()
        .filter(|c| encode_path(c) == dir_name)
        .map(str::to_string);

    // A session can be renamed multiple times over its life, and the rename
    // can land anywhere in the file (not just the first SCAN_LINE_BUDGET
    // lines) — scan the whole file for title events, keeping the last of each
    // kind. Cheap substring pre-check avoids parsing JSON for most lines.
    let mut custom_title: Option<String> = None;
    let mut ai_title: Option<String> = None;
    {
        let f = fs::File::open(path).context("open session (title pass)")?;
        let reader = BufReader::new(f);
        for line in reader.lines() {
            let line = match line {
                Ok(l) => l,
                Err(_) => break,
            };
            let is_title = line.contains("\"customTitle\"") || line.contains("\"aiTitle\"");
            let is_cwd = dir_cwd.is_none() && line.contains("\"cwd\"");
            if !is_title && !is_cwd {
                continue;
            }
            let ev: RawEvent = match serde_json::from_str(&line) {
                Ok(ev) => ev,
                Err(_) => continue,
            };
            if is_cwd {
                if let Some(c) = ev.cwd.as_deref().filter(|c| encode_path(c) == dir_name) {
                    dir_cwd = Some(c.to_string());
                }
            }
            match ev.ty.as_deref() {
                Some("custom-title") if ev.custom_title.is_some() => custom_title = ev.custom_title,
                Some("ai-title") if ev.ai_title.is_some() => ai_title = ev.ai_title,
                _ => {}
            }
        }
    }

    // Prefer the cwd that matches the project dir; otherwise an existing
    // recorded cwd; otherwise the (lossy) path decoded from the dir name, which
    // handles repo moves/renames.
    let resolved_cwd = dir_cwd
        .or_else(|| cwd.clone().filter(|c| Path::new(c).is_dir()))
        .or_else(|| fallback_cwd.map(|p| p.to_string_lossy().to_string()))
        .or(cwd);

    Ok(Session {
        id,
        path: path.to_path_buf(),
        cwd: resolved_cwd,
        git_branch,
        first_prompt,
        custom_title,
        ai_title,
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

/// For a user event that is a slash-command invocation, `"/name args"`.
fn extract_command_prompt(ev: &RawEvent) -> Option<String> {
    if ev.ty.as_deref() != Some("user") || ev.is_meta == Some(true) {
        return None;
    }
    let text = extract_raw_text(ev)?;
    let name = tag_value(&text, "command-name")?;
    let args = tag_value(&text, "command-args").unwrap_or_default();
    let joined = format!("{name} {args}");
    Some(joined.split_whitespace().collect::<Vec<_>>().join(" "))
}

fn tag_value(text: &str, tag: &str) -> Option<String> {
    let open = format!("<{tag}>");
    let start = text.find(&open)? + open.len();
    let end = text[start..].find(&format!("</{tag}>"))? + start;
    Some(text[start..end].to_string())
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
    /// A human-friendly title: the user's `/rename` title if present, then
    /// Claude's auto-generated title, otherwise a short snippet of the first
    /// user prompt, otherwise "(untitled)".
    pub fn display_title(&self) -> String {
        if let Some(t) = self.custom_title.as_ref().or(self.ai_title.as_ref()) {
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

/// One human-readable message from a transcript.
pub struct Turn {
    pub role: &'static str,
    pub text: String,
}

/// User prompts and assistant text from a transcript, oldest first. Tool calls,
/// tool results, meta/skill injections and sub-agent chatter are left out.
pub fn read_turns(path: &Path) -> Vec<Turn> {
    let mut out = Vec::new();
    let Ok(f) = fs::File::open(path) else {
        return out;
    };
    for line in BufReader::new(f).lines() {
        let Ok(line) = line else { break };
        if !(line.contains("\"type\":\"user\"") || line.contains("\"type\":\"assistant\"")) {
            continue;
        }
        let Ok(ev) = serde_json::from_str::<RawEvent>(&line) else {
            continue;
        };
        if ev.is_sidechain == Some(true) {
            continue;
        }
        match ev.ty.as_deref() {
            Some("user") if is_real_user_prompt(&ev) => {
                if let Some(text) = extract_prompt_text(&ev) {
                    out.push(Turn { role: "USER", text });
                }
            }
            Some("assistant") => {
                if let Some(text) = extract_all_text(&ev) {
                    out.push(Turn { role: "CLAUDE", text });
                }
            }
            _ => {}
        }
    }
    out
}

fn extract_all_text(ev: &RawEvent) -> Option<String> {
    let content = ev.message.as_ref()?.content.as_ref()?;
    let text = match content {
        Content::Text(s) => s.clone(),
        Content::Parts(parts) => parts
            .iter()
            .filter(|p| p.ty.as_deref() == Some("text"))
            .filter_map(|p| p.text.as_deref())
            .collect::<Vec<_>>()
            .join("\n"),
    };
    let text = text.trim().to_string();
    if text.is_empty() { None } else { Some(text) }
}

/// The last `max_chars` worth of turns, oldest first, each turn clipped.
pub fn tail_text(turns: &[Turn], max_chars: usize, per_turn: usize) -> String {
    let mut chunks: Vec<String> = Vec::new();
    let mut used = 0usize;
    for t in turns.iter().rev() {
        let mut text: String = t.text.chars().take(per_turn).collect();
        if t.text.chars().count() > per_turn {
            text.push('…');
        }
        let chunk = format!("{}: {}", t.role, text);
        used += chunk.chars().count() + 2;
        if used > max_chars && !chunks.is_empty() {
            break;
        }
        chunks.push(chunk);
    }
    chunks.reverse();
    chunks.join("\n\n")
}
