//! The processes tab: a folder's saved commands (`.macaroni/processes.toml`, see
//! [`crate::processes`]), each running in its own terminal, picked from a list at the left or
//! from tabs along the top (one switch for every processes tab, saved with the session).
//! Processes are added, edited and removed in the tab, which writes the file; each has a
//! "start on open" switch.
//!
//! The model holds the kind and the folder ([`TabKind::Processes`], [`Tab::cwd`]). The
//! terminals belong to the folder, not the tab (`App.processes`, a [`Group`] per folder), so
//! two tabs for one folder show the same processes. A folder's group is made when its first
//! tab appears (which starts the processes marked to start) and ended, with its terminals,
//! when its last tab closes ([`App::processes_sync`], after every command). Their sessions'
//! ids come from their own range ([`PROCESS_IDS`]), like tmux panes', since no model tab runs
//! them: `session_event` hands their events here ([`App::process_event`]).
//!
//! Each command is typed into a new shell, as a workspace's startup command is, so it runs
//! with the user's profile and leaves a prompt behind when it ends. Its state comes from the
//! shell's prompt marks; a shell without them (cmd) shows as running until it ends.
//!
//! [`Tab::cwd`]: macaroni_core::Tab::cwd

use std::collections::{BTreeSet, HashMap};
use std::path::{Path, PathBuf};

use iced::widget::{Space, button, column, container, row, text, text_input};
use iced::{Color, Element, Fill, Task, alignment};
use macaroni_core::{Command, PaneId, SessionId, TabId, TabKind};
use macaroni_term::{GridSize, Session, SessionConfig, SessionEvent, Source};

use super::agent_tab::short_path;
use super::git_tab::{centered, error_banner, separator, small_button, tooltip_button};
use super::widgets::{flat_button, input_style, one_line, thin_scroll};
use crate::icons::{Icon, icon};
use crate::message::Started;
use crate::processes::{self, Process};
use crate::state::Starting;
use crate::vscode::off_thread;
use crate::{App, Message};

/// The first id of processes' sessions: far past any id the model hands out, and below
/// tmux panes' ([`crate::update::tmux::PANE_IDS`]).
pub(crate) const PROCESS_IDS: u64 = 1 << 61;

/// How often the files of processes tabs on screen are read again, for edits made elsewhere.
pub const PROCESS_TICK: std::time::Duration = std::time::Duration::from_secs(2);

/// The top bar's height.
const BAR_HEIGHT: f32 = 44.0;

/// The list's share of the tab's width, and its limits.
const LIST_SHARE: f32 = 0.28;
/// The narrowest the list gets.
const LIST_MIN: f32 = 180.0;
/// The widest the list gets.
const LIST_MAX: f32 = 300.0;

/// A process's row height in the list.
const ROW_HEIGHT: f32 = 40.0;

/// The size of names and body text.
const TEXT_SIZE: f32 = 12.5;

/// The size of commands and states.
const SMALL_SIZE: f32 = 11.0;

/// A state dot's diameter.
const DOT: f32 = 8.0;

/// The add and edit form's widest.
const FORM_WIDTH: f32 = 520.0;

/// The size of the start on open switch's box.
const CHECK_SIZE: f32 = 14.0;

/// The form's name field, focused when the form opens.
const NAME_INPUT: &str = "processes-name";

/// What a grid starts at before its view has reported a size, when no terminal has yet.
const FIRST_GRID: (u16, u16) = (120, 32);

/// A folder's processes and their terminals, in `App.processes`.
#[derive(Debug, Default)]
pub struct Group {
    /// The file's processes, in order.
    list: Vec<Process>,
    /// The terminal of each process that was started, by name.
    runs: HashMap<String, Run>,
    /// The file's text when it was last read or written (`None`: no file), so a read that
    /// finds it unchanged changes nothing.
    text: Option<String>,
    /// Why the file couldn't be read or written, until closed. A file that doesn't parse
    /// leaves the last good list in place.
    error: Option<String>,
}

/// A started process: its terminal and how it's doing.
#[derive(Debug)]
struct Run {
    /// Its session, in `App.starting` until the shell is up, then in `App.running`.
    session: SessionId,
    /// How it's doing.
    state: RunState,
}

/// How a started process is doing.
#[derive(Debug, Clone, PartialEq, Eq)]
enum RunState {
    /// Its command is running (or its shell doesn't mark prompts, so it can't be told).
    Running,
    /// Its command ended, with this exit code, and its shell is at a prompt.
    Finished(Option<i32>),
    /// Its shell ended.
    Ended,
    /// Its shell couldn't start, for this reason.
    Failed(String),
}

/// One processes tab's own state, in `App.process_tabs`.
#[derive(Debug, Default)]
pub struct ProcessTab {
    /// The process shown, by name; `None` shows the first.
    selected: Option<String>,
    /// The add or edit form, while it's open.
    form: Option<Form>,
}

