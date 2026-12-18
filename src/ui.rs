use anyhow::Result;
use crossterm::event::{self, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use crossterm::execute;
use crossterm::terminal::{
    EnterAlternateScreen, LeaveAlternateScreen, disable_raw_mode, enable_raw_mode,
};
use ratatui::Terminal;
use ratatui::backend::CrosstermBackend;
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Clear, List, ListItem, ListState, Paragraph, Wrap};
use std::collections::{HashMap, HashSet};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::io;
use std::path::PathBuf;
use std::time::{Duration, Instant, SystemTime};

use crate::bookmarks::{self, Bookmark};
use crate::config::Config;
use crate::launch::{self, HandoffSpec};
use crate::session::{self, Session};
use crate::topics::{self, Job, JobResult, Status, Topic};
use crate::trash;
use crate::worktree::{self, Worktree};

#[derive(PartialEq, Eq)]
enum Focus {
    Left,
    Right,
}

#[derive(PartialEq, Eq)]
enum View {
    Main,
    Bookmarks,
    Topics,
}

struct App {
    config: Config,
    projects_root: PathBuf,
    worktrees: Vec<Worktree>,
    sessions_by_cwd: HashMap<String, Vec<Session>>,
    focus: Focus,
    wt_state: ListState,
    sess_state: ListState,
    toast: Option<(String, Instant)>,
    quit: bool,
    view: View,
    bookmarks: Vec<Bookmark>,
    bm_query: String,
    bm_state: ListState,
    pending_delete: Option<PendingDelete>,
    all_sessions: Vec<Session>,
    topics: Vec<Topic>,
    tp_state: ListState,
    tp_query: String,
    tp_filtering: bool,
    show_done: bool,
    busy: HashSet<String>,
    tx: Sender<JobResult>,
    rx: Receiver<JobResult>,
}

struct PendingDelete {
    session_paths: Vec<PathBuf>,
    label: String,
}

impl App {
    fn new(config: Config, projects_root: PathBuf) -> Self {
        let (tx, rx) = channel();
        let mut s = Self {
            config,
            projects_root,
            worktrees: Vec::new(),
            sessions_by_cwd: HashMap::new(),
            focus: Focus::Left,
            wt_state: ListState::default(),
            sess_state: ListState::default(),
            toast: None,
            quit: false,
            view: View::Main,
            bookmarks: Vec::new(),
            bm_query: String::new(),
            bm_state: ListState::default(),
            pending_delete: None,
            all_sessions: Vec::new(),
            topics: Vec::new(),
            tp_state: ListState::default(),
            tp_query: String::new(),
            tp_filtering: false,
            show_done: false,
            busy: HashSet::new(),
            tx,
            rx,
        };
        s.refresh();
        s
    }

    fn refresh(&mut self) {
        self.worktrees = worktree::discover(&self.config.expanded_repo_roots()).unwrap_or_default();
        let sessions = session::scan(&self.projects_root).unwrap_or_default();
        self.all_sessions = sessions.clone();
        self.sessions_by_cwd = session::group_by_cwd(sessions);

        let wt_cwds: std::collections::HashSet<String> = self
            .worktrees
            .iter()
            .map(|w| w.path.to_string_lossy().to_string())
            .collect();
        let mut orphans: Vec<String> = self
            .sessions_by_cwd
            .keys()
            .filter(|cwd| !wt_cwds.contains(*cwd) && cwd.as_str() != "?")
            .cloned()
            .collect();
        orphans.sort();
        for cwd in orphans {
            self.worktrees.push(Worktree {
                repo: "(other)".to_string(),
                path: PathBuf::from(&cwd),
                branch: None,
                head: String::new(),
                dirty: false,
                is_main: false,
            });
        }

        self.reload_topics();
        if self.wt_state.selected().is_none() && !self.worktrees.is_empty() {
            self.wt_state.select(Some(0));
        }
        self.sess_state.select(Some(0));

        self.bookmarks = bookmarks::load_chrome().unwrap_or_default();
    }

    fn visible_bookmarks(&self) -> Vec<&Bookmark> {
        bookmarks::filter(&self.bookmarks, &self.bm_query)
    }

    /// Rebuild topics from the cached sessions/worktrees (no disk scan), keeping
    /// the selected topic selected.
    fn reload_topics(&mut self) {
        let keep = self.current_topic().map(|t| t.key.clone());
        let wts: Vec<Worktree> = self.worktrees.iter().filter(|w| w.repo != "(other)").cloned().collect();
        self.topics = topics::build(&self.all_sessions, &wts, &self.config);
        let idx = {
            let vis = self.visible_topics();
            keep.and_then(|k| vis.iter().position(|t| t.key == k))
                .unwrap_or_else(|| self.tp_state.selected().unwrap_or(0).min(vis.len().saturating_sub(1)))
        };
        self.tp_state.select(Some(idx));
    }

