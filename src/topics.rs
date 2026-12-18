use anyhow::{anyhow, Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crate::config::Config;
use crate::session::{self, Session};
use crate::worktree::Worktree;

/// Unassigned sessions this recent show up as one-session topics so nothing
/// you touched lately is invisible.
const PSEUDO_TOPIC_DAYS: u64 = 14;

// ───────────────────────────── state on disk ─────────────────────────────

pub fn state_dir() -> PathBuf {
    dirs::home_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join(".ccx")
}

fn topics_dir() -> PathBuf {
    state_dir().join("topics")
}

fn assignments_path() -> PathBuf {
    state_dir().join("assignments.json")
}

pub fn now_secs() -> u64 {
    secs(SystemTime::now())
}

pub fn secs(t: SystemTime) -> u64 {
    t.duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

pub fn systime(secs: u64) -> SystemTime {
    UNIX_EPOCH + Duration::from_secs(secs)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "kebab-case")]
pub enum Status {
    WaitingOnMe,
    #[default]
    Active,
    WaitingOnOthers,
    Parked,
    Done,
}

impl Status {
    const ALL: [Status; 5] = [
        Status::WaitingOnMe,
        Status::Active,
        Status::WaitingOnOthers,
        Status::Parked,
        Status::Done,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Status::WaitingOnMe => "waiting-on-me",
            Status::Active => "active",
            Status::WaitingOnOthers => "waiting-on-others",
            Status::Parked => "parked",
            Status::Done => "done",
        }
    }

    pub fn badge(self) -> &'static str {
        match self {
            Status::WaitingOnMe => "ME ",
            Status::Active => "ACT",
            Status::WaitingOnOthers => "WAI",
            Status::Parked => "PRK",
            Status::Done => "OK ",
        }
    }

    pub fn next(self) -> Status {
        let i = Self::ALL.iter().position(|s| *s == self).unwrap_or(0);
        Self::ALL[(i + 1) % Self::ALL.len()]
    }

    pub fn parse(s: &str) -> Option<Status> {
        match s.trim().to_ascii_lowercase().as_str() {
            "waiting-on-me" | "me" | "needs-me" => Some(Status::WaitingOnMe),
            "active" | "wip" => Some(Status::Active),
            "waiting-on-others" | "waiting" | "blocked" => Some(Status::WaitingOnOthers),
            "parked" | "park" => Some(Status::Parked),
            "done" | "closed" => Some(Status::Done),
            _ => None,
        }
    }
}

/// What the user (or a summary job) has recorded about a topic. Everything
/// else about a topic is derived from sessions and worktrees on each refresh.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Stored {
    #[serde(default)]
    pub status: Status,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub left_off: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub open: Option<String>,
    /// `last_active` of the topic when `left_off` was generated.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub left_off_for: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resolution: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resolved_at: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub created: Option<u64>,
}