/// The add or edit form's fields.
#[derive(Debug, Clone, Default)]
struct Form {
    /// The name of the process being edited; `None` adds one.
    editing: Option<String>,
    /// The name typed.
    name: String,
    /// The command typed.
    command: String,
    /// The folder typed, relative to the tab's.
    dir: String,
    /// Start on open.
    start: bool,
    /// Why it couldn't be saved.
    error: Option<String>,
}

/// What a processes tab's controls send, wrapped in `Message::Processes`.
#[derive(Debug, Clone)]
pub enum ProcessMessage {
    /// Show a process, by name.
    Select(String),
    /// Start a process, or start it again.
    Start(String),
    /// End a process's terminal.
    Stop(String),
    /// Flip a process's start on open.
    ToggleStart(String),
    /// Open the form for a new process.
    Add,
    /// Open the form for a process.
    Edit(String),
    /// Stop a process and take it out of the file.
    Remove(String),
    /// The form's name changed.
    Name(String),
    /// The form's command changed.
    CommandText(String),
    /// The form's folder changed.
    Dir(String),
    /// The form's start on open was flipped.
    FormStart,
    /// Save the form.
    Save,
    /// Close the form.
    Cancel,
    /// Switch every processes tab between the list and tabs.
    ToggleLayout,
    /// Open the file in an editor, writing it first if there's none.
    OpenFile,
    /// Read the file again.
    Reload,
    /// Close the error banner.
    DismissError,
}

impl App {
    /// Opens a processes tab in `pane` for its workspace's folder (else the project the pane's
    /// folder is in, else that folder, else the home folder).
    pub(crate) fn open_processes_tab(&mut self, pane: PaneId) -> Task<Message> {
        self.menu = None;
        let home = crate::home_dir();
        let pane_dir = self.pane_dir(pane);
        let folder = self
            .model
            .workspace_of_pane(pane)
            .and_then(|ws| self.model.workspace(ws)?.cwd.clone())
            .map(PathBuf::from)
            .filter(|dir| dir.is_dir())
            .or_else(|| crate::agent_setup::project_of(pane_dir.as_deref(), home.as_deref()))
            .or(pane_dir)
            .or(home)
            .map(|d| d.to_string_lossy().into_owned())
            .unwrap_or_default();
        let mut tasks = Vec::new();
        if self.model.pane(pane).is_some() {
            tasks.push(self.apply(Command::FocusPane(pane)));
        }
        tasks.push(self.apply(Command::OpenProcesses {
            folder,
            split: None,
        }));
        Task::batch(tasks)
    }

    /// Every processes tab, in any window.
    fn processes_tabs(&self) -> Vec<TabId> {
        self.model
            .all_workspaces()
            .iter()
            .flat_map(|ws| ws.layout.leaves())
            .filter_map(|pane| self.model.pane(pane))
            .flat_map(|pane| pane.tabs.iter().copied())
            .filter(|tab| {
                self.model
                    .tab(*tab)
                    .is_some_and(|t| t.kind == TabKind::Processes)
            })
            .collect()
    }

    /// The processes tabs on screen, in any window.
    pub(crate) fn shown_processes_tabs(&self) -> Vec<TabId> {
        self.processes_tabs()
            .into_iter()
            .filter(|tab| self.model.tab_visible(*tab))
            .collect()
    }

    /// A processes tab's folder; `None` for another kind of tab or one without a folder.
    fn processes_folder(&self, tab: TabId) -> Option<PathBuf> {
        self.model
            .tab(tab)
            .filter(|t| t.kind == TabKind::Processes)
            .and_then(|t| t.cwd.clone())
            .map(PathBuf::from)
    }

    /// Whether `id` is a process's session.
    pub(crate) fn is_process(id: SessionId) -> bool {
        (PROCESS_IDS..crate::update::tmux::PANE_IDS).contains(&id.0)
    }

    /// Makes a group for each folder that gained its first processes tab, reading its file and
    /// starting the processes marked to start, and ends the group (and its terminals) of each
    /// folder that lost its last. Waits for the session event channel: until it exists no
    /// terminal can start, and [`App::events_ready`] calls this again.
    pub(crate) fn processes_sync(&mut self) -> Task<Message> {
        let tabs = self.processes_tabs();
        self.process_tabs.retain(|tab, _| tabs.contains(tab));
        if self.events.is_none() {
            return Task::none();
        }
        let folders: BTreeSet<PathBuf> = tabs
            .iter()
            .filter_map(|tab| self.processes_folder(*tab))
            .collect();
        let gone: Vec<PathBuf> = self
            .processes
            .keys()
            .filter(|folder| !folders.contains(*folder))
            .cloned()
            .collect();
        for folder in gone {
            if let Some(group) = self.processes.remove(&folder) {
                for run in group.runs.values() {
                    self.end_session(run.session);
                }
            }
        }
        let mut tasks = Vec::new();
        for folder in folders {
            if self.processes.contains_key(&folder) {
                continue;
            }
            self.processes.insert(folder.clone(), Group::default());
            self.reload_processes(&folder);
            let starting: Vec<String> = self.processes[&folder]
                .list
                .iter()
                .filter(|p| p.start)
                .map(|p| p.name.clone())
                .collect();
            for name in starting {
                tasks.push(self.start_process(&folder, &name));
            }
        }
        Task::batch(tasks)
    }

