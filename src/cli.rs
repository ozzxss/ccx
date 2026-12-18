use anyhow::{anyhow, bail, Context, Result};
use std::io::Read;
use std::path::Path;

use crate::config::Config;
use crate::launch::{self, HandoffSpec};
use crate::session::{self, Session};
use crate::topics::{self, Job, Status, Topic};
use crate::worktree::{self, Worktree};
use crate::{search, ui};

struct World {
    sessions: Vec<Session>,
    worktrees: Vec<Worktree>,
    topics: Vec<Topic>,
}

fn load(cfg: &Config, projects_root: &Path) -> Result<World> {
    let worktrees = worktree::discover(&cfg.expanded_repo_roots())?;
    let sessions = session::scan(projects_root)?;
    let topics = topics::build(&sessions, &worktrees, cfg);
    Ok(World { sessions, worktrees, topics })
}

fn take_flag(args: &mut Vec<String>, name: &str) -> bool {
    match args.iter().position(|a| a == name) {
        Some(i) => {
            args.remove(i);
            true
        }
        None => false,
    }
}

fn take_opt(args: &mut Vec<String>, name: &str) -> Result<Option<String>> {
    match args.iter().position(|a| a == name) {
        Some(i) => {
            if i + 1 >= args.len() {
                bail!("{name} needs a value");
            }
            let v = args.remove(i + 1);
            args.remove(i);
            Ok(Some(v))
        }
        None => Ok(None),
    }
}

fn age(secs: u64) -> String {
    ui::humanize_age(topics::systime(secs))
}

fn one_line(s: &str, n: usize) -> String {
    let flat = s.split_whitespace().collect::<Vec<_>>().join(" ");
    if flat.chars().count() <= n {
        flat
    } else {
        format!("{}…", flat.chars().take(n.saturating_sub(1)).collect::<String>())
    }
}

fn read_stdin() -> Result<String> {
    let mut s = String::new();
    std::io::stdin().read_to_string(&mut s).context("read stdin")?;
    Ok(s)
}

// ───────────────────────────── topics ─────────────────────────────

/// `ccx topics refresh [--all]`: (re)write "where I left off" for every open
/// topic whose summary is missing or older than its last activity.
fn refresh_left_off(cfg: &Config, projects_root: &Path, all: bool) -> Result<()> {
    use std::sync::atomic::{AtomicUsize, Ordering};
    const MAX_AGE_SECS: u64 = 60 * 86_400;
    let w = load(cfg, projects_root)?;
    let now = topics::now_secs();
    let todo: Vec<&Topic> = w
        .topics
        .iter()
        .filter(|t| t.status != Status::Done && !t.sessions.is_empty())
        .filter(|t| t.left_off.is_none() || t.left_off_stale)
        .filter(|t| all || now.saturating_sub(t.last_active) <= MAX_AGE_SECS)
        .collect();
    if todo.is_empty() {
        println!("all open topics already have an up-to-date summary");
        return Ok(());
    }
    eprintln!("summarizing {} topics with {}…", todo.len(), cfg.summary_model);
    let next = AtomicUsize::new(0);
    let failures = AtomicUsize::new(0);
    std::thread::scope(|scope| {
        for _ in 0..4 {
            scope.spawn(|| loop {
                let i = next.fetch_add(1, Ordering::Relaxed);
                let Some(t) = todo.get(i) else { break };
                let res = topics::run_job(t, Job::LeftOff, &cfg.summary_model)
                    .and_then(|text| topics::apply_job(&t.key, Job::LeftOff, &text, t.last_active));
                match res {
                    Ok(()) => eprintln!("  [{}/{}] {}", i + 1, todo.len(), t.key),
                    Err(e) => {
                        failures.fetch_add(1, Ordering::Relaxed);
                        eprintln!("  [{}/{}] {} failed: {e}", i + 1, todo.len(), t.key);
                    }
                }
            });
        }
    });
    let failed = failures.load(Ordering::Relaxed);
    println!("updated {} topics{}", todo.len() - failed, if failed > 0 { format!(", {failed} failed") } else { String::new() });
    Ok(())
}

