#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]
//! rimdeck — RimWorld mod manager GUI (GPL-3.0-only), built on the shared rimdeck core.
//!
//! Inspired by RimSort (https://github.com/RimSort/RimSort).

mod manage;
mod theme;

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

use iced::keyboard::{self, key::Named, Key};
use iced::widget::operation::{self, RelativeOffset};
use iced::widget::{
    button, column, container, image, mouse_area, pick_list, row, rule, scrollable, space, text,
    text_input, toggler, tooltip,
};
use iced::{Alignment, Element, Length, Subscription, Task};

use rimdeck_core::issues::{self, Severity};
use rimdeck_core::model::{Mod, ModSource};
use rimdeck_core::session::{self, Session};
use rimdeck_core::settings::{Settings, SettingsField, SortMode, SteamBackend};

const INACTIVE_LIST: &str = "inactive-list";
const ACTIVE_LIST: &str = "active-list";
const INFO_PANEL: &str = "info-panel";
/// Room on the right of scrolled lists so the scrollbar doesn't cover text or buttons.
const SCROLLBAR_GUTTER: iced::Padding = iced::Padding {
    top: 0.0,
    right: 14.0,
    bottom: 0.0,
    left: 0.0,
};

fn main() -> iced::Result {
    session::init_tracing();
    iced::application(Gui::boot, Gui::update, Gui::view)
        .title(Gui::title)
        .subscription(Gui::subscription)
        .theme(|_: &Gui| theme::theme())
        .font(theme::FONT_FILES[0])
        .font(theme::FONT_FILES[1])
        .font(theme::FONT_FILES[2])
        .default_font(theme::FONT)
        // Below this the toolbar and the three panes start squeezing each other.
        .window(iced::window::Settings {
            size: iced::Size::new(1400.0, 860.0),
            min_size: Some(iced::Size::new(1000.0, 540.0)),
            // Rendered from assets/icon.svg; lives in this crate so the published package has it.
            icon: iced::window::icon::from_file_data(include_bytes!("../icon-256.png"), None).ok(),
            // Closing asks to save first when the load order has unsaved edits (CloseRequested).
            exit_on_close_request: false,
            ..Default::default()
        })
        .run()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum View {
    Mods,
    Workshop,
    Updates,
    Github,
    Git,
    Settings,
}

impl View {
    const TABS: [(View, &'static str); 6] = [
        (View::Mods, "Mods"),
        (View::Workshop, "Workshop"),
        (View::Updates, "Updates"),
        (View::Github, "GitHub"),
        (View::Git, "Git"),
        (View::Settings, "Settings"),
    ];
}

struct Gui {
    session: Session,
    view: View,
    selected: Option<PathBuf>,
    inactive_search: String,
    active_search: String,
    /// Text being edited on the settings page, one per `SettingsField`.
    settings_draft: HashMap<SettingsField, String>,
    previews: HashMap<PathBuf, Option<image::Handle>>,
    /// Refresh was pressed once with unsaved edits; the next press discards them.
    confirm_refresh: bool,
    /// Folder armed for deletion; a second Delete press on the same row removes it.
    confirm_delete: Option<PathBuf>,
    workshop_query: String,
    github_query: String,
    git_query: String,
    /// Collection URL or ID typed into the Packs section.
    pack_query: String,
    /// packageId typed into the rule editor in the info panel.
    rule_input: String,
    /// The second toolbar row with occasional tools is showing.
    tools_open: bool,
    /// "Deactivate all mods" was pressed once; the next press clears the load order.
    confirm_clear: bool,
    /// Run game was pressed with unsaved edits; the next press launches the saved order.
    confirm_launch: bool,
    /// Save was pressed while ModsConfig.xml lists mods that weren't found on disk.
    confirm_save: bool,
    /// Save settings was pressed while the change would drop unsaved load-order edits.
    confirm_settings: bool,
    /// The save-before-closing dialog is open; further close clicks wait for it.
    close_asking: bool,
    /// Missing mods the open close dialog quoted; Yes only saves if they are still the same.
    close_missing: Vec<String>,
}

/// Keyboard shortcuts on the Mods tab.
#[derive(Debug, Clone, Copy)]
enum KeyCmd {
    /// Up/Down: select the previous/next mod in the selected mod's list.
    Step(isize),
    /// Ctrl+Up/Down (Ctrl+PageUp/PageDown/Home/End for bigger jumps): move the selected active mod.
    Move(isize),
    /// Enter: activate or deactivate the selected mod.
    Toggle,
    /// Ctrl+S: save ModsConfig.xml.
    Save,
}

const PAGE: isize = 20;
const FAR: isize = isize::MAX / 2;

fn key_cmd(event: keyboard::Event) -> Option<KeyCmd> {
    let keyboard::Event::KeyPressed { key, modifiers, .. } = event else {
        return None;
    };
    let ctrl = modifiers.command();
    match key.as_ref() {
        // step and move_active clamp at the ends, so "far" means first or last.
        Key::Named(Named::ArrowUp) if ctrl => Some(KeyCmd::Move(-1)),
        Key::Named(Named::ArrowDown) if ctrl => Some(KeyCmd::Move(1)),
        Key::Named(Named::PageUp) if ctrl => Some(KeyCmd::Move(-PAGE)),
        Key::Named(Named::PageDown) if ctrl => Some(KeyCmd::Move(PAGE)),
        Key::Named(Named::Home) if ctrl => Some(KeyCmd::Move(-FAR)),
        Key::Named(Named::End) if ctrl => Some(KeyCmd::Move(FAR)),
        Key::Named(Named::ArrowUp) => Some(KeyCmd::Step(-1)),
        Key::Named(Named::ArrowDown) => Some(KeyCmd::Step(1)),
        Key::Named(Named::PageUp) => Some(KeyCmd::Step(-PAGE)),
        Key::Named(Named::PageDown) => Some(KeyCmd::Step(PAGE)),
        Key::Named(Named::Home) => Some(KeyCmd::Step(-FAR)),
        Key::Named(Named::End) => Some(KeyCmd::Step(FAR)),
        Key::Named(Named::Enter) => Some(KeyCmd::Toggle),
        Key::Character("s") if ctrl => Some(KeyCmd::Save),
        _ => None,
    }
}

#[derive(Debug, Clone)]
enum Message {
    Tick,
    CloseRequested(iced::window::Id),
    /// Answer to the save-before-closing dialog: Some(true) save, Some(false) discard, None stay.
    CloseAnswer(iced::window::Id, Option<bool>),
    Key(KeyCmd),
    /// Enter in a mod search box: select the first match (`true` = active list).
    SearchSubmit(bool),
    /// Clicked issue: select the mod with this packageId.
    SelectPackage(String),
    BuildDb,
    Tool(Tool),
    ToggleTools,
    Textures {
        clean: bool,
    },
    Select(PathBuf),
    Toggle(PathBuf),
    InactiveSearch(String),
    ActiveSearch(String),
    MoveSelected(isize),
    Sort,
    SortMode(SortMode),
    Save,
    Refresh,
    Clear,
    Launch,
    FetchDbs,
    UpdateSelected,
    ToggleLoadTop,
    ToggleLoadBottom,
    RuleInput(String),
    RuleAdd {
        before: bool,
    },
    RuleRemove {
        other: String,
        before: bool,
    },
    Nav(View),
    SettingsEdit(SettingsField, String),
    SaveSettings,
    /// Pick a folder for a path field in Settings.
    BrowseFolder(SettingsField),
    /// Enter in a settings box: saves, but never confirms the drop-load-order warning
    /// (a held Enter repeats and would confirm its own warning).
    SubmitSettings,
    ImportList,
    ExportList,
    ImportPicked(Option<PathBuf>),
    ExportPicked(Option<PathBuf>),
    WorkshopQuery(String),
    WorkshopSearch,
    WorkshopCollection,
    SteamBackend(SteamBackend),
    /// A .NET SpecialFolder name: "Programs" (Start menu) or "Desktop".
    #[cfg(windows)]
    AddShortcut(&'static str),
    CheckUpdates,
    PackQuery(String),
    TrackPack,
    CheckPacks,
    SyncPack(String),
    SyncAllPacks,
    UntrackPack(String),
    UpdateAllOutdated,
    UpdateWorkshop(String),
    OpenInSteam(String),
    /// First press arms (keyed by the mod folder), second unsubscribes.
    Unsubscribe {
        id: String,
        path: PathBuf,
    },
    WorkshopDownload {
        id: String,
        title: String,
        activate: bool,
    },
    GithubQuery(String),
    GithubInstall,
    GithubCheck,
    GithubUpdate(PathBuf),
    GithubToggleAuto(PathBuf),
    GithubDelete(PathBuf),
    GitQuery(String),
    GitClone,
    GitCheck,
    GitPullBehind,
    GitPull(PathBuf),
    GitDelete(PathBuf),
}

/// Occasional actions, behind "More tools" so the toolbar fits and the bulk clear sits apart.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Tool {
    UpdateDatabases,
    BuildSteamDb,
    OptimizeTextures,
    RemoveDds,
    DeactivateAll,
}

impl Tool {
    const ALL: [Tool; 5] = [
        Tool::UpdateDatabases,
        Tool::BuildSteamDb,
        Tool::OptimizeTextures,
        Tool::RemoveDds,
        Tool::DeactivateAll,
    ];

    fn message(self) -> Message {
        match self {
            Tool::UpdateDatabases => Message::FetchDbs,
            Tool::BuildSteamDb => Message::BuildDb,
            Tool::OptimizeTextures => Message::Textures { clean: false },
            Tool::RemoveDds => Message::Textures { clean: true },
            Tool::DeactivateAll => Message::Clear,
        }
    }
}

impl std::fmt::Display for Tool {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Tool::UpdateDatabases => "Update databases",
            Tool::BuildSteamDb => "Build Steam DB",
            Tool::OptimizeTextures => "Optimize textures",
            Tool::RemoveDds => "Remove DDS",
            Tool::DeactivateAll => "Deactivate all mods",
        })
    }
}