    /// Reads `folder`'s file again. A changed list replaces the group's, and a process that's
    /// no longer in it is stopped. A missing file is an empty list.
    fn reload_processes(&mut self, folder: &Path) {
        let read = processes::read_text(folder);
        let Some(group) = self.processes.get_mut(folder) else {
            return;
        };
        let text = match read {
            Ok(text) => text,
            Err(err) => {
                group.error = Some(format!(
                    "Couldn't read {}: {err}",
                    processes::path(folder).display()
                ));
                return;
            }
        };
        if group.text == text {
            return;
        }
        match processes::parse(text.as_deref().unwrap_or_default()) {
            Ok(list) => {
                group.text = text;
                group.error = None;
                group.list = list;
                let gone: Vec<String> = group
                    .runs
                    .keys()
                    .filter(|name| !group.list.iter().any(|p| &p.name == *name))
                    .cloned()
                    .collect();
                let ended: Vec<SessionId> = gone
                    .iter()
                    .filter_map(|name| group.runs.remove(name))
                    .map(|run| run.session)
                    .collect();
                for id in ended {
                    self.end_session(id);
                }
            }
            Err(err) => {
                group.text = text;
                group.error = Some(format!("{}: {err}", processes::path(folder).display()));
            }
        }
    }

    /// Writes `folder`'s list to its file, noting what was written so the next read doesn't
    /// count it as an edit.
    fn save_processes(&mut self, folder: &Path) {
        let Some(group) = self.processes.get_mut(folder) else {
            return;
        };
        match processes::write(folder, &group.list) {
            Ok(text) => {
                group.text = Some(text);
                group.error = None;
            }
            Err(err) => {
                group.error = Some(format!(
                    "Couldn't save {}: {err}",
                    processes::path(folder).display()
                ));
            }
        }
    }

    /// Starts process `name` of `folder` in a new shell, ending the one it had: the shell
    /// starts off the UI thread (finished by [`App::session_started`], which types the command
    /// queued as typeahead), at the last terminal's size until its view reports its own.
    fn start_process(&mut self, folder: &Path, name: &str) -> Task<Message> {
        let Some(events) = self.events.clone() else {
            return Task::none();
        };
        let Some(process) = self
            .processes
            .get(folder)
            .and_then(|g| g.list.iter().find(|p| p.name == name))
            .cloned()
        else {
            return Task::none();
        };
        self.stop_process(folder, name);
        self.process_ids += 1;
        let id = SessionId(PROCESS_IDS + self.process_ids);
        let size = self.hidden_size.unwrap_or(GridSize {
            cols: FIRST_GRID.0,
            rows: FIRST_GRID.1,
            cell_width: self.metrics.cell_width.round() as u16,
            cell_height: self.metrics.cell_height.round() as u16,
        });
        // A folder that's gone would make the spawn fail; the tab's own folder is the next best.
        let cwd = Some(process.cwd(folder))
            .filter(|dir| dir.is_dir())
            .unwrap_or_else(|| folder.to_path_buf());
        let shell = &self.config.shell;
        let config = SessionConfig {
            source: Source::Local,
            program: shell.program.clone().filter(|p| !p.trim().is_empty()),
            args: shell.args.clone(),
            cwd: Some(cwd),
            size,
            scrollback: self.config.terminal.scrollback,
            env: self.process_env(folder),
            colors: Some(self.palette.default_colors()),
            cursor: crate::update::config::cursor_shape(self.config.terminal.cursor_style),
            triggers: self.triggers.watched(),
        };
        self.starting.insert(
            id,
            Starting {
                tab: None,
                spawned: size,
                size,
                restored: crate::session::SavedTab::default(),
            },
        );
        self.typeahead
            .insert(id, format!("{}\r", process.command).into_bytes());
        if let Some(group) = self.processes.get_mut(folder) {
            group.runs.insert(
                name.to_owned(),
                Run {
                    session: id,
                    state: RunState::Running,
                },
            );
        }
        Task::future(off_thread(move || {
            Session::spawn(config, move |event| {
                let _ = events.unbounded_send((id, event));
            })
        }))
        .map(move |result| Message::SessionStarted(id, Started::new(result)))
    }