pub fn sanitize_key(k: &str) -> String {
    k.chars()
        .map(|c| if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.') { c } else { '-' })
        .collect()
}

/// Ticket keys are upper case (`PLAT-2429`); everything else is a lower-case slug.
pub fn canon_key(s: &str) -> String {
    let up = s.trim().to_ascii_uppercase();
    if is_ticket(&up) {
        up
    } else {
        sanitize_key(s.trim()).to_ascii_lowercase()
    }
}

fn kind_of(key: &str) -> Kind {
    if is_ticket(key) {
        Kind::Ticket
    } else if key.starts_with("s-") && key.len() == 10 {
        Kind::Session
    } else {
        Kind::Dir
    }
}

fn stored_path(key: &str) -> PathBuf {
    topics_dir().join(format!("{}.json", sanitize_key(key)))
}

pub fn load_stored(key: &str) -> Stored {
    fs::read_to_string(stored_path(key))
        .ok()
        .and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or_default()
}

pub fn save_stored(key: &str, st: &Stored) -> Result<()> {
    let dir = topics_dir();
    fs::create_dir_all(&dir).context("create ~/.ccx/topics")?;
    let path = stored_path(key);
    let tmp = path.with_extension("json.tmp");
    fs::write(&tmp, serde_json::to_string_pretty(st)? + "\n").context("write topic")?;
    fs::rename(&tmp, &path).context("replace topic")?;
    Ok(())
}

pub fn update_stored(key: &str, f: impl FnOnce(&mut Stored)) -> Result<()> {
    let mut st = load_stored(key);
    if st.created.is_none() {
        st.created = Some(now_secs());
    }
    f(&mut st);
    save_stored(key, &st)
}

fn load_all_stored() -> HashMap<String, Stored> {
    let mut out = HashMap::new();
    let Ok(rd) = fs::read_dir(topics_dir()) else {
        return out;
    };
    for e in rd.flatten() {
        let p = e.path();
        if p.extension().and_then(|s| s.to_str()) != Some("json") {
            continue;
        }
        let Some(stem) = p.file_stem().and_then(|s| s.to_str()) else { continue };
        if let Some(st) = fs::read_to_string(&p).ok().and_then(|t| serde_json::from_str(&t).ok()) {
            out.insert(stem.to_string(), st);
        }
    }
    out
}

fn load_assignments() -> HashMap<String, String> {
    fs::read_to_string(assignments_path())
        .ok()
        .and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or_default()
}

pub fn assign_session(session_id: &str, key: &str) -> Result<()> {
    let mut m = load_assignments();
    m.insert(session_id.to_string(), key.to_string());
    fs::create_dir_all(state_dir())?;
    fs::write(assignments_path(), serde_json::to_string_pretty(&m)? + "\n")?;
    Ok(())
}

// ───────────────────────────── ticket detection ─────────────────────────────

const NOT_TICKETS: &[&str] = &[
    "UTF", "SHA", "ISO", "AES", "RSA", "TLS", "SSL", "TCP", "UDP", "USB", "PCI", "MD", "HTTP",
    "IPV", "RFC", "CVE", "GPT", "COVID",
];

/// First Jira-style key (`PLAT-2429`, `DVT-069`) in `s`.
pub fn find_ticket(s: &str) -> Option<String> {
    let b = s.as_bytes();
    let mut i = 0;
    while i < b.len() {
        if b[i].is_ascii_uppercase() && (i == 0 || !b[i - 1].is_ascii_alphanumeric()) {
            let mut j = i;
            while j < b.len() && b[j].is_ascii_uppercase() {
                j += 1;
            }
            if (2..=6).contains(&(j - i)) && j < b.len() && b[j] == b'-' {
                let mut k = j + 1;
                while k < b.len() && b[k].is_ascii_digit() {
                    k += 1;
                }
                if (1..=6).contains(&(k - j - 1)) && (k == b.len() || !b[k].is_ascii_alphanumeric()) {
                    if !NOT_TICKETS.contains(&&s[i..j]) {
                        return Some(s[i..k].to_string());
                    }
                }
            }
            i = j.max(i + 1);
            continue;
        }
        i += 1;
    }
    None
}

pub fn is_ticket(s: &str) -> bool {
    find_ticket(s).as_deref() == Some(s)
}

// ───────────────────────────── derived topics ─────────────────────────────

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    Ticket,
    Dir,
    Session,
}

#[derive(Debug, Clone, Serialize)]
pub struct SessionRef {
    pub id: String,
    pub cwd: Option<String>,
    pub title: String,
    pub first_prompt: Option<String>,
    pub mtime: u64,
    #[serde(skip)]
    pub path: PathBuf,
}

#[derive(Debug, Clone, Serialize)]
pub struct Topic {
    pub key: String,
    pub kind: Kind,
    pub title: String,
    pub status: Status,
    pub next: Option<String>,
    pub left_off: Option<String>,
    pub left_off_stale: bool,
    pub open: Option<String>,
    pub resolution: Option<String>,
    pub last_active: u64,
    /// Where to start a fresh session for this topic.
    pub cwd: Option<String>,
    /// Newest first.
    pub sessions: Vec<SessionRef>,
}

pub fn clip_title(s: &str, n: usize) -> String {
    let flat = s.split_whitespace().collect::<Vec<_>>().join(" ");
    if flat.chars().count() <= n {
        flat
    } else {
        format!("{}…", flat.chars().take(n.saturating_sub(1)).collect::<String>().trim_end())
    }
}