impl Gui {
    fn boot() -> (Self, Task<Message>) {
        let settings = Settings::load().unwrap_or_else(|e| {
            tracing::warn!("settings load failed: {e}");
            Settings::default().with_autodetect()
        });
        let mut session = Session::new(settings);
        let view = if session.start() {
            View::Mods
        } else {
            View::Settings
        };
        let mut gui = Self {
            session,
            view: View::Mods,
            selected: None,
            inactive_search: String::new(),
            active_search: String::new(),
            settings_draft: HashMap::new(),
            previews: HashMap::new(),
            confirm_refresh: false,
            confirm_delete: None,
            workshop_query: String::new(),
            github_query: String::new(),
            git_query: String::new(),
            pack_query: String::new(),
            rule_input: String::new(),
            tools_open: false,
            confirm_clear: false,
            confirm_launch: false,
            close_asking: false,
            close_missing: Vec::new(),
            confirm_settings: false,
            confirm_save: false,
        };
        if view == View::Settings {
            gui.open_settings();
        }
        (gui, Task::none())
    }

    fn title(&self) -> String {
        let dirty = if self.session.dirty { " *" } else { "" };
        format!("rimdeck{dirty}")
    }

    fn subscription(&self) -> Subscription<Message> {
        // Only keys no widget used (a focused text box keeps its own Enter/arrows).
        let keys = Subscription::batch([
            keyboard::listen().filter_map(|e| key_cmd(e).map(Message::Key)),
            iced::window::close_requests().map(Message::CloseRequested),
        ]);
        if self.session.is_busy() {
            Subscription::batch([
                keys,
                iced::time::every(Duration::from_millis(100)).map(|_| Message::Tick),
            ])
        } else {
            keys
        }
    }

    fn open_settings(&mut self) {
        let s = &self.session.settings;
        self.settings_draft = SettingsField::ALL
            .iter()
            .filter(|f| !f.is_cycle())
            .map(|&f| (f, s.field_edit_value(f)))
            .collect();
        self.view = View::Settings;
    }

    fn update(&mut self, message: Message) -> Task<Message> {
        let before = self.selected.clone();
        let task = self.handle(message);
        if self.selected == before {
            return task;
        }
        // A newly selected mod's details start at the top, where its name and actions are.
        Task::batch([task, operation::snap_to(INFO_PANEL, RelativeOffset::START)])
    }