    /// The environment of `folder`'s processes: the variables of the workspace its first tab
    /// is in, then the control socket's, so `macaroni-cli` works in them.
    fn process_env(&self, folder: &Path) -> Vec<(String, String)> {
        let mut env = self
            .processes_tabs()
            .into_iter()
            .find(|tab| self.processes_folder(*tab).as_deref() == Some(folder))
            .and_then(|tab| self.workspace_of_tab(tab))
            .and_then(|ws| self.model.workspace(ws))
            .map(|ws| ws.env.clone())
            .unwrap_or_default();
        if let Some(endpoint) = &self.ipc.endpoint {
            env.push((macaroni_ipc::SOCKET_ENV.to_owned(), endpoint.clone()));
        }
        env
    }

    /// Ends process `name`'s terminal, if it has one.
    fn stop_process(&mut self, folder: &Path, name: &str) {
        if let Some(run) = self
            .processes
            .get_mut(folder)
            .and_then(|g| g.runs.remove(name))
        {
            self.end_session(run.session);
        }
    }

    /// Drops a process's session, which kills its shell. One still starting is dropped when it
    /// comes up, since `session_started` finds nothing waiting for it.
    fn end_session(&mut self, id: SessionId) {
        self.running.remove(&id);
        self.starting.remove(&id);
        self.typeahead.remove(&id);
        self.triggers.forget(id);
    }

    /// The started process whose session is `id`.
    fn run_mut(&mut self, id: SessionId) -> Option<&mut Run> {
        self.processes
            .values_mut()
            .flat_map(|g| g.runs.values_mut())
            .find(|run| run.session == id)
    }

    /// A process's shell couldn't start: its tab says why.
    pub(crate) fn process_failed(&mut self, id: SessionId, error: String) {
        if let Some(run) = self.run_mut(id) {
            run.state = RunState::Failed(error);
        }
    }

    /// An event from a process's terminal other than new output: its command starting or
    /// finishing, its shell ending, or a clipboard write. Titles, folders and notifications
    /// have no tab of their own to go to.
    pub(crate) fn process_event(&mut self, id: SessionId, event: SessionEvent) -> Task<Message> {
        let state = match event {
            SessionEvent::CommandStarted(_) => RunState::Running,
            SessionEvent::CommandFinished { exit, .. } => RunState::Finished(exit),
            SessionEvent::Exited(_) => {
                self.triggers.forget(id);
                RunState::Ended
            }
            SessionEvent::ClipboardStore(text) => return iced::clipboard::write(text),
            _ => return Task::none(),
        };
        if let Some(run) = self.run_mut(id) {
            run.state = state;
        }
        Task::none()
    }

    /// A process's terminal was clicked while its tab wasn't focused: the processes tab showing
    /// it is selected.
    pub(crate) fn process_clicked(&mut self, id: SessionId) -> Task<Message> {
        let tab = self
            .shown_processes_tabs()
            .into_iter()
            .find(|tab| self.process_session(*tab) == Some(id));
        match tab {
            Some(tab) => self.apply(Command::SelectTab(tab)),
            None => Task::none(),
        }
    }

    /// The name of the process tab `tab` shows: its pick if that's still there, else the
    /// first.
    fn selected_process(&self, tab: TabId) -> Option<String> {
        let group = self.processes.get(&self.processes_folder(tab)?)?;
        let picked = self.process_tabs.get(&tab).and_then(|s| s.selected.clone());
        picked
            .filter(|name| group.list.iter().any(|p| &p.name == name))
            .or_else(|| group.list.first().map(|p| p.name.clone()))
    }

    /// The terminal processes tab `tab` shows, if its process was started and the form isn't
    /// over it: what gets the keyboard, copy and find.
    pub(crate) fn process_session(&self, tab: TabId) -> Option<SessionId> {
        if self
            .process_tabs
            .get(&tab)
            .is_some_and(|s| s.form.is_some())
        {
            return None;
        }
        let name = self.selected_process(tab)?;
        let group = self.processes.get(&self.processes_folder(tab)?)?;
        group.runs.get(&name).map(|run| run.session)
    }

    /// Reads the files of the processes tabs on screen again.
    pub(crate) fn processes_tick(&mut self) {
        let folders: BTreeSet<PathBuf> = self
            .shown_processes_tabs()
            .into_iter()
            .filter_map(|tab| self.processes_folder(tab))
            .collect();
        for folder in folders {
            self.reload_processes(&folder);
        }
    }