    fn visible_topics(&self) -> Vec<&Topic> {
        let words: Vec<String> = self.tp_query.split_whitespace().map(|w| w.to_ascii_lowercase()).collect();
        self.topics
            .iter()
            .filter(|t| self.show_done || t.status != Status::Done)
            .filter(|t| {
                words.is_empty() || {
                    let blob = t.search_blob();
                    words.iter().all(|w| blob.contains(w.as_str()))
                }
            })
            .collect()
    }

    fn current_topic(&self) -> Option<&Topic> {
        let idx = self.tp_state.selected()?;
        self.visible_topics().get(idx).copied()
    }

    fn move_topic(&mut self, delta: i32) {
        let len = self.visible_topics().len();
        if len == 0 {
            return;
        }
        let cur = self.tp_state.selected().unwrap_or(0) as i32;
        self.tp_state.select(Some((cur + delta).rem_euclid(len as i32) as usize));
    }

    fn handle_key_topics(&mut self, key: KeyEvent) {
        if self.tp_filtering {
            match key.code {
                KeyCode::Esc => {
                    self.tp_filtering = false;
                    self.tp_query.clear();
                }
                KeyCode::Enter => self.tp_filtering = false,
                KeyCode::Backspace => {
                    self.tp_query.pop();
                }
                KeyCode::Down => self.move_topic(1),
                KeyCode::Up => self.move_topic(-1),
                KeyCode::Char(c) => self.tp_query.push(c),
                _ => {}
            }
            if matches!(key.code, KeyCode::Backspace | KeyCode::Char(_) | KeyCode::Esc) {
                self.tp_state.select(Some(0));
            }
            return;
        }
        match key.code {
            KeyCode::Char('c') if key.modifiers.contains(KeyModifiers::CONTROL) => self.quit = true,
            KeyCode::Char('q') => self.quit = true,
            KeyCode::Esc if !self.tp_query.is_empty() => {
                self.tp_query.clear();
                self.tp_state.select(Some(0));
            }
            KeyCode::Esc | KeyCode::Char('t') => self.view = View::Main,
            KeyCode::Char('/') => self.tp_filtering = true,
            KeyCode::Down | KeyCode::Char('j') => self.move_topic(1),
            KeyCode::Up | KeyCode::Char('k') => self.move_topic(-1),
            KeyCode::Enter => self.action_open_topic(),
            KeyCode::Char('s') => self.action_cycle_status(),
            KeyCode::Char('u') => self.start_job(Job::LeftOff),
            KeyCode::Char('x') => self.action_done(),
            KeyCode::Char('a') => {
                self.show_done = !self.show_done;
                self.tp_state.select(Some(0));
                self.show_toast(if self.show_done { "showing done topics" } else { "hiding done topics" });
            }
            KeyCode::Char('c') => self.action_copy_topic(),
            KeyCode::Char('R') => self.action_root(),
            KeyCode::Char('r') => {
                self.refresh();
                self.show_toast("refreshed");
            }
            _ => {}
        }
    }

    /// Where `Enter` on a topic goes: its latest session in the directory that
    /// session was recorded in, else a fresh session in the topic's directory.
    fn topic_spec(&self) -> Option<HandoffSpec> {
        let t = self.current_topic()?;
        match t.resume_target() {
            Some((cwd, id)) => Some(HandoffSpec::new(cwd, Some(id), None, &t.tab_title())),
            None => t.cwd.as_deref().map(|cwd| HandoffSpec::new(cwd, None, None, &t.tab_title())),
        }
    }

    fn action_open_topic(&mut self) {
        let Some(spec) = self.topic_spec() else {
            self.show_toast("topic has no directory — `ccx topic new <key> --dir`, or hand off from the root chat");
            return;
        };
        match launch::open_spec(&self.config.handoff_terminal, &spec) {
            Ok(m) => self.show_toast(m),
            Err(e) => self.show_toast(format!("open failed: {e}")),
        }
    }

    fn action_copy_topic(&mut self) {
        let Some(spec) = self.topic_spec() else {
            self.show_toast("topic has no directory");
            return;
        };
        match launch::open_spec("clipboard", &spec) {
            Ok(m) => self.show_toast(m),
            Err(e) => self.show_toast(format!("clipboard failed: {e}")),
        }
    }

    fn action_root(&mut self) {
        let spec = match crate::cli::root_spec(&self.config, &self.projects_root, false) {
            Ok(s) => s,
            Err(e) => {
                self.show_toast(format!("root chat setup failed: {e}"));
                return;
            }
        };
        match launch::open_spec(&self.config.handoff_terminal, &spec) {
            Ok(m) => self.show_toast(format!("root chat: {m}")),
            Err(e) => self.show_toast(format!("root chat failed: {e}")),
        }
    }

    fn action_cycle_status(&mut self) {
        let Some(t) = self.current_topic() else { return };
        let (key, next) = (t.key.clone(), t.status.next());
        match topics::update_stored(&key, |s| s.status = next) {
            Ok(()) => {
                self.reload_topics();
                self.show_toast(format!("{key}: {}", next.label()));
            }
            Err(e) => self.show_toast(format!("save failed: {e}")),
        }
    }

