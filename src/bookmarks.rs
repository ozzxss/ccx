use anyhow::Result;
use serde_json::Value;
use std::fs;
use std::path::PathBuf;

#[derive(Debug, Clone)]
pub struct Bookmark {
    pub folder: String,
    pub title: String,
    pub url: String,
}

pub fn load_chrome() -> Result<Vec<Bookmark>> {
    let Some(home) = dirs::home_dir() else {
        return Ok(Vec::new());
    };
    let path: PathBuf = home.join(".config/google-chrome/Default/Bookmarks");
    if !path.is_file() {
        return Ok(Vec::new());
    }
    let text = fs::read_to_string(&path)?;
    let v: Value = serde_json::from_str(&text)?;
    let mut out = Vec::new();
    if let Some(roots) = v.get("roots").and_then(|r| r.as_object()) {
        for root_name in &["bookmark_bar", "other", "synced"] {
            if let Some(root) = roots.get(*root_name) {
                walk(root, "", &mut out);
            }
        }
    }
    Ok(out)
}

fn walk(n: &Value, folder_path: &str, out: &mut Vec<Bookmark>) {
    let name = n.get("name").and_then(|v| v.as_str()).unwrap_or("");
    let ty = n.get("type").and_then(|v| v.as_str()).unwrap_or("");
    if ty == "url" {
        let url = n.get("url").and_then(|v| v.as_str()).unwrap_or("");
        out.push(Bookmark {
            folder: folder_path.to_string(),
            title: name.to_string(),
            url: url.to_string(),
        });
    } else {
        let new_path = if folder_path.is_empty() {
            name.to_string()
        } else if name.is_empty() {
            folder_path.to_string()
        } else {
            format!("{} / {}", folder_path, name)
        };
        if let Some(arr) = n.get("children").and_then(|v| v.as_array()) {
            for c in arr {
                walk(c, &new_path, out);
            }
        }
    }
}

pub fn filter<'a>(bookmarks: &'a [Bookmark], query: &str) -> Vec<&'a Bookmark> {
    let q = query.to_lowercase();
    let terms: Vec<&str> = q.split_whitespace().collect();
    if terms.is_empty() {
        return bookmarks.iter().collect();
    }
    bookmarks
        .iter()
        .filter(|b| {
            let hay_title = b.title.to_lowercase();
            let hay_url = b.url.to_lowercase();
            let hay_folder = b.folder.to_lowercase();
            terms
                .iter()
                .all(|t| hay_title.contains(t) || hay_url.contains(t) || hay_folder.contains(t))
        })
        .collect()
}