    /// Applies a processes tab's message.
    pub(crate) fn processes_update(
        &mut self,
        tab: TabId,
        message: ProcessMessage,
    ) -> Task<Message> {
        let Some(folder) = self.processes_folder(tab) else {
            return Task::none();
        };
        let state = self.process_tabs.entry(tab).or_default();
        match message {
            ProcessMessage::Select(name) => {
                state.selected = Some(name);
                state.form = None;
            }
            ProcessMessage::Start(name) => {
                state.selected = Some(name.clone());
                return self.start_process(&folder, &name);
            }
            ProcessMessage::Stop(name) => self.stop_process(&folder, &name),
            ProcessMessage::ToggleStart(name) => {
                if let Some(p) = self
                    .processes
                    .get_mut(&folder)
                    .and_then(|g| g.list.iter_mut().find(|p| p.name == name))
                {
                    p.start = !p.start;
                    self.save_processes(&folder);
                }
            }
            ProcessMessage::Add => {
                state.form = Some(Form::default());
                return iced::widget::operation::focus(NAME_INPUT);
            }
            ProcessMessage::Edit(name) => {
                let Some(p) = self
                    .processes
                    .get(&folder)
                    .and_then(|g| g.list.iter().find(|p| p.name == name))
                else {
                    return Task::none();
                };
                state.form = Some(Form {
                    editing: Some(p.name.clone()),
                    name: p.name.clone(),
                    command: p.command.clone(),
                    dir: p.dir.clone().unwrap_or_default(),
                    start: p.start,
                    error: None,
                });
                return iced::widget::operation::focus(NAME_INPUT);
            }
            ProcessMessage::Remove(name) => {
                self.stop_process(&folder, &name);
                if let Some(group) = self.processes.get_mut(&folder) {
                    group.list.retain(|p| p.name != name);
                }
                self.save_processes(&folder);
            }
            ProcessMessage::Name(value) => {
                if let Some(form) = &mut state.form {
                    form.name = value;
                }
            }
            ProcessMessage::CommandText(value) => {
                if let Some(form) = &mut state.form {
                    form.command = value;
                }
            }
            ProcessMessage::Dir(value) => {
                if let Some(form) = &mut state.form {
                    form.dir = value;
                }
            }
            ProcessMessage::FormStart => {
                if let Some(form) = &mut state.form {
                    form.start = !form.start;
                }
            }
            ProcessMessage::Save => return self.save_form(tab, &folder),
            ProcessMessage::Cancel => state.form = None,
            ProcessMessage::ToggleLayout => {
                self.processes_as_tabs = !self.processes_as_tabs;
                self.session_dirty = true;
            }
            ProcessMessage::OpenFile => {
                let path = processes::path(&folder);
                if !path.exists() {
                    self.save_processes(&folder);
                }
                crate::open_text_file(&path, None, None);
            }
            ProcessMessage::Reload => self.reload_processes(&folder),
            ProcessMessage::DismissError => {
                if let Some(group) = self.processes.get_mut(&folder) {
                    group.error = None;
                }
            }
        }
        Task::none()
    }

    /// Saves the form of tab `tab`: a new process is added to the file and started; an edited
    /// one is changed in place (a running one keeps running as it was until started again).
    fn save_form(&mut self, tab: TabId, folder: &Path) -> Task<Message> {
        let Some(form) = self.process_tabs.get(&tab).and_then(|s| s.form.clone()) else {
            return Task::none();
        };
        let Some(group) = self.processes.get_mut(folder) else {
            return Task::none();
        };
        let name = form.name.trim().to_owned();
        let command = form.command.trim().to_owned();
        let taken = group
            .list
            .iter()
            .any(|p| p.name == name && form.editing.as_ref() != Some(&p.name));
        let error = if name.is_empty() {
            Some("Give it a name.")
        } else if command.is_empty() {
            Some("Give it a command to run.")
        } else if taken {
            Some("Another process has that name.")
        } else {
            None
        };
        if let Some(error) = error {
            if let Some(form) = self
                .process_tabs
                .get_mut(&tab)
                .and_then(|s| s.form.as_mut())
            {
                form.error = Some(error.to_owned());
            }
            return Task::none();
        }
        let process = Process {
            name: name.clone(),
            command,
            dir: Some(form.dir.trim().to_owned()).filter(|d| !d.is_empty()),
            start: form.start,
        };
        let added = match &form.editing {
            Some(old) => {
                if let Some(at) = group.list.iter().position(|p| &p.name == old) {
                    group.list[at] = process;
                }
                if let Some(run) = group.runs.remove(old) {
                    group.runs.insert(name.clone(), run);
                }
                false
            }
            None => {
                group.list.push(process);
                true
            }
        };
        self.save_processes(folder);
        if let Some(state) = self.process_tabs.get_mut(&tab) {
            state.form = None;
            state.selected = Some(name.clone());
        }
        if added {
            self.start_process(folder, &name)
        } else {
            Task::none()
        }
    }