    fn handle(&mut self, message: Message) -> Task<Message> {
        // Any other action disarms the two-press confirmations.
        if !matches!(message, Message::Refresh | Message::Tick) {
            self.confirm_refresh = false;
        }
        if !matches!(message, Message::Tool(Tool::DeactivateAll) | Message::Tick) {
            self.confirm_clear = false;
        }
        if !matches!(message, Message::Launch | Message::Tick) {
            self.confirm_launch = false;
        }
        if !matches!(
            message,
            Message::Save | Message::Tick | Message::Key(KeyCmd::Save)
        ) {
            self.confirm_save = false;
        }
        if !matches!(
            message,
            Message::Unsubscribe { .. }
                | Message::GithubDelete(_)
                | Message::GitDelete(_)
                | Message::Tick
        ) {
            self.confirm_delete = None;
        }
        if !matches!(
            message,
            Message::SaveSettings | Message::SubmitSettings | Message::Tick
        ) {
            self.confirm_settings = false;
        }
        match message {
            Message::BrowseFolder(field) => {
                let current = self.settings_draft.get(&field).cloned().unwrap_or_default();
                let mut dialog = rfd::AsyncFileDialog::new();
                if Path::new(&current).is_dir() {
                    dialog = dialog.set_directory(&current);
                }
                Task::perform(dialog.pick_folder(), move |f| match f {
                    Some(f) => Message::SettingsEdit(field, f.path().display().to_string()),
                    None => Message::Tick,
                })
            }
            Message::CloseRequested(_) if self.close_asking => Task::none(),
            Message::CloseRequested(id) if self.session.dirty => {
                self.close_asking = true;
                self.close_missing = self.session.missing_from_disk.clone();
                // Plain Yes/No/Cancel: on Windows rfd drops custom button labels without an extra feature.
                let dialog = rfd::AsyncMessageDialog::new()
                    .set_level(rfd::MessageLevel::Warning)
                    .set_title("rimdeck")
                    .set_description(match self.session.missing_from_disk.len() {
                        0 => "Save your load order changes before closing?\n\nYes saves ModsConfig.xml. No closes without saving.".to_string(),
                        n => format!("Save your load order changes before closing?\n\nYes saves ModsConfig.xml and drops {} it lists that weren't found on disk. No closes without saving.", plural(n, "mod")),
                    })
                    .set_buttons(rfd::MessageButtons::YesNoCancel)
                    .show();
                Task::perform(dialog, move |answer| {
                    Message::CloseAnswer(
                        id,
                        match answer {
                            rfd::MessageDialogResult::Yes => Some(true),
                            rfd::MessageDialogResult::No => Some(false),
                            _ => None,
                        },
                    )
                })
            }
            Message::CloseRequested(id) => iced::window::close(id),
            Message::CloseAnswer(id, answer) => {
                self.close_asking = false;
                match answer {
                    Some(true) if self.session.missing_from_disk != self.close_missing => {
                        self.session.status = "The missing mods changed while the dialog was open, so nothing was saved. Close again to see the new list.".into();
                        Task::none()
                    }
                    Some(true) => {
                        self.session.save_mods_config();
                        // A failed save keeps the window open; its error is in the status bar.
                        if self.session.dirty {
                            Task::none()
                        } else {
                            iced::window::close(id)
                        }
                    }
                    Some(false) => iced::window::close(id),
                    None => Task::none(),
                }
            }
            Message::ImportList => Task::perform(
                rfd::AsyncFileDialog::new()
                    .add_filter("Mod list", &["xml"])
                    .set_directory(Settings::default_lists_dir())
                    .pick_file(),
                |f| Message::ImportPicked(f.map(|f| f.path().to_path_buf())),
            ),
            Message::ExportList => Task::perform(
                rfd::AsyncFileDialog::new()
                    .add_filter("Mod list", &["xml"])
                    .set_directory(Settings::default_lists_dir())
                    .set_file_name("modlist.xml")
                    .save_file(),
                |f| Message::ExportPicked(f.map(|f| f.path().to_path_buf())),
            ),
            Message::Key(cmd) => {
                if self.view != View::Mods {
                    return Task::none();
                }
                match cmd {
                    KeyCmd::Step(delta) => self.step(delta),
                    KeyCmd::Move(delta) => self.apply(Message::MoveSelected(delta)),
                    KeyCmd::Toggle => self.toggle_and_advance(),
                    // Ctrl+S saves but never confirms dropping missing mods (it can repeat).
                    KeyCmd::Save if self.confirm_save => {}
                    KeyCmd::Save => self.apply(Message::Save),
                }
                self.reveal()
            }
            Message::SelectPackage(pid) => {
                let Some(p) = self.find_package(&pid) else {
                    self.session.status =
                        format!("{pid} isn't installed, so there is nothing to show");
                    return Task::none();
                };
                // A filter that hides the target would leave the details changed but the row unseen.
                self.unhide(&p);
                self.select(p);
                self.reveal()
            }
            Message::SearchSubmit(active) => {
                let first = self.visible(active).into_iter().next();
                let Some(p) = first else {
                    // No match: stay in the box rather than aim Enter at a hidden selection.
                    return Task::none();
                };
                self.select(p);
                // Leave the box so the next Enter toggles the selection instead of resubmitting.
                Task::batch([self.reveal(), operation::focus(iced::widget::Id::unique())])
            }
            other => {
                // A toggled mod lands in the other list, often far down it.
                let reveal = matches!(other, Message::MoveSelected(_) | Message::Toggle(_));
                self.apply(other);
                if reveal {
                    self.reveal()
                } else {
                    Task::none()
                }
            }
        }
    }

    /// The filtered inactive (`false`) or active (`true`) list as shown.
    fn visible(&self, active: bool) -> Vec<PathBuf> {
        let s = &self.session;
        if active {
            s.filtered_active(&self.active_search)
        } else {
            s.filtered_inactive(&self.inactive_search)
        }
    }

    /// Enter: toggle the selected mod and select its neighbour in the same list, so Enter can
    /// work down a run of mods instead of following each one to the other list.
    fn toggle_and_advance(&mut self) {
        let Some(p) = self.selected.clone() else {
            return;
        };
        let list = self.visible(self.session.is_active(&p));
        if !list.contains(&p) {
            return; // hidden by a filter, as Move up/down
        }
        let next = list.iter().position(|x| *x == p).and_then(|i| {
            list.get(i + 1)
                .or_else(|| i.checked_sub(1).and_then(|j| list.get(j)))
                .cloned()
        });
        let was_active = self.session.is_active(&p);
        self.session.toggle(&p);
        if self.session.is_active(&p) == was_active {
            return; // refused (a reload is running): stay on this mod so a retry hits it
        }
        match next {
            Some(n) => self.select(n),
            // The list's last match: follow the mod so it stays selected and in view.
            None => {
                self.unhide(&p);
                self.select(p);
            }
        }
    }

    /// Clear the filter on the list holding `p` when that filter hides it.
    fn unhide(&mut self, p: &Path) {
        let active = self.session.is_active(p);
        if !self.visible(active).iter().any(|x| x == p) {
            if active {
                self.active_search.clear();
            } else {
                self.inactive_search.clear();
            }
        }
    }