    fn action_done(&mut self) {
        let Some(t) = self.current_topic() else { return };
        let (key, has_sessions) = (t.key.clone(), !t.sessions.is_empty());
        if let Err(e) = topics::update_stored(&key, |s| s.status = Status::Done) {
            self.show_toast(format!("save failed: {e}"));
            return;
        }
        if has_sessions {
            // Start the job while the topic is still addressable, then hide it.
            self.start_job_for(&key, Job::Resolution);
            self.show_toast(format!("{key}: done — writing resolution note in the background"));
        } else {
            self.show_toast(format!("{key}: done"));
        }
        self.reload_topics();
    }

    fn start_job(&mut self, job: Job) {
        let Some(key) = self.current_topic().map(|t| t.key.clone()) else { return };
        self.start_job_for(&key, job);
        self.show_toast(format!("{key}: summarizing…"));
    }

    fn start_job_for(&mut self, key: &str, job: Job) {
        let Some(topic) = self.topics.iter().find(|t| t.key == key).cloned() else { return };
        if topic.sessions.is_empty() {
            self.show_toast(format!("{key} has no sessions to summarize"));
            return;
        }
        if !self.busy.insert(key.to_string()) {
            return;
        }
        let (tx, model) = (self.tx.clone(), self.config.summary_model.clone());
        std::thread::spawn(move || {
            let result = topics::run_job(&topic, job, &model).map_err(|e| e.to_string());
            let _ = tx.send(JobResult { key: topic.key.clone(), job, stamp: topic.last_active, result });
        });
    }

    fn poll_jobs(&mut self) {
        let mut changed = false;
        while let Ok(r) = self.rx.try_recv() {
            self.busy.remove(&r.key);
            let saved = match &r.result {
                Ok(text) => topics::apply_job(&r.key, r.job, text, r.stamp).map_err(|e| e.to_string()),
                Err(e) => Err(e.clone()),
            };
            match saved {
                Ok(()) => {
                    changed = true;
                    let what = if r.job == Job::LeftOff { "summary updated" } else { "resolution note saved" };
                    self.show_toast(format!("{}: {what}", r.key));
                }
                Err(e) => self.show_toast(format!("{}: summary failed — {e}", r.key)),
            }
        }
        if changed {
            self.reload_topics();
        }
    }

    fn enter_bookmarks(&mut self) {
        self.view = View::Bookmarks;
        self.bm_query.clear();
        self.bm_state.select(Some(0));
    }