    /// A processes tab's content: the bar, then the processes as a list beside the shown one,
    /// or as tabs above it. `focused` when its pane has the focus.
    pub(crate) fn processes_body(
        &self,
        tab: TabId,
        focused: bool,
        width: f32,
    ) -> Element<'_, Message> {
        let c = self.chrome;
        let Some(folder) = self.processes_folder(tab) else {
            return centered(c, "This processes tab has no folder.");
        };
        let Some(group) = self.processes.get(&folder) else {
            return centered(c, "Starting...");
        };
        let selected = self.selected_process(tab);
        let mut body = column![self.processes_bar(tab, &folder), separator(c)];
        if let Some(error) = &group.error {
            body = body.push(error_banner(
                c,
                error,
                Message::Processes(tab, ProcessMessage::DismissError),
            ));
        }
        let detail = self.process_detail(tab, &folder, group, selected.as_deref(), focused);
        let main: Element<'_, Message> = if self.processes_as_tabs {
            column![
                self.process_strip(tab, group, selected.as_deref()),
                separator(c),
                detail
            ]
            .into()
        } else {
            let rule =
                container(Space::new().width(1).height(Fill)).style(move |_| container::Style {
                    background: Some(c.separator.into()),
                    ..container::Style::default()
                });
            row![
                container(self.process_list(tab, group, selected.as_deref()))
                    .width((width * LIST_SHARE).clamp(LIST_MIN, LIST_MAX)),
                rule,
                detail,
            ]
            .into()
        };
        body.push(container(main).height(Fill)).into()
    }

    /// The top bar: what the tab is, its folder, and its buttons.
    fn processes_bar(&self, tab: TabId, folder: &Path) -> Element<'_, Message> {
        let c = self.chrome;
        let send = move |m: ProcessMessage| Some(Message::Processes(tab, m));
        let (layout_icon, layout_name) = if self.processes_as_tabs {
            (Icon::PanelLeft, "Show as a list")
        } else {
            (Icon::PanelTop, "Show as tabs")
        };
        container(
            row![
                icon(Icon::Activity, 16.0, c.label),
                column![
                    one_line("Processes", TEXT_SIZE, c.text),
                    one_line(short_path(folder), SMALL_SIZE, c.muted),
                ]
                .spacing(1)
                .width(Fill),
                tooltip_button(c, Icon::Plus, "Add a process", send(ProcessMessage::Add)),
                tooltip_button(
                    c,
                    layout_icon,
                    layout_name,
                    send(ProcessMessage::ToggleLayout)
                ),
                tooltip_button(
                    c,
                    Icon::FileText,
                    "Open .macaroni/processes.toml",
                    send(ProcessMessage::OpenFile),
                ),
                tooltip_button(
                    c,
                    Icon::Reload,
                    "Read the file again",
                    send(ProcessMessage::Reload)
                ),
            ]
            .spacing(4)
            .align_y(alignment::Vertical::Center),
        )
        .height(BAR_HEIGHT)
        .padding([0, 12])
        .align_y(alignment::Vertical::Center)
        .into()
    }

    /// The processes as a list: each one's state, name and command.
    fn process_list<'a>(
        &self,
        tab: TabId,
        group: &'a Group,
        selected: Option<&str>,
    ) -> Element<'a, Message> {
        let c = self.chrome;
        let mut list = column![].spacing(1).padding([4, 6]);
        for p in &group.list {
            let on = selected == Some(p.name.as_str());
            let (color, _) = self.run_state(group.runs.get(&p.name));
            let content = row![
                dot(color),
                column![
                    one_line(p.name.as_str(), TEXT_SIZE, c.text),
                    one_line(p.command.as_str(), SMALL_SIZE, c.muted),
                ]
                .spacing(1)
                .width(Fill)
                .clip(true),
            ]
            .spacing(8)
            // The button's fixed height would otherwise leave the row at its top.
            .height(Fill)
            .align_y(alignment::Vertical::Center);
            list = list.push(
                button(content)
                    .on_press(Message::Processes(
                        tab,
                        ProcessMessage::Select(p.name.clone()),
                    ))
                    .width(Fill)
                    .height(ROW_HEIGHT)
                    .padding([0, 8])
                    .style(move |_, s| flat_button(c, s, on.then_some(c.raised))),
            );
        }
        thin_scroll(c, list).height(Fill).into()
    }

    /// The processes as tabs along the top: each one's state and name.
    fn process_strip<'a>(
        &self,
        tab: TabId,
        group: &'a Group,
        selected: Option<&str>,
    ) -> Element<'a, Message> {
        let c = self.chrome;
        let mut strip = row![].spacing(2).align_y(alignment::Vertical::Center);
        for p in &group.list {
            let on = selected == Some(p.name.as_str());
            let (color, _) = self.run_state(group.runs.get(&p.name));
            strip = strip.push(
                button(
                    row![
                        dot(color),
                        one_line(
                            p.name.as_str(),
                            TEXT_SIZE,
                            if on { c.text } else { c.label }
                        )
                    ]
                    .spacing(7)
                    .align_y(alignment::Vertical::Center),
                )
                .on_press(Message::Processes(
                    tab,
                    ProcessMessage::Select(p.name.clone()),
                ))
                .padding([5, 10])
                .style(move |_, s| flat_button(c, s, on.then_some(c.raised))),
            );
        }
        container(
            iced::widget::scrollable(strip)
                .direction(iced::widget::scrollable::Direction::Horizontal(
                    super::widgets::thin_scrollbar(),
                ))
                .style(move |theme, status| super::widgets::thin_scroll_style(c, theme, status))
                .width(Fill),
        )
        .padding([4, 8])
        .into()
    }

    /// The shown process: its bar, then its terminal, or what to do when it has none. The form
    /// takes its place while open, and with no processes, a note on adding one.
    fn process_detail<'a>(
        &'a self,
        tab: TabId,
        folder: &Path,
        group: &'a Group,
        selected: Option<&str>,
        focused: bool,
    ) -> Element<'a, Message> {
        let c = self.chrome;
        let send = move |m: ProcessMessage| Message::Processes(tab, m);
        if let Some(form) = self.process_tabs.get(&tab).and_then(|s| s.form.as_ref()) {
            return self.process_form(tab, folder, form);
        }
        let Some(process) = selected.and_then(|name| group.list.iter().find(|p| p.name == name))
        else {
            return container(
                column![
                    text("No processes yet. Add the commands you keep running here, like a dev server or a test watcher.")
                        .size(TEXT_SIZE)
                        .color(c.muted)
                        .align_x(alignment::Horizontal::Center),
                    small_button(c, "Add a process", false, Some(send(ProcessMessage::Add))),
                ]
                .spacing(12)
                .align_x(alignment::Horizontal::Center),
            )
            .padding(16)
            .center(Fill)
            .into();
        };
        let name = process.name.clone();
        let run = group.runs.get(&name);
        let (color, state) = self.run_state(run);
        let (check, check_color) = if process.start {
            (Icon::Checked, c.text)
        } else {
            (Icon::Unchecked, c.label)
        };
        let start_switch = button(
            row![
                icon(check, CHECK_SIZE, check_color),
                one_line("Start on open", SMALL_SIZE, c.label)
            ]
            .spacing(6)
            .align_y(alignment::Vertical::Center),
        )
        .on_press(send(ProcessMessage::ToggleStart(name.clone())))
        .padding([4, 8])
        .style(move |_, s| flat_button(c, s, None));
        let mut buttons = row![start_switch]
            .spacing(2)
            .align_y(alignment::Vertical::Center);
        let live = matches!(
            run.map(|r| &r.state),
            Some(RunState::Running | RunState::Finished(_))
        );
        buttons = buttons.push(if live {
            tooltip_button(
                c,
                Icon::Reload,
                "Restart",
                Some(send(ProcessMessage::Start(name.clone()))),
            )
        } else {
            tooltip_button(
                c,
                Icon::Play,
                "Start",
                Some(send(ProcessMessage::Start(name.clone()))),
            )
        });
        buttons = buttons
            .push(tooltip_button(
                c,
                Icon::Stop,
                "Stop",
                run.map(|_| send(ProcessMessage::Stop(name.clone()))),
            ))
            .push(tooltip_button(
                c,
                Icon::Pencil,
                "Edit",
                Some(send(ProcessMessage::Edit(name.clone()))),
            ))
            .push(tooltip_button(
                c,
                Icon::Trash,
                "Remove",
                Some(send(ProcessMessage::Remove(name.clone()))),
            ));
        let where_ = match process.dir.as_deref().filter(|d| !d.trim().is_empty()) {
            Some(dir) => format!("{} \u{b7} in {dir}", process.command),
            None => process.command.clone(),
        };
        let bar = container(
            row![
                dot(color),
                column![
                    row![
                        one_line(process.name.as_str(), TEXT_SIZE, c.text),
                        one_line(state, SMALL_SIZE, c.muted),
                    ]
                    .spacing(8)
                    .align_y(alignment::Vertical::Center),
                    one_line(where_, SMALL_SIZE, c.muted),
                ]
                .spacing(1)
                .width(Fill)
                .clip(true),
                buttons,
            ]
            .spacing(8)
            .align_y(alignment::Vertical::Center),
        )
        .padding([6, 12]);
        let screen: Element<'a, Message> = match run {
            Some(Run {
                state: RunState::Failed(error),
                ..
            }) => centered(c, &format!("The shell couldn't start: {error}")),
            Some(run) => {
                let snapshot = self
                    .running
                    .get(&run.session)
                    .map_or(&self.empty, |r| &r.snapshot);
                self.terminal_view(run.session, snapshot, focused, c.s.panes.terminal_padding)
            }
            None => container(
                column![
                    text("Not running.").size(TEXT_SIZE).color(c.muted),
                    small_button(
                        c,
                        "Start",
                        false,
                        Some(send(ProcessMessage::Start(name.clone())))
                    ),
                ]
                .spacing(12)
                .align_x(alignment::Horizontal::Center),
            )
            .center(Fill)
            .into(),
        };
        column![bar, separator(c), container(screen).height(Fill)]
            .width(Fill)
            .into()
    }

    /// The add or edit form.
    fn process_form<'a>(&self, tab: TabId, folder: &Path, form: &'a Form) -> Element<'a, Message> {
        let c = self.chrome;
        let send = move |m: ProcessMessage| Message::Processes(tab, m);
        let field = |placeholder: &str, value: &str, on: fn(String) -> ProcessMessage| {
            text_input(placeholder, value)
                .on_input(move |v| Message::Processes(tab, on(v)))
                .on_submit(send(ProcessMessage::Save))
                .size(TEXT_SIZE)
                .padding([7, 10])
                .style(move |_, status| input_style(c, status))
        };
        let label = |words: String| one_line(words, TEXT_SIZE, c.text);
        let (check, check_color) = if form.start {
            (Icon::Checked, c.text)
        } else {
            (Icon::Unchecked, c.label)
        };
        let title = match &form.editing {
            Some(name) => format!("Edit {name}"),
            None => "Add a process".to_owned(),
        };
        let mut content = column![
            one_line(title, TEXT_SIZE + 1.5, c.text),
            label("Name".to_owned()),
            field("e.g. web", &form.name, ProcessMessage::Name).id(NAME_INPUT),
            label("Command".to_owned()),
            field(
                "e.g. npm run dev",
                &form.command,
                ProcessMessage::CommandText
            ),
            label(format!("Folder, in {}", short_path(folder))),
            field(
                "Blank for the folder itself",
                &form.dir,
                ProcessMessage::Dir
            ),
            button(
                row![
                    icon(check, CHECK_SIZE, check_color),
                    one_line("Start when this tab opens", TEXT_SIZE, c.text)
                ]
                .spacing(8)
                .align_y(alignment::Vertical::Center),
            )
            .on_press(send(ProcessMessage::FormStart))
            .padding([4, 0])
            .style(move |_, s| {
                let mut style = flat_button(c, s, None);
                style.background = None;
                style
            }),
        ]
        .spacing(8);
        if let Some(error) = &form.error {
            content = content.push(text(error.as_str()).size(SMALL_SIZE).color(c.danger));
        }
        content = content.push(
            row![
                Space::new().width(Fill),
                small_button(c, "Cancel", false, Some(send(ProcessMessage::Cancel))),
                small_button(
                    c,
                    if form.editing.is_some() {
                        "Save"
                    } else {
                        "Add and start"
                    },
                    false,
                    Some(send(ProcessMessage::Save))
                ),
            ]
            .spacing(8),
        );
        thin_scroll(
            c,
            container(content.max_width(FORM_WIDTH))
                .padding(20)
                .width(Fill)
                .align_x(alignment::Horizontal::Center),
        )
        .height(Fill)
        .into()
    }

    /// A process's dot color and what it's doing, from its run (`None`: never started, or
    /// stopped).
    fn run_state(&self, run: Option<&Run>) -> (Color, String) {
        let c = self.chrome;
        let green = rgb(self.palette.ansi[2]);
        let red = rgb(self.palette.ansi[1]);
        match run.map(|r| &r.state) {
            None => (c.faint, "Stopped".to_owned()),
            Some(RunState::Running) => (green, "Running".to_owned()),
            Some(RunState::Finished(Some(0) | None)) => (c.muted, "Finished".to_owned()),
            Some(RunState::Finished(Some(code))) => (red, format!("Exited with {code}")),
            Some(RunState::Ended) => (c.faint, "Shell ended".to_owned()),
            Some(RunState::Failed(_)) => (red, "Couldn't start".to_owned()),
        }
    }
}

/// A round dot in `color`, for a process's state.
fn dot<'a>(color: Color) -> Element<'a, Message> {
    container(Space::new().width(DOT).height(DOT))
        .style(move |_| container::Style {
            background: Some(color.into()),
            border: iced::Border::default().rounded(DOT / 2.0),
            ..container::Style::default()
        })
        .into()
}

/// A palette color as iced's.
fn rgb(c: macaroni_term::Rgb) -> Color {
    Color::from_rgb8(c.r, c.g, c.b)
}