pub fn topics_cmd(cfg: &Config, projects_root: &Path, mut args: Vec<String>) -> Result<()> {
    let all = take_flag(&mut args, "--all");
    let json = take_flag(&mut args, "--json");
    if args.first().map(|s| s.as_str()) == Some("refresh") {
        return refresh_left_off(cfg, projects_root, all);
    }
    let w = load(cfg, projects_root)?;
    let shown: Vec<&Topic> = w.topics.iter().filter(|t| all || t.status != Status::Done).collect();
    if json {
        println!("{}", serde_json::to_string_pretty(&shown)?);
        return Ok(());
    }
    if shown.is_empty() {
        println!("no topics");
    }
    for t in shown {
        println!("{}  {:<14} {:>8}  {}", t.status.badge(), t.key, age(t.last_active), one_line(&t.title, 80));
        if let Some(l) = &t.left_off {
            println!("      ↳ {}{}", one_line(l, 150), if t.left_off_stale { "  (stale)" } else { "" });
        }
        if let Some(o) = &t.open {
            println!("      ? {}", one_line(o, 150));
        }
        if let Some(n) = &t.next {
            println!("      → {}", one_line(n, 150));
        }
    }
    Ok(())
}

pub fn topic_cmd(cfg: &Config, projects_root: &Path, mut args: Vec<String>) -> Result<()> {
    let usage = "usage: ccx topic <show|set|note|done|left-off|new|adopt> ...";
    if args.is_empty() {
        bail!(usage);
    }
    let sub = args.remove(0);
    let json = take_flag(&mut args, "--json");

    if sub == "new" {
        let make_dir = take_flag(&mut args, "--dir");
        let key = args
            .first()
            .ok_or_else(|| anyhow!("usage: ccx topic new <key> [title...] [--dir]"))?
            .clone();
        let title = args[1..].join(" ");
        let dir = topics::create(cfg, &key, &title, make_dir)?;
        println!(
            "created topic {}{}",
            topics::canon_key(&key),
            if make_dir { format!(" at {}", dir.display()) } else { String::new() }
        );
        return Ok(());
    }

    let w = load(cfg, projects_root)?;
    match sub.as_str() {
        "show" => {
            let q = args.first().ok_or_else(|| anyhow!("usage: ccx topic show <key>"))?;
            let t = topics::find_topic(&w.topics, q)?;
            if json {
                println!("{}", serde_json::to_string_pretty(t)?);
                return Ok(());
            }
            println!("{}  [{}]  {}", t.key, t.status.label(), t.title);
            println!("last active: {}", age(t.last_active));
            println!("directory:   {}", t.cwd.as_deref().unwrap_or("(none — `ccx topic new <key> --dir`)"));
            for (label, v) in [("left off", &t.left_off), ("open", &t.open), ("next", &t.next)] {
                if let Some(v) = v {
                    let stale = if label == "left off" && t.left_off_stale { "  (stale)" } else { "" };
                    println!("{label}: {v}{stale}");
                }
            }
            if let Some(r) = &t.resolution {
                println!("\nresolution:\n{r}");
            }
            println!("\nsessions:");
            for s in &t.sessions {
                println!(
                    "  {}  {:>8}  {}  {}",
                    &s.id[..8.min(s.id.len())],
                    age(s.mtime),
                    s.cwd.as_deref().unwrap_or("?"),
                    one_line(&s.title, 70)
                );
            }
        }
        "set" => {
            if args.len() < 3 {
                bail!("usage: ccx topic set <key> <status|next|title> <value...>");
            }
            let t = topics::find_topic(&w.topics, &args[0])?;
            let value = args[2..].join(" ");
            let key = t.key.clone();
            match args[1].as_str() {
                "status" => {
                    let st = Status::parse(&value).ok_or_else(|| {
                        anyhow!("status must be one of: waiting-on-me, active, waiting-on-others, parked, done")
                    })?;
                    topics::update_stored(&key, |s| s.status = st)?;
                }
                "next" => topics::update_stored(&key, |s| {
                    s.next = if value == "-" { None } else { Some(value.clone()) }
                })?,
                "title" => topics::update_stored(&key, |s| s.title = Some(value.clone()))?,
                f => bail!("unknown field '{f}' (status|next|title)"),
            }
            println!("{key}: {} updated", args[1]);
        }
        "note" => {
            let q = args.first().ok_or_else(|| anyhow!("usage: ccx topic note <key> <text...|->"))?;
            let t = topics::find_topic(&w.topics, q)?;
            let text = if args.get(1).map(|s| s.as_str()) == Some("-") {
                read_stdin()?
            } else {
                args[1..].join(" ")
            };
            let key = t.key.clone();
            topics::update_stored(&key, |s| {
                s.resolution = Some(text.trim().to_string());
                s.resolved_at = Some(topics::now_secs());
            })?;
            println!("{key}: resolution note saved");
        }
        "done" => {
            let no_note = take_flag(&mut args, "--no-note");
            let q = args.first().ok_or_else(|| anyhow!("usage: ccx topic done <key> [--no-note]"))?;
            let t = topics::find_topic(&w.topics, q)?;
            let key = t.key.clone();
            topics::update_stored(&key, |s| s.status = Status::Done)?;
            println!("{key}: marked done");
            if !no_note && !t.sessions.is_empty() {
                eprintln!("writing resolution note with {}…", cfg.summary_model);
                let note = topics::run_job(t, Job::Resolution, &cfg.summary_model)?;
                topics::apply_job(&key, Job::Resolution, &note, t.last_active)?;
                println!("\n{note}");
            }
        }
        "left-off" => {
            let q = args.first().ok_or_else(|| anyhow!("usage: ccx topic left-off <key>"))?;
            let t = topics::find_topic(&w.topics, q)?;
            let text = topics::run_job(t, Job::LeftOff, &cfg.summary_model)?;
            topics::apply_job(&t.key, Job::LeftOff, &text, t.last_active)?;
            println!("{text}");
        }
        "adopt" => {
            if args.len() < 2 {
                bail!("usage: ccx topic adopt <session-id-prefix> <key>");
            }
            let hits: Vec<&Session> = w.sessions.iter().filter(|s| s.id.starts_with(&args[0])).collect();
            let s = match hits.as_slice() {
                [s] => *s,
                [] => bail!("no session starts with '{}'", args[0]),
                _ => bail!("'{}' matches several sessions; use more characters", args[0]),
            };
            let key = topics::canon_key(&args[1]);
            topics::assign_session(&s.id, &key)?;
            topics::update_stored(&key, |_| {})?;
            println!("session {} → topic {key}", &s.id[..8.min(s.id.len())]);
        }
        other => bail!("unknown topic command '{other}'\n{usage}"),
    }
    Ok(())
}

