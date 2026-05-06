use anyhow::Result;
use std::path::{Path, PathBuf};
use std::process::Command;

#[derive(Debug, Clone)]
pub struct Worktree {
    pub repo: String,
    pub path: PathBuf,
    pub branch: Option<String>,
    pub head: String,
    pub dirty: bool,
    pub is_main: bool,
}

pub fn discover(repo_roots: &[PathBuf]) -> Result<Vec<Worktree>> {
    let mut out = Vec::new();
    for root in repo_roots {
        if !root.is_dir() {
            continue;
        }
        for entry in std::fs::read_dir(root)?.flatten() {
            let repo_dir = entry.path();
            if !is_git_repo(&repo_dir) {
                continue;
            }
            let repo_name = repo_dir
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or("?")
                .to_string();
            match list_worktrees(&repo_dir, &repo_name) {
                Ok(mut wts) => out.append(&mut wts),
                Err(_) => continue,
            }
        }
    }
    out.sort_by(|a, b| {
        a.repo
            .cmp(&b.repo)
            .then_with(|| b.is_main.cmp(&a.is_main))
            .then_with(|| a.path.cmp(&b.path))
    });
    Ok(out)
}

fn is_git_repo(path: &Path) -> bool {
    path.join(".git").is_dir()
}

fn list_worktrees(repo_dir: &Path, repo_name: &str) -> Result<Vec<Worktree>> {
    let out = Command::new("git")
        .args(["-C"])
        .arg(repo_dir)
        .args(["worktree", "list", "--porcelain"])
        .output()?;
    if !out.status.success() {
        return Ok(Vec::new());
    }
    let text = String::from_utf8_lossy(&out.stdout);

    let mut worktrees = Vec::new();
    let mut cur_path: Option<PathBuf> = None;
    let mut cur_head: Option<String> = None;
    let mut cur_branch: Option<String> = None;

    for line in text.lines() {
        if line.is_empty() {
            if let Some(path) = cur_path.take() {
                let head = cur_head.take().unwrap_or_default();
                let branch = cur_branch.take();
                let is_main = path == repo_dir;
                let dirty = git_is_dirty(&path);
                worktrees.push(Worktree {
                    repo: repo_name.to_string(),
                    path,
                    branch,
                    head,
                    dirty,
                    is_main,
                });
            }
            continue;
        }
        if let Some(rest) = line.strip_prefix("worktree ") {
            cur_path = Some(PathBuf::from(rest));
        } else if let Some(rest) = line.strip_prefix("HEAD ") {
            cur_head = Some(rest.chars().take(7).collect());
        } else if let Some(rest) = line.strip_prefix("branch ") {
            cur_branch = Some(rest.strip_prefix("refs/heads/").unwrap_or(rest).to_string());
        }
    }
    if let Some(path) = cur_path {
        let head = cur_head.unwrap_or_default();
        let branch = cur_branch;
        let is_main = path == repo_dir;
        let dirty = git_is_dirty(&path);
        worktrees.push(Worktree {
            repo: repo_name.to_string(),
            path,
            branch,
            head,
            dirty,
            is_main,
        });
    }
    Ok(worktrees)
}

fn git_is_dirty(path: &Path) -> bool {
    let out = Command::new("git")
        .args(["-C"])
        .arg(path)
        .args(["status", "--porcelain"])
        .output();
    match out {
        Ok(o) if o.status.success() => !o.stdout.is_empty(),
        _ => false,
    }
}
