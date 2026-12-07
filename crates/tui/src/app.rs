use std::collections::{HashMap, HashSet};
use std::io::{self, stdout};
use std::ops::{Deref, DerefMut};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use anyhow::Context;
use crossterm::event::{
    self, DisableMouseCapture, EnableMouseCapture, Event, KeyCode, KeyEvent, KeyEventKind,
    KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};
use crossterm::execute;
use crossterm::terminal::{
    disable_raw_mode, enable_raw_mode, EnterAlternateScreen, LeaveAlternateScreen,
};
use ratatui::backend::CrosstermBackend;
use ratatui::layout::Rect;
use ratatui::widgets::ListState;
use ratatui::Terminal;
use ratatui_image::picker::Picker;
use ratatui_image::protocol::StatefulProtocol;

use rimdeck_core::github::GithubModEntry;
use rimdeck_core::gitmod::{self, GitModInfo};
use rimdeck_core::model::Mod;
use rimdeck_core::session::{self, Session};
use rimdeck_core::settings::{Settings, SettingsField};
use rimdeck_core::workshop::WorkshopItem;

use crate::fs_browser::FileBrowser;
use crate::preview;
use crate::ui;

/// Pause longer than this between notches and the next click is slow again.
const WHEEL_RESET: Duration = Duration::from_millis(200);
const SPINNER_TICK: Duration = Duration::from_millis(80);
const SPINNER_FRAMES: &[&str] = &["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Screen {
    Main,
    Settings,
    Help,
    ImageWarning,
    Workshop,
    Github,
    Git,
    Updates,
    Packs,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Pane {
    Inactive,
    Active,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InputMode {
    Normal,
    Search,
    SettingsEdit,
    PathPrompt,
    FileExplorer,
    WorkshopQuery,
    GithubQuery,
    GitQuery,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PathPromptKind {
    Export,
    /// `a <id>` / `b <id>` add a user loadAfter / loadBefore rule; `-a` / `-b` remove.
    Rule,
    /// A Workshop collection URL or ID to track as a pack.
    Pack,
}

/// Terminal frontend state. Domain state lives in `session`; `Deref` lets the drawing
/// code read session fields (`app.mods`, `app.status`, ...) without a prefix.
pub struct App {
    pub session: Session,
    pub screen: Screen,
    pub pane: Pane,
    pub input_mode: InputMode,
    pub settings_field: SettingsField,
    pub edit_buffer: String,
    pub selected_inactive: usize,
    pub selected_active: usize,
    pub inactive_state: ListState,
    pub active_state: ListState,
    pub search: String,
    pub should_quit: bool,
    // Risky keys arm and `y` confirms. Never the same key twice: on Windows a held key
    // arrives as repeated presses, so it would confirm itself.
    /// `r` was pressed with unsaved edits; `y` discards them.
    confirm_refresh: bool,
    /// `q` (or Ctrl+C) was pressed with unsaved edits; `y` quits anyway.
    confirm_quit: bool,
    /// `g` was pressed with unsaved edits; `y` launches the saved order.
    confirm_launch: bool,
    /// `w` was pressed while ModsConfig.xml lists mods missing from disk; `y` saves anyway.
    confirm_save: bool,
    /// GitHub/Git mod folder armed by `X`; `y` deletes it.
    confirm_delete: Option<PathBuf>,
    /// `s` in Settings would drop unsaved load-order edits; `y` saves anyway.
    confirm_settings_save: bool,
    /// First line shown in the help overlay.
    pub help_scroll: u16,
    /// Settings as they were when the settings screen opened; Esc restores them.
    settings_backup: Option<rimdeck_core::settings::Settings>,
    /// The mod the info pane was last scrolled for; a new selection starts at the top.
    info_path: Option<PathBuf>,
    pub warning_scroll: u16,
    pub info_scroll: u16,
    pub info_area: Rect,
    pub inactive_area: Rect,
    pub active_area: Rect,
    pub issues_area: Rect,
    pub explorer_area: Rect,
    pub picker: Option<Picker>,
    pub preview_cache: HashMap<PathBuf, StatefulProtocol>,
    pub preview_failed: HashSet<PathBuf>,
    pub current_preview: Option<PathBuf>,
    pub terminal_name: String,
    pub after_warning: Screen,
    pub path_prompt: PathPromptKind,
    pub file_browser: FileBrowser,
    pub last_browse_dir: Option<PathBuf>,
    pub workshop_query: String,
    pub workshop_selected: usize,
    pub workshop_state: ListState,
    pub workshop_area: Rect,
    pub updates_selected: usize,
    pub updates_state: ListState,
    pub packs_selected: usize,
    pub packs_state: ListState,
    /// Workshop ID armed by `X`; `y` unsubscribes it.
    confirm_unsubscribe: Option<String>,
    pub github_query: String,
    pub github_selected: usize,
    pub github_state: ListState,
    pub github_area: Rect,
    pub git_query: String,
    pub git_selected: usize,
    pub git_state: ListState,
    pub git_area: Rect,
    spinner_frame: usize,
    last_spin: Instant,
    scroll_streak: u32,
    scroll_dir: isize,
    last_scroll: Instant,
}

impl Deref for App {
    type Target = Session;
    fn deref(&self) -> &Session {
        &self.session
    }
}

impl DerefMut for App {
    fn deref_mut(&mut self) -> &mut Session {
        &mut self.session
    }
}

/// Clamp `sel` to `len` items and mirror it into the ratatui list state.
fn clamp_list(sel: &mut usize, state: &mut ListState, len: usize) {
    *sel = (*sel).min(len.saturating_sub(1));
    state.select((len > 0).then_some(*sel));
}

impl App {
    pub fn new(settings: Settings) -> Self {
        let mut session = Session::new(settings);
        let first_run = !session.start();
        let after_warning = if first_run {
            Screen::Settings
        } else {
            Screen::Main
        };
        if first_run {
            session.status = "Set RimWorld paths, then press s to save".into();
        }
        // First run opens Settings (after the notice); Esc there drops edits like any other visit.
        let settings_backup = first_run.then(|| session.settings.clone());
        Self {
            session,
            // Only for a new user; the notice is about preview quality, not worth a stop every launch.
            screen: if first_run {
                Screen::ImageWarning
            } else {
                Screen::Main
            },
            pane: Pane::Inactive,
            input_mode: InputMode::Normal,
            settings_field: SettingsField::GameInstall,
            edit_buffer: String::new(),
            selected_inactive: 0,
            selected_active: 0,
            inactive_state: ListState::default(),
            active_state: ListState::default(),
            search: String::new(),
            should_quit: false,
            confirm_refresh: false,
            confirm_quit: false,
            confirm_launch: false,
            confirm_delete: None,
            confirm_save: false,
            settings_backup,
            confirm_settings_save: false,
            help_scroll: 0,
            info_path: None,
            warning_scroll: 0,
            info_scroll: 0,
            info_area: Rect::default(),
            inactive_area: Rect::default(),
            active_area: Rect::default(),
            issues_area: Rect::default(),
            explorer_area: Rect::default(),
            picker: None,
            preview_cache: HashMap::new(),
            preview_failed: HashSet::new(),
            current_preview: None,
            terminal_name: preview::terminal_emulator_name(),
            after_warning,
            path_prompt: PathPromptKind::Export,
            file_browser: FileBrowser::default(),
            last_browse_dir: None,
            workshop_query: String::new(),
            workshop_selected: 0,
            workshop_state: ListState::default(),
            workshop_area: Rect::default(),
            updates_selected: 0,
            updates_state: ListState::default(),
            packs_selected: 0,
            packs_state: ListState::default(),
            confirm_unsubscribe: None,
            github_query: String::new(),
            github_selected: 0,
            github_state: ListState::default(),
            github_area: Rect::default(),
            git_query: String::new(),
            git_selected: 0,
            git_state: ListState::default(),
            git_area: Rect::default(),
            spinner_frame: 0,
            last_spin: Instant::now(),
            scroll_streak: 0,
            scroll_dir: 0,
            last_scroll: Instant::now(),
        }
    }

    pub fn spinner_glyph(&self) -> &'static str {
        SPINNER_FRAMES[self.spinner_frame % SPINNER_FRAMES.len()]
    }

    pub fn tick_spinner(&mut self) {
        if !self.is_busy() {
            return;
        }
        let now = Instant::now();
        if now.saturating_duration_since(self.last_spin) >= SPINNER_TICK {
            self.spinner_frame = self.spinner_frame.wrapping_add(1);
            self.last_spin = now;
        }
    }

    /// Drain session workers and fix up UI state they invalidate.
    pub fn poll(&mut self) {
        // Open Settings edits are a draft until saved: workers see (and may save) the saved
        // settings, so a pack check landing now can't write edits the user then cancels.
        if let Some(saved) = self.settings_backup.as_mut() {
            std::mem::swap(&mut self.session.settings, saved);
        }
        let events = self.session.poll();
        if let Some(saved) = self.settings_backup.as_mut() {
            std::mem::swap(&mut self.session.settings, saved);
            self.session.settings.packs = saved.packs.clone(); // titles a pack check fetched
        }
        for ev in events {
            match ev {
                session::Event::Reloaded => {
                    // What `y` would drop may have changed; ask again on the next `w`.
                    self.confirm_save = false;
                    self.preview_cache.clear();
                    self.preview_failed.clear();
                    self.current_preview = None;
                    self.clamp_selection();
                    let len = self.session.git_items.len();
                    clamp_list(&mut self.git_selected, &mut self.git_state, len);
                }
                session::Event::WorkshopResults => {
                    self.workshop_selected = 0;
                    let len = self.session.workshop_items.len();
                    clamp_list(&mut self.workshop_selected, &mut self.workshop_state, len);
                    self.leave_query(Screen::Workshop, InputMode::WorkshopQuery);
                }
                session::Event::GithubInstalled => {
                    self.leave_query(Screen::Github, InputMode::GithubQuery);
                }
                session::Event::GitCloned => self.leave_query(Screen::Git, InputMode::GitQuery),
            }
        }
    }

    /// A job finished: leave its query box, but only if the user is still in it.
    fn leave_query(&mut self, screen: Screen, mode: InputMode) {
        if self.screen == screen && self.input_mode == mode {
            self.input_mode = InputMode::Normal;
        }
    }

    pub fn filtered_inactive(&self) -> Vec<PathBuf> {
        self.session.filtered_inactive(&self.search)
    }

    pub fn filtered_active(&self) -> Vec<PathBuf> {
        self.session.filtered_active(&self.search)
    }

    fn selected_path(&self) -> Option<PathBuf> {
        let (paths, idx) = match self.pane {
            Pane::Inactive => (self.filtered_inactive(), self.selected_inactive),
            Pane::Active => (self.filtered_active(), self.selected_active),
        };
        paths.get(idx).cloned()
    }

    pub fn selected_mod(&self) -> Option<&Mod> {
        self.selected_path().and_then(|p| self.session.mod_ref(&p))
    }

    pub fn ensure_preview(&mut self) {
        let Some(path) = self.selected_mod().and_then(Mod::preview_path) else {
            self.current_preview = None;
            return;
        };
        if self.preview_failed.contains(&path) {
            self.current_preview = None;
            return;
        }
        if !self.preview_cache.contains_key(&path) {
            let loaded = self
                .picker
                .as_mut()
                .map(|picker| preview::load_protocol(picker, &path));
            match loaded {
                Some(Ok(protocol)) => {
                    if self.preview_cache.len() >= 12 {
                        if let Some(evict) =
                            self.preview_cache.keys().find(|k| *k != &path).cloned()
                        {
                            self.preview_cache.remove(&evict);
                        }
                    }
                    self.preview_cache.insert(path.clone(), protocol);
                }
                Some(Err(e)) => {
                    tracing::debug!("preview {}: {e}", path.display());
                    self.preview_failed.insert(path);
                    self.current_preview = None;
                    return;
                }
                None => {
                    self.current_preview = None;
                    return;
                }
            }
        }
        self.current_preview = Some(path);
    }

    fn clamp_selection(&mut self) {
        let inact = self.filtered_inactive().len();
        let act = self.filtered_active().len();
        clamp_list(&mut self.selected_inactive, &mut self.inactive_state, inact);
        clamp_list(&mut self.selected_active, &mut self.active_state, act);
    }

    fn move_sel(&mut self, delta: isize) {
        let len = match self.pane {
            Pane::Inactive => self.filtered_inactive().len(),
            Pane::Active => self.filtered_active().len(),
        };
        if len == 0 {
            return;
        }
        let sel = match self.pane {
            Pane::Inactive => &mut self.selected_inactive,
            Pane::Active => &mut self.selected_active,
        };
        // Clamp, not wrap: a page jump near the top of 1,600 mods must not land at the bottom.
        *sel = (*sel as isize + delta).clamp(0, len as isize - 1) as usize;
        self.clamp_selection();
    }

    fn scroll_sel(&mut self, delta: isize) {
        let len = match self.pane {
            Pane::Inactive => self.filtered_inactive().len(),
            Pane::Active => self.filtered_active().len(),
        };
        if len == 0 {
            return;
        }
        let sel = match self.pane {
            Pane::Inactive => &mut self.selected_inactive,
            Pane::Active => &mut self.selected_active,
        };
        *sel = (*sel as isize + delta).clamp(0, len as isize - 1) as usize;
        self.clamp_selection();
    }

    fn accelerate_wheel(&mut self, dir: isize) -> isize {
        let now = Instant::now();
        let same_dir = self.scroll_dir == dir;
        let recent = now.saturating_duration_since(self.last_scroll) < WHEEL_RESET;
        if same_dir && recent {
            self.scroll_streak = self.scroll_streak.saturating_add(1);
        } else {
            self.scroll_streak = 1;
        }
        self.scroll_dir = dir;
        self.last_scroll = now;
        wheel_list_lines(self.scroll_streak)
    }

    fn toggle_selected(&mut self) {
        if let Some(path) = self.selected_path() {
            self.session.toggle(&path);
            self.clamp_selection();
        }
    }

    fn reorder_active(&mut self, delta: isize) {
        if self.pane != Pane::Active {
            self.session.status = "Reorder works in the Load order pane (Tab switches)".into();
            return;
        }
        let Some(path) = self.filtered_active().get(self.selected_active).cloned() else {
            return;
        };
        self.session.move_active(&path, delta);
        if let Some(new_sel) = self.filtered_active().iter().position(|p| p == &path) {
            self.selected_active = new_sel;
        }
        self.clamp_selection();
    }

    fn sort_list(&mut self) {
        self.session.sort();
        self.clamp_selection();
    }

    fn cycle_sort_mode(&mut self) {
        let mode = self.session.settings.sort_mode.toggle();
        self.session.set_sort_mode(mode);
        self.session.status.push_str(" (press s to sort)");
    }

    fn start_export(&mut self) {
        self.path_prompt = PathPromptKind::Export;
        self.edit_buffer = Settings::default_list_path().display().to_string();
        self.input_mode = InputMode::PathPrompt;
        self.session.status = "Export list: enter a path".into();
    }

    fn start_import(&mut self) {
        let start = self
            .last_browse_dir
            .clone()
            .unwrap_or_else(Settings::default_lists_dir);
        if !start.is_dir() {
            let _ = std::fs::create_dir_all(&start);
        }
        self.file_browser = FileBrowser::open(start);
        self.input_mode = InputMode::FileExplorer;
        self.session.status = "Load list: pick an XML file".into();
    }

    fn close_explorer(&mut self) {
        self.input_mode = InputMode::Normal;
        self.session.status = "Cancelled".into();
    }

    fn confirm_explorer(&mut self) {
        if let Some(path) = self.file_browser.activate() {
            self.load_list_from(&path);
        }
    }

    fn load_list_from(&mut self, path: &Path) {
        if self.session.load_list(path) {
            self.input_mode = InputMode::Normal;
            self.last_browse_dir = path.parent().map(Path::to_path_buf);
            self.clamp_selection();
        }
    }

    fn finish_path_prompt(&mut self) {
        let raw = std::mem::take(&mut self.edit_buffer).trim().to_string();
        self.input_mode = InputMode::Normal;
        if raw.is_empty() {
            self.session.status = "Cancelled (empty path)".into();
            return;
        }
        match self.path_prompt {
            PathPromptKind::Export => self.session.export_list(Path::new(&raw)),
            PathPromptKind::Rule => self.apply_rule_command(&raw),
            PathPromptKind::Pack => {
                self.session.track_pack(&raw);
            }
        }
    }

    fn start_rule_prompt(&mut self) {
        let Some(pid) = self.selected_mod().map(|m| m.package_id.clone()) else {
            self.session.status = "No mod selected".into();
            return;
        };
        self.path_prompt = PathPromptKind::Rule;
        self.edit_buffer.clear();
        self.input_mode = InputMode::PathPrompt;
        self.session.status = format!("Rule for {pid}");
    }

    fn apply_rule_command(&mut self, command: &str) {
        let Some(pid) = self.selected_mod().map(|m| m.package_id.clone()) else {
            return;
        };
        let (verb, other) = command.split_once(' ').unwrap_or((command, ""));
        let (before, on) = match verb {
            "a" => (false, true),
            "b" => (true, true),
            "-a" => (false, false),
            "-b" => (true, false),
            _ => {
                self.session.status = "Rule: use a <id>, b <id>, -a <id> or -b <id>".into();
                return;
            }
        };
        self.session.set_user_order_rule(&pid, other, before, on);
    }

    /// The status to show. While a save that drops missing mods is armed, its prompt wins over
    /// job progress, which would otherwise hide what `y` is about to do.
    pub fn status_line(&self) -> String {
        if self.confirm_save {
            let n = self.session.missing_from_disk.len();
            let mods = if n == 1 {
                "1 mod".to_string()
            } else {
                format!("{n} mods")
            };
            format!(
                "y saves anyway: {mods} in ModsConfig.xml weren't found on disk and would be dropped"
            )
        } else {
            self.session.status.clone()
        }
    }

    fn quit(&mut self) {
        if self.session.dirty {
            self.confirm_quit = true;
            self.session.status =
                "Unsaved changes: press y to quit without saving, or w to save".into();
        } else {
            self.should_quit = true;
        }
    }

    fn launch_rimworld(&mut self) {
        self.session.launch();
    }

    fn toggle_user_load_top(&mut self) {
        if let Some(pid) = self.selected_mod().map(|m| m.package_id.clone()) {
            self.session.toggle_user_load_top(&pid);
        }
    }

    fn toggle_user_load_bottom(&mut self) {
        if let Some(pid) = self.selected_mod().map(|m| m.package_id.clone()) {
            self.session.toggle_user_load_bottom(&pid);
        }
    }

    fn update_selected_mod(&mut self) {
        match self.selected_path() {
            Some(path) => self.session.update_mod(&path),
            None => self.session.status = "No mod selected".into(),
        }
    }

    // ---- workshop overlay -------------------------------------------------

    fn open_workshop_search(&mut self) {
        self.screen = Screen::Workshop;
        self.input_mode = InputMode::WorkshopQuery;
        self.session.status = "Workshop search: type a query or published file ID".into();
    }

    fn close_workshop(&mut self) {
        self.screen = Screen::Main;
        self.input_mode = InputMode::Normal;
        self.session.status = "Closed workshop search".into();
    }

    pub fn selected_workshop_item(&self) -> Option<&WorkshopItem> {
        self.session.workshop_items.get(self.workshop_selected)
    }

    fn start_workshop_search(&mut self) {
        self.session.search_workshop(&self.workshop_query);
    }

    fn queue_workshop_download(&mut self, activate: bool) {
        let Some(item) = self.selected_workshop_item().cloned() else {
            self.session.status = "No workshop result selected".into();
            return;
        };
        self.session
            .download_workshop(&item.published_file_id, &item.title, activate);
    }

    // ---- GitHub overlay ---------------------------------------------------

    pub fn github_entry_for(&self, path: &Path) -> Option<&GithubModEntry> {
        self.session.github_mods.by_path(path)
    }

    pub fn selected_github_entry(&self) -> Option<&GithubModEntry> {
        self.session.github_mods.mods.get(self.github_selected)
    }

    fn selected_github_path(&self) -> Option<PathBuf> {
        self.selected_github_entry().map(|e| e.mod_path.clone())
    }

    fn open_github(&mut self) {
        self.screen = Screen::Github;
        self.session.reload_github_cache();
        let len = self.session.github_mods.mods.len();
        if len == 0 {
            self.input_mode = InputMode::GithubQuery;
            self.session.status = "GitHub: paste owner/repo or a github.com URL".into();
        } else {
            self.input_mode = InputMode::Normal;
            clamp_list(&mut self.github_selected, &mut self.github_state, len);
            self.session.status = format!("GitHub: {len} tracked mod(s)");
        }
    }

    fn close_github(&mut self) {
        self.screen = Screen::Main;
        self.input_mode = InputMode::Normal;
        self.session.status = "Closed GitHub mods".into();
    }

    fn start_github_install(&mut self) {
        self.session.github_install(&self.github_query);
    }

    fn start_github_check(&mut self, force: bool) {
        self.session.github_check(force);
    }

    fn start_github_update_selected(&mut self) {
        match self.selected_github_path() {
            Some(p) => self.session.github_update(&p),
            None => self.session.status = "GitHub: no tracked mod selected".into(),
        }
    }

    fn toggle_github_auto_update(&mut self) {
        match self.selected_github_path() {
            Some(p) => self.session.github_toggle_auto_update(&p),
            None => self.session.status = "GitHub: no tracked mod selected".into(),
        }
    }

    fn uninstall_github(&mut self, path: &Path) {
        self.session.github_uninstall(path);
        let len = self.session.github_mods.mods.len();
        clamp_list(&mut self.github_selected, &mut self.github_state, len);
    }

    /// `X`: arm deleting `path` and say what `y` will do.
    fn arm_delete(&mut self, path: Option<PathBuf>, what: &str) {
        match path {
            Some(p) => {
                self.session.status = format!("Press y to delete {} from disk", p.display());
                self.confirm_delete = Some(p);
            }
            None => self.session.status = format!("No {what} selected"),
        }
    }

    // ---- git overlay ------------------------------------------------------

    pub fn selected_git_item(&self) -> Option<&GitModInfo> {
        self.session.git_items.get(self.git_selected)
    }

    fn open_git(&mut self) {
        self.screen = Screen::Git;
        self.session.refresh_git_items();
        let len = self.session.git_items.len();
        clamp_list(&mut self.git_selected, &mut self.git_state, len);
        if !gitmod::git_available() {
            self.input_mode = InputMode::Normal;
            self.session.status = "Git: git is not on PATH".into();
        } else if len == 0 {
            self.input_mode = InputMode::GitQuery;
            self.session.status =
                "Git: paste a clone URL (GitHub, GitLab, GitGud, Forgejo, …)".into();
        } else {
            self.input_mode = InputMode::Normal;
            self.session.status = format!("Git: {len} cloned mod(s)");
        }
    }

    fn close_git(&mut self) {
        self.screen = Screen::Main;
        self.input_mode = InputMode::Normal;
        self.session.status = "Closed git updater".into();
    }

    fn start_git_clone(&mut self) {
        self.session.git_clone(&self.git_query);
    }

    fn start_git_check(&mut self) {
        self.session.git_check();
    }

    fn start_git_pull_selected(&mut self) {
        match self.selected_git_item().map(|i| i.path.clone()) {
            Some(p) => self.session.git_pull(&p),
            None => self.session.status = "Git: no cloned mod selected".into(),
        }
    }

    fn start_git_pull_updates(&mut self) {
        self.session.git_pull_updates();
    }

    fn uninstall_git(&mut self, path: &Path) {
        self.session.git_uninstall(path);
        let len = self.session.git_items.len();
        clamp_list(&mut self.git_selected, &mut self.git_state, len);
    }

    fn save_settings(&mut self) {
        if self.session.save_settings() {
            self.settings_backup = None;
            self.screen = Screen::Main;
        }
    }

    pub fn handle_key(&mut self, key: KeyEvent) {
        if key.kind == KeyEventKind::Repeat {
            let explorer = self.input_mode == InputMode::FileExplorer;
            let workshop = self.screen == Screen::Workshop && self.input_mode == InputMode::Normal;
            let github = self.screen == Screen::Github && self.input_mode == InputMode::Normal;
            let git = self.screen == Screen::Git && self.input_mode == InputMode::Normal;
            let updates = matches!(self.screen, Screen::Updates | Screen::Packs);
            if !explorer
                && !workshop
                && !github
                && !git
                && !updates
                && (self.input_mode != InputMode::Normal || self.screen != Screen::Main)
            {
                return;
            }
            match key.code {
                KeyCode::Up
                | KeyCode::Down
                | KeyCode::PageUp
                | KeyCode::PageDown
                | KeyCode::Char('j')
                | KeyCode::Char('k')
                | KeyCode::Char('[')
                | KeyCode::Char(']') => {}
                _ => return,
            }
        } else if key.kind != KeyEventKind::Press {
            return;
        }
        match self.input_mode {
            InputMode::Search => self.handle_search_key(key),
            InputMode::SettingsEdit => self.handle_settings_edit_key(key),
            InputMode::PathPrompt => self.handle_path_prompt_key(key),
            InputMode::FileExplorer => self.handle_file_explorer_key(key),
            InputMode::WorkshopQuery => self.handle_workshop_query_key(key),
            InputMode::GithubQuery => self.handle_github_query_key(key),
            InputMode::GitQuery => self.handle_git_query_key(key),
            InputMode::Normal => match self.screen {
                Screen::ImageWarning => {
                    if matches!(key.code, KeyCode::Enter | KeyCode::Esc | KeyCode::Char(' ')) {
                        self.dismiss_image_warning();
                    }
                }
                Screen::Help => {
                    // draw_help clamps this to the last line, so scrolling back responds at once.
                    let step: i16 = match key.code {
                        KeyCode::Down | KeyCode::Char('j') => 1,
                        KeyCode::Up | KeyCode::Char('k') => -1,
                        KeyCode::PageDown => 10,
                        KeyCode::PageUp => -10,
                        _ => 0,
                    };
                    self.help_scroll = self.help_scroll.saturating_add_signed(step);
                    if matches!(
                        key.code,
                        KeyCode::Esc | KeyCode::Char('?') | KeyCode::Char('q')
                    ) {
                        self.screen = Screen::Main;
                    }
                }
                Screen::Settings => self.handle_settings_key(key),
                Screen::Workshop => self.handle_workshop_list_key(key),
                Screen::Github => self.handle_github_list_key(key),
                Screen::Git => self.handle_git_list_key(key),
                Screen::Updates => self.handle_updates_key(key),
                Screen::Packs => self.handle_packs_key(key),
                Screen::Main => self.handle_main_key(key),
            },
        }
    }

    fn dismiss_image_warning(&mut self) {
        self.screen = self.after_warning;
        if self.status.is_empty() {
            self.status = format!("Previews may look blocky in {}", self.terminal_name);
        }
    }

    pub fn handle_mouse(&mut self, mouse: MouseEvent) {
        if self.screen == Screen::ImageWarning {
            if matches!(mouse.kind, MouseEventKind::Down(MouseButton::Left)) {
                self.dismiss_image_warning();
            }
            return;
        }
        if self.input_mode == InputMode::FileExplorer {
            self.handle_explorer_mouse(mouse);
            return;
        }
        if self.screen == Screen::Workshop {
            self.handle_workshop_mouse(mouse);
            return;
        }
        if self.screen == Screen::Github {
            self.handle_github_mouse(mouse);
            return;
        }
        if self.screen == Screen::Git {
            self.handle_git_mouse(mouse);
            return;
        }
        if self.screen != Screen::Main
            || matches!(
                self.input_mode,
                InputMode::PathPrompt | InputMode::SettingsEdit
            )
        {
            return;
        }
        let col = mouse.column;
        let row = mouse.row;
        match mouse.kind {
            MouseEventKind::ScrollUp | MouseEventKind::ScrollDown => {
                let dir: isize = if matches!(mouse.kind, MouseEventKind::ScrollUp) {
                    -1
                } else {
                    1
                };
                let step = self.accelerate_wheel(dir);
                if point_in(self.issues_area, col, row) {
                    let lines = wheel_pane_lines(self.scroll_streak);
                    if dir < 0 {
                        self.warning_scroll = self.warning_scroll.saturating_sub(lines);
                    } else {
                        self.warning_scroll = self.warning_scroll.saturating_add(lines);
                    }
                } else if point_in(self.info_area, col, row) {
                    let lines = wheel_pane_lines(self.scroll_streak);
                    if dir < 0 {
                        self.info_scroll = self.info_scroll.saturating_sub(lines);
                    } else {
                        self.info_scroll = self.info_scroll.saturating_add(lines);
                    }
                } else if point_in(self.inactive_area, col, row) {
                    self.pane = Pane::Inactive;
                    self.scroll_sel(dir * step);
                } else if point_in(self.active_area, col, row) {
                    self.pane = Pane::Active;
                    self.scroll_sel(dir * step);
                } else {
                    self.scroll_sel(dir * step);
                }
            }
            MouseEventKind::Down(MouseButton::Left) => {
                if point_in(self.inactive_area, col, row) {
                    self.pane = Pane::Inactive;
                    let len = self.filtered_inactive().len();
                    if let Some(i) =
                        list_index_at(self.inactive_area, self.inactive_state.offset(), row, len)
                    {
                        self.selected_inactive = i;
                        self.clamp_selection();
                    }
                } else if point_in(self.active_area, col, row) {
                    self.pane = Pane::Active;
                    let len = self.filtered_active().len();
                    if let Some(i) =
                        list_index_at(self.active_area, self.active_state.offset(), row, len)
                    {
                        self.selected_active = i;
                        self.clamp_selection();
                    }
                }
            }
            _ => {}
        }
    }

    fn handle_search_key(&mut self, key: KeyEvent) {
        match key.code {
            KeyCode::Esc => {
                self.search.clear();
                self.input_mode = InputMode::Normal;
                self.clamp_selection();
            }
            // Finish filtering only; Enter again toggles, so a broad query can't flip the top match.
            KeyCode::Enter => self.input_mode = InputMode::Normal,
            KeyCode::Backspace => {
                self.search.pop();
                self.selected_inactive = 0;
                self.selected_active = 0;
                self.clamp_selection();
            }
            KeyCode::Char(c) => {
                self.search.push(c);
                self.selected_inactive = 0;
                self.selected_active = 0;
                self.clamp_selection();
            }
            _ => {}
        }
    }

    fn handle_file_explorer_key(&mut self, key: KeyEvent) {
        match key.code {
            KeyCode::Esc | KeyCode::Char('q') => self.close_explorer(),
            KeyCode::Enter | KeyCode::Right => self.confirm_explorer(),
            KeyCode::Backspace | KeyCode::Left | KeyCode::Char('h') => self.file_browser.go_up(),
            KeyCode::Down | KeyCode::Char('j') => self.file_browser.move_sel(1),
            KeyCode::Up | KeyCode::Char('k') => self.file_browser.move_sel(-1),
            KeyCode::PageDown => self.file_browser.move_sel(10),
            KeyCode::PageUp => self.file_browser.move_sel(-10),
            _ => {}
        }
    }

    fn handle_explorer_mouse(&mut self, mouse: MouseEvent) {
        let col = mouse.column;
        let row = mouse.row;
        if !point_in(self.explorer_area, col, row) {
            return;
        }
        match mouse.kind {
            MouseEventKind::ScrollUp | MouseEventKind::ScrollDown => {
                let dir: isize = if matches!(mouse.kind, MouseEventKind::ScrollUp) {
                    -1
                } else {
                    1
                };
                let step = self.accelerate_wheel(dir);
                self.file_browser.scroll_sel(dir * step);
            }
            MouseEventKind::Down(MouseButton::Left) => {
                let len = self.file_browser.entries.len();
                if let Some(i) = list_index_at(
                    self.explorer_area,
                    self.file_browser.state.offset(),
                    row,
                    len,
                ) {
                    self.file_browser.select_index(i);
                }
            }
            _ => {}
        }
    }

    fn handle_path_prompt_key(&mut self, key: KeyEvent) {
        match key.code {
            KeyCode::Esc => {
                self.input_mode = InputMode::Normal;
                self.edit_buffer.clear();
                self.status = "Cancelled".into();
            }
            KeyCode::Enter => self.finish_path_prompt(),
            KeyCode::Backspace => {
                self.edit_buffer.pop();
            }
            KeyCode::Char(c) => self.edit_buffer.push(c),
            _ => {}
        }
    }

    fn handle_settings_edit_key(&mut self, key: KeyEvent) {
        match key.code {
            KeyCode::Esc => {
                self.input_mode = InputMode::Normal;
                self.edit_buffer.clear();
            }
            KeyCode::Enter => {
                self.session
                    .settings
                    .set_text_field(self.settings_field, self.edit_buffer.trim());
                self.input_mode = InputMode::Normal;
                self.edit_buffer.clear();
            }
            KeyCode::Backspace => {
                self.edit_buffer.pop();
            }
            KeyCode::Char(c) => self.edit_buffer.push(c),
            _ => {}
        }
    }

    fn handle_settings_key(&mut self, key: KeyEvent) {
        let settings_save_armed = std::mem::take(&mut self.confirm_settings_save);
        if settings_save_armed && key.code != KeyCode::Char('y') {
            self.session.status.clear();
        }
        match key.code {
            KeyCode::Esc | KeyCode::Char('q') => {
                // Leaving without saving drops the edits, as the GUI's Cancel does.
                if let Some(saved) = self.settings_backup.take() {
                    self.session.settings = saved;
                }
                self.screen = Screen::Main;
            }
            KeyCode::Char('s') if self.session.dirty && self.session.settings_change_reloads() => {
                self.confirm_settings_save = true;
                self.session.status =
                    "y saves anyway: these settings reload the mod list and drop the unsaved load order"
                        .into();
            }
            KeyCode::Char('s') => self.save_settings(),
            KeyCode::Char('y') if settings_save_armed => self.save_settings(),
            KeyCode::Up | KeyCode::Char('k') => {
                self.settings_field = self.settings_field.prev();
            }
            KeyCode::Down | KeyCode::Char('j') => {
                self.settings_field = self.settings_field.next();
            }
            KeyCode::Enter | KeyCode::Char('e') => {
                if self.settings_field.is_cycle() {
                    self.session.settings.cycle_field(self.settings_field);
                } else {
                    self.edit_buffer = self.settings.field_edit_value(self.settings_field);
                    self.input_mode = InputMode::SettingsEdit;
                }
            }
            _ => {}
        }
    }

    fn handle_main_key(&mut self, key: KeyEvent) {
        let refresh_armed = std::mem::take(&mut self.confirm_refresh);
        let unsubscribe_armed = std::mem::take(&mut self.confirm_unsubscribe);
        let quit_armed = std::mem::take(&mut self.confirm_quit);
        let launch_armed = std::mem::take(&mut self.confirm_launch);
        let save_armed = std::mem::take(&mut self.confirm_save);
        // A disarmed "press y" prompt would make y look broken.
        if (refresh_armed
            || quit_armed
            || launch_armed
            || save_armed
            || unsubscribe_armed.is_some())
            && key.code != KeyCode::Char('y')
        {
            self.session.status.clear();
        }
        if key.modifiers.contains(KeyModifiers::CONTROL) {
            match key.code {
                KeyCode::Char('j') => self.reorder_active(1),
                KeyCode::Char('k') => self.reorder_active(-1),
                KeyCode::Char('c') => self.quit(),
                _ => {}
            }
            return;
        }
        match key.code {
            KeyCode::Char('q') => self.quit(),
            KeyCode::Char('y') if quit_armed => self.should_quit = true,
            KeyCode::Char('y') if launch_armed => self.launch_rimworld(),
            KeyCode::Char('y') if refresh_armed => self.reload(),
            KeyCode::Char('y') if save_armed => self.save_mods_config(),
            KeyCode::Char('y') => {
                // Only the mod still selected: a mouse click may have moved the selection.
                let selected = self
                    .selected_mod()
                    .and_then(|m| m.published_file_id.clone());
                match unsubscribe_armed {
                    Some(id) if Some(&id) == selected.as_ref() => {
                        self.session.unsubscribe_workshop(vec![id]);
                    }
                    Some(_) => {
                        self.session.status = "Selection changed; nothing unsubscribed".into()
                    }
                    None => {}
                }
            }
            // After Enter ends a search the filter stays; Esc brings the full lists back.
            KeyCode::Esc if !self.search.is_empty() => {
                self.search.clear();
                self.clamp_selection();
            }
            KeyCode::Tab => {
                self.pane = match self.pane {
                    Pane::Inactive => Pane::Active,
                    Pane::Active => Pane::Inactive,
                };
            }
            KeyCode::Down | KeyCode::Char('j') => self.move_sel(1),
            KeyCode::Up | KeyCode::Char('k') => self.move_sel(-1),
            KeyCode::PageDown => self.move_sel(10),
            KeyCode::PageUp => self.move_sel(-10),
            KeyCode::Home => self.move_sel(isize::MIN / 2),
            KeyCode::End => self.move_sel(isize::MAX / 2),
            KeyCode::Enter => self.toggle_selected(),
            KeyCode::Char('/') => {
                self.input_mode = InputMode::Search;
            }
            KeyCode::Char('s') => self.sort_list(),
            KeyCode::Char('S') => self.cycle_sort_mode(),
            KeyCode::Char('w') if !self.session.missing_from_disk.is_empty() => {
                self.confirm_save = true;
            }
            KeyCode::Char('w') => self.save_mods_config(),
            KeyCode::Char('l') | KeyCode::Char('i') => self.start_import(),
            KeyCode::Char('e') => self.start_export(),
            KeyCode::Char('g') if self.session.dirty => {
                self.confirm_launch = true;
                self.session.status =
                    "Unsaved changes: press y to run the saved load order, or w to save first"
                        .into();
            }
            KeyCode::Char('g') => self.launch_rimworld(),
            KeyCode::Char('t') => self.toggle_user_load_top(),
            KeyCode::Char('R') => self.start_rule_prompt(),
            KeyCode::Char('b') => self.toggle_user_load_bottom(),
            KeyCode::Char('d') => self.start_fetch(false),
            KeyCode::Char('D') => self.build_db(),
            KeyCode::Char('o') => self.optimize_textures(false),
            KeyCode::Char('O') => self.optimize_textures(true),
            KeyCode::Char('n') => self.open_workshop_search(),
            KeyCode::Char('h') => self.open_github(),
            KeyCode::Char('G') => self.open_git(),
            KeyCode::Char('U') => self.open_updates(),
            KeyCode::Char('P') => {
                self.screen = Screen::Packs;
                if self.session.pack_status.is_empty() && !self.session.settings.packs.is_empty() {
                    self.session.check_packs();
                }
            }
            KeyCode::Char('W') => match self
                .selected_mod()
                .and_then(|m| m.published_file_id.clone())
            {
                Some(id) => self.session.open_in_steam(&id),
                None => self.session.status = "Selected mod is not from the Workshop".into(),
            },
            KeyCode::Char('X') => {
                let target = self
                    .selected_mod()
                    .and_then(|m| Some((m.published_file_id.clone()?, m.name.clone())));
                self.unsubscribe_key(target);
            }
            KeyCode::Char('u') => self.update_selected_mod(),
            KeyCode::Char('r') if self.session.dirty => {
                self.confirm_refresh = true;
                self.session.status = "Unsaved changes: press y to discard them".into();
            }
            KeyCode::Char('r') => self.reload(),
            KeyCode::Char('p') => {
                self.settings_backup = Some(self.session.settings.clone());
                self.screen = Screen::Settings;
            }
            KeyCode::Char('?') => {
                self.help_scroll = 0;
                self.screen = Screen::Help;
            }
            KeyCode::Char('[') => {
                self.warning_scroll = self.warning_scroll.saturating_sub(1);
            }
            KeyCode::Char(']') => {
                self.warning_scroll = self.warning_scroll.saturating_add(1);
            }
            _ => {}
        }
    }

    fn handle_workshop_query_key(&mut self, key: KeyEvent) {
        match key.code {
            KeyCode::Esc => {
                if self.workshop_items.is_empty() {
                    self.close_workshop();
                } else {
                    self.input_mode = InputMode::Normal;
                }
            }
            KeyCode::Enter => self.start_workshop_search(),
            KeyCode::Backspace => {
                self.workshop_query.pop();
            }
            KeyCode::Char(c) => self.workshop_query.push(c),
            _ => {}
        }
    }

    fn handle_workshop_list_key(&mut self, key: KeyEvent) {
        match key.code {
            KeyCode::Esc | KeyCode::Char('q') => self.close_workshop(),
            KeyCode::Char('/') | KeyCode::Char('n') => {
                self.input_mode = InputMode::WorkshopQuery;
            }
            KeyCode::Down | KeyCode::Char('j') => self.move_workshop_sel(1),
            KeyCode::Up | KeyCode::Char('k') => self.move_workshop_sel(-1),
            KeyCode::PageDown => self.move_workshop_sel(10),
            KeyCode::PageUp => self.move_workshop_sel(-10),
            KeyCode::Enter => self.queue_workshop_download(true),
            KeyCode::Char(' ') => self.queue_workshop_download(false),
            KeyCode::Char('u') => self.queue_workshop_download(false),
            KeyCode::Char('c') => self.session.import_collection(&self.workshop_query),
            _ => {}
        }
    }

    fn move_workshop_sel(&mut self, delta: isize) {
        let len = self.workshop_items.len();
        if len == 0 {
            return;
        }
        let next = (self.workshop_selected as isize + delta).clamp(0, len as isize - 1) as usize;
        self.workshop_selected = next;
        self.workshop_state.select(Some(next));
    }

    fn handle_workshop_mouse(&mut self, mouse: MouseEvent) {
        if self.input_mode == InputMode::WorkshopQuery {
            return;
        }
        let col = mouse.column;
        let row = mouse.row;
        if !point_in(self.workshop_area, col, row) {
            return;
        }
        match mouse.kind {
            MouseEventKind::ScrollUp | MouseEventKind::ScrollDown => {
                let dir: isize = if matches!(mouse.kind, MouseEventKind::ScrollUp) {
                    -1
                } else {
                    1
                };
                let step = self.accelerate_wheel(dir);
                self.scroll_workshop_sel(dir * step);
            }
            MouseEventKind::Down(MouseButton::Left) => {
                let len = self.workshop_items.len();
                if let Some(i) =
                    list_index_at(self.workshop_area, self.workshop_state.offset(), row, len)
                {
                    self.workshop_selected = i;
                    self.workshop_state.select(Some(i));
                }
            }
            _ => {}
        }
    }

    fn scroll_workshop_sel(&mut self, delta: isize) {
        let len = self.workshop_items.len();
        if len == 0 {
            return;
        }
        let next = (self.workshop_selected as isize + delta).clamp(0, len as isize - 1) as usize;
        self.workshop_selected = next;
        self.workshop_state.select(Some(next));
    }

    fn handle_github_query_key(&mut self, key: KeyEvent) {
        match key.code {
            KeyCode::Esc => {
                if self.github_mods.mods.is_empty() {
                    self.close_github();
                } else {
                    self.input_mode = InputMode::Normal;
                }
            }
            KeyCode::Enter => self.start_github_install(),
            KeyCode::Backspace => {
                self.github_query.pop();
            }
            KeyCode::Char(c) => self.github_query.push(c),
            _ => {}
        }
    }

    // ---- Workshop updates overlay -------------------------------------------

    fn open_updates(&mut self) {
        self.screen = Screen::Updates;
        self.input_mode = InputMode::Normal;
        if self.session.updates_checked {
            let len = self.session.workshop_updates.len();
            clamp_list(&mut self.updates_selected, &mut self.updates_state, len);
        } else {
            self.session.check_workshop_updates();
        }
    }

    fn selected_update(&self) -> Option<(String, String)> {
        let u = self.session.workshop_updates.get(self.updates_selected)?;
        Some((u.published_file_id.clone(), u.name.clone()))
    }

    /// `X` arms unsubscribing (Steam app backend; Steam deletes the files); `y` confirms.
    fn unsubscribe_key(&mut self, target: Option<(String, String)>) {
        let Some((id, name)) = target else {
            self.session.status = "Selected mod is not from the Workshop".into();
            return;
        };
        if self.session.settings.steam_backend != rimdeck_core::settings::SteamBackend::Steamworks {
            self.session.unsubscribe_workshop(vec![id]); // explains the backend requirement
        } else {
            self.session.status =
                format!("Press y to unsubscribe from {name} (Steam removes its files)");
            self.confirm_unsubscribe = Some(id);
        }
    }

    fn handle_packs_key(&mut self, key: KeyEvent) {
        let len = self.session.settings.packs.len();
        let selected = self
            .session
            .settings
            .packs
            .get(self.packs_selected)
            .map(|p| p.id.clone());
        match key.code {
            KeyCode::Esc | KeyCode::Char('q') => self.screen = Screen::Main,
            KeyCode::Down | KeyCode::Char('j') if len > 0 => {
                self.packs_selected = (self.packs_selected + 1) % len;
            }
            KeyCode::Up | KeyCode::Char('k') if len > 0 => {
                self.packs_selected = (self.packs_selected + len - 1) % len;
            }
            KeyCode::Char('c') => self.session.check_packs(),
            KeyCode::Char('A') => self.session.sync_all_packs(),
            KeyCode::Char('t') | KeyCode::Char('/') => {
                self.path_prompt = PathPromptKind::Pack;
                self.edit_buffer.clear();
                self.input_mode = InputMode::PathPrompt;
            }
            KeyCode::Enter | KeyCode::Char('s') => {
                if let Some(id) = selected {
                    self.session.sync_packs(vec![id]);
                }
            }
            KeyCode::Char('o') => {
                if let Some(id) = selected {
                    self.session.open_in_steam(&id);
                }
            }
            // Stopping tracking leaves every mod installed, so no confirmation.
            KeyCode::Char('X') => {
                if let Some(id) = selected {
                    self.session.untrack_pack(&id);
                }
            }
            _ => {}
        }
        let len = self.session.settings.packs.len();
        clamp_list(&mut self.packs_selected, &mut self.packs_state, len);
    }

    fn handle_updates_key(&mut self, key: KeyEvent) {
        let unsubscribe_armed = std::mem::take(&mut self.confirm_unsubscribe);
        if unsubscribe_armed.is_some() && key.code != KeyCode::Char('y') {
            self.session.status.clear();
        }
        let len = self.session.workshop_updates.len();
        match key.code {
            KeyCode::Esc | KeyCode::Char('q') => self.screen = Screen::Main,
            KeyCode::Down | KeyCode::Char('j') if len > 0 => {
                self.updates_selected = (self.updates_selected + 1).min(len - 1);
            }
            KeyCode::Up | KeyCode::Char('k') => {
                self.updates_selected = self.updates_selected.saturating_sub(1);
            }
            KeyCode::PageDown if len > 0 => {
                self.updates_selected = (self.updates_selected + 10).min(len - 1);
            }
            KeyCode::PageUp => self.updates_selected = self.updates_selected.saturating_sub(10),
            KeyCode::Char('c') => self.session.check_workshop_updates(),
            KeyCode::Char('A') => self.session.update_all_outdated(),
            KeyCode::Char('b') => {
                self.session
                    .settings
                    .cycle_field(rimdeck_core::settings::SettingsField::SteamBackend);
                let backend = self.session.settings.steam_backend;
                self.session.set_steam_backend(backend);
            }
            KeyCode::Enter | KeyCode::Char('u') => {
                if let Some((id, _)) = self.selected_update() {
                    self.session.update_workshop_items(vec![id]);
                }
            }
            KeyCode::Char('o') => {
                if let Some((id, _)) = self.selected_update() {
                    self.session.open_in_steam(&id);
                }
            }
            KeyCode::Char('X') => {
                let target = self.selected_update();
                self.unsubscribe_key(target);
            }
            KeyCode::Char('y') => {
                let selected = self.selected_update().map(|(id, _)| id);
                match unsubscribe_armed {
                    Some(id) if Some(&id) == selected.as_ref() => {
                        self.session.unsubscribe_workshop(vec![id]);
                    }
                    Some(_) => {
                        self.session.status = "Selection changed; nothing unsubscribed".into()
                    }
                    None => {}
                }
            }
            _ => {}
        }
        clamp_list(&mut self.updates_selected, &mut self.updates_state, len);
    }

    fn handle_github_list_key(&mut self, key: KeyEvent) {
        let delete_armed = self.confirm_delete.take();
        if delete_armed.is_some() && key.code != KeyCode::Char('y') {
            self.session.status.clear();
        }
        match key.code {
            KeyCode::Esc | KeyCode::Char('q') => self.close_github(),
            KeyCode::Char('/') | KeyCode::Char('h') => {
                self.input_mode = InputMode::GithubQuery;
            }
            KeyCode::Down | KeyCode::Char('j') => self.move_github_sel(1),
            KeyCode::Up | KeyCode::Char('k') => self.move_github_sel(-1),
            KeyCode::PageDown => self.move_github_sel(10),
            KeyCode::PageUp => self.move_github_sel(-10),
            KeyCode::Enter | KeyCode::Char('u') => self.start_github_update_selected(),
            KeyCode::Char('c') => self.start_github_check(true),
            KeyCode::Char('a') => self.toggle_github_auto_update(),
            KeyCode::Char('X') => {
                let path = self.selected_github_path();
                self.arm_delete(path, "tracked GitHub mod");
            }
            KeyCode::Char('y') => {
                let selected = self.selected_github_path();
                match delete_armed {
                    Some(p) if Some(&p) == selected.as_ref() => self.uninstall_github(&p),
                    Some(_) => self.session.status = "Selection changed; nothing deleted".into(),
                    None => {}
                }
            }
            _ => {}
        }
    }

    fn move_github_sel(&mut self, delta: isize) {
        let len = self.github_mods.mods.len();
        if len == 0 {
            return;
        }
        let next = (self.github_selected as isize + delta).clamp(0, len as isize - 1) as usize;
        self.github_selected = next;
        self.github_state.select(Some(next));
    }

    fn handle_github_mouse(&mut self, mouse: MouseEvent) {
        if self.input_mode == InputMode::GithubQuery {
            return;
        }
        let col = mouse.column;
        let row = mouse.row;
        if !point_in(self.github_area, col, row) {
            return;
        }
        match mouse.kind {
            MouseEventKind::ScrollUp | MouseEventKind::ScrollDown => {
                let dir: isize = if matches!(mouse.kind, MouseEventKind::ScrollUp) {
                    -1
                } else {
                    1
                };
                let step = self.accelerate_wheel(dir);
                self.scroll_github_sel(dir * step);
            }
            MouseEventKind::Down(MouseButton::Left) => {
                let len = self.github_mods.mods.len();
                if let Some(i) =
                    list_index_at(self.github_area, self.github_state.offset(), row, len)
                {
                    self.github_selected = i;
                    self.github_state.select(Some(i));
                }
            }
            _ => {}
        }
    }

    fn scroll_github_sel(&mut self, delta: isize) {
        let len = self.github_mods.mods.len();
        if len == 0 {
            return;
        }
        let next = (self.github_selected as isize + delta).clamp(0, len as isize - 1) as usize;
        self.github_selected = next;
        self.github_state.select(Some(next));
    }

    fn handle_git_query_key(&mut self, key: KeyEvent) {
        match key.code {
            KeyCode::Esc => {
                if self.git_items.is_empty() {
                    self.close_git();
                } else {
                    self.input_mode = InputMode::Normal;
                }
            }
            KeyCode::Enter => self.start_git_clone(),
            KeyCode::Backspace => {
                self.git_query.pop();
            }
            KeyCode::Char(c) => self.git_query.push(c),
            _ => {}
        }
    }

    fn handle_git_list_key(&mut self, key: KeyEvent) {
        let delete_armed = self.confirm_delete.take();
        if delete_armed.is_some() && key.code != KeyCode::Char('y') {
            self.session.status.clear();
        }
        match key.code {
            KeyCode::Esc | KeyCode::Char('q') => self.close_git(),
            KeyCode::Char('/') | KeyCode::Char('G') => {
                self.input_mode = InputMode::GitQuery;
            }
            KeyCode::Down | KeyCode::Char('j') => self.move_git_sel(1),
            KeyCode::Up | KeyCode::Char('k') => self.move_git_sel(-1),
            KeyCode::PageDown => self.move_git_sel(10),
            KeyCode::PageUp => self.move_git_sel(-10),
            KeyCode::Enter | KeyCode::Char('u') => self.start_git_pull_selected(),
            KeyCode::Char('c') => self.start_git_check(),
            KeyCode::Char('A') => self.start_git_pull_updates(),
            KeyCode::Char('X') => {
                let path = self.selected_git_item().map(|i| i.path.clone());
                self.arm_delete(path, "cloned mod");
            }
            KeyCode::Char('y') => {
                let selected = self.selected_git_item().map(|i| i.path.clone());
                match delete_armed {
                    Some(p) if Some(&p) == selected.as_ref() => self.uninstall_git(&p),
                    Some(_) => self.session.status = "Selection changed; nothing deleted".into(),
                    None => {}
                }
            }
            _ => {}
        }
    }

    fn move_git_sel(&mut self, delta: isize) {
        let len = self.git_items.len();
        if len == 0 {
            return;
        }
        let next = (self.git_selected as isize + delta).clamp(0, len as isize - 1) as usize;
        self.git_selected = next;
        self.git_state.select(Some(next));
    }

    fn handle_git_mouse(&mut self, mouse: MouseEvent) {
        if self.input_mode == InputMode::GitQuery {
            return;
        }
        let col = mouse.column;
        let row = mouse.row;
        if !point_in(self.git_area, col, row) {
            return;
        }
        match mouse.kind {
            MouseEventKind::ScrollUp | MouseEventKind::ScrollDown => {
                let dir: isize = if matches!(mouse.kind, MouseEventKind::ScrollUp) {
                    -1
                } else {
                    1
                };
                let step = self.accelerate_wheel(dir);
                self.scroll_git_sel(dir * step);
            }
            MouseEventKind::Down(MouseButton::Left) => {
                let len = self.git_items.len();
                if let Some(i) = list_index_at(self.git_area, self.git_state.offset(), row, len) {
                    self.git_selected = i;
                    self.git_state.select(Some(i));
                }
            }
            _ => {}
        }
    }

    fn scroll_git_sel(&mut self, delta: isize) {
        let len = self.git_items.len();
        if len == 0 {
            return;
        }
        let next = (self.git_selected as isize + delta).clamp(0, len as isize - 1) as usize;
        self.git_selected = next;
        self.git_state.select(Some(next));
    }
}

pub fn run() -> anyhow::Result<()> {
    session::init_tracing();
    let settings = Settings::load().unwrap_or_else(|e| {
        tracing::warn!("settings load failed: {e}");
        Settings::default().with_autodetect()
    });
    let mut app = App::new(settings);
    app.picker = Some(preview::init_picker());

    enable_raw_mode()?;
    let mut stdout = stdout();
    execute!(stdout, EnterAlternateScreen, EnableMouseCapture)?;
    let backend = CrosstermBackend::new(stdout);
    let mut terminal = Terminal::new(backend)?;

    let result = run_loop(&mut terminal, &mut app);

    disable_raw_mode()?;
    execute!(
        terminal.backend_mut(),
        LeaveAlternateScreen,
        DisableMouseCapture
    )?;
    terminal.show_cursor()?;
    result
}

fn run_loop(
    terminal: &mut Terminal<CrosstermBackend<io::Stdout>>,
    app: &mut App,
) -> anyhow::Result<()> {
    loop {
        app.poll();
        app.tick_spinner();
        terminal
            .draw(|frame| ui::draw(frame, app))
            .context("draw")?;
        if event::poll(Duration::from_millis(50))? {
            loop {
                match event::read()? {
                    Event::Key(key) => app.handle_key(key),
                    Event::Mouse(mouse) => app.handle_mouse(mouse),
                    Event::Resize(_, _) => {}
                    _ => {}
                }
                if app.should_quit || !event::poll(Duration::from_millis(0))? {
                    break;
                }
            }
        }
        if app.should_quit {
            break;
        }
        // Wheel, `]` or a shorter recheck must not scroll the problems pane past its last page.
        let rows = usize::from(app.issues_area.height.saturating_sub(2)).max(1);
        let last_page = u16::try_from(app.issues.len().saturating_sub(rows)).unwrap_or(u16::MAX);
        app.warning_scroll = app.warning_scroll.min(last_page);
        let selected = app.selected_path();
        if selected != app.info_path {
            app.info_scroll = 0;
            app.info_path = selected;
        }
    }
    Ok(())
}

fn point_in(area: Rect, col: u16, row: u16) -> bool {
    col >= area.x
        && col < area.x.saturating_add(area.width)
        && row >= area.y
        && row < area.y.saturating_add(area.height)
}

fn list_index_at(area: Rect, offset: usize, row: u16, len: usize) -> Option<usize> {
    if row <= area.y || row + 1 >= area.y.saturating_add(area.height) {
        return None;
    }
    let inner = usize::from(row.saturating_sub(area.y.saturating_add(1)));
    let idx = offset.saturating_add(inner);
    (idx < len).then_some(idx)
}

/// Precise for the first two notches, then ramps up while the wheel keeps moving.
fn wheel_list_lines(streak: u32) -> isize {
    match streak {
        0..=2 => 1,
        3 | 4 => 3,
        5 | 6 => 8,
        7 | 8 => 16,
        _ => 28,
    }
}

fn wheel_pane_lines(streak: u32) -> u16 {
    match streak {
        0..=2 => 1,
        3 | 4 => 2,
        5 | 6 => 4,
        _ => 8,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_draft_survives_polling_and_esc_drops_it() {
        // Default settings: first run, no game folder, so no scan or file write starts.
        let mut app = App::new(Settings::default());
        app.screen = Screen::Settings;
        let draft = std::path::PathBuf::from("C:/draft");
        app.session.settings.local_mods = draft.clone();
        app.poll();
        assert_eq!(app.session.settings.local_mods, draft);
        app.handle_key(KeyEvent::from(KeyCode::Esc));
        assert_eq!(app.session.settings.local_mods, std::path::PathBuf::new());
    }

    #[test]
    fn spinner_cycles_through_frames() {
        assert_eq!(SPINNER_FRAMES[0], "⠋");
        assert_eq!(SPINNER_FRAMES.len(), 10);
        assert_eq!(SPINNER_FRAMES[10 % SPINNER_FRAMES.len()], "⠋");
        assert_ne!(SPINNER_FRAMES[1], SPINNER_FRAMES[0]);
    }

    #[test]
    fn first_wheel_notches_are_precise() {
        assert_eq!(wheel_list_lines(1), 1);
        assert_eq!(wheel_list_lines(2), 1);
        assert_eq!(wheel_pane_lines(1), 1);
        assert_eq!(wheel_pane_lines(2), 1);
    }

    #[test]
    fn continued_wheeling_accelerates() {
        assert!(wheel_list_lines(4) > wheel_list_lines(2));
        assert!(wheel_list_lines(8) > wheel_list_lines(4));
        assert!(wheel_list_lines(12) > wheel_list_lines(8));
        assert!(wheel_pane_lines(8) > wheel_pane_lines(2));
    }
}