// ───────────────────────────── search ─────────────────────────────

pub fn search_cmd(cfg: &Config, projects_root: &Path, mut args: Vec<String>) -> Result<()> {
    let json = take_flag(&mut args, "--json");
    if args.is_empty() {
        bail!("usage: ccx search <words...> [--json]");
    }
    let w = load(cfg, projects_root)?;
    let r = search::run(&args, &w.sessions, &w.topics);
    if json {
        println!("{}", serde_json::json!({ "topics": r.topics, "sessions": r.sessions }));
        return Ok(());
    }
    if r.topics.is_empty() && r.sessions.is_empty() {
        println!("nothing matches all of: {}", args.join(" "));
        return Ok(());
    }
    if !r.topics.is_empty() {
        println!("TOPICS");
        for t in &r.topics {
            println!("  {:<14} [{}] {}", t.key, t.status, one_line(&t.title, 70));
            if !t.snippet.is_empty() {
                println!("      {}", t.snippet);
            }
        }
    }
    if !r.sessions.is_empty() {
        println!("SESSIONS (transcript matches)");
        for s in &r.sessions {
            println!(
                "  {}  {:>8}  {}  {}",
                &s.id[..8.min(s.id.len())],
                age(s.mtime),
                s.topic.as_deref().map(|t| format!("topic {t}")).unwrap_or_else(|| "no topic".into()),
                one_line(&s.title, 60)
            );
            println!("      {}", s.cwd.as_deref().unwrap_or("?"));
            if !s.snippet.is_empty() {
                println!("      {}", s.snippet);
            }
        }
    }
    Ok(())
}

// ───────────────────────────── handoff ─────────────────────────────

/// Dir name, branch and ticket for a new worktree: tickets keep their key,
/// anything else is slugged.
fn worktree_names(cfg: &Config, name: &str) -> (String, String, Option<String>) {
    let key = topics::canon_key(name);
    let ticket = topics::is_ticket(&key).then(|| key.clone());
    let leaf = if ticket.is_some() { key } else { topics::sanitize_key(name).to_ascii_lowercase() };
    (format!("{}-{leaf}", cfg.branch_prefix), format!("{}/{leaf}", cfg.branch_prefix), ticket)
}

