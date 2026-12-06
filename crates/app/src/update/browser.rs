//! Browser tabs: placing their windows over their panes, their events, and the address bar.
//!
//! A browser page is a native child view laid over its pane, not something iced draws.
//! So after every update [`App::sync_browsers`] moves each window to its pane's last reported
//! bounds ([`Message::BrowserBounds`]) or hides it, starts the ones shown for the first time,
//! and moves keyboard focus between macaroni and the page as the focused tab changes. Events
//! from the page arrive as [`Message::Browser`]. See `references/browser.md`.

use iced::{Rectangle, Task};
use macaroni_config::OpenLinks;
use macaroni_core::{BrowserId, Command, Direction, TabId, TabKind};

use crate::browser::{self, BrowserMessage};
use crate::message::{Message, Nav};
use crate::{App, open_url};

impl App {
    /// Moves every browser over its pane or hides it, starts browsers shown for the first time,
    /// and moves keyboard focus into a page when its tab becomes the focused one.
    ///
    /// Side effects: moves, shows, hides and focuses native windows, and may start a web engine.
    pub(crate) fn sync_browsers(&mut self) {
        self.place_browsers();
        self.follow_focused_tab();
    }

    /// Puts each browser over its pane in its tab's window, or hides it while its tab is off
    /// screen or covered. A page whose tab moved to another window moves with it (or, where it
    /// can't be moved, opens again there). A browser whose start failed isn't retried; one in
    /// a window whose native handle isn't known yet waits.
    fn place_browsers(&mut self) {
        let ids: Vec<BrowserId> = self.browsers.keys().copied().collect();
        let menu = self.menu_bounds();
        let dragging = self
            .item_drag
            .is_some_and(|d| d.dragging && d.tab().is_some());
        let focused_window = self.model.focused_window();
        let ui = self.ui_scale();
        for id in ids {
            let tab = self.browser_tab(id);
            let window = tab.and_then(|t| self.model.window_of_tab(t));
            let Some(win) = window
                .and_then(|w| self.os_window(w))
                .and_then(|w| self.wins.get(&w))
                .copied()
            else {
                continue;
            };
            let Some(parent) = win.parent else {
                continue;
            };
            // A file tab's page shows only while the tab shows it (not its source).
            let visible = tab.is_some_and(|tab| {
                self.model.tab_visible(tab)
                    && (self.browsers[&id].file.is_none() || self.tab_page_shown(tab) == Some(id))
            });
            // Menus and dialogs only open in the focused window.
            let here = window == Some(focused_window);
            if let Some(panel) = self.browsers.get_mut(&id)
                && panel.parent.is_some_and(|p| p != parent)
                && let Some(b) = &panel.browser
            {
                if !b.reparent(parent) {
                    // Opens again in the new window, at its tab's address.
                    panel.browser = None;
                }
                // The bounds stay: the new window's view may well have reported them already
                // (its handle arrives after it first draws), and it only reports changes.
                panel.parent = Some(parent);
            }
            let panel = &self.browsers[&id];
            // Nothing iced draws can cover a page, so pages under the menu or the settings
            // dialog step aside.
            // A dragged tab's drop markers would be hidden under pages too.
            // A drag can end over any window, so its pages all step aside.
            let covered = |b: &Rectangle| {
                dragging
                    || here && self.settings.is_some()
                    || here
                        && (self.icon_picker.is_some()
                            || self.folder_dialog.is_some()
                            || self.command_palette.is_some()
                            || self.worktree_dialog.is_some()
                            || self.rebuild.confirming()
                            || self.dashboard
                            || self.pane_letters
                            || self.env_dialog.is_some()
                            || menu.iter().any(|m| m.intersects(b)))
            };
            let want = panel
                .bounds
                .filter(|b| visible && !covered(b))
                .map(|b| browser::physical(b, win.scale * ui));
            // A page hidden while it holds the keyboard hands it back first: WebView2 takes
            // focus back into a page hidden with it, and the page would pull its tab forward.
            if want.is_none() && self.page_focus == Some(id) {
                self.blur_page();
            }
            let panel = &self.browsers[&id];
            if panel.browser.is_none() && panel.error.is_none() && want.is_some() {
                self.start_browser(id, parent, want);
                if let Some(panel) = self.browsers.get_mut(&id) {
                    panel.parent = Some(parent);
                }
            } else if let Some(b) = &panel.browser {
                b.place(want);
            }
        }
    }