    /// Select the mod `delta` rows away in the selected mod's list (first active mod if none).
    fn step(&mut self, delta: isize) {
        let current = self.selected.as_ref().and_then(|p| {
            [false, true].into_iter().find_map(|active| {
                let list = self.visible(active);
                let i = list.iter().position(|x| x == p)?;
                Some((list, i))
            })
        });
        let next = match current {
            Some((list, i)) => {
                let j = (i as isize + delta).clamp(0, list.len() as isize - 1) as usize;
                list.into_iter().nth(j)
            }
            None => self
                .visible(true)
                .into_iter()
                .next()
                .or_else(|| self.visible(false).into_iter().next()),
        };
        if let Some(p) = next {
            self.select(p);
        }
    }

    /// Scroll the list holding the selected mod so the selection is in view.
    fn reveal(&self) -> Task<Message> {
        let Some(p) = &self.selected else {
            return Task::none();
        };
        for (active, id) in [(false, INACTIVE_LIST), (true, ACTIVE_LIST)] {
            let list = self.visible(active);
            if let Some(i) = list.iter().position(|x| x == p) {
                // Snapping to index/(len-1) keeps that row inside the viewport for any row height.
                let y = i as f32 / list.len().saturating_sub(1).max(1) as f32;
                return operation::snap_to(
                    id,
                    RelativeOffset {
                        x: None,
                        y: Some(y),
                    },
                );
            }
        }
        Task::none()
    }

    fn apply(&mut self, message: Message) {
        let s = &mut self.session;
        match message {
            Message::Key(_) | Message::SearchSubmit(_) | Message::SelectPackage(_) => {} // handled in `update`
            Message::BuildDb => s.build_db(),
            Message::ToggleTools => self.tools_open = !self.tools_open,
            // The armed button's own label asks for confirmation; no status text to go stale.
            Message::Tool(Tool::DeactivateAll) if !self.confirm_clear => self.confirm_clear = true,
            Message::Tool(tool) => {
                self.tools_open = false;
                self.confirm_clear = false;
                self.apply(tool.message());
            }
            Message::Textures { clean } => s.optimize_textures(clean),
            Message::Tick => {
                for ev in s.poll() {
                    match ev {
                        session::Event::Reloaded => {
                            // The count it showed may have changed; ask again on the next Save.
                            self.confirm_save = false;
                            self.previews.clear();
                            if let Some(p) = self.selected.take() {
                                if self.session.mod_ref(&p).is_some() {
                                    self.select(p);
                                }
                            }
                        }
                        session::Event::GithubInstalled => self.github_query.clear(),
                        session::Event::GitCloned => self.git_query.clear(),
                        session::Event::WorkshopResults => {}
                    }
                }
            }
            Message::ImportList | Message::ExportList => {} // handled in `update`
            Message::ImportPicked(Some(p)) => {
                s.load_list(&p);
            }
            Message::ExportPicked(Some(p)) => s.export_list(&p),
            Message::ImportPicked(None) | Message::ExportPicked(None) => {}
            Message::Select(p) => self.select(p),
            Message::Toggle(p) => {
                s.toggle(&p);
                self.unhide(&p);
                self.select(p);
            }
            Message::InactiveSearch(q) => self.inactive_search = q,
            Message::ActiveSearch(q) => self.active_search = q,
            Message::MoveSelected(delta) => {
                // Only a row the user can see: a filter may be hiding the selection.
                if let Some(p) = self
                    .selected
                    .clone()
                    .filter(|p| self.visible(true).contains(p))
                {
                    self.session.move_active(&p, delta);
                }
            }
            Message::Sort => s.sort(),
            Message::SortMode(mode) => s.set_sort_mode(mode),
            Message::Save if !s.missing_from_disk.is_empty() && !self.confirm_save => {
                self.confirm_save = true;
                s.status = format!(
                    "{} in ModsConfig.xml weren't found on disk (Workshop folder offline?). Saving drops them: press Save again to continue.",
                    plural(s.missing_from_disk.len(), "mod")
                );
            }
            Message::Save => {
                self.confirm_save = false;
                s.save_mods_config();
            }
            Message::Refresh => {
                if s.dirty && !self.confirm_refresh {
                    self.confirm_refresh = true;
                } else {
                    self.confirm_refresh = false;
                    s.reload();
                }
            }
            Message::Clear => s.clear_active(),
            // The armed button's label says what the next press does.
            Message::Launch if s.dirty && !self.confirm_launch => self.confirm_launch = true,
            Message::Launch => {
                self.confirm_launch = false;
                s.launch();
            }
            Message::FetchDbs => s.start_fetch(false),
            Message::UpdateSelected => {
                if let Some(p) = &self.selected {
                    s.update_mod(p);
                }
            }
            Message::ToggleLoadTop | Message::ToggleLoadBottom => {
                let Some(pid) = self
                    .selected
                    .as_ref()
                    .and_then(|p| s.mod_ref(p))
                    .map(|m| m.package_id.clone())
                else {
                    return;
                };
                if matches!(message, Message::ToggleLoadTop) {
                    s.toggle_user_load_top(&pid);
                } else {
                    s.toggle_user_load_bottom(&pid);
                }
            }
            Message::RuleInput(v) => self.rule_input = v,
            Message::RuleAdd { before } => {
                if let Some(pid) = self.selected_package_id() {
                    let other = std::mem::take(&mut self.rule_input);
                    self.session.set_user_order_rule(&pid, &other, before, true);
                }
            }
            Message::RuleRemove { other, before } => {
                if let Some(pid) = self.selected_package_id() {
                    self.session
                        .set_user_order_rule(&pid, &other, before, false);
                }
            }
            Message::Nav(View::Settings) => self.open_settings(),
            Message::Nav(view) => {
                self.confirm_delete = None;
                self.view = view;
                match view {
                    View::Github => s.reload_github_cache(),
                    View::Git => s.refresh_git_items(),
                    _ => {}
                }
            }
            Message::SettingsEdit(field, value) => {
                self.settings_draft.insert(field, value);
            }
            Message::SubmitSettings if self.confirm_settings => {}
            Message::SubmitSettings => self.apply(Message::SaveSettings),
            Message::SaveSettings => {
                // Only edited fields, decided before any setter runs: setting Game install fills a
                // blank Local mods, which an unchanged blank draft must not then clear.
                let edited: Vec<(SettingsField, String)> = self
                    .settings_draft
                    .iter()
                    .filter(|(&f, v)| **v != s.settings.field_edit_value(f))
                    .map(|(&f, v)| (f, v.clone()))
                    .collect();
                // Switch instance first so path edits in the same save apply to the new one.
                let (instance, rest): (Vec<_>, Vec<_>) = edited
                    .into_iter()
                    .partition(|(f, _)| *f == SettingsField::Instance);
                let before = s.settings.clone();
                for (field, value) in instance.into_iter().chain(rest) {
                    s.settings.set_text_field(field, &value);
                }
                if s.dirty && s.settings_change_reloads() && !self.confirm_settings {
                    s.settings = before;
                    self.confirm_settings = true;
                    s.status = "These settings reload the mod list and drop your unsaved load order. Press Save settings again to continue, or save the load order first.".into();
                    return;
                }
                self.confirm_settings = false;
                if s.save_settings() {
                    self.view = View::Mods;
                } else {
                    s.settings = before; // the draft stays in the form for a retry
                }
            }
            other => self.apply_manage(other),
        }
    }