pub fn handoff_cmd(cfg: &Config, projects_root: &Path, mut args: Vec<String>) -> Result<()> {
    let usage = "usage: ccx handoff <topic:KEY | worktree-name | path | new:REPO:NAME> [--prompt TEXT | --prompt-file F | --prompt-stdin (optional; opens with no prompt by default)] [--fresh] [--session ID] [--title T] [--here] [--dry-run] [--force]";
    let fresh = take_flag(&mut args, "--fresh");
    let here = take_flag(&mut args, "--here");
    let dry = take_flag(&mut args, "--dry-run");
    let force = take_flag(&mut args, "--force");
    let stdin_prompt = take_flag(&mut args, "--prompt-stdin");
    let session_arg = take_opt(&mut args, "--session")?;
    let title_arg = take_opt(&mut args, "--title")?;
    let terminal = take_opt(&mut args, "--terminal")?.unwrap_or_else(|| cfg.handoff_terminal.clone());
    let prompt_opt = take_opt(&mut args, "--prompt")?;
    let prompt_file = take_opt(&mut args, "--prompt-file")?;
    let prompt = match (prompt_opt, prompt_file, stdin_prompt) {
        (Some(p), _, _) => Some(p),
        (None, Some(f), _) => Some(std::fs::read_to_string(&f).with_context(|| format!("read {f}"))?),
        (None, None, true) => Some(read_stdin()?),
        _ => None,
    }
    .map(|p| p.trim().to_string())
    .filter(|p| !p.is_empty());
    let target = args.first().ok_or_else(|| anyhow!(usage))?.clone();

    let w = load(cfg, projects_root)?;
    let by_cwd = session::group_by_cwd(w.sessions.clone());

    let (cwd, resume_id, mut title) = if let Some(rest) = target.strip_prefix("new:") {
        let (repo_name, name) = rest
            .split_once(':')
            .ok_or_else(|| anyhow!("new: needs REPO:NAME, e.g. new:robot-stack:PLAT-2429"))?;
        let repo = w
            .worktrees
            .iter()
            .find(|x| x.is_main && x.repo == repo_name)
            .ok_or_else(|| anyhow!("no repo named '{repo_name}' under {:?}", cfg.repo_roots))?;
        let (dir_name, branch, ticket) = worktree_names(cfg, name);
        let planned = repo.path.join(".claude/worktrees").join(&dir_name);
        eprintln!("new worktree {} on branch {branch}", planned.display());
        if let Some(g) = worktree::free_gib(&repo.path) {
            eprintln!("disk: {g} GiB free");
            if g < 5 && !force {
                bail!("only {g} GiB free — refusing to create a worktree (use --force to override)");
            }
        }
        if dry {
            println!("dry run: would create {} and open it", planned.display());
            return Ok(());
        }
        let path = worktree::create(&repo.path, &dir_name, &branch)?;
        if let Some(k) = ticket.as_deref() {
            topics::update_stored(k, |_| {})?;
        }
        let title = ticket
            .as_deref()
            .map(|k| topics::find_topic(&w.topics, k).map(|t| t.tab_title()).unwrap_or_else(|_| k.to_string()))
            .unwrap_or_else(|| dir_name.clone());
        (path.to_string_lossy().to_string(), None, title)
    } else if let Some(q) = target.strip_prefix("topic:") {
        let t = topics::find_topic(&w.topics, q)?;
        if let Some(id) = &session_arg {
            let s = t
                .sessions
                .iter()
                .find(|s| s.id.starts_with(id.as_str()))
                .ok_or_else(|| anyhow!("topic {} has no session {id}", t.key))?;
            let cwd = s.cwd.clone().ok_or_else(|| anyhow!("session has no cwd"))?;
            (cwd, Some(s.id.clone()), t.tab_title())
        } else if let (false, Some((cwd, id))) = (fresh, t.resume_target()) {
            (cwd.to_string(), Some(id.to_string()), t.tab_title())
        } else {
            let cwd = t.cwd.clone().ok_or_else(|| {
                anyhow!(
                    "topic {} has no directory — run `ccx topic new {} --dir` or hand off to a worktree",
                    t.key,
                    t.key
                )
            })?;
            (cwd, None, t.tab_title())
        }
    } else {
        let wt_path = if Path::new(&target).is_dir() {
            std::fs::canonicalize(&target)?
        } else {
            let t = target.as_str();
            let exact: Vec<&Worktree> = w
                .worktrees
                .iter()
                .filter(|x| {
                    x.path.file_name().and_then(|n| n.to_str()) == Some(t) || x.branch.as_deref() == Some(t)
                })
                .collect();
            let pool: Vec<&Worktree> = if exact.is_empty() {
                w.worktrees
                    .iter()
                    .filter(|x| {
                        x.path.to_string_lossy().contains(t) || x.branch.as_deref().is_some_and(|b| b.contains(t))
                    })
                    .collect()
            } else {
                exact
            };
            match pool.as_slice() {
                [x] => x.path.clone(),
                [] => bail!("no worktree matches '{t}'"),
                many => bail!(
                    "'{t}' is ambiguous: {}",
                    many.iter()
                        .take(8)
                        .map(|x| format!(
                            "{}/{}",
                            x.repo,
                            x.path.file_name().and_then(|n| n.to_str()).unwrap_or("?")
                        ))
                        .collect::<Vec<_>>()
                        .join(", ")
                ),
            }
        };
        let key = wt_path.to_string_lossy().to_string();
        let latest = by_cwd.get(&key).and_then(|v| v.first());
        let resume = match (&session_arg, fresh) {
            (Some(id), _) => Some(id.clone()),
            (None, true) => None,
            (None, false) => latest.map(|s| s.id.clone()),
        };
        let name = wt_path.file_name().and_then(|n| n.to_str()).unwrap_or("claude").to_string();
        let title = topics::find_ticket(&name)
            .and_then(|k| w.topics.iter().find(|t| t.key == k))
            .map(|t| t.tab_title())
            .unwrap_or(name);
        (key, resume, title)
    };

    if let Some(t) = title_arg {
        title = t;
    }
    let spec = HandoffSpec::new(&cwd, resume_id.as_deref(), prompt.clone(), &title);
    if dry {
        println!("dry run: tab \"{}\": cd {} && {}", title, launch::shell_quote(&cwd), spec.shell_command());
        return Ok(());
    }
    let msg = if here {
        launch::exec_claude(&spec)?;
        String::new()
    } else {
        launch::open_spec(&terminal, &spec)?
    };
    println!(
        "{msg}: {} — {}{}",
        title,
        resume_id
            .as_deref()
            .map(|i| format!("resuming {}", &i[..8.min(i.len())]))
            .unwrap_or_else(|| "fresh session".into()),
        prompt.map(|p| format!(", brief {} chars", p.chars().count())).unwrap_or_default()
    );
    Ok(())
}

