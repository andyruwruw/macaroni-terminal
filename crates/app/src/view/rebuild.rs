//! "Rebuild from source": the status at the foot of the sidebar and the restart dialog.
//!
//! The `rebuild_from_source` action (in the command palette only for builds that know their
//! checkout, [`rebuild::source`]) starts a build in the background ([`rebuild::build`]) and
//! the sidebar says so. Nothing else changes while it runs. When it's done the status offers
//! Restart, or after a failure the build's log (in a file tab). Restart, or the action again,
//! asks first, listing the terminals still running a command, since a restart stops them
//! (agents resume; plain commands don't). Confirming hands over to [`rebuild::install`] and
//! quits as the last window's close button would, saving the session the new build restores.
//!
//! In dev mode (`[developer] dev_mode`, on by default in local builds, [`rebuild::local_build`])
//! the custom title bar also has a button for it, left of the settings gear. It sends the same
//! action, and is dimmed and does nothing while a build runs or when the build doesn't know its
//! checkout.

use iced::widget::{Space, button, column, container, mouse_area, opaque, row, text, tooltip};
use iced::{Border, Color, Element, Fill, Task, alignment};
use macaroni_core::TabKind;

use super::sidebar::name_tip;
use super::title_bar::caption_button;
use super::widgets::{flat_button, one_line, shadow};
use crate::icons::{Icon, icon};
use crate::theme::Chrome;
use crate::{App, Message, glass, rebuild};

/// The dialog's width when the window has room.
const DIALOG_WIDTH: f32 = 440.0;

/// The least room the dialog leaves around it, across both sides together.
const DIALOG_MARGIN: f32 = 48.0;

/// Corner radius of the dialog.
const RADIUS: f32 = 12.0;

/// The dialog's title size.
const TITLE_SIZE: f32 = 16.0;

/// Everything else's text size, the sidebar status's too.
const TEXT_SIZE: f32 = 12.5;

/// The sidebar status's icon size.
const STATUS_ICON_SIZE: f32 = 14.0;

/// The title bar button's glyph size at the default caption icon size, near the gear's.
const BUTTON_GLYPH: f32 = 14.0;

/// How long the pointer rests on the title bar button before its tip shows.
const TIP_DELAY: std::time::Duration = std::time::Duration::from_millis(500);

/// The most running commands the dialog lists; the rest are counted.
const MAX_LISTED: usize = 8;

/// Where a rebuild is, kept in `App.rebuild`.
#[derive(Debug, Default)]
pub struct Rebuild {
    /// The build's progress.
    stage: Stage,
    /// The restart dialog is open.
    confirm: bool,
}

/// A rebuild's progress.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
enum Stage {
    /// Nothing built or building.
    #[default]
    Idle,
    /// `cargo xtask rebuild --build-only` is running.
    Building,
    /// The bundle is built; restarting installs it.
    Ready,
    /// The build, or starting the install, failed, and why.
    Failed(String),
}

/// What the status, the dialog and the action send, wrapped in [`Message::Rebuild`].
#[derive(Debug, Clone)]
pub enum RebuildMessage {
    /// The `rebuild_from_source` action: start a build, or once one is ready, ask to restart.
    Action,
    /// The build finished.
    Built(Result<(), String>),
    /// Open the restart dialog.
    AskRestart,
    /// Close the restart dialog.
    Cancel,
    /// Install the build and restart.
    Restart,
    /// Open the build's log in a file tab.
    ShowLog,
    /// Hide a failure.
    Dismiss,
}

impl Rebuild {
    /// Whether the restart dialog is open.
    pub fn confirming(&self) -> bool {
        self.confirm
    }

    /// Closes the restart dialog; whether it was open.
    pub fn dismiss(&mut self) -> bool {
        std::mem::take(&mut self.confirm)
    }
}