    fn view(&self) -> Element<'_, Message> {
        let tabs = View::TABS.iter().map(|&(view, label)| {
            let open = view == self.view;
            button(
                // One weight for every tab: a bolder open tab shifted the ones after it.
                text(label).size(15).font(theme::MEDIUM),
            )
            .on_press(Message::Nav(view))
            .padding([6, 14])
            .style(move |t, status| theme::tab(t, status, open))
            .into()
        });
        let header = row(tabs)
            .push(space::horizontal())
            .push(
                text(format!(
                    "Instance: {}",
                    self.session.settings.instance_name()
                ))
                .size(13)
                .color(theme::DUST),
            )
            .spacing(2)
            .padding(iced::Padding {
                top: 6.0,
                right: 14.0,
                bottom: 0.0,
                left: 10.0,
            })
            .align_y(Alignment::Center);
        let body = match self.view {
            View::Mods => self.main_view(),
            View::Workshop => self.workshop_view(),
            View::Updates => self.updates_view(),
            View::Github => self.github_view(),
            View::Git => self.git_view(),
            View::Settings => self.settings_view(),
        };
        column![header, body, self.status_bar()].into()
    }

    // ---- main window ------------------------------------------------------

    fn main_view(&self) -> Element<'_, Message> {
        let s = &self.session;
        // Fixed widths: a label that grows with state would shift its neighbours under the pointer.
        let save = fixed_button(
            if self.confirm_save {
                "Save anyway?"
            } else if s.dirty {
                "Save changes"
            } else {
                "Save"
            },
            150.0,
        )
        .on_press(Message::Save)
        .style(if self.confirm_save {
            theme::danger
        } else if s.dirty {
            theme::attention
        } else {
            theme::quiet
        });
        let reload = fixed_button(
            if self.confirm_refresh {
                "Discard changes?"
            } else {
                "Reload"
            },
            150.0,
        )
        .on_press(Message::Refresh)
        .style(if self.confirm_refresh {
            theme::danger
        } else {
            theme::quiet
        });
        let tools = [
            ("Import list…", Message::ImportList),
            ("Export list…", Message::ExportList),
        ]
        .map(|(label, msg)| button(label).on_press(msg).style(theme::subtle).into());
        // A button, not a pick_list: pick_list fires an option on Ctrl+scroll while closed.
        // Same label open or closed, so the toolbar never shifts (see fixed_button).
        let more = button("More tools")
            .on_press(Message::ToggleTools)
            .style(if self.tools_open {
                theme::quiet
            } else {
                theme::subtle
            });
        // Sort and its mode read as one control; Run game is the only filled button.
        let sort = row![
            button("Sort").on_press(Message::Sort).style(theme::quiet),
            pick_list(
                &SortMode::ALL[..],
                Some(s.settings.sort_mode),
                Message::SortMode
            )
            .style(theme::pick),
        ]
        .spacing(2);
        let toolbar = row![
            sort,
            save,
            reload,
            space::horizontal(),
            row(tools).spacing(6),
            more,
            fixed_button(
                if self.confirm_launch {
                    "Run saved order?"
                } else {
                    "Run game"
                },
                160.0,
            )
            .on_press(Message::Launch)
            .style(if self.confirm_launch {
                theme::attention
            } else {
                theme::primary
            }),
        ]
        .spacing(8)
        .padding([10, 12])
        .align_y(Alignment::Center);

        let lists = row![
            self.mod_list(false),
            self.mod_list(true),
            container(self.info_panel()).width(Length::FillPortion(3)),
        ]
        .spacing(10)
        .padding([0, 12])
        // 4:1 gives the lists the room; the problems panel still fits a summary and rows at the
        // minimum window height.
        .height(Length::FillPortion(4));

        let mut page = column![toolbar];
        if self.tools_open {
            let mut tools = row![].spacing(8).padding(iced::Padding {
                bottom: 10.0,
                ..iced::Padding::from([0, 12])
            });
            for tool in Tool::ALL {
                if tool == Tool::DeactivateAll {
                    let label = if self.confirm_clear {
                        "Confirm: deactivate all".to_string()
                    } else {
                        tool.to_string()
                    };
                    tools = tools.push(space::horizontal()).push(
                        button(text(label))
                            .on_press(Message::Tool(tool))
                            .style(theme::danger),
                    );
                } else {
                    tools = tools.push(
                        button(text(tool.to_string()))
                            .on_press(Message::Tool(tool))
                            .style(theme::subtle),
                    );
                }
            }
            page = page.push(tools);
        } else {
            page = page.push(space::vertical().height(0));
        }
        page.push(
            column![
                lists,
                container(self.issues_panel())
                    .padding([10, 12])
                    .height(Length::FillPortion(1)),
            ]
            .height(Length::Fill),
        )
        .height(Length::Fill)
        .into()
    }

    /// The inactive list, or the load order (numbered by its real position, also while filtered).
    fn mod_list(&self, active: bool) -> Element<'_, Message> {
        let s = &self.session;
        let paths = self.visible(active);
        let positions: HashMap<&PathBuf, usize> = if active {
            s.active_paths
                .iter()
                .enumerate()
                .map(|(i, p)| (p, i + 1))
                .collect()
        } else {
            HashMap::new()
        };
        let worst = self.worst_issues();
        let rows = paths.iter().filter_map(|p| {
            let m = s.mod_ref(p)?;
            let severity = if active {
                worst.get(m.package_id.as_str()).copied()
            } else {
                None
            };
            Some(self.mod_row(m, positions.get(p).copied(), severity))
        });
        let (title, count, query, on_search): (_, _, _, fn(String) -> Message) = if active {
            (
                "Load order",
                format!("{} active", s.active_paths.len()),
                &self.active_search,
                Message::ActiveSearch,
            )
        } else {
            (
                "Inactive",
                s.inactive_paths.len().to_string(),
                &self.inactive_search,
                Message::InactiveSearch,
            )
        };
        let mut header = row![
            text(title).size(16).font(theme::SEMIBOLD),
            text(count).size(13).color(theme::DUST),
            space::horizontal(),
        ]
        .spacing(8)
        // Same height with or without the Move buttons, so both columns start level.
        .height(28)
        .align_y(Alignment::Center);
        if active {
            let movable = self
                .selected
                .as_ref()
                .is_some_and(|p| s.is_active(p) && self.visible(true).contains(p));
            // The fast moves only exist on the keyboard, so name them here.
            let hint = |b| {
                tooltip(
                    b,
                    container(
                        text(
                            "Ctrl+↑/↓ one row · Ctrl+PgUp/PgDn 20 rows · Ctrl+Home/End to the ends",
                        )
                        .size(12),
                    )
                    .padding(6)
                    .style(theme::panel),
                    tooltip::Position::Bottom,
                )
            };
            header = header
                .push(hint(small_button(
                    "Move up",
                    movable.then_some(Message::MoveSelected(-1)),
                )))
                .push(hint(small_button(
                    "Move down",
                    movable.then_some(Message::MoveSelected(1)),
                )));
        }
        column![
            header,
            text_input("Filter by name, packageId or author", query)
                .on_input(on_search)
                .on_submit(Message::SearchSubmit(active))
                .padding(6)
                .size(14),
            container(
                // Fill: an empty list would otherwise shrink to the gutter and show as a stripe.
                scrollable(column(rows).width(Length::Fill).padding(SCROLLBAR_GUTTER))
                    .style(theme::scroll)
                    .id(if active { ACTIVE_LIST } else { INACTIVE_LIST })
                    .height(Length::Fill)
            )
            .style(theme::panel)
            .padding(4)
            .height(Length::Fill),
        ]
        .spacing(6)
        .width(Length::FillPortion(if active { 4 } else { 3 }))
        .into()
    }

    fn mod_row<'a>(
        &self,
        m: &'a Mod,
        position: Option<usize>,
        severity: Option<Severity>,
    ) -> Element<'a, Message> {
        let selected = self.selected.as_deref() == Some(m.path.as_path());
        let mut line = row![].spacing(8).align_y(Alignment::Center);
        if let Some(n) = position {
            let (glyph, color, size) = severity_glyph(severity);
            line = line
                .push(
                    text(n.to_string())
                        .size(12)
                        .color(theme::DUST)
                        .width(34)
                        .align_x(iced::alignment::Horizontal::Right),
                )
                .push(text(glyph).size(size).color(color).width(14));
        }
        line = line
            .push(
                text(source_tag(m.source))
                    .size(11)
                    .color(theme::DUST)
                    .width(24),
            )
            // One line per mod: wrapped names made rows uneven; the clip below cuts long ones.
            .push(
                text(&m.name)
                    .size(14)
                    .wrapping(iced::widget::text::Wrapping::None),
            );
        // Not a button: a button captures the press, so MouseArea would never see the double-click.
        let row_box = container(line)
            .width(Length::Fill)
            .clip(true)
            .padding([3, 6])
            .style(if selected {
                theme::selected_row
            } else {
                container::transparent
            });
        mouse_area(row_box)
            .interaction(iced::mouse::Interaction::Pointer)
            .on_press(Message::Select(m.path.clone()))
            .on_double_click(Message::Toggle(m.path.clone()))
            .into()
    }

    /// Worst issue per packageId, built once per frame instead of once per row.
    fn worst_issues(&self) -> HashMap<&str, Severity> {
        let mut worst = HashMap::new();
        for issue in &self.session.issues {
            worst
                .entry(issue.package_id.as_str())
                .and_modify(|w: &mut Severity| *w = (*w).min(issue.severity))
                .or_insert(issue.severity);
        }
        worst
    }

    /// Active copy first, so an issue jumps to the mod that is actually loaded.
    fn find_package(&self, package_id: &str) -> Option<PathBuf> {
        let s = &self.session;
        s.active_paths
            .iter()
            .chain(&s.inactive_paths)
            .find(|p| {
                s.mod_ref(p)
                    .is_some_and(|m| m.package_id.eq_ignore_ascii_case(package_id))
            })
            .cloned()
    }

    fn info_panel(&self) -> Element<'_, Message> {
        let s = &self.session;
        let Some(m) = self.selected.as_ref().and_then(|p| s.mod_ref(p)) else {
            return container(
                text("Select a mod to see its details. Double-click it or press Enter to activate or deactivate it.")
                    .size(14)
                    .color(theme::DUST),
            )
            .padding(16)
            .style(theme::panel)
            .height(Length::Fill)
            .width(Length::Fill)
            .into();
        };
        let mut col = column![].spacing(8).padding(16);
        if let Some(handle) = self.preview(m) {
            col = col.push(image(handle).width(Length::Fill).height(140));
        }
        // Actions sit right under the name so a tall preview or many issues never push them out of view.
        let mut actions = row![button(if s.is_active(&m.path) {
            "Deactivate"
        } else {
            "Activate"
        })
        .on_press(Message::Toggle(m.path.clone()))
        .style(theme::quiet)]
        .spacing(8);
        if s.can_update(&m.path) {
            actions = actions.push(
                button("Update")
                    .on_press(Message::UpdateSelected)
                    .style(theme::quiet),
            );
        }
        if let Some(pfid) = &m.published_file_id {
            actions = actions.push(
                button("Open in Steam")
                    .on_press(Message::OpenInSteam(pfid.clone()))
                    .style(theme::quiet),
            );
            if s.settings.steam_backend == SteamBackend::Steamworks {
                actions = actions.push(self.unsubscribe_button(pfid, &m.path));
            }
        }
        col = col.push(
            column![
                text(&m.name).size(22).font(theme::SEMIBOLD),
                text(m.author_line()).size(14).color(theme::DUST),
            ]
            .spacing(2),
        );
        col = col.push(actions.wrap().vertical_spacing(8));
        for issue in s.issues.iter().filter(|i| i.package_id == m.package_id) {
            let (glyph, color, size) = severity_glyph(Some(issue.severity));
            col = col.push(
                row![
                    text(glyph).size(size).color(color),
                    text(&issue.message).size(13)
                ]
                .spacing(8)
                .align_y(Alignment::Center),
            );
        }
        col = col
            .push(field("Package ID", m.package_id.clone()))
            .push(field("Source", m.source.label().to_string()));
        if !m.mod_version.is_empty() {
            col = col.push(field("Version", m.mod_version.clone()));
        }
        if !m.supported_versions.is_empty() {
            col = col.push(field("Game versions", m.supported_versions.join(", ")));
        }
        if let Some(pfid) = &m.published_file_id {
            col = col.push(field("Workshop ID", pfid.clone()));
        }
        if !m.dependencies.is_empty() {
            let deps = m
                .dependencies
                .iter()
                .map(|d| {
                    if d.display_name.is_empty() {
                        d.package_id.as_str()
                    } else {
                        d.display_name.as_str()
                    }
                })
                .collect::<Vec<_>>()
                .join(", ");
            col = col.push(field("Requires", deps));
        }
        // Folder paths have no spaces to break at, so give them the panel's full width.
        col = col.push(
            column![
                text("Folder").size(13).color(theme::DUST),
                text(m.path.display().to_string())
                    .size(12)
                    .wrapping(iced::widget::text::Wrapping::WordOrGlyph),
            ]
            .spacing(2),
        );
        col = col.push(self.rules_editor(m));
        if !m.description.is_empty() {
            col = col
                .push(rule::horizontal(1))
                .push(text(&m.description).size(14));
        }
        container(scrollable(col).style(theme::scroll).id(INFO_PANEL))
            .style(theme::panel)
            .height(Length::Fill)
            .width(Length::Fill)
            .into()
    }

    fn selected_package_id(&self) -> Option<String> {
        let p = self.selected.as_ref()?;
        self.session.mod_ref(p).map(|m| m.package_id.clone())
    }

    /// Community rules (read-only) and user rules (removable) plus an add row.
    fn rules_editor<'a>(&'a self, m: &'a Mod) -> Element<'a, Message> {
        let s = &self.session;
        let (c_after, c_before) = s.community_rules.order_rules(&m.package_id);
        let (u_after, u_before) = s.user_rules.order_rules(&m.package_id);
        let mut col = column![
            text("Load order rules").size(16).font(theme::SEMIBOLD),
            toggler(s.user_rules.load_top(&m.package_id))
                .label("Always load at the top")
                .text_size(14)
                .on_toggle(|_| Message::ToggleLoadTop),
            toggler(s.user_rules.load_bottom(&m.package_id))
                .label("Always load at the bottom")
                .text_size(14)
                .on_toggle(|_| Message::ToggleLoadBottom),
        ]
        .spacing(6)
        .padding(iced::Padding {
            top: 8.0,
            ..iced::Padding::ZERO
        });
        for (pinned, place) in [
            (s.community_rules.load_top(&m.package_id), "top"),
            (s.community_rules.load_bottom(&m.package_id), "bottom"),
        ] {
            if pinned {
                col = col.push(
                    text(format!("Always loads at the {place} (community rule)"))
                        .size(13)
                        .color(theme::DUST),
                );
            }
        }
        for (ids, before) in [(c_after, false), (c_before, true)] {
            for id in ids {
                let kind = if before { "before" } else { "after" };
                col = col.push(
                    text(format!("Loads {kind} {id} (community rule)"))
                        .size(13)
                        .color(theme::DUST),
                );
            }
        }
        for (ids, before) in [(u_after, false), (u_before, true)] {
            for id in ids {
                let kind = if before { "before" } else { "after" };
                col = col.push(
                    row![
                        text(format!("Loads {kind} {id}")).size(13),
                        button(text("✕").size(12))
                            .on_press(Message::RuleRemove { other: id, before })
                            .padding([0, 6])
                            .style(theme::bare(theme::DUST)),
                    ]
                    .spacing(6)
                    .align_y(Alignment::Center),
                );
            }
        }
        // Stacked: beside two buttons the box is a few characters wide in a narrow panel.
        col.push(
            column![
                text_input("Another mod's packageId", &self.rule_input)
                    .on_input(Message::RuleInput)
                    .on_submit(Message::RuleAdd { before: false })
                    .padding(5)
                    .size(13),
                row![
                    small_button("Load after it", Some(Message::RuleAdd { before: false })),
                    small_button("Load before it", Some(Message::RuleAdd { before: true })),
                ]
                .spacing(6),
            ]
            .spacing(6),
        )
        .into()
    }

    fn preview(&self, m: &Mod) -> Option<image::Handle> {
        self.previews.get(&m.path).cloned().flatten()
    }

    /// Select a mod and cache its preview handle (stable handles avoid re-decoding).
    fn select(&mut self, p: PathBuf) {
        if let Some(m) = self.session.mod_ref(&p) {
            let handle = m.preview_path().map(image::Handle::from_path);
            self.previews.entry(p.clone()).or_insert(handle);
        }
        self.selected = Some(p);
    }

    fn issues_panel(&self) -> Element<'_, Message> {
        let s = &self.session;
        let summary = if s.first_scan_pending() {
            "Reading mods…".to_string()
        } else if s.issues.is_empty() {
            "No problems found in the load order.".to_string()
        } else {
            issues::summary(&s.issues)
        };
        let lines = s.issues.iter().map(|i| {
            let (glyph, color, size) = severity_glyph(Some(i.severity));
            mouse_area(
                row![
                    text(glyph).size(size).color(color).width(14),
                    text(&i.message).size(14)
                ]
                .spacing(6)
                .align_y(Alignment::Center),
            )
            .interaction(iced::mouse::Interaction::Pointer)
            .on_press(Message::SelectPackage(i.package_id.clone()))
            .into()
        });
        container(
            column![
                row![
                    text(summary).size(16).font(theme::SEMIBOLD),
                    text(if s.issues.is_empty() {
                        ""
                    } else {
                        "Click one to find the mod"
                    })
                    .size(12)
                    .color(theme::DUST),
                ]
                .spacing(10)
                .align_y(Alignment::Center),
                scrollable(
                    column(lines)
                        .spacing(3)
                        .width(Length::Fill)
                        .padding(SCROLLBAR_GUTTER),
                )
                .style(theme::scroll)
                .width(Length::Fill)
                .height(Length::Fill),
            ]
            .spacing(6),
        )
        .padding([10, 14])
        .style(theme::panel)
        .width(Length::Fill)
        .height(Length::Fill)
        .into()
    }

    fn status_bar(&self) -> Element<'_, Message> {
        let s = &self.session;
        let mut line = row![].spacing(8).align_y(Alignment::Center);
        if s.is_busy() {
            line = line.push(text("●").size(10).color(theme::VERDIGRIS));
        }
        line = line.push(text(&s.status).size(13));
        container(line)
            .padding([5, 14])
            .width(Length::Fill)
            .style(theme::status_bar)
            .into()
    }

    // ---- settings ---------------------------------------------------------

    fn settings_view(&self) -> Element<'_, Message> {
        let s = &self.session;
        // No page title: the open tab names the page, and every tab starts at the same edge.
        let mut form = column![row![
            text("Instance").size(16).font(theme::SEMIBOLD),
            text(format!(
                "A new name creates one, an existing name switches to it, -name deletes it. Now: {}.",
                s.settings.field_display(SettingsField::Instance)
            ))
            .size(12)
            .color(theme::DUST),
        ]
        .spacing(10)
        .align_y(Alignment::Center)]
        .spacing(12)
        .padding(12)
        // Wide enough that long paths (Config dir, the auto-detected SteamCMD) aren't cut off.
        .max_width(960);
        if !s.settings.game_install_ok() {
            form = form.push(
                text("Game install doesn't look like a RimWorld folder yet. Point it at the folder that holds RimWorldWin64.exe.")
                    .color(theme::OCHRE),
            );
        }
        // Sort mode is on the main toolbar and saves immediately, so it is not a draft field here.
        for &f in SettingsField::ALL.iter().filter(|f| !f.is_cycle()) {
            let group = match f {
                SettingsField::GameInstall => Some("Paths"),
                SettingsField::CommunityRulesUrl => Some("Databases and credentials"),
                _ => None,
            };
            if let Some(group) = group {
                form = form.push(section(group));
            }
            let value = self
                .settings_draft
                .get(&f)
                .map(String::as_str)
                .unwrap_or("");
            // Shows auto-detected and environment values that an empty box would hide.
            let shown = s.settings.field_display(f);
            let hint = if matches!(
                f,
                SettingsField::SteamCmdPath
                    | SettingsField::SteamApiKey
                    | SettingsField::GithubToken
            ) && !shown.is_empty()
            {
                shown
            } else {
                f.label().to_string()
            };
            let mut input = text_input(&hint, value)
                .on_input(move |v| Message::SettingsEdit(f, v))
                .on_submit(Message::SubmitSettings)
                .padding(6)
                .size(14);
            if matches!(f, SettingsField::SteamApiKey | SettingsField::GithubToken) {
                input = input.secure(true);
            }
            // Under the "Instance" heading the field is just its name.
            let label = if f == SettingsField::Instance {
                "Name"
            } else {
                f.label()
            };
            let mut line = row![text(label).size(14).color(theme::DUST).width(150), input]
                .spacing(10)
                .align_y(Alignment::Center);
            if matches!(
                f,
                SettingsField::GameInstall
                    | SettingsField::LocalMods
                    | SettingsField::Workshop
                    | SettingsField::ConfigDir
            ) {
                line = line.push(
                    button("Browse…")
                        .on_press(Message::BrowseFolder(f))
                        .style(theme::quiet),
                );
            }
            form = form.push(line);
        }
        form = form.push(section("Integration"));
        form = form.push(
            row![
                text("Workshop via").size(14).color(theme::DUST).width(150),
                pick_list(
                    &SteamBackend::ALL[..],
                    Some(s.settings.steam_backend),
                    Message::SteamBackend
                )
                .style(theme::pick),
                text("Applies right away").size(12).color(theme::DUST),
            ]
            .spacing(10)
            .align_y(Alignment::Center),
        );
        #[cfg(windows)]
        {
            form = form.push(
                row![
                    text("Shortcuts").size(14).color(theme::DUST).width(150),
                    button("Add to Start menu")
                        .on_press(Message::AddShortcut("Programs"))
                        .style(theme::quiet),
                    button("Add desktop icon")
                        .on_press(Message::AddShortcut("Desktop"))
                        .style(theme::quiet),
                    text("Start menu entries show up in Windows search")
                        .size(12)
                        .color(theme::DUST),
                ]
                .spacing(10)
                .align_y(Alignment::Center),
            );
        }
        // Room above: Save and Cancel act on the page, not on the Integration group.
        form = form.push(space::vertical().height(4));
        let mut actions = row![button(if self.confirm_settings {
            "Save and drop load order changes?"
        } else {
            "Save settings"
        })
        .on_press(Message::SaveSettings)
        .style(if self.confirm_settings {
            theme::danger
        } else {
            theme::primary
        })]
        .spacing(8);
        if s.settings.game_install_ok() {
            actions = actions.push(
                button("Cancel")
                    .on_press(Message::Nav(View::Mods))
                    .style(theme::quiet),
            );
        }
        form = form.push(actions);
        if let Some(p) = Settings::config_file_path() {
            form = form.push(
                text(format!("Settings file: {}", p.display()))
                    .size(12)
                    .color(theme::DUST),
            );
        }
        scrollable(form)
            .style(theme::scroll)
            .height(Length::Fill)
            .into()
    }
}

