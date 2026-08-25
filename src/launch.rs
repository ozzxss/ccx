use anyhow::{Context, Result};
use std::fs;
use std::path::Path;
use std::process::{Command, Stdio};

const CCX_TASK_LABEL: &str = "ccx: resume Claude session";

pub fn open_url(url: &str) -> Result<()> {
    Command::new("xdg-open")
        .arg(url)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .context("spawn `xdg-open`")?;
    Ok(())
}

/// Open VS Code at `worktree` with a tasks.json that auto-runs
/// `claude --resume <session_id>` in the integrated terminal on folder open.
///
/// Returns true if `.vscode/tasks.json` was created or modified.
/// Caller is responsible for any clipboard fallback for the "already-open" case.
pub fn open_vscode_with_integrated_resume(worktree: &Path, session_id: Option<&str>) -> Result<bool> {
    let modified = write_resume_task(worktree, session_id)?;

    Command::new("code")
        .arg(worktree)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .context("spawn `code`")?;

    Ok(modified)
}

pub fn write_resume_task(worktree: &Path, session_id: Option<&str>) -> Result<bool> {
    let vscode_dir = worktree.join(".vscode");
    fs::create_dir_all(&vscode_dir).context("create .vscode dir")?;
    let tasks_path = vscode_dir.join("tasks.json");
    upsert_ccx_task(&tasks_path, session_id)
}

fn upsert_ccx_task(path: &Path, session_id: Option<&str>) -> Result<bool> {
    let command = match session_id {
        Some(id) => format!("claude --resume {}", id),
        None => "claude".to_string(),
    };
    let new_task = serde_json::json!({
        "label": CCX_TASK_LABEL,
        "type": "shell",
        "command": command,
        "presentation": {
            "reveal": "always",
            "panel": "new",
            "focus": true,
            "clear": false
        },
        "runOptions": {
            "runOn": "folderOpen"
        },
        "problemMatcher": []
    });

    let mut root: serde_json::Value = if path.is_file() {
        match fs::read_to_string(path) {
            Ok(text) if text.trim().is_empty() => {
                serde_json::json!({"version": "2.0.0", "tasks": []})
            }
            Ok(text) => match serde_json::from_str::<serde_json::Value>(&text) {
                Ok(v) => v,
                Err(_) => {
                    let backup = path.with_file_name("tasks.json.ccx-backup");
                    fs::copy(path, &backup).context("backup unparseable tasks.json")?;
                    serde_json::json!({"version": "2.0.0", "tasks": []})
                }
            },
            Err(_) => serde_json::json!({"version": "2.0.0", "tasks": []}),
        }
    } else {
        serde_json::json!({"version": "2.0.0", "tasks": []})
    };

    if !root.is_object() {
        root = serde_json::json!({"version": "2.0.0", "tasks": []});
    }
    let obj = root.as_object_mut().unwrap();
    obj.entry("version")
        .or_insert(serde_json::json!("2.0.0"));
    obj.entry("tasks").or_insert(serde_json::json!([]));

    let old_serialized = serde_json::to_string(obj.get("tasks").unwrap()).unwrap_or_default();

    let tasks = obj
        .get_mut("tasks")
        .and_then(|v| v.as_array_mut())
        .ok_or_else(|| anyhow::anyhow!("tasks field is not an array"))?;
    tasks.retain(|t| t.get("label").and_then(|l| l.as_str()) != Some(CCX_TASK_LABEL));
    tasks.push(new_task);

    let new_serialized = serde_json::to_string(obj.get("tasks").unwrap()).unwrap_or_default();
    let changed = old_serialized != new_serialized || !path.is_file();

    let pretty = serde_json::to_string_pretty(&root)? + "\n";
    fs::write(path, pretty).context("write .vscode/tasks.json")?;
    Ok(changed)
}

pub fn copy_resume_cmd(cwd: &str, session_id: Option<&str>) -> Result<String> {
    let cmd = match session_id {
        Some(id) => format!("cd {} && claude --resume {}", cwd, id),
        None => format!("cd {} && claude", cwd),
    };
    let mut cb = arboard::Clipboard::new().context("open clipboard")?;
    cb.set_text(cmd.clone()).context("set clipboard text")?;
    Ok(cmd)
}

pub fn spawn_terminal(terminal: &str, cwd: &str, session_id: Option<&str>) -> Result<()> {
    let cmd = match session_id {
        Some(id) => format!("claude --resume {}", id),
        None => "claude".to_string(),
    };
    match terminal {
        "gnome-terminal" => {
            Command::new("gnome-terminal")
                .args(["--working-directory", cwd, "--", "bash", "-lc"])
                .arg(&cmd)
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .context("spawn gnome-terminal")?;
        }
        "kitty" => {
            Command::new("kitty")
                .args(["--directory", cwd, "bash", "-lc"])
                .arg(&cmd)
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .context("spawn kitty")?;
        }
        "alacritty" => {
            Command::new("alacritty")
                .args(["--working-directory", cwd, "-e", "bash", "-lc"])
                .arg(&cmd)
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .context("spawn alacritty")?;
        }
        "wezterm" => {
            Command::new("wezterm")
                .args(["start", "--cwd", cwd, "--", "bash", "-lc"])
                .arg(&cmd)
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .context("spawn wezterm")?;
        }
        "foot" => {
            Command::new("foot")
                .args(["--working-directory", cwd, "bash", "-lc"])
                .arg(&cmd)
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .context("spawn foot")?;
        }
        other => anyhow::bail!("unknown terminal: {}", other),
    }
    Ok(())
}