    fn handle_key_bookmarks(&mut self, key: KeyEvent) {
        match key.code {
            KeyCode::Esc => {
                self.view = View::Main;
            }
            KeyCode::Char('c') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                self.view = View::Main;
            }
            KeyCode::Enter => {
                let url = self
                    .visible_bookmarks()
                    .get(self.bm_state.selected().unwrap_or(0))
                    .map(|b| b.url.clone());
                if let Some(u) = url {
                    match launch::open_url(&u) {
                        Ok(()) => self.show_toast(format!("opened {}", short_url(&u))),
                        Err(e) => self.show_toast(format!("open failed: {e}")),
                    }
                }
            }
            KeyCode::Down => {
                let len = self.visible_bookmarks().len();
                if len > 0 {
                    let cur = self.bm_state.selected().unwrap_or(0) as i32;
                    self.bm_state.select(Some(((cur + 1).rem_euclid(len as i32)) as usize));
                }
            }
            KeyCode::Up => {
                let len = self.visible_bookmarks().len();
                if len > 0 {
                    let cur = self.bm_state.selected().unwrap_or(0) as i32;
                    self.bm_state.select(Some(((cur - 1).rem_euclid(len as i32)) as usize));
                }
            }
            KeyCode::Backspace => {
                self.bm_query.pop();
                self.bm_state.select(Some(0));
            }
            KeyCode::Char(c) => {
                self.bm_query.push(c);
                self.bm_state.select(Some(0));
            }
            _ => {}
        }
    }

    fn current_worktree(&self) -> Option<&Worktree> {
        let idx = self.wt_state.selected()?;
        self.worktrees.get(idx)
    }

    fn current_sessions(&self) -> &[Session] {
        match self.current_worktree() {
            Some(w) => {
                let key = w.path.to_string_lossy().to_string();
                self.sessions_by_cwd
                    .get(&key)
                    .map(|v| v.as_slice())
                    .unwrap_or(&[])
            }
            None => &[],
        }
    }

    fn current_session(&self) -> Option<&Session> {
        let idx = self.sess_state.selected()?;
        self.current_sessions().get(idx)
    }

    fn show_toast(&mut self, msg: impl Into<String>) {
        self.toast = Some((msg.into(), Instant::now()));
    }

    fn handle_key(&mut self, key: KeyEvent) {
        if key.kind != KeyEventKind::Press {
            return;
        }
        if self.pending_delete.is_some() {
            self.handle_key_delete_confirm(key);
            return;
        }
        if self.view == View::Bookmarks {
            self.handle_key_bookmarks(key);
            return;
        }
        if self.view == View::Topics {
            self.handle_key_topics(key);
            return;
        }
        match key.code {
            KeyCode::Char('q') | KeyCode::Esc => self.quit = true,
            KeyCode::Char('c') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                self.quit = true
            }
            KeyCode::Char('b') => self.enter_bookmarks(),
            KeyCode::Char('t') => {
                self.view = View::Topics;
                if self.tp_state.selected().is_none() {
                    self.tp_state.select(Some(0));
                }
            }
            KeyCode::Char('R') => self.action_root(),
            KeyCode::Char('d') => self.action_start_delete(),
            KeyCode::Char('D') => self.action_start_bulk_delete(),
            KeyCode::Char('r') => {
                self.refresh();
                self.show_toast("refreshed");
            }
            KeyCode::Tab | KeyCode::Char('h') | KeyCode::Char('l') | KeyCode::Left | KeyCode::Right => {
                self.focus = match self.focus {
                    Focus::Left => Focus::Right,
                    Focus::Right => Focus::Left,
                };
            }
            KeyCode::Down | KeyCode::Char('j') => self.move_selection(1),
            KeyCode::Up | KeyCode::Char('k') => self.move_selection(-1),
            KeyCode::Char('v') => self.action_open_vscode(),
            KeyCode::Char('c') => self.action_copy_cmd(),
            KeyCode::Enter => self.action_resume(),
            _ => {}
        }
    }

    fn move_selection(&mut self, delta: i32) {
        match self.focus {
            Focus::Left => {
                let len = self.worktrees.len();
                if len == 0 {
                    return;
                }
                let cur = self.wt_state.selected().unwrap_or(0) as i32;
                let next = (cur + delta).rem_euclid(len as i32) as usize;
                self.wt_state.select(Some(next));
                self.sess_state.select(Some(0));
            }
            Focus::Right => {
                let len = self.current_sessions().len();
                if len == 0 {
                    return;
                }
                let cur = self.sess_state.selected().unwrap_or(0) as i32;
                let next = (cur + delta).rem_euclid(len as i32) as usize;
                self.sess_state.select(Some(next));
            }
        }
    }

    fn action_open_vscode(&mut self) {
        let Some(w) = self.current_worktree() else {
            return;
        };
        let worktree = w.path.clone();
        let worktree_str = worktree.to_string_lossy().to_string();

        if !worktree.is_dir() {
            self.show_toast(format!("path no longer exists: {}", worktree.display()));
            let id = self.current_session().map(|s| s.id.clone());
            let _ = launch::copy_resume_cmd(&worktree_str, id.as_deref());
            return;
        }

        let id = self.current_session().map(|s| s.id.clone());

        match launch::open_vscode_with_integrated_resume(&worktree, id.as_deref()) {
            Ok(_) => {
                let _ = launch::copy_resume_cmd(&worktree_str, id.as_deref());
                match &id {
                    Some(id) => self.show_toast(format!(
                        "VS Code opening — Claude will resume {} in integrated terminal (also in clipboard as fallback)",
                        &id[..8.min(id.len())]
                    )),
                    None => self.show_toast(
                        "VS Code opening — Claude will launch fresh in integrated terminal (also in clipboard as fallback)",
                    ),
                }
            }
            Err(e) => {
                self.show_toast(format!("vscode+resume failed: {e}"));
            }
        }
    }

    fn action_copy_cmd(&mut self) {
        let Some(w) = self.current_worktree() else {
            return;
        };
        let cwd = w.path.to_string_lossy().to_string();
        let id = self.current_session().map(|s| s.id.clone());
        match launch::copy_resume_cmd(&cwd, id.as_deref()) {
            Ok(_) => self.show_toast(if id.is_some() {
                "resume cmd copied to clipboard"
            } else {
                "launch cmd copied to clipboard (no session to resume)"
            }),
            Err(e) => self.show_toast(format!("clipboard failed: {e}")),
        }
    }

    fn action_start_delete(&mut self) {
        let Some(s) = self.current_session() else {
            self.show_toast("no session selected");
            return;
        };
        let title = s.display_title();
        self.pending_delete = Some(PendingDelete {
            session_paths: vec![s.path.clone()],
            label: title,
        });
    }

    fn action_start_bulk_delete(&mut self) {
        let Some(w) = self.current_worktree() else {
            self.show_toast("no worktree selected");
            return;
        };
        if w.repo != "(other)" {
            self.show_toast("bulk delete is only for orphaned session groups");
            return;
        }
        if w.path.is_dir() {
            self.show_toast("worktree path still exists — delete sessions individually with 'd'");
            return;
        }
        let sessions = self.current_sessions();
        if sessions.is_empty() {
            self.show_toast("no sessions in this group");
            return;
        }
        let session_paths: Vec<PathBuf> = sessions.iter().map(|s| s.path.clone()).collect();
        let label = format!("{} sessions — {}", session_paths.len(), w.path.display());
        self.pending_delete = Some(PendingDelete {
            session_paths,
            label,
        });
    }

    fn handle_key_delete_confirm(&mut self, key: KeyEvent) {
        match key.code {
            KeyCode::Char('y') | KeyCode::Char('Y') => {
                let Some(pd) = self.pending_delete.take() else { return; };
                let total = pd.session_paths.len();
                let mut ok = 0usize;
                let mut last_err: Option<String> = None;
                for path in &pd.session_paths {
                    match trash::trash_session(path) {
                        Ok(_) => ok += 1,
                        Err(e) => last_err = Some(e.to_string()),
                    }
                }
                self.refresh();
                // keep selection in bounds
                let n = self.current_sessions().len();
                if let Some(cur) = self.sess_state.selected() {
                    if n == 0 {
                        self.sess_state.select(Some(0));
                    } else if cur >= n {
                        self.sess_state.select(Some(n - 1));
                    }
                }
                match last_err {
                    None => self.show_toast(format!("moved {ok} session(s) to trash")),
                    Some(e) => self.show_toast(format!(
                        "moved {ok}/{total} to trash — last error: {e}"
                    )),
                }
            }
            KeyCode::Char('n') | KeyCode::Char('N') | KeyCode::Esc => {
                self.pending_delete = None;
            }
            _ => {}
        }
    }

    fn action_resume(&mut self) {
        let Some(w) = self.current_worktree() else {
            return;
        };
        let cwd = w.path.to_string_lossy().to_string();
        let id = self.current_session().map(|s| s.id.clone());
        if self.config.terminal == "clipboard" {
            match launch::copy_resume_cmd(&cwd, id.as_deref()) {
                Ok(_) => self.show_toast(if id.is_some() {
                    "resume cmd copied — paste into your terminal"
                } else {
                    "launch cmd copied — paste into your terminal (no session to resume)"
                }),
                Err(e) => self.show_toast(format!("clipboard failed: {e}")),
            }
        } else {
            match launch::spawn_terminal(&self.config.terminal, &cwd, id.as_deref()) {
                Ok(()) => self.show_toast(format!("launched {} at {}", self.config.terminal, cwd)),
                Err(e) => self.show_toast(format!("terminal spawn failed: {e}")),
            }
        }
    }
}

