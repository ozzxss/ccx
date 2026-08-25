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
use std::collections::HashMap;
use std::io;
use std::path::PathBuf;
use std::time::{Duration, Instant, SystemTime};

use crate::bookmarks::{self, Bookmark};
use crate::config::Config;
use crate::launch;
use crate::session::{self, Session};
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
}

struct PendingDelete {
    session_paths: Vec<PathBuf>,
    label: String,
}

impl App {
    fn new(config: Config, projects_root: PathBuf) -> Self {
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
        };
        s.refresh();
        s
    }

    fn refresh(&mut self) {
        self.worktrees = worktree::discover(&self.config.expanded_repo_roots()).unwrap_or_default();
        let sessions = session::scan(&self.projects_root).unwrap_or_default();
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

        if self.wt_state.selected().is_none() && !self.worktrees.is_empty() {
            self.wt_state.select(Some(0));
        }
        self.sess_state.select(Some(0));

        self.bookmarks = bookmarks::load_chrome().unwrap_or_default();
    }

    fn visible_bookmarks(&self) -> Vec<&Bookmark> {
        bookmarks::filter(&self.bookmarks, &self.bm_query)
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
        match key.code {
            KeyCode::Char('q') | KeyCode::Esc => self.quit = true,
            KeyCode::Char('c') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                self.quit = true
            }
            KeyCode::Char('b') => self.enter_bookmarks(),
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
        let title = s
            .custom_title
            .clone()
            .or_else(|| s.first_prompt.clone().map(|p| p.chars().take(60).collect()))
            .unwrap_or_else(|| format!("session {}", &s.id[..8.min(s.id.len())]));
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
        None => Line::from(Span::styled(
            "◇ (untitled)",
            Style::default().fg(Color::DarkGray),
        )),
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

fn render_footer(f: &mut ratatui::Frame, area: Rect, app: &App) {
    let text = if app.view == View::Bookmarks {
        "type to search  ↑/↓ move  enter open in browser  esc back  ^C quit"
    } else {
        "j/k move  tab switch  enter copy-cmd  v vscode+integrated  b bookmarks  d delete  D delete-gone-group  r refresh  q quit"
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
