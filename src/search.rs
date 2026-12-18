use serde::Serialize;
use std::fs;
use std::io::{BufRead, BufReader};
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Mutex;

use crate::session::Session;
use crate::topics::{self, Topic};

#[derive(Debug, Serialize)]
pub struct TopicHit {
    pub key: String,
    pub status: &'static str,
    pub title: String,
    pub score: u32,
    pub snippet: String,
}

#[derive(Debug, Serialize)]
pub struct SessionHit {
    pub id: String,
    pub cwd: Option<String>,
    pub title: String,
    pub topic: Option<String>,
    pub mtime: u64,
    pub score: u32,
    pub snippet: String,
}

pub struct Results {
    pub topics: Vec<TopicHit>,
    pub sessions: Vec<SessionHit>,
}

/// All terms must appear (case-insensitive). Topics are matched on their card
/// (title, notes, resolution, session titles); sessions on the full text of
/// every user/assistant message, tool input and tool result in the transcript.
pub fn run(terms: &[String], sessions: &[Session], topics: &[Topic]) -> Results {
    let terms: Vec<String> = terms.iter().map(|t| t.to_ascii_lowercase()).filter(|t| !t.is_empty()).collect();
    if terms.is_empty() {
        return Results { topics: vec![], sessions: vec![] };
    }

    let mut topic_hits: Vec<TopicHit> = topics
        .iter()
        .filter_map(|t| {
            let blob = t.search_blob();
            if !terms.iter().all(|w| blob.contains(w.as_str())) {
                return None;
            }
            let mut score = 1;
            if let Some(r) = &t.resolution {
                let rl = r.to_ascii_lowercase();
                score += 5 * terms.iter().filter(|w| rl.contains(w.as_str())).count() as u32;
            }
            let tl = format!("{} {}", t.key, t.title).to_ascii_lowercase();
            score += 3 * terms.iter().filter(|w| tl.contains(w.as_str())).count() as u32;
            let snippet = t
                .resolution
                .as_deref()
                .into_iter()
                .chain(t.left_off.as_deref())
                .chain(t.open.as_deref())
                .find_map(|f| snippet_around(f, &terms))
                .unwrap_or_default();
            Some(TopicHit {
                key: t.key.clone(),
                status: t.status.label(),
                title: t.title.clone(),
                score,
                snippet,
            })
        })
        .collect();
    topic_hits.sort_by(|a, b| b.score.cmp(&a.score));

    // Transcript scan, in parallel over sessions.
    let topic_of = |id: &str| -> Option<String> {
        topics.iter().find(|t| t.sessions.iter().any(|s| s.id == id)).map(|t| t.key.clone())
    };
    let next = AtomicUsize::new(0);
    let hits: Mutex<Vec<SessionHit>> = Mutex::new(Vec::new());
    let workers = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(4).min(8);
    std::thread::scope(|scope| {
        for _ in 0..workers {
            scope.spawn(|| loop {
                let i = next.fetch_add(1, Ordering::Relaxed);
                let Some(s) = sessions.get(i) else { break };
                if let Some((score, snippet)) = scan_transcript(&s.path, &terms) {
                    hits.lock().unwrap().push(SessionHit {
                        id: s.id.clone(),
                        cwd: s.cwd.clone(),
                        title: s.display_title(),
                        topic: topic_of(&s.id),
                        mtime: topics::secs(s.mtime),
                        score,
                        snippet,
                    });
                }
            });
        }
    });
    let mut session_hits = hits.into_inner().unwrap();
    session_hits.sort_by(|a, b| b.score.cmp(&a.score).then(b.mtime.cmp(&a.mtime)));
    session_hits.truncate(15);

    Results { topics: topic_hits, sessions: session_hits }
}

fn scan_transcript(path: &Path, terms: &[String]) -> Option<(u32, String)> {
    let f = fs::File::open(path).ok()?;
    // Per term: matches in conversation (prompts, replies, tool inputs) vs in
    // tool output, which is mostly file dumps and logs and counts for less.
    let mut prose_n = vec![0u32; terms.len()];
    let mut tool_n = vec![0u32; terms.len()];
    let mut snippet: Option<String> = None;
    let mut snippet_is_prose = false;
    for line in BufReader::new(f).lines() {
        let Ok(line) = line else { break };
        if !(line.contains("\"type\":\"user\"") || line.contains("\"type\":\"assistant\"")) {
            continue;
        }
        let lower = line.to_ascii_lowercase();
        if !terms.iter().any(|t| lower.contains(t.as_str())) {
            continue;
        }
        let Ok(v) = serde_json::from_str::<serde_json::Value>(&line) else { continue };
        if v.get("isMeta").and_then(|m| m.as_bool()) == Some(true) {
            continue;
        }
        let (mut prose, mut tool) = (String::new(), String::new());
        collect_text(v.get("message").and_then(|m| m.get("content")).unwrap_or(&serde_json::Value::Null), &mut prose, &mut tool);
        for (text, counts, is_prose) in [(&prose, &mut prose_n, true), (&tool, &mut tool_n, false)] {
            let tl = text.to_ascii_lowercase();
            for (i, t) in terms.iter().enumerate() {
                counts[i] += tl.matches(t.as_str()).count() as u32;
            }
            if (snippet.is_none() || (is_prose && !snippet_is_prose)) && terms.iter().any(|t| tl.contains(t.as_str())) {
                snippet = snippet_around(text, terms);
                snippet_is_prose = is_prose;
            }
        }
    }
    if (0..terms.len()).any(|i| prose_n[i] + tool_n[i] == 0) {
        return None;
    }
    let score = (0..terms.len()).map(|i| 3 * prose_n[i].min(5) + tool_n[i].min(2)).sum();
    Some((score, snippet.unwrap_or_default()))
}

fn collect_text(v: &serde_json::Value, prose: &mut String, tool: &mut String) {
    match v {
        serde_json::Value::String(s) => {
            prose.push_str(s);
            prose.push('\n');
        }
        serde_json::Value::Array(a) => a.iter().for_each(|x| collect_text(x, prose, tool)),
        serde_json::Value::Object(o) => match o.get("type").and_then(|t| t.as_str()) {
            Some("thinking") => {}
            Some("tool_result") => {
                if let Some(c) = o.get("content") {
                    let mut ignored = String::new();
                    collect_text(c, tool, &mut ignored);
                    tool.push_str(&ignored);
                }
            }
            _ => o
                .iter()
                .filter(|(k, _)| k.as_str() != "signature")
                .for_each(|(_, x)| collect_text(x, prose, tool)),
        },
        _ => {}
    }
}

/// ~160 chars of `text` around the first term that occurs in it, on one line.
fn snippet_around(text: &str, terms: &[String]) -> Option<String> {
    let lower = text.to_ascii_lowercase();
    let pos = terms.iter().filter_map(|t| lower.find(t.as_str())).min()?;
    let start = text[..pos].char_indices().rev().nth(60).map(|(i, _)| i).unwrap_or(0);
    let end = text[pos..].char_indices().nth(100).map(|(i, _)| pos + i).unwrap_or(text.len());
    let one_line = text[start..end].split_whitespace().collect::<Vec<_>>().join(" ");
    Some(format!("{}{}{}", if start > 0 { "…" } else { "" }, one_line, if end < text.len() { "…" } else { "" }))
}