pub fn run(config: Config, projects_root: PathBuf) -> Result<()> {
    enable_raw_mode()?;
    let mut stdout = io::stdout();
    execute!(stdout, EnterAlternateScreen)?;
    let backend = CrosstermBackend::new(stdout);
    let mut terminal = Terminal::new(backend)?;

    let mut app = App::new(config, projects_root);

    let result = event_loop(&mut terminal, &mut app);

    disable_raw_mode()?;
    execute!(terminal.backend_mut(), LeaveAlternateScreen)?;
    terminal.show_cursor()?;
    result
}

fn event_loop<B: ratatui::backend::Backend>(
    terminal: &mut Terminal<B>,
    app: &mut App,
) -> Result<()> {
    loop {
        app.poll_jobs();
        terminal.draw(|f| render(f, app))?;

        if event::poll(Duration::from_millis(200))? {
            if let Event::Key(key) = event::read()? {
                app.handle_key(key);
            }
        }

        if let Some((_, t)) = &app.toast {
            if t.elapsed() > Duration::from_secs(3) {
                app.toast = None;
            }
        }

        if app.quit {
            break;
        }
    }
    Ok(())
}

fn render(f: &mut ratatui::Frame, app: &App) {
    let size = f.area();
    let vchunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Min(1), Constraint::Length(1), Constraint::Length(1)])
        .split(size);

    if app.view == View::Bookmarks {
        render_bookmarks(f, vchunks[0], app);
    } else if app.view == View::Topics {
        render_topics(f, vchunks[0], app);
    } else {
        let hchunks = Layout::default()
            .direction(Direction::Horizontal)
            .constraints([Constraint::Percentage(38), Constraint::Percentage(62)])
            .split(vchunks[0]);
        render_worktrees(f, hchunks[0], app);
        render_sessions(f, hchunks[1], app);
    }
    render_footer(f, vchunks[1], app);
    render_toast(f, vchunks[2], app);

    if let Some(pd) = &app.pending_delete {
        render_delete_confirm(f, size, pd);
    }
}

fn render_delete_confirm(f: &mut ratatui::Frame, area: Rect, pd: &PendingDelete) {
    let w = area.width.saturating_sub(10).min(80).max(40);
    let h = 7u16;
    let x = area.x + (area.width.saturating_sub(w)) / 2;
    let y = area.y + (area.height.saturating_sub(h)) / 2;
    let rect = Rect { x, y, width: w, height: h };

    f.render_widget(Clear, rect);
    let body = format!(
        "Move to trash?\n\n  {}\n\n  y = yes    n / esc = cancel",
        truncate(&pd.label, (w as usize).saturating_sub(6))
    );
    let p = Paragraph::new(body)
        .block(
            Block::default()
                .borders(Borders::ALL)
                .title(" Move to trash ")
                .border_style(Style::default().fg(Color::Red).add_modifier(Modifier::BOLD)),
        )
        .wrap(Wrap { trim: false });
    f.render_widget(p, rect);
}

fn truncate(s: &str, n: usize) -> String {
    if s.chars().count() <= n {
        s.to_string()
    } else {
        let mut out: String = s.chars().take(n.saturating_sub(1)).collect();
        out.push('…');
        out
    }
}