impl App {
    /// Applies a rebuild message.
    pub(crate) fn rebuild_update(&mut self, message: RebuildMessage) -> Task<Message> {
        let state = &mut self.rebuild;
        match message {
            RebuildMessage::Action => match state.stage {
                Stage::Building => {}
                Stage::Ready => return self.rebuild_update(RebuildMessage::AskRestart),
                Stage::Idle | Stage::Failed(_) => {
                    if rebuild::source().is_none() {
                        return Task::none();
                    }
                    state.stage = Stage::Building;
                    return Task::future(crate::vscode::off_thread(rebuild::build))
                        .map(|built| Message::Rebuild(RebuildMessage::Built(built)));
                }
            },
            RebuildMessage::Built(Ok(())) => state.stage = Stage::Ready,
            RebuildMessage::Built(Err(error)) => state.stage = Stage::Failed(error),
            RebuildMessage::AskRestart => {
                if state.stage == Stage::Ready {
                    self.menu = None;
                    self.command_palette = None;
                    state.confirm = true;
                }
            }
            RebuildMessage::Cancel => state.confirm = false,
            RebuildMessage::Restart => {
                state.confirm = false;
                if let Err(error) = rebuild::install() {
                    state.stage = Stage::Failed(error);
                    return Task::none();
                }
                // As the last window's close button: every window is saved, then the app quits
                // and the install it just started takes over.
                return self.save_and_exit();
            }
            RebuildMessage::ShowLog => {
                let pane = self.model.active_workspace().focused;
                return self.open_file_tab(pane, rebuild::log_path());
            }
            RebuildMessage::Dismiss => state.stage = Stage::Idle,
        }
        Task::none()
    }

    /// Every terminal running a command, as its workspace, the command and whether it's an
    /// agent that a restart resumes.
    fn running_commands(&self) -> Vec<(String, String, bool)> {
        let mut found = Vec::new();
        for ws in self.model.all_workspaces() {
            for pane in ws.layout.leaves() {
                let Some(pane) = self.model.pane(pane) else {
                    continue;
                };
                for &id in &pane.tabs {
                    let Some(tab) = self.model.tab(id) else {
                        continue;
                    };
                    let TabKind::Terminal(session) = tab.kind else {
                        continue;
                    };
                    if let Some(command) =
                        self.running.get(&session).and_then(|r| r.command.clone())
                    {
                        let resumes = tab.agent.as_ref().is_some_and(|a| a.session_id.is_some());
                        found.push((ws.name.clone(), command, resumes));
                    }
                }
            }
        }
        found
    }

    /// Whether dev mode is on: as `[developer] dev_mode` says, else in local builds.
    pub(crate) fn dev_mode(&self) -> bool {
        self.config.developer.dev_mode(rebuild::local_build())
    }