// ───────────────────────────── root chat ─────────────────────────────

fn root_claude_md(cfg: &Config, exe: &str) -> String {
    let home = cfg.topics_home().to_string_lossy().to_string();
    let template = r#"# ccx root chat

(Generated by `ccx root` — edits are overwritten on the next launch.)

You are the dispatcher for the user's ~15 parallel topics of work at Aescape. You run from
`@HOME@/_root`, you are read-only (Edit/Write are disabled), and you never fix code here.
Your job is to keep track of everything in flight and send work to the right place.

## What you do
1. Answer "what's open?", "where did I leave off on X?", "have we seen this before?" from the topic board and past transcripts.
2. Explain a solution or diagnosis when no code change is needed. For Jira tickets use the `aescape-rca:rca` skill
   (via the Skill tool). If an investigation will be long, hand it off to the topic's own session instead of running it here.
3. For anything that needs edits: hand off to a worktree or topic directory. The handoff opens a new Warp tab with Claude
   seeded with your brief.

## Commands (run with Bash)
`CCX=@EXE@`

- `$CCX topics [--all] [--json]` — the board, most urgent first (waiting-on-me, active, waiting-on-others, parked, done)
- `$CCX topic show <key>` — card, resolution note, sessions
- `$CCX search <words...>` — every word must match; searches topic cards, resolution notes and the full text of all past transcripts
- `$CCX topic set <key> status <waiting-on-me|active|waiting-on-others|parked|done>`
- `$CCX topic set <key> next "<text>"` or `title "<text>"`
- `$CCX topic new <key> "<title>" [--dir]` — `--dir` creates `@HOME@/<key>/` for work that belongs to no repo
- `$CCX topic adopt <session-id-prefix> <key>` — attach a loose session to a topic
- `$CCX topic done <key>` — marks done and writes the resolution note (symptom, root cause, fix, PR, files)
- `$CCX topic left-off <key>` — refresh the "where I left off" summary
- `$CCX handoff <target> [--fresh] [--session ID] [--title T]` — opens a new Warp tab with Claude at the target and
  nothing typed into it: the user writes the first message themselves. Targets: `topic:<key>`, a worktree
  name/branch/path, or `new:<repo>:<TICKET-or-name>` (creates a worktree). Existing topics and worktrees resume their
  latest session by default; `--fresh` starts a new one.
  NEVER pass `--prompt`, `--prompt-file` or `--prompt-stdin`, and never write a brief or summary for the new session.

## Style (most important)
- Be terse. One short line per reply unless asked for more. No preamble, no recap of what you did, no caveats
  (never warn about duplicate tabs or already-open sessions), no menus of options.
- "handoff", or any request to move or continue work somewhere, means do it now: pick the target from the board, run
  `$CCX handoff`, and reply with one line (target + session). Do not ask whether the session is open or for
  confirmation, and do not compose any text for the new session.
- Never ask for confirmation, including for `new:` worktrees and `topic done`. Ask one short question only when
  the target is truly ambiguous (several plausible topics), listing the candidates.

## Rules
- At the start of a conversation run `$CCX topics` so you know the board.
- Before investigating a ticket or symptom, run `$CCX search <ticket key> <symptom words>`. If it was solved before,
  cite the resolution note and session id in one line.
- Prefer reusing an existing worktree or session over creating one.
- When handing off to a new worktree, add `--title "<KEY · 3-5 word description>"` so the tab has a real name.
- Work that belongs to no repo: `$CCX topic new <slug> "<title>" --dir`, then hand off to `topic:<slug>`.
- Keep this conversation small. Delegate heavy digging to the topic's own session.
"#;
    template.replace("@HOME@", &home).replace("@EXE@", exe)
}