fn render_bookmarks(f: &mut ratatui::Frame, area: Rect, app: &App) {
    let vchunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Length(3), Constraint::Min(1)])
        .split(area);

    // Search box
    let results = app.visible_bookmarks();
    let total = app.bookmarks.len();
    let shown = results.len();
    let title = format!(" Bookmarks — {shown}/{total} ");
    let prompt = format!("/ {}_", app.bm_query);
    let search = Paragraph::new(Span::styled(
        prompt,
        Style::default().fg(Color::White).add_modifier(Modifier::BOLD),
    ))
    .block(
        Block::default()
            .borders(Borders::ALL)
            .title(title)
            .border_style(Style::default().fg(Color::Cyan)),
    );
    f.render_widget(search, vchunks[0]);

    // Results list
    let items: Vec<ListItem> = results
        .iter()
        .map(|b| {
            let dom = b
                .url
                .split("://")
                .nth(1)
                .unwrap_or(&b.url)
                .split('/')
                .next()
                .unwrap_or("")
                .to_string();
            let header = Line::from(vec![
                Span::styled(
                    b.title.clone(),
                    Style::default()
                        .fg(Color::White)
                        .add_modifier(Modifier::BOLD),
                ),
                Span::raw("  "),
                Span::styled(dom, Style::default().fg(Color::Green)),
            ]);
            let sub = Line::from(Span::styled(
                format!("  {}", b.folder),
                Style::default().fg(Color::DarkGray),
            ));
            ListItem::new(vec![header, sub])
        })
        .collect();

    let list = List::new(items)
        .block(Block::default().borders(Borders::ALL))
        .highlight_style(
            Style::default()
                .bg(Color::DarkGray)
                .add_modifier(Modifier::BOLD),
        );

    let mut state = app.bm_state.clone();
    f.render_stateful_widget(list, vchunks[1], &mut state);
}

fn short_url(u: &str) -> String {
    let s = u.split("://").nth(1).unwrap_or(u);
    s.chars().take(60).collect()
}

fn render_worktrees(f: &mut ratatui::Frame, area: Rect, app: &App) {
    let mut items: Vec<ListItem> = Vec::new();
    let mut last_repo: Option<String> = None;

    for w in &app.worktrees {
        if last_repo.as_deref() != Some(w.repo.as_str()) {
            items.push(ListItem::new(Line::from(Span::styled(
                format!("▸ {}", w.repo),
                Style::default()
                    .fg(Color::Cyan)
                    .add_modifier(Modifier::BOLD),
            ))));
            last_repo = Some(w.repo.clone());
        }
        let name = w
            .path
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("?");
        let branch = w.branch.clone().unwrap_or_else(|| format!("({})", w.head));
        let marker = if w.is_main { "●" } else { "○" };
        let mut spans = vec![
            Span::raw(format!("  {marker} ")),
            Span::styled(name.to_string(), Style::default().fg(Color::White)),
            Span::raw("  "),
            Span::styled(branch, Style::default().fg(Color::Yellow)),
        ];
        if w.dirty {
            spans.push(Span::styled(
                "  dirty",
                Style::default().fg(Color::Red),
            ));
        }
        if w.repo == "(other)" && !w.path.is_dir() {
            spans.push(Span::styled(
                "  [gone]",
                Style::default().fg(Color::DarkGray).add_modifier(Modifier::BOLD),
            ));
        }
        items.push(ListItem::new(Line::from(spans)));
    }

    if app.worktrees.is_empty() {
        items.push(ListItem::new(Line::from(Span::styled(
            "(no worktrees found — check repo_roots in config)",
            Style::default().fg(Color::DarkGray),
        ))));
    }

    let border_style = if app.focus == Focus::Left {
        Style::default().fg(Color::Cyan)
    } else {
        Style::default().fg(Color::DarkGray)
    };
    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(border_style)
        .title(" Worktrees ");

    let list = List::new(items).block(block).highlight_style(
        Style::default()
            .bg(Color::DarkGray)
            .add_modifier(Modifier::BOLD),
    );

    let mut state = app.wt_state.clone();
    let selected = state.selected().unwrap_or(0);
    let display_selected = list_index_for_worktree(&app.worktrees, selected);
    state.select(Some(display_selected));

    f.render_stateful_widget(list, area, &mut state);
}

fn list_index_for_worktree(worktrees: &[Worktree], wt_idx: usize) -> usize {
    let mut display = 0usize;
    let mut last_repo: Option<&str> = None;
    for (i, w) in worktrees.iter().enumerate() {
        if last_repo != Some(w.repo.as_str()) {
            display += 1;
            last_repo = Some(w.repo.as_str());
        }
        if i == wt_idx {
            return display;
        }
        display += 1;
    }
    display
}