    /// Dev mode's title bar button, with a tip saying what it does; nothing outside dev mode.
    pub(super) fn rebuild_button(&self) -> Option<Element<'_, Message>> {
        if !self.dev_mode() {
            return None;
        }
        let c = self.chrome;
        let action = Some(Message::Rebuild(RebuildMessage::Action));
        let (glyph, message, tip) = match (rebuild::source(), &self.rebuild.stage) {
            (None, _) => (
                Icon::Wrench,
                None,
                "Rebuild from source: this build doesn't know where its source is".to_owned(),
            ),
            (Some(_), Stage::Building) => {
                (Icon::Wrench, None, "Building macaroni\u{2026}".to_owned())
            }
            (Some(_), Stage::Ready) => (
                Icon::Reload,
                action,
                "Restart into the new build".to_owned(),
            ),
            (Some(source), Stage::Idle | Stage::Failed(_)) => (
                Icon::Wrench,
                action,
                format!("Rebuild from {}", source.display()),
            ),
        };
        Some(
            tooltip(
                caption_button(c, glyph, BUTTON_GLYPH, message, Some(c.hover)),
                name_tip(c, tip),
                tooltip::Position::Bottom,
            )
            .delay(TIP_DELAY)
            .into(),
        )
    }

    /// The rebuild's status for the foot of the sidebar; nothing while idle.
    pub(super) fn rebuild_status(&self) -> Option<Element<'_, Message>> {
        let c = self.chrome;
        let send = Message::Rebuild;
        let (glyph, label, color, actions): (Icon, String, Color, Vec<Element<'_, Message>>) =
            match &self.rebuild.stage {
                Stage::Idle => return None,
                Stage::Building => (
                    Icon::Wrench,
                    "Building macaroni\u{2026}".to_owned(),
                    c.muted,
                    Vec::new(),
                ),
                Stage::Ready => (
                    Icon::Reload,
                    "Update ready".to_owned(),
                    c.text,
                    vec![small(c, "Restart", send(RebuildMessage::AskRestart))],
                ),
                Stage::Failed(_) => (
                    Icon::Ban,
                    "Build failed".to_owned(),
                    c.danger,
                    vec![
                        small(c, "Log", send(RebuildMessage::ShowLog)),
                        button(icon(Icon::Close, 10.0, c.muted))
                            .on_press(send(RebuildMessage::Dismiss))
                            .style(move |_, status| flat_button(c, status, None))
                            .padding(5)
                            .into(),
                    ],
                ),
            };
        let mut line = row![
            icon(glyph, STATUS_ICON_SIZE, color),
            one_line(label, TEXT_SIZE, color).width(Fill),
        ]
        .spacing(8)
        .align_y(alignment::Vertical::Center);
        for action in actions {
            line = line.push(action);
        }
        Some(
            container(line)
                .padding([6.0, c.s.sidebar.padding + 8.0])
                .width(Fill)
                .into(),
        )
    }

    /// The restart dialog over a dimmed app, or nothing while it's closed.
    pub(crate) fn rebuild_dialog_view(&self) -> Option<Element<'_, Message>> {
        if !self.rebuild.confirm {
            return None;
        }
        let c = self.chrome;
        let send = Message::Rebuild;
        let mut content = column![
            row![
                one_line("Restart macaroni?", TITLE_SIZE, c.text),
                Space::new().width(Fill),
                button(icon(Icon::Close, 14.0, c.muted))
                    .on_press(send(RebuildMessage::Cancel))
                    .style(move |_, status| flat_button(c, status, None))
                    .padding(5),
            ]
            .align_y(alignment::Vertical::Center),
            text("The new build is installed and macaroni starts again with your workspaces and tabs.")
                .size(TEXT_SIZE)
                .color(c.muted),
        ]
        .spacing(12);
        let running = self.running_commands();
        if !running.is_empty() {
            let mut list = column![
                text("These are still running and will be stopped:")
                    .size(TEXT_SIZE)
                    .color(c.text)
            ]
            .spacing(4);
            for (workspace, command, resumes) in running.iter().take(MAX_LISTED) {
                let note = if *resumes { " (resumes after)" } else { "" };
                list = list.push(
                    one_line(format!("{workspace}: {command}{note}"), TEXT_SIZE, c.muted)
                        .width(Fill),
                );
            }
            if running.len() > MAX_LISTED {
                let more = running.len() - MAX_LISTED;
                list = list.push(one_line(format!("and {more} more"), TEXT_SIZE, c.muted));
            }
            content = content.push(list);
        }
        content = content.push(
            row![
                Space::new().width(Fill),
                action(c, "Cancel", RebuildMessage::Cancel, false),
                action(c, "Restart", RebuildMessage::Restart, true),
            ]
            .spacing(8),
        );
        let card = container(content)
            .padding(20)
            .width((self.window_size().width - DIALOG_MARGIN).clamp(280.0, DIALOG_WIDTH))
            .style(move |_| container::Style {
                background: Some(
                    if c.glass.is_some() {
                        c.popup
                    } else {
                        c.background
                    }
                    .into(),
                ),
                border: Border {
                    color: if c.glass.is_some() {
                        Color::TRANSPARENT
                    } else {
                        c.item_edge
                    },
                    width: 1.0,
                    radius: RADIUS.into(),
                },
                shadow: shadow(c.menu_shadow, 12.0, 40.0),
                ..container::Style::default()
            });
        let backdrop = mouse_area(
            container(opaque(glass::sheet(c, card, RADIUS, 1.0)))
                .center(Fill)
                .style(move |_| container::Style {
                    background: Some(c.overlay.into()),
                    ..container::Style::default()
                }),
        )
        .on_press(send(RebuildMessage::Cancel));
        Some(backdrop.into())
    }
}

/// A small text button in the sidebar status.
fn small<'a>(c: Chrome, label: &'a str, message: Message) -> Element<'a, Message> {
    button(one_line(label, TEXT_SIZE, c.text))
        .on_press(message)
        .padding([3, 10])
        .style(move |_, status| {
            let mut style = flat_button(c, status, Some(c.raised));
            style.border = Border {
                color: c.separator,
                width: 1.0,
                radius: c.s.controls.radius.into(),
            };
            style
        })
        .into()
}

/// A dialog button with an outline; `primary` is raised, the others sunken.
fn action<'a>(
    c: Chrome,
    label: &'a str,
    message: RebuildMessage,
    primary: bool,
) -> Element<'a, Message> {
    button(one_line(label, TEXT_SIZE, c.text))
        .on_press(Message::Rebuild(message))
        .padding([6, 14])
        .style(move |_, status| {
            let mut style = flat_button(c, status, Some(if primary { c.raised } else { c.sunken }));
            style.border = Border {
                color: c.separator,
                width: 1.0,
                radius: c.s.controls.radius.into(),
            };
            style
        })
        .into()
}