impl Topic {
    /// Short human label for a terminal tab, e.g. "PLAT-2409 · Rca plat-2409".
    pub fn tab_title(&self) -> String {
        let t = self.title.trim();
        let full = if t.is_empty() {
            self.key.clone()
        } else if self.kind == Kind::Session || t.to_ascii_uppercase().starts_with(&self.key.to_ascii_uppercase()) {
            t.to_string()
        } else {
            format!("{} · {}", self.key, t)
        };
        clip_title(&full, 40)
    }

    /// The place and session to resume: `claude --resume` only finds a session
    /// from the cwd it was recorded in, so these two always travel together.
    pub fn resume_target(&self) -> Option<(&str, &str)> {
        let s = self.sessions.iter().find(|s| s.cwd.as_deref().is_some_and(|c| Path::new(c).is_dir()))?;
        Some((s.cwd.as_deref()?, s.id.as_str()))
    }

    pub fn search_blob(&self) -> String {
        let mut b = format!("{} {}", self.key, self.title);
        for f in [&self.next, &self.left_off, &self.open, &self.resolution].into_iter().flatten() {
            b.push(' ');
            b.push_str(f);
        }
        for s in &self.sessions {
            b.push(' ');
            b.push_str(&s.title);
            if let Some(p) = &s.first_prompt {
                b.push(' ');
                b.push_str(p);
            }
        }
        b.to_ascii_lowercase()
    }
}

fn derive(s: &Session, wts: &[Worktree], home: &Path, now: u64) -> Option<(String, Kind)> {
    let cwd = s.cwd.as_deref().unwrap_or("");

    // Sessions run from the topics home are keyed by their directory; `_`
    // directories (the root chat) are not topics.
    if !cwd.is_empty() {
        if let Ok(rel) = Path::new(cwd).strip_prefix(home) {
            if let Some(c) = rel.components().next() {
                let slug = c.as_os_str().to_string_lossy().to_string();
                if slug.starts_with('_') {
                    return None;
                }
                let key = canon_key(&slug);
                return Some((key.clone(), kind_of(&key)));
            }
        }
    }

    let wt = wts.iter().find(|w| !w.is_main && w.path.to_string_lossy() == cwd);
    let in_worktree_dir = cwd.contains("/.claude/worktrees/");
    let dir_name = Path::new(cwd).file_name().and_then(|n| n.to_str());
    let candidates = [
        wt.and_then(|w| w.branch.as_deref()).and_then(find_ticket),
        if in_worktree_dir { dir_name.and_then(find_ticket) } else { None },
        s.git_branch.as_deref().and_then(find_ticket),
        s.custom_title.as_deref().and_then(find_ticket),
        s.ai_title.as_deref().and_then(find_ticket),
        s.first_prompt.as_deref().and_then(find_ticket),
    ];
    if let Some(t) = candidates.into_iter().flatten().next() {
        return Some((t, Kind::Ticket));
    }
    // A worktree with no ticket in its name is a topic of its own.
    if in_worktree_dir {
        if let Some(n) = dir_name {
            return Some((canon_key(n), Kind::Dir));
        }
    }
    if now.saturating_sub(secs(s.mtime)) <= PSEUDO_TOPIC_DAYS * 86_400 {
        let id8: String = s.id.chars().take(8).collect();
        return Some((format!("s-{id8}"), Kind::Session));
    }
    None
}

fn worktree_for_ticket<'a>(key: &str, wts: &'a [Worktree]) -> Option<&'a Worktree> {
    wts.iter().filter(|w| !w.is_main && w.path.is_dir()).find(|w| {
        w.branch.as_deref().and_then(find_ticket).as_deref() == Some(key)
            || w.path.file_name().and_then(|n| n.to_str()).and_then(find_ticket).as_deref() == Some(key)
    })
}