    /// When the focused tab changes, gives the keyboard to its page, or back to macaroni. Only
    /// on a change: clicking into macaroni's UI while a browser tab stays focused is handled by
    /// [`App::reclaim_focus`], and a page not yet started takes focus in `start_browser`.
    fn follow_focused_tab(&mut self) {
        let focused = self.model.focused_tab();
        let (focused_id, focused_kind) = (focused.id, focused.kind.clone());
        if self.last_focused_tab == Some(focused_id) {
            return;
        }
        self.last_focused_tab = Some(focused_id);
        match focused_kind {
            TabKind::Browser(id) => {
                if let Some(b) = self.browsers.get(&id).and_then(|p| p.browser.as_ref()) {
                    b.focus();
                    self.page_focus = Some(id);
                }
            }
            TabKind::Terminal(_)
            | TabKind::Git
            | TabKind::Tmux
            | TabKind::AgentSetup
            | TabKind::File
            | TabKind::Processes => self.blur_page(),
        }
    }

    /// Gives the keyboard back to macaroni from the page that has it, if any.
    pub(crate) fn blur_page(&mut self) {
        if let Some(id) = self.page_focus.take()
            && let Some(b) = self.browsers.get(&id).and_then(|p| p.browser.as_ref())
        {
            b.blur();
        }
    }

    /// Opens the browser window for a panel, at its tab's address (or the home page), with the
    /// configured engine. If the engine can't start, the panel keeps the error and shows it
    /// instead. Does nothing until the browser event channel exists.
    fn start_browser(
        &mut self,
        id: BrowserId,
        parent: isize,
        bounds: Option<macaroni_browser::Bounds>,
    ) {
        let Some(events) = self.browser_events.clone() else {
            return;
        };
        let file_page = self.browsers.get(&id).is_some_and(|p| p.file.is_some());
        let url = if file_page {
            let Some(server) = crate::preview::server::running() else {
                return;
            };
            server.connect(events.clone());
            server.url(id)
        } else {
            self.model
                .tab_for_browser(id)
                .and_then(|t| self.model.tab(t)?.url.clone())
                .filter(|u| !u.is_empty())
                .unwrap_or_else(|| self.config.browser.home.clone())
        };
        // A VS Code tab (restored, say) waits for its server, which starts now if it isn't
        // running; `place_browsers` tries again on the next update. One that failed to start
        // loads anyway and shows the browser's error.
        let web = &mut self.vscode_web;
        if web.owns(&url) && !web.ready && web.error.is_none() {
            web.ensure_started();
            if web.server.is_some() {
                return;
            }
        }
        let Some(panel) = self.browsers.get_mut(&id) else {
            return;
        };
        let keys = events.clone();
        let opened = macaroni_browser::Browser::open(
            browser::engine(self.config.browser.engine),
            &browser::data_dir(),
            &crate::chromium::dir(),
            parent,
            &url,
            bounds,
            move |event| {
                let _ = events.unbounded_send((id, BrowserMessage::Event(event)));
            },
            browser::shortcuts(self.shared_keymap.clone(), move |action| {
                let _ = keys.unbounded_send((id, BrowserMessage::Action(action)));
            }),
        );
        let browser = match opened {
            Ok(b) => panel.browser.insert(b),
            Err(err) => {
                panel.error = Some(err);
                return;
            }
        };
        // A browser started by switching to its tab takes the keyboard, like an existing one.
        if self.model.focused_tab().kind == TabKind::Browser(id) {
            browser.focus();
            self.page_focus = Some(id);
        }
    }