fn field<'a>(label: &'a str, value: String) -> Element<'a, Message> {
    row![
        text(label).size(13).color(theme::DUST).width(100),
        // Folder paths have no spaces to break at.
        text(value)
            .size(13)
            .wrapping(iced::widget::text::Wrapping::WordOrGlyph)
    ]
    .spacing(8)
    .into()
}

fn fixed_button(label: &str, width: f32) -> iced::widget::Button<'_, Message> {
    button(
        text(label)
            .width(Length::Fill)
            .align_x(iced::alignment::Horizontal::Center),
    )
    .width(width)
}

fn small_button(label: &str, msg: Option<Message>) -> Element<'_, Message> {
    button(text(label).size(13))
        .on_press_maybe(msg)
        .padding([3, 8])
        .style(theme::quiet)
        .into()
}

/// A Settings group heading, with extra room above it to separate the groups.
fn section(label: &str) -> Element<'_, Message> {
    container(text(label).size(16).font(theme::SEMIBOLD))
        .padding(iced::Padding {
            top: 8.0,
            ..iced::Padding::ZERO
        })
        .into()
}

fn plural(n: usize, word: &str) -> String {
    if n == 1 {
        format!("1 {word}")
    } else {
        format!("{n} {word}s")
    }
}

/// Shape and color together, so severity never depends on color alone. Sizes differ because
/// the fallback font draws ● much smaller than ▲; the error must not be the faintest mark.
fn severity_glyph(severity: Option<Severity>) -> (&'static str, iced::Color, f32) {
    match severity {
        Some(Severity::Error) => ("●", theme::BRICK, 14.0),
        Some(Severity::Warning) => ("▲", theme::OCHRE, 11.0),
        Some(Severity::Version) => ("○", theme::DUST, 11.0),
        None => ("", theme::DUST, 11.0),
    }
}

fn source_tag(source: ModSource) -> &'static str {
    match source {
        ModSource::Dlc => "DLC",
        ModSource::Local => "L",
        ModSource::Workshop => "W",
    }
}
