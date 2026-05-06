use anyhow::{Context, Result};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

/// Move a session JSONL and its companion directory (if any) to the ccx trash.
/// Returns the destination directory inside the trash for display.
pub fn trash_session(jsonl_path: &Path) -> Result<PathBuf> {
    if !jsonl_path.is_file() {
        anyhow::bail!("not a file: {}", jsonl_path.display());
    }
    let trash_dir = trash_root()?;
    fs::create_dir_all(&trash_dir).context("create trash dir")?;

    let ts = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);

    let file_name = jsonl_path
        .file_name()
        .and_then(|s| s.to_str())
        .ok_or_else(|| anyhow::anyhow!("invalid file name"))?;
    let id = jsonl_path
        .file_stem()
        .and_then(|s| s.to_str())
        .ok_or_else(|| anyhow::anyhow!("invalid stem"))?;

    let dest_jsonl = trash_dir.join(format!("{ts}-{file_name}"));
    if fs::rename(jsonl_path, &dest_jsonl).is_err() {
        fs::copy(jsonl_path, &dest_jsonl).context("copy jsonl to trash")?;
        fs::remove_file(jsonl_path).context("remove source jsonl after copy")?;
    }

    // Companion subagent/sidechain directory <id>/ next to the jsonl
    if let Some(parent) = jsonl_path.parent() {
        let side = parent.join(id);
        if side.is_dir() {
            let dest_side = trash_dir.join(format!("{ts}-{id}"));
            let _ = fs::rename(&side, &dest_side);
        }
    }

    Ok(dest_jsonl)
}

fn trash_root() -> Result<PathBuf> {
    let home = dirs::home_dir().ok_or_else(|| anyhow::anyhow!("no home dir"))?;
    Ok(home.join(".local/share/ccx/trash"))
}