fn render_sessions(f: &mut ratatui::Frame, area: Rect, app: &App) {
    let sessions = app.current_sessions();
    let title = match app.current_worktree() {
        Some(w) => format!(
            " Sessions — {}/{} ",
            w.repo,
            w.path.file_name().and_then(|s| s.to_str()).unwrap_or("?")
        ),
        None => " Sessions ".to_string(),
    };

    let items: Vec<ListItem> = if sessions.is_empty() {
        vec![ListItem::new(Line::from(Span::styled(
            "(no sessions — enter/v/c will launch fresh claude here)",
            Style::default().fg(Color::DarkGray),
        )))]
    } else {
        sessions.iter().map(session_to_item).collect()
    };

    let border_style = if app.focus == Focus::Right {
        Style::default().fg(Color::Cyan)
    } else {
        Style::default().fg(Color::DarkGray)
    };
    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(border_style)
        .title(title);

    let list = List::new(items).block(block).highlight_style(
        Style::default()
            .bg(Color::DarkGray)
            .add_modifier(Modifier::BOLD),
    );

    let mut state = app.sess_state.clone();
    f.render_stateful_widget(list, area, &mut state);
}

fn session_to_item(s: &Session) -> ListItem<'static> {
    let age = humanize_age(s.mtime);
    let size = humanize_size(s.size);
    let branch = s.git_branch.clone().unwrap_or_else(|| "?".to_string());

    let title_line = match &s.custom_title {
        Some(t) => Line::from(vec![
            Span::styled("◆ ", Style::default().fg(Color::Magenta)),
            Span::styled(
                t.clone(),
                Style::default()
                    .fg(Color::Magenta)
                    .add_modifier(Modifier::BOLD),
            ),
        ]),
        None => Line::from(vec![
            Span::styled("◇ ", Style::default().fg(Color::DarkGray)),
            Span::styled(s.display_title(), Style::default().fg(Color::DarkGray)),
        ]),
    };

    let meta = Line::from(vec![
        Span::raw("  "),
        Span::styled(age, Style::default().fg(Color::Green)),
        Span::raw("  "),
        Span::styled(branch, Style::default().fg(Color::Yellow)),
        Span::raw("  "),
        Span::styled(size, Style::default().fg(Color::Blue)),
        Span::raw("  "),
        Span::styled(
            s.id.chars().take(8).collect::<String>(),
            Style::default().fg(Color::DarkGray),
        ),
    ]);

    let preview = s
        .first_prompt
        .clone()
        .unwrap_or_else(|| "(no prompt found)".to_string());
    let preview_truncated: String = preview.chars().take(200).collect();
    let body = Line::from(Span::styled(
        format!("  {}", preview_truncated),
        Style::default().fg(Color::White),
    ));
    ListItem::new(vec![title_line, meta, body, Line::from("")])
}

fn status_style(s: Status) -> Style {
    match s {
        Status::WaitingOnMe => Style::default().fg(Color::Red).add_modifier(Modifier::BOLD),
        Status::Active => Style::default().fg(Color::Green),
        Status::WaitingOnOthers => Style::default().fg(Color::Yellow),
        Status::Parked => Style::default().fg(Color::Gray),
        Status::Done => Style::default().fg(Color::DarkGray),
    }
}