    /// Handles what a browser reported: its address, title, loading state, a click into the
    /// page, a request for a new window, closing itself, a shortcut pressed in the page, or
    /// page text for the control API. Ignored once the browser's tab is gone.
    pub(crate) fn browser_message(
        &mut self,
        id: BrowserId,
        message: BrowserMessage,
    ) -> Task<Message> {
        use macaroni_browser::Event;
        let Some(tab) = self.browser_tab(id) else {
            return Task::none();
        };
        if self.browsers.get(&id).is_some_and(|p| p.file.is_some()) {
            return self.file_page_message(id, tab, message);
        }
        match message {
            BrowserMessage::Event(Event::Address(url)) => {
                if let Some(panel) = self.browsers.get_mut(&id) {
                    panel.address = url.clone();
                }
                self.apply(Command::SetBrowserUrl(id, url))
            }
            BrowserMessage::Event(Event::Title(title)) => self.page_title(id, tab, title),
            BrowserMessage::Event(Event::Loading {
                loading,
                back,
                forward,
            }) => {
                if let Some(panel) = self.browsers.get_mut(&id) {
                    panel.loading = loading;
                    panel.back = back;
                    panel.forward = forward;
                }
                Task::none()
            }
            BrowserMessage::Event(Event::Focused) => self.page_focused(id, tab),
            // Pages' popups and `target=_blank` links open as tabs beside this one.
            BrowserMessage::Event(Event::NewWindow(url)) => {
                self.apply(Command::OpenBrowserBeside { beside: tab, url })
            }
            // The page closed itself (window.close()).
            BrowserMessage::Event(Event::Closed) => self.apply(Command::BrowserClosed(id)),
            BrowserMessage::Action(action) => self.perform(action),
            BrowserMessage::Text(request, text) => {
                self.page_text(tab, request, text);
                Task::none()
            }
            BrowserMessage::Found(query, found) => {
                self.page_found(id, &query, found);
                Task::none()
            }
            BrowserMessage::Link(_) => Task::none(),
        }
    }

    /// The tab a page belongs to: its browser tab, or the file tab it renders.
    pub(crate) fn browser_tab(&self, id: BrowserId) -> Option<TabId> {
        self.model
            .tab_for_browser(id)
            .or_else(|| self.browsers.get(&id)?.file)
    }

    /// What a file or agent setup tab's page reported. Its links go to the tab (files open in tabs, web
    /// addresses in the browser); a page that navigated away anyway (a link the script didn't
    /// catch) is sent back. Titles, history and closing don't apply.
    fn file_page_message(
        &mut self,
        id: BrowserId,
        tab: TabId,
        message: BrowserMessage,
    ) -> Task<Message> {
        use macaroni_browser::Event;
        match message {
            BrowserMessage::Event(Event::Address(url)) => {
                let Some(server) = crate::preview::server::running() else {
                    return Task::none();
                };
                if server.is_page(id, &url) || url.starts_with("about:") {
                    return Task::none();
                }
                if let Some(b) = self.browsers.get(&id).and_then(|p| p.browser.as_ref()) {
                    b.navigate(&server.url(id));
                }
                let link = server
                    .file_of(&url)
                    .map_or(url, |file| file.to_string_lossy().into_owned());
                self.page_link(tab, link)
            }
            BrowserMessage::Event(Event::Loading { loading, .. }) => {
                if let Some(panel) = self.browsers.get_mut(&id) {
                    panel.loading = loading;
                }
                Task::none()
            }
            BrowserMessage::Event(Event::Focused) => self.page_focused(id, tab),
            BrowserMessage::Event(Event::NewWindow(url)) | BrowserMessage::Link(url) => {
                self.page_link(tab, url)
            }
            BrowserMessage::Action(action) => self.perform(action),
            BrowserMessage::Found(query, found) => {
                self.page_found(id, &query, found);
                Task::none()
            }
            BrowserMessage::Event(Event::Title(_) | Event::Closed) | BrowserMessage::Text(..) => {
                Task::none()
            }
        }
    }

    /// Shows the page's new title on its tab and tells subscribers.
    fn page_title(&mut self, id: BrowserId, tab: TabId, title: String) -> Task<Message> {
        let task = self.apply(Command::SetBrowserTitle(id, Some(title)));
        let title = self
            .model
            .tab(tab)
            .and_then(|t| t.label().map(str::to_owned));
        self.broadcast(macaroni_ipc::Event::TitleChanged { tab: tab.0, title });
        task
    }