pub fn root_spec(cfg: &Config, projects_root: &Path, fresh: bool) -> Result<HandoffSpec> {
    let dir = cfg.topics_home().join("_root");
    std::fs::create_dir_all(&dir).with_context(|| format!("create {}", dir.display()))?;
    let exe = std::env::current_exe()?.to_string_lossy().to_string();
    std::fs::write(dir.join("CLAUDE.md"), root_claude_md(cfg, &exe)).context("write root CLAUDE.md")?;

    let project_dir = projects_root.join(session::encode_path(&dir.to_string_lossy()));
    let has_history = std::fs::read_dir(&project_dir)
        .map(|rd| rd.flatten().any(|e| e.path().extension().and_then(|s| s.to_str()) == Some("jsonl")))
        .unwrap_or(false);

    let mut claude_args: Vec<String> = Vec::new();
    if has_history && !fresh {
        claude_args.push("--continue".into());
    }
    claude_args.extend([
        "--append-system-prompt".into(),
        "You are a terse dispatcher. Reply in one short line. Never explain what you did or add caveats. \
         When asked to hand off, run `ccx handoff <target>` immediately, with no prompt text and no questions."
            .into(),
    ]);
    claude_args.extend(["--disallowedTools".into(), "Edit,Write,NotebookEdit".into()]);
    claude_args.extend(["--allowedTools".into(), format!("Bash({exe}:*)")]);
    for r in cfg.expanded_repo_roots() {
        claude_args.extend(["--add-dir".into(), r.to_string_lossy().to_string()]);
    }
    Ok(HandoffSpec {
        cwd: dir.to_string_lossy().to_string(),
        claude_args,
        prompt: None,
        title: "ccx root".into(),
    })
}

pub fn root_cmd(cfg: &Config, projects_root: &Path, mut args: Vec<String>) -> Result<()> {
    let fresh = take_flag(&mut args, "--new");
    let spec = root_spec(cfg, projects_root, fresh)?;
    if take_flag(&mut args, "--print") {
        println!("cd {} && {}", launch::shell_quote(&spec.cwd), spec.shell_command());
        return Ok(());
    }
    if take_flag(&mut args, "--warp") {
        println!("{}", launch::open_spec(&cfg.handoff_terminal, &spec)?);
        return Ok(());
    }
    launch::exec_claude(&spec)
}