fn render_topics(f: &mut ratatui::Frame, area: Rect, app: &App) {
    let hchunks = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([Constraint::Percentage(55), Constraint::Percentage(45)])
        .split(area);

    let visible = app.visible_topics();
    let width = hchunks[0].width.saturating_sub(4) as usize;
    let items: Vec<ListItem> = visible
        .iter()
        .map(|t| {
            let busy = if app.busy.contains(&t.key) { "  …" } else { "" };
            let head = Line::from(vec![
                Span::styled(t.status.badge().to_string(), status_style(t.status)),
                Span::raw(" "),
                Span::styled(t.key.clone(), Style::default().fg(Color::Cyan).add_modifier(Modifier::BOLD)),
                Span::raw("  "),
                Span::styled(humanize_age(topics::systime(t.last_active)), Style::default().fg(Color::Green)),
                Span::raw("  "),
                Span::styled(
                    truncate(&t.title, width.saturating_sub(t.key.chars().count() + 24)),
                    Style::default().fg(Color::White),
                ),
                Span::styled(busy, Style::default().fg(Color::Yellow)),
            ]);
            let sub_text = match (&t.next, &t.left_off) {
                (Some(n), _) => format!("→ {n}"),
                (None, Some(l)) => format!("{l}{}", if t.left_off_stale { " (stale)" } else { "" }),
                _ => "(no summary — press u)".to_string(),
            };
            let sub = Line::from(Span::styled(
                format!("    {}", truncate(&sub_text, width.saturating_sub(4))),
                Style::default().fg(Color::DarkGray),
            ));
            ListItem::new(vec![head, sub])
        })
        .collect();

    let filter = if app.tp_filtering {
        format!("  /{}_", app.tp_query)
    } else if !app.tp_query.is_empty() {
        format!("  /{}", app.tp_query)
    } else {
        String::new()
    };
    let hidden = app.topics.iter().filter(|t| t.status == Status::Done).count();
    let title = format!(
        " Topics — {}/{}{}{} ",
        visible.len(),
        app.topics.len(),
        if app.show_done || hidden == 0 { String::new() } else { format!(", {hidden} done hidden") },
        filter
    );
    let list = List::new(items)
        .block(
            Block::default()
                .borders(Borders::ALL)
                .border_style(Style::default().fg(Color::Cyan))
                .title(title),
        )
        .highlight_style(Style::default().bg(Color::DarkGray).add_modifier(Modifier::BOLD));
    let mut state = app.tp_state.clone();
    f.render_stateful_widget(list, hchunks[0], &mut state);

    let label = |l: &str| Span::styled(format!("{l}: "), Style::default().fg(Color::Cyan));
    let mut lines: Vec<Line> = Vec::new();
    match app.current_topic() {
        None => lines.push(Line::from(Span::styled("(no topics match)", Style::default().fg(Color::DarkGray)))),
        Some(t) => {
            lines.push(Line::from(vec![
                Span::styled(t.key.clone(), Style::default().fg(Color::Cyan).add_modifier(Modifier::BOLD)),
                Span::raw("  "),
                Span::styled(t.status.label().to_string(), status_style(t.status)),
            ]));
            lines.push(Line::from(Span::styled(t.title.clone(), Style::default().add_modifier(Modifier::BOLD))));
            lines.push(Line::from(vec![
                label("dir"),
                Span::raw(t.cwd.clone().unwrap_or_else(|| "(none)".to_string())),
            ]));
            lines.push(Line::from(""));
            let stale = if t.left_off_stale { " (stale — u to refresh)" } else { "" };
            for (l, v) in [("left off", &t.left_off), ("open", &t.open), ("next", &t.next)] {
                if let Some(v) = v {
                    let suffix = if l == "left off" { stale } else { "" };
                    lines.push(Line::from(vec![label(l), Span::raw(format!("{v}{suffix}"))]));
                }
            }
            if let Some(r) = &t.resolution {
                lines.push(Line::from(""));
                lines.push(Line::from(Span::styled("resolution", Style::default().fg(Color::Magenta).add_modifier(Modifier::BOLD))));
                lines.extend(r.lines().map(|l| Line::from(l.to_string())));
            }
            lines.push(Line::from(""));
            lines.push(Line::from(Span::styled(
                format!("sessions ({})", t.sessions.len()),
                Style::default().fg(Color::Cyan),
            )));
            for s in t.sessions.iter().take(12) {
                lines.push(Line::from(vec![
                    Span::styled(s.id.chars().take(8).collect::<String>(), Style::default().fg(Color::DarkGray)),
                    Span::raw("  "),
                    Span::styled(humanize_age(topics::systime(s.mtime)), Style::default().fg(Color::Green)),
                    Span::raw("  "),
                    Span::raw(truncate(&s.title, (hchunks[1].width as usize).saturating_sub(24))),
                ]));
            }
        }
    }
    let detail = Paragraph::new(lines)
        .block(Block::default().borders(Borders::ALL).border_style(Style::default().fg(Color::DarkGray)).title(" Detail "))
        .wrap(Wrap { trim: false });
    f.render_widget(detail, hchunks[1]);
}

fn render_footer(f: &mut ratatui::Frame, area: Rect, app: &App) {
    let text = if app.view == View::Bookmarks {
        "type to search  ↑/↓ move  enter open in browser  esc back  ^C quit"
    } else if app.view == View::Topics {
        if app.tp_filtering {
            "type to filter  ↑/↓ move  enter keep filter  esc clear"
        } else {
            "j/k move  enter open  / filter  s status  u summarize  x done+note  a show-done  c copy-cmd  R root-chat  t/esc back  q quit"
        }
    } else {
        "j/k move  tab switch  enter copy-cmd  v vscode+integrated  t topics  R root-chat  b bookmarks  d delete  D delete-gone-group  r refresh  q quit"
    };
    let p = Paragraph::new(Span::styled(
        text,
        Style::default().fg(Color::DarkGray),
    ));
    f.render_widget(p, area);
}

fn render_toast(f: &mut ratatui::Frame, area: Rect, app: &App) {
    if let Some((msg, _)) = &app.toast {
        let p = Paragraph::new(Span::styled(
            msg.clone(),
            Style::default().fg(Color::Green).add_modifier(Modifier::BOLD),
        ))
        .wrap(Wrap { trim: true });
        f.render_widget(p, area);
    }
}

pub fn humanize_age(t: SystemTime) -> String {
    let secs = SystemTime::now()
        .duration_since(t)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    if secs < 60 {
        "just now".to_string()
    } else if secs < 3600 {
        format!("{}m ago", secs / 60)
    } else if secs < 86400 {
        format!("{}h ago", secs / 3600)
    } else if secs < 86400 * 30 {
        format!("{}d ago", secs / 86400)
    } else {
        format!("{}mo ago", secs / (86400 * 30))
    }
}

pub fn humanize_size(b: u64) -> String {
    if b < 1024 {
        format!("{}B", b)
    } else if b < 1024 * 1024 {
        format!("{:.0}K", b as f64 / 1024.0)
    } else {
        format!("{:.1}M", b as f64 / (1024.0 * 1024.0))
    }
}
