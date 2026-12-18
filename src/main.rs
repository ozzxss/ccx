mod bookmarks;
mod cli;
mod config;
mod launch;
mod search;
mod session;
mod topics;
mod trash;
mod ui;
mod worktree;

use anyhow::Result;
use std::path::PathBuf;

fn main() -> Result<()> {
    // Let `ccx ... | head` exit cleanly instead of panicking on EPIPE.
    #[cfg(unix)]
    unsafe {
        libc::signal(libc::SIGPIPE, libc::SIG_DFL);
    }
    let args: Vec<String> = std::env::args().skip(1).collect();
    let cfg = config::Config::load()?;
    let projects_root = dirs::home_dir()
        .map(|h| h.join(".claude").join("projects"))
        .unwrap_or_else(|| PathBuf::from(".claude/projects"));

    match args.first().map(|s| s.as_str()) {
        Some("--sessions") => print_sessions(&projects_root),
        Some("--worktrees") => print_worktrees(&cfg),
        Some("--join") => print_joined(&cfg, &projects_root),
        Some("--write-tasks") => write_tasks_debug(&args),
        Some("--run-handoff") => launch::run_handoff(args.get(1).map(|s| s.as_str()).unwrap_or("")),
        Some("topics") => cli::topics_cmd(&cfg, &projects_root, args[1..].to_vec()),
        Some("topic") => cli::topic_cmd(&cfg, &projects_root, args[1..].to_vec()),
        Some("search") => cli::search_cmd(&cfg, &projects_root, args[1..].to_vec()),
        Some("handoff") => cli::handoff_cmd(&cfg, &projects_root, args[1..].to_vec()),
        Some("root") => cli::root_cmd(&cfg, &projects_root, args[1..].to_vec()),
        Some("--help") | Some("-h") => {
            print_help();
            Ok(())
        }
        _ => ui::run(cfg, projects_root),
    }
}

fn write_tasks_debug(args: &[String]) -> Result<()> {
    let worktree = args
        .get(1)
        .ok_or_else(|| anyhow::anyhow!("usage: ccx --write-tasks <worktree> <session-id>"))?;
    let session_id = args
        .get(2)
        .ok_or_else(|| anyhow::anyhow!("usage: ccx --write-tasks <worktree> <session-id>"))?;
    let changed = launch::write_resume_task(std::path::Path::new(worktree), Some(session_id.as_str()))?;
    println!("wrote .vscode/tasks.json at {} (changed={})", worktree, changed);
    Ok(())
}

fn print_help() {
    println!("ccx — Claude session & worktree tracker");
    println!();
    println!("usage:");
    println!("  ccx                launch the TUI");
    println!("  ccx --sessions     dump scanned sessions to stdout");
    println!("  ccx --worktrees    dump discovered worktrees to stdout");
    println!("  ccx --join         dump worktrees with their sessions");
    println!();
    println!("topics & root chat:");
    println!("  ccx root [--new]   open the root chat (a read-only Claude session that dispatches work)");
    println!("  ccx topics [--all] [--json]");
    println!("  ccx topic show|set|note|done|left-off|new|adopt ...");
    println!("  ccx search <words...>        topics, resolution notes and all transcripts");
    println!("  ccx handoff <target>         open Claude in a worktree/topic in a new Warp tab (nothing typed for you)");
    println!();
    println!("config: ~/.config/ccx/config.toml");
}

fn print_sessions(projects_root: &std::path::Path) -> Result<()> {
    let sessions = session::scan(projects_root)?;
    println!("found {} sessions", sessions.len());
    for s in &sessions {
        let age = ui::humanize_age(s.mtime);
        let size = ui::humanize_size(s.size);
        let title = s.display_title();
        let preview: String = s
            .first_prompt
            .clone()
            .unwrap_or_else(|| "(none)".into())
            .chars()
            .take(60)
            .collect();
        println!(
            "{}  {:>10}  {:>6}  {:<36}  {:<40}  {}",
            &s.id[..8.min(s.id.len())],
            age,
            size,
            title,
            s.cwd.clone().unwrap_or_else(|| "?".into()),
            preview
        );
    }
    Ok(())
}

fn print_worktrees(cfg: &config::Config) -> Result<()> {
    let wts = worktree::discover(&cfg.expanded_repo_roots())?;
    println!("found {} worktrees", wts.len());
    for w in &wts {
        let branch = w.branch.clone().unwrap_or_else(|| w.head.clone());
        let dirty = if w.dirty { " dirty" } else { "" };
        let kind = if w.is_main { "main" } else { "wt  " };
        println!("{}  {:<16}  {:<32}  {}{}", kind, w.repo, branch, w.path.display(), dirty);
    }
    Ok(())
}

fn print_joined(cfg: &config::Config, projects_root: &std::path::Path) -> Result<()> {
    let wts = worktree::discover(&cfg.expanded_repo_roots())?;
    let sessions = session::scan(projects_root)?;
    let by_cwd = session::group_by_cwd(sessions);

    let wt_cwds: std::collections::HashSet<String> = wts
        .iter()
        .map(|w| w.path.to_string_lossy().to_string())
        .collect();

    for w in &wts {
        let key = w.path.to_string_lossy().to_string();
        let ss = by_cwd.get(&key).map(Vec::as_slice).unwrap_or(&[]);
        let branch = w.branch.clone().unwrap_or_else(|| w.head.clone());
        println!("\n{:<16} {:<32}  {}  ({} sessions)", w.repo, branch, w.path.display(), ss.len());
        for s in ss.iter().take(5) {
            print_joined_session(s);
        }
    }

    let mut orphans: Vec<(&String, &Vec<session::Session>)> = by_cwd
        .iter()
        .filter(|(cwd, _)| !wt_cwds.contains(*cwd) && cwd.as_str() != "?")
        .collect();
    orphans.sort_by(|a, b| a.0.cmp(b.0));
    if !orphans.is_empty() {
        println!("\n--- (other) — session cwds not matching any worktree ---");
        for (cwd, ss) in orphans {
            let exists = std::path::Path::new(cwd).is_dir();
            let tag = if exists { "" } else { " [path gone]" };
            println!("\n{:<16} {}{}  ({} sessions)", "(other)", cwd, tag, ss.len());
            for s in ss.iter().take(5) {
                print_joined_session(s);
            }
        }
    }
    Ok(())
}

fn print_joined_session(s: &session::Session) {
    let age = ui::humanize_age(s.mtime);
    let title = s.display_title();
    let preview: String = s
        .first_prompt
        .clone()
        .unwrap_or_else(|| "(none)".into())
        .chars()
        .take(60)
        .collect();
    println!(
        "    {:>10}  {}  {:<36}  {}",
        age,
        &s.id[..8.min(s.id.len())],
        title,
        preview
    );
}
