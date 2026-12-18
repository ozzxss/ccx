use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};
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
    if terminal == "warp" {
        let title = Path::new(cwd).file_name().and_then(|n| n.to_str()).unwrap_or("claude");
        return spawn_warp(&HandoffSpec::new(cwd, session_id, None, title));
    }
    let cmd = match session_id {
        Some(id) => format!("claude --resume {}", id),
        None => "claude".to_string(),
    };
    spawn_terminal_cmd(terminal, cwd, &cmd)
}

fn spawn_terminal_cmd(terminal: &str, cwd: &str, cmd: &str) -> Result<()> {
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

// ───────────────────────────── handoffs ─────────────────────────────

/// "Open Claude here, like this." `claude_args` come before the optional
/// initial `prompt` (e.g. `["--resume", "<id>"]`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HandoffSpec {
    pub cwd: String,
    #[serde(default)]
    pub claude_args: Vec<String>,
    #[serde(default)]
    pub prompt: Option<String>,
    #[serde(default)]
    pub title: String,
}

impl HandoffSpec {
    pub fn new(cwd: &str, session_id: Option<&str>, prompt: Option<String>, title: &str) -> Self {
        Self {
            cwd: cwd.to_string(),
            claude_args: session_id
                .map(|id| vec!["--resume".to_string(), id.to_string()])
                .unwrap_or_default(),
            prompt,
            title: title.to_string(),
        }
    }

    fn claude_argv(&self) -> Vec<String> {
        let mut v = self.claude_args.clone();
        if let Some(p) = &self.prompt {
            v.push(p.clone());
        }
        v
    }

    /// `claude ...` as a line a shell can run.
    pub fn shell_command(&self) -> String {
        let mut parts = vec!["claude".to_string()];
        parts.extend(self.claude_argv().iter().map(|a| shell_quote(a)));
        parts.join(" ")
    }
}

pub fn shell_quote(s: &str) -> String {
    if !s.is_empty() && s.chars().all(|c| c.is_ascii_alphanumeric() || "_@%+=:,./-".contains(c)) {
        s.to_string()
    } else {
        format!("'{}'", s.replace('\'', "'\\''"))
    }
}

fn handoffs_dir() -> PathBuf {
    crate::topics::state_dir().join("handoffs")
}

fn write_spec(spec: &HandoffSpec) -> Result<PathBuf> {
    let dir = handoffs_dir();
    fs::create_dir_all(&dir).context("create ~/.ccx/handoffs")?;
    // Specs are only read once, right after being written.
    if let Ok(rd) = fs::read_dir(&dir) {
        for e in rd.flatten() {
            let old = e
                .metadata()
                .and_then(|m| m.modified())
                .ok()
                .and_then(|t| t.elapsed().ok())
                .is_some_and(|age| age.as_secs() > 7 * 86_400);
            if old {
                let _ = fs::remove_file(e.path());
            }
        }
    }
    let millis = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    let path = dir.join(format!("{millis}-{}.json", std::process::id()));
    fs::write(&path, serde_json::to_string_pretty(spec)?).context("write handoff spec")?;
    Ok(path)
}

/// `ccx --run-handoff <spec>`: chdir and replace this process with `claude`.
/// Only returns on failure.
pub fn run_handoff(spec_path: &str) -> Result<()> {
    let spec: HandoffSpec = serde_json::from_str(&fs::read_to_string(spec_path).context("read handoff spec")?)
        .context("parse handoff spec")?;
    exec_claude(&spec)
}

pub fn exec_claude(spec: &HandoffSpec) -> Result<()> {
    use std::io::Write;
    use std::os::unix::process::CommandExt;
    let mut cmd = Command::new("claude");
    cmd.args(spec.claude_argv()).current_dir(&spec.cwd);
    if !spec.title.is_empty() {
        // Claude Code retitles the terminal as the conversation goes on, which
        // would replace the tab name we chose. Set it ourselves and tell
        // Claude to leave it alone.
        cmd.env("CLAUDE_CODE_DISABLE_TERMINAL_TITLE", "1");
        if unsafe { libc::isatty(1) } == 1 {
            let clean: String = spec.title.chars().filter(|c| !c.is_control()).collect();
            print!("\x1b]0;{clean}\x07");
            let _ = std::io::stdout().flush();
        }
    }
    let err = cmd.exec();
    Err(anyhow::Error::new(err).context(format!("exec claude in {}", spec.cwd)))
}

fn json_str(s: &str) -> String {
    // A JSON string is a valid YAML double-quoted scalar.
    serde_json::to_string(s).unwrap_or_else(|_| "\"\"".to_string())
}

/// Warp can't take a command on its command line, so write a Tab Config that
/// cd's and runs `ccx --run-handoff`, then open it: `warp://tab_config/<name>`
/// opens as a new tab in the active window (and a new window only if none is open).
pub fn spawn_warp(spec: &HandoffSpec) -> Result<()> {
    let spec_path = write_spec(spec)?;
    let exe = std::env::current_exe().context("locate ccx binary")?;
    let cmd = format!(
        "{} --run-handoff {}",
        shell_quote(&exe.to_string_lossy()),
        shell_quote(&spec_path.to_string_lossy())
    );
    let data = dirs::data_dir().context("no data dir")?.join("warp-terminal");
    let dir = data.join("tab_configs");
    fs::create_dir_all(&dir).context("create warp tab_configs dir")?;
    let title = if spec.title.is_empty() { "ccx" } else { &spec.title };
    // JSON string escapes are valid TOML basic-string escapes.
    let toml = format!(
        "name = \"ccx handoff\"\ntitle = {}\n\n[[panes]]\nid = \"main\"\ntype = \"terminal\"\ndirectory = {}\ncommands = [{}]\n",
        json_str(title),
        json_str(&spec.cwd),
        json_str(&cmd)
    );
    fs::write(dir.join("ccx_handoff.toml"), toml).context("write warp tab config")?;
    // Earlier versions used a launch configuration, which always opens a new window.
    let _ = fs::remove_file(data.join("launch_configurations").join("ccx-handoff.yaml"));
    open_url("warp://tab_config/ccx_handoff")
}

/// Open `spec` in `terminal` ("warp", "clipboard", or one of the terminals
/// `spawn_terminal` knows). Returns a message for the user.
pub fn open_spec(terminal: &str, spec: &HandoffSpec) -> Result<String> {
    match terminal {
        "clipboard" => {
            let cmd = format!("cd {} && {}", shell_quote(&spec.cwd), spec.shell_command());
            let mut cb = arboard::Clipboard::new().context("open clipboard")?;
            cb.set_text(cmd).context("set clipboard text")?;
            Ok("command copied — paste into your terminal".to_string())
        }
        "warp" => {
            spawn_warp(spec)?;
            Ok("opened Warp tab".to_string())
        }
        other => {
            spawn_terminal_cmd(other, &spec.cwd, &spec.shell_command())?;
            Ok(format!("launched {other} at {}", spec.cwd))
        }
    }
}