pub fn build(sessions: &[Session], worktrees: &[Worktree], cfg: &Config) -> Vec<Topic> {
    let home = cfg.topics_home();
    let assignments = load_assignments();
    let stored = load_all_stored();
    let now = now_secs();

    let mut groups: HashMap<String, (Kind, Vec<&Session>)> = HashMap::new();
    for s in sessions {
        let derived = match assignments.get(&s.id) {
            Some(k) => {
                let key = canon_key(k);
                Some((key.clone(), kind_of(&key)))
            }
            None => derive(s, worktrees, &home, now),
        };
        if let Some((key, kind)) = derived {
            groups.entry(key).or_insert_with(|| (kind, Vec::new())).1.push(s);
        }
    }
    for key in stored.keys() {
        groups.entry(key.clone()).or_insert_with(|| (kind_of(key), Vec::new()));
    }

    let mut out: Vec<Topic> = groups
        .into_iter()
        .map(|(key, (kind, mut ss))| {
            ss.sort_by(|a, b| b.mtime.cmp(&a.mtime));
            let mut seen = HashSet::new();
            ss.retain(|s| seen.insert(s.id.clone()));

            let st = stored.get(&key).cloned().unwrap_or_default();
            let last_active = ss.first().map(|s| secs(s.mtime)).unwrap_or(st.created.unwrap_or(0));
            let title = st
                .title
                .clone()
                .or_else(|| ss.first().map(|s| s.display_title()))
                .unwrap_or_else(|| key.clone());
            let cwd = worktree_for_ticket(&key, worktrees)
                .map(|w| w.path.to_string_lossy().to_string())
                .or_else(|| {
                    ss.iter()
                        .filter_map(|s| s.cwd.clone())
                        .find(|c| Path::new(c).is_dir())
                })
                .or_else(|| {
                    let d = home.join(&key);
                    d.is_dir().then(|| d.to_string_lossy().to_string())
                });
            let left_off_stale =
                st.left_off.is_some() && st.left_off_for.map_or(true, |t| t < last_active);
            Topic {
                kind,
                title,
                status: st.status,
                next: st.next,
                left_off: st.left_off,
                left_off_stale,
                open: st.open,
                resolution: st.resolution,
                last_active,
                cwd,
                sessions: ss
                    .iter()
                    .map(|s| SessionRef {
                        id: s.id.clone(),
                        cwd: s.cwd.clone(),
                        title: s.display_title(),
                        first_prompt: s.first_prompt.as_ref().map(|p| p.chars().take(300).collect()),
                        mtime: secs(s.mtime),
                        path: s.path.clone(),
                    })
                    .collect(),
                key,
            }
        })
        .collect();

    out.sort_by(|a, b| {
        status_rank(a.status)
            .cmp(&status_rank(b.status))
            .then(b.last_active.cmp(&a.last_active))
            .then(a.key.cmp(&b.key))
    });
    out
}

fn status_rank(s: Status) -> u8 {
    match s {
        Status::WaitingOnMe => 0,
        Status::Active => 1,
        Status::WaitingOnOthers => 2,
        Status::Parked => 3,
        Status::Done => 4,
    }
}

/// Exact key, then a unique key/title substring.
pub fn find_topic<'a>(topics: &'a [Topic], q: &str) -> Result<&'a Topic> {
    let key = canon_key(q);
    if let Some(t) = topics.iter().find(|t| t.key == key) {
        return Ok(t);
    }
    let ql = q.trim().to_ascii_lowercase();
    let hits: Vec<&Topic> = topics
        .iter()
        .filter(|t| t.key.to_ascii_lowercase().contains(&ql) || t.title.to_ascii_lowercase().contains(&ql))
        .collect();
    match hits.as_slice() {
        [t] => Ok(t),
        [] => Err(anyhow!("no topic matches '{q}' (try `ccx topics --all`)")),
        many => Err(anyhow!(
            "'{q}' is ambiguous: {}",
            many.iter().take(8).map(|t| t.key.as_str()).collect::<Vec<_>>().join(", ")
        )),
    }
}

// ───────────────────────────── summary jobs ─────────────────────────────

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Job {
    LeftOff,
    Resolution,
}

pub struct JobResult {
    pub key: String,
    pub job: Job,
    pub stamp: u64,
    pub result: std::result::Result<String, String>,
}