    /// A click in a page gave it the keyboard: its tab becomes the focused one.
    fn page_focused(&mut self, id: BrowserId, tab: TabId) -> Task<Message> {
        self.page_focus = Some(id);
        // The main window lost focus to the page, but the user is still in macaroni.
        self.window_focused = true;
        // Set first, so `follow_focused_tab` doesn't treat the `SelectTab` below as a change
        // and focus the page again.
        self.last_focused_tab = Some(tab);
        if self.model.focused_tab().id == tab {
            return Task::none();
        }
        self.apply(Command::SelectTab(tab))
    }

    /// Answers the control API caller that asked for this page's text (a request id already
    /// answered or unknown is ignored).
    fn page_text(&mut self, tab: TabId, request: u64, text: String) {
        if let Some((conn, id)) = self.text_requests.remove(&request) {
            let tab = self.model.tab(tab);
            let page = macaroni_ipc::Page {
                url: tab.and_then(|t| t.url.clone()),
                title: tab.and_then(|t| t.label().map(str::to_owned)),
                text,
            };
            self.respond(
                conn,
                id,
                serde_json::to_value(page).map_err(|e| e.to_string()),
            );
        }
    }

    /// Remembers where a browser's pane is, for placing its window.
    pub(crate) fn browser_bounds(&mut self, id: BrowserId, bounds: Rectangle) -> Task<Message> {
        if let Some(panel) = self.browsers.get_mut(&id) {
            panel.bounds = Some(bounds);
        }
        Task::none()
    }

    /// Typing in the address bar.
    pub(crate) fn address_input(&mut self, id: BrowserId, text: String) -> Task<Message> {
        if let Some(panel) = self.browsers.get_mut(&id) {
            panel.address = text;
        }
        Task::none()
    }

    /// Goes to what's in the address bar (an address, or search words), then hands the
    /// keyboard to the page. A blank bar does nothing.
    pub(crate) fn address_submit(&mut self, id: BrowserId) -> Task<Message> {
        if let Some(panel) = self.browsers.get_mut(&id)
            && !panel.address.trim().is_empty()
        {
            let url = browser::resolve(&panel.address);
            panel.address = url.clone();
            if let Some(b) = &panel.browser {
                b.navigate(&url);
                b.focus();
                self.page_focus = Some(id);
            }
        }
        Task::none()
    }

    /// The address bar's back, forward, reload, stop and devtools buttons.
    pub(crate) fn nav(&self, id: BrowserId, nav: Nav) -> Task<Message> {
        if let Some(b) = self.browsers.get(&id).and_then(|p| p.browser.as_ref()) {
            match nav {
                Nav::Back => b.back(),
                Nav::Forward => b.forward(),
                Nav::Reload => b.reload(),
                Nav::Stop => b.stop(),
                Nav::DevTools => b.devtools(),
            }
        }
        Task::none()
    }

    /// Opens a link from a terminal in a browser pane (see [`App::open_in_browser_pane`]), or in
    /// the system browser with `[browser] open_links = "system"` and on platforms without
    /// browser tabs (everything but Windows and macOS).
    pub(crate) fn open_link(&mut self, url: String) -> Task<Message> {
        let tabs = cfg!(any(windows, target_os = "macos"));
        if self.config.browser.open_links == OpenLinks::System || !tabs {
            open_url(&url);
            return Task::none();
        }
        self.open_in_browser_pane(url)
    }

    /// Opens `url` in a new tab of the active workspace's browser pane (the first pane whose
    /// active tab is a browser), else in a new split to the right of the focused pane.
    pub(crate) fn open_in_browser_pane(&mut self, url: String) -> Task<Message> {
        let ws = self.model.active_workspace();
        let pane = ws.layout.leaves().into_iter().find(|p| {
            self.model
                .pane(*p)
                .and_then(|p| self.model.tab(p.active))
                .is_some_and(|t| matches!(t.kind, TabKind::Browser(_)))
        });
        let split = match pane {
            Some(pane) => {
                // Focusing a pane never quits, so there's no task to keep.
                let _ = self.apply(Command::FocusPane(pane));
                None
            }
            None => Some(Direction::Right),
        };
        self.apply(Command::OpenBrowser { url, split })
    }
}