fn build_prompt(t: &Topic, job: Job) -> Result<String> {
    if t.sessions.is_empty() {
        return Err(anyhow!("topic {} has no sessions to summarize", t.key));
    }
    match job {
        Job::LeftOff => {
            let turns = session::read_turns(&t.sessions[0].path);
            let tail = session::tail_text(&turns, 7_000, 1_400);
            Ok(format!(
                "You are summarizing the end of a Claude Code working session so its owner can pick \
                 the work back up later.\n\nTopic: {} ({})\n\nTranscript tail, oldest first:\n---\n{}\n---\n\n\
                 Reply with exactly two lines, plain text, no markdown, no preamble:\n\
                 STATE: <what was done and where things stand, max 200 characters>\n\
                 OPEN: <what is unresolved or the very next step, max 200 characters>\n\
                 Use only facts in the transcript.",
                t.title, t.key, tail
            ))
        }
        Job::Resolution => {
            let mut body = String::new();
            for s in t.sessions.iter().take(3) {
                let turns = session::read_turns(&s.path);
                body.push_str(&format!(
                    "### Session {} — {}\nFirst prompt: {}\n\n{}\n\n",
                    &s.id[..8.min(s.id.len())],
                    s.title,
                    s.first_prompt.as_deref().unwrap_or("(none)"),
                    session::tail_text(&turns, 6_000, 1_400)
                ));
            }
            Ok(format!(
                "Write a resolution note for a finished piece of work, for its owner's future self who \
                 will have forgotten the details and will search for it by symptom.\n\n\
                 Topic: {} ({})\n\n{}\n\
                 Reply in plain text, no markdown, at most 8 lines, one per label, in this order \
                 (leave out a label only if the transcript says nothing about it):\n\
                 SYMPTOM: ...\nROOT CAUSE: ...\nFIX: ...\nPR/COMMITS: ...\nKEY FILES: ...\nFOLLOW-UPS: ...\n\
                 Use only facts present in the transcripts. Write \"unknown\" rather than guessing.",
                t.title, t.key, body
            ))
        }
    }
}

/// Run one summary job synchronously (spawns `claude -p`).
pub fn run_job(t: &Topic, job: Job, model: &str) -> Result<String> {
    let prompt = build_prompt(t, job)?;
    claude_oneshot(model, &prompt)
}

/// A single, tool-less, non-persisted `claude -p` call. Runs from the temp dir
/// with no MCP servers so it starts fast and leaves no session behind.
fn claude_oneshot(model: &str, prompt: &str) -> Result<String> {
    use std::io::Write;
    let mut child = Command::new("claude")
        .args(["-p", "--model", model, "--no-session-persistence", "--strict-mcp-config", "--disable-slash-commands", "--tools", ""])
        .current_dir(std::env::temp_dir())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .context("spawn `claude`")?;
    child
        .stdin
        .take()
        .context("claude stdin")?
        .write_all(prompt.as_bytes())
        .context("write prompt")?;
    let out = child.wait_with_output().context("wait for claude")?;
    if !out.status.success() {
        return Err(anyhow!(
            "claude -p failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    let text = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if text.is_empty() {
        return Err(anyhow!("claude -p returned nothing"));
    }
    Ok(text)
}

/// Store a finished job's output on the topic card.
pub fn apply_job(key: &str, job: Job, text: &str, stamp: u64) -> Result<()> {
    update_stored(key, |st| match job {
        Job::LeftOff => {
            let field = |label: &str| {
                text.lines()
                    .find_map(|l| l.trim().strip_prefix(label))
                    .map(|v| v.trim().to_string())
                    .filter(|v| !v.is_empty())
            };
            let state = field("STATE:");
            let open = field("OPEN:");
            if state.is_none() && open.is_none() {
                st.left_off = Some(text.trim().to_string());
                st.open = None;
            } else {
                st.left_off = state;
                st.open = open;
            }
            st.left_off_for = Some(stamp);
        }
        Job::Resolution => {
            st.resolution = Some(text.trim().to_string());
            st.resolved_at = Some(now_secs());
        }
    })
}

/// Create the card (and optionally the directory) for a topic that has no
/// sessions yet.
pub fn create(cfg: &Config, key: &str, title: &str, make_dir: bool) -> Result<PathBuf> {
    let key = canon_key(key);
    if key.is_empty() || key.starts_with('_') {
        return Err(anyhow!("invalid topic key"));
    }
    update_stored(&key, |st| {
        if !title.is_empty() {
            st.title = Some(title.to_string());
        }
    })?;
    let dir = cfg.topics_home().join(&key);
    if make_dir {
        fs::create_dir_all(&dir).context("create topic dir")?;
        let notes = dir.join("notes.md");
        if !notes.exists() {
            fs::write(&notes, format!("# {}\n\n", if title.is_empty() { &key } else { title }))?;
        }
    }
    Ok(dir)
}
