//! Browser tabs: the app side of `macaroni-browser`.
//!
//! A browser is a native child window laid over its pane, not something iced draws. The pane
//! body holds a [`BrowserHost`] placeholder that reports where it was laid out; after every
//! update [`crate::App::sync_browsers`] moves each browser over its placeholder, or hides it
//! when its tab isn't on screen. Like terminals, a browser starts the first time it's shown.
//!
//! Also here: [`prefer_gl`] (which `main` must call before iced creates its renderer), the
//! profile directory, the [`engine`] from the config, the address bar's [`resolve`], and
//! [`shortcuts`], which lets macaroni's keymap see keys pressed inside a page. Everything that
//! touches a web engine itself is in the `macaroni-browser` crate.

use std::sync::{Arc, Mutex};

use iced::advanced::widget::{self, Tree, Widget};
use iced::advanced::{Clipboard, Layout, Shell, layout, mouse, renderer};
use iced::keyboard::key::{Code, Named, Physical};
use iced::keyboard::{Key, Modifiers};
use iced::{Element, Event, Length, Rectangle, Size, Theme, window};
use macaroni_browser::{Bounds, Engine, KeyPress};
use macaroni_config::BrowserEngine;
use macaroni_core::BrowserId;

use crate::keymap::{Action, Keymap};

/// The engine `[browser] engine` picks for pages opened from now on.
pub fn engine(setting: BrowserEngine) -> Engine {
    match setting {
        BrowserEngine::System => Engine::System,
        BrowserEngine::Chromium => Engine::Chromium,
    }
}

/// Browsers are child windows, and on Windows DWM draws a DX12 or Vulkan (flip model) swap chain
/// over its window's children, hiding them. A GL swap chain leaves them visible, so iced renders
/// with GL there unless `WGPU_BACKEND` says otherwise.
pub fn prefer_gl() {
    if cfg!(windows) && std::env::var_os("WGPU_BACKEND").is_none() {
        // SAFETY: called first thing in main, before any other thread exists.
        #[allow(unsafe_code)]
        unsafe {
            std::env::set_var("WGPU_BACKEND", "gl");
        }
    }
}

/// Cookies and cache: `%LOCALAPPDATA%\macaroni\browser` on Windows, `~/Library/Application
/// Support/macaroni/browser` elsewhere (the temp dir if neither variable is set). A test run
/// with its own config dir gets its own profile too (`<config dir>/browser`): Chromium allows
/// one process per profile.
pub fn data_dir() -> std::path::PathBuf {
    local_data("browser")
}

/// `name` in macaroni's local (not roaming) data folder, as [`data_dir`] picks it.
pub(crate) fn local_data(name: &str) -> std::path::PathBuf {
    if std::env::var_os("MACARONI_CONFIG_DIR").is_some() {
        return macaroni_config::config_dir().join(name);
    }
    let base = if cfg!(windows) {
        std::env::var_os("LOCALAPPDATA").map(std::path::PathBuf::from)
    } else {
        std::env::var_os("HOME").map(|h| {
            std::path::PathBuf::from(h)
                .join("Library")
                .join("Application Support")
        })
    };
    base.unwrap_or_else(std::env::temp_dir)
        .join("macaroni")
        .join(name)
}

/// What a browser sends the app.
#[derive(Debug, Clone)]
pub enum BrowserMessage {
    /// Something happened in the page: navigation, title, loading state, focus, a new window.
    Event(macaroni_browser::Event),
    /// A macaroni shortcut pressed while the page had focus.
    Action(Action),
    /// Page text asked for over the control API: the request's id and the text.
    Text(u64, String),
    /// Whether a find in the page matched, for the query it was for.
    Found(String, bool),
    /// A link clicked in a file tab's page, as written in the document (see `preview`).
    Link(String),
}

/// The app's state for one browser tab, in `App.browsers`. Created when the tab is opened; the
/// browser itself starts later, the first time the tab is on screen.
pub struct Panel {
    /// The running browser; `None` until it starts, or if it couldn't. Dropping it closes the
    /// page.
    pub browser: Option<macaroni_browser::Browser>,
    /// The address bar's text: the page's address until the user edits it.
    pub address: String,
    /// Whether the page is loading (the reload button turns into a stop button).
    pub loading: bool,
    /// Whether there's history to go back to.
    pub back: bool,
    /// Whether there's history to go forward to.
    pub forward: bool,
    /// Where the pane body was laid out, in logical pixels.
    pub bounds: Option<Rectangle>,
    /// Why the browser couldn't start.
    pub error: Option<String>,
    /// The page's zoom, 1.0 for 100% (one of [`PAGE_ZOOMS`]).
    pub zoom: f64,
    /// The native window the page was opened in or moved to; a tab moved to another window
    /// moves its page when this differs.
    pub parent: Option<isize>,
    /// The file tab whose rendered Markdown or diagram this page shows, or the agent setup tab
    /// whose Markdown it shows (`crate::preview`); `None` for a browser tab's page.
    pub file: Option<macaroni_core::TabId>,
}

/// The zoom steps `zoom_in` and `zoom_out` move a page through, as browsers have them.
pub const PAGE_ZOOMS: [f64; 13] = [
    0.5, 0.67, 0.75, 0.8, 0.9, 1.0, 1.1, 1.25, 1.5, 1.75, 2.0, 2.5, 3.0,
];

/// The zoom one step from `current` (`Some(true)` in, `Some(false)` out), or 100% for `None`;
/// clamped to [`PAGE_ZOOMS`]' ends.
pub fn next_zoom(current: f64, step: Option<bool>) -> f64 {
    match step {
        None => 1.0,
        Some(true) => PAGE_ZOOMS
            .iter()
            .copied()
            .find(|z| *z > current + 1e-6)
            .unwrap_or(PAGE_ZOOMS[PAGE_ZOOMS.len() - 1]),
        Some(false) => PAGE_ZOOMS
            .iter()
            .rev()
            .copied()
            .find(|z| *z < current - 1e-6)
            .unwrap_or(PAGE_ZOOMS[0]),
    }
}

impl Panel {
    /// A tab for `url`, not started yet.
    pub fn new(url: &str) -> Self {
        Self {
            browser: None,
            address: url.to_owned(),
            loading: false,
            back: false,
            forward: false,
            bounds: None,
            error: None,
            zoom: 1.0,
            parent: None,
            file: None,
        }
    }

    /// File or agent setup tab `tab`'s page, not started yet. Its address is the preview server's.
    pub fn for_file(tab: macaroni_core::TabId) -> Self {
        Self {
            file: Some(tab),
            ..Self::new("")
        }
    }
}

/// Logical `bounds` in physical pixels for placing the native window. Edges are rounded, not
/// sizes, so neighbouring rectangles still meet exactly.
pub fn physical(bounds: Rectangle, scale: f32) -> Bounds {
    let x = (bounds.x * scale).round() as i32;
    let y = (bounds.y * scale).round() as i32;
    Bounds {
        x,
        y,
        width: ((bounds.x + bounds.width) * scale).round() as i32 - x,
        height: ((bounds.y + bounds.height) * scale).round() as i32 - y,
    }
}

/// What the user typed in the address bar, as a URL: a search unless it looks like an address.
pub fn resolve(input: &str) -> String {
    let input = input.trim();
    // A scheme (`https://`, `about:`, `data:`), but not `localhost:3000`.
    let scheme = input.split_once(':').is_some_and(|(scheme, rest)| {
        !scheme.is_empty()
            && scheme.chars().all(|c| c.is_ascii_alphabetic() || c == '-')
            && !rest.starts_with(|c: char| c.is_ascii_digit())
    });
    if scheme {
        return input.to_owned();
    }
    let host = input.split('/').next().unwrap_or_default();
    let looks_like_host = !input.contains(' ')
        && (host.contains('.') || host.starts_with("localhost") || host.contains(':'));
    if looks_like_host {
        let local = host.starts_with("localhost") || host.starts_with("127.");
        format!("{}://{input}", if local { "http" } else { "https" })
    } else {
        let query: String = input
            .bytes()
            .map(|b| match b {
                b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                    (b as char).to_string()
                }
                b' ' => "+".to_owned(),
                _ => format!("%{b:02X}"),
            })
            .collect();
        format!("https://www.google.com/search?q={query}")
    }
}

/// The handler a browser calls for keys pressed in the page: macaroni's shortcuts win, except
/// copy, paste and find, which belong to the page. Chromium runs it on its own UI thread, so the
/// keymap is shared behind a lock (`App.shared_keymap`, replaced on config reload) and a match goes back
/// through `send`. Returns whether the key was taken, so the page doesn't also see it.
pub fn shortcuts(
    keymap: Arc<Mutex<Keymap>>,
    send: impl Fn(Action) + Send + Sync + 'static,
) -> impl Fn(KeyPress) -> bool + Send + Sync + 'static {
    move |press| {
        let Some((key, physical)) = iced_key(press.code) else {
            return false;
        };
        let mut mods = Modifiers::empty();
        mods.set(Modifiers::CTRL, press.ctrl);
        mods.set(Modifiers::SHIFT, press.shift);
        mods.set(Modifiers::ALT, press.alt);
        mods.set(Modifiers::LOGO, press.meta);
        let action = keymap
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .lookup(&key, physical, mods);
        match action {
            None | Some(Action::Copy | Action::Paste) => false,
            Some(action) => {
                send(action);
                true
            }
        }
    }
}

/// A Windows virtual-key code as the iced key a US layout produces, for the keymap. Only the
/// keys default shortcuts use (letters, digits, Tab, Enter, arrows, Page Up and Down, Home, End,
/// F1 to F24, `,` `[` `]` `=` `-` `` ` ``); `None` for the rest.
fn iced_key(vk: u32) -> Option<(Key, Physical)> {
    const LETTERS: [Code; 26] = [
        Code::KeyA,
        Code::KeyB,
        Code::KeyC,
        Code::KeyD,
        Code::KeyE,
        Code::KeyF,
        Code::KeyG,
        Code::KeyH,
        Code::KeyI,
        Code::KeyJ,
        Code::KeyK,
        Code::KeyL,
        Code::KeyM,
        Code::KeyN,
        Code::KeyO,
        Code::KeyP,
        Code::KeyQ,
        Code::KeyR,
        Code::KeyS,
        Code::KeyT,
        Code::KeyU,
        Code::KeyV,
        Code::KeyW,
        Code::KeyX,
        Code::KeyY,
        Code::KeyZ,
    ];
    const DIGITS: [Code; 10] = [
        Code::Digit0,
        Code::Digit1,
        Code::Digit2,
        Code::Digit3,
        Code::Digit4,
        Code::Digit5,
        Code::Digit6,
        Code::Digit7,
        Code::Digit8,
        Code::Digit9,
    ];
    const FUNCTION_KEYS: [(Named, Code); 24] = [
        (Named::F1, Code::F1),
        (Named::F2, Code::F2),
        (Named::F3, Code::F3),
        (Named::F4, Code::F4),
        (Named::F5, Code::F5),
        (Named::F6, Code::F6),
        (Named::F7, Code::F7),
        (Named::F8, Code::F8),
        (Named::F9, Code::F9),
        (Named::F10, Code::F10),
        (Named::F11, Code::F11),
        (Named::F12, Code::F12),
        (Named::F13, Code::F13),
        (Named::F14, Code::F14),
        (Named::F15, Code::F15),
        (Named::F16, Code::F16),
        (Named::F17, Code::F17),
        (Named::F18, Code::F18),
        (Named::F19, Code::F19),
        (Named::F20, Code::F20),
        (Named::F21, Code::F21),
        (Named::F22, Code::F22),
        (Named::F23, Code::F23),
        (Named::F24, Code::F24),
    ];
    let character =
        |c: char, code: Code| Some((Key::Character(c.to_string().into()), Physical::Code(code)));
    let named = |n: Named, code: Code| Some((Key::Named(n), Physical::Code(code)));
    match vk {
        0x41..=0x5A => {
            let i = (vk - 0x41) as usize;
            character((b'a' + i as u8) as char, LETTERS[i])
        }
        0x30..=0x39 => {
            let i = (vk - 0x30) as usize;
            character((b'0' + i as u8) as char, DIGITS[i])
        }
        0x09 => named(Named::Tab, Code::Tab),
        0x0D => named(Named::Enter, Code::Enter),
        0x25 => named(Named::ArrowLeft, Code::ArrowLeft),
        0x26 => named(Named::ArrowUp, Code::ArrowUp),
        0x27 => named(Named::ArrowRight, Code::ArrowRight),
        0x28 => named(Named::ArrowDown, Code::ArrowDown),
        0xBB => character('=', Code::Equal),
        0xBC => character(',', Code::Comma),
        0xBD => character('-', Code::Minus),
        0xDB => character('[', Code::BracketLeft),
        0xDD => character(']', Code::BracketRight),
        0xC0 => character('`', Code::Backquote),
        0x21 => named(Named::PageUp, Code::PageUp),
        0x22 => named(Named::PageDown, Code::PageDown),
        0x23 => named(Named::End, Code::End),
        0x24 => named(Named::Home, Code::Home),
        0x70..=0x87 => {
            let i = (vk - 0x70) as usize;
            let (n, code) = FUNCTION_KEYS[i];
            named(n, code)
        }
        _ => None,
    }
}

/// The empty pane body a browser window is laid over (or a tmux tab's panes, which need its
/// size). Reports its bounds whenever they change.
///
/// It draws nothing; the page is a native window that covers it. Bounds are reported on
/// redraws, since `layout` can't publish messages.
pub struct BrowserHost<M, K = BrowserId> {
    /// What's placed over this host: the browser, or the tmux tab.
    id: K,
    /// Builds the message (`Message::BrowserBounds`) from the host's logical bounds.
    on_bounds: Box<dyn Fn(Rectangle) -> M>,
}

impl<M, K> BrowserHost<M, K> {
    /// A placeholder for `id`, reporting its bounds with `on_bounds`.
    pub fn new(id: K, on_bounds: impl Fn(Rectangle) -> M + 'static) -> Self {
        Self {
            id,
            on_bounds: Box::new(on_bounds),
        }
    }
}

/// The host's state in the widget tree.
struct State<K> {
    /// The last bounds reported, and for what: iced reuses state by tree position, so a
    /// different browser's host in this spot still reports.
    reported: Option<(K, Rectangle)>,
}

impl<M, K: Copy + PartialEq + 'static> Widget<M, Theme, iced::Renderer> for BrowserHost<M, K> {
    fn tag(&self) -> widget::tree::Tag {
        widget::tree::Tag::of::<State<K>>()
    }

    fn state(&self) -> widget::tree::State {
        widget::tree::State::new(State::<K> { reported: None })
    }

    fn size(&self) -> Size<Length> {
        Size::new(Length::Fill, Length::Fill)
    }

    fn layout(
        &mut self,
        _tree: &mut Tree,
        _renderer: &iced::Renderer,
        limits: &layout::Limits,
    ) -> layout::Node {
        layout::Node::new(limits.max())
    }

    fn update(
        &mut self,
        tree: &mut Tree,
        event: &Event,
        layout: Layout<'_>,
        _cursor: mouse::Cursor,
        _renderer: &iced::Renderer,
        _clipboard: &mut dyn Clipboard,
        shell: &mut Shell<'_, M>,
        _viewport: &Rectangle,
    ) {
        if let Event::Window(window::Event::RedrawRequested(_)) = event {
            let state = tree.state.downcast_mut::<State<K>>();
            let now = Some((self.id, layout.bounds()));
            if state.reported != now {
                state.reported = now;
                shell.publish((self.on_bounds)(layout.bounds()));
            }
        }
    }

    fn draw(
        &self,
        _tree: &Tree,
        _renderer: &mut iced::Renderer,
        _theme: &Theme,
        _style: &renderer::Style,
        _layout: Layout<'_>,
        _cursor: mouse::Cursor,
        _viewport: &Rectangle,
    ) {
    }
}

impl<'a, M: 'a, K: Copy + PartialEq + 'static> From<BrowserHost<M, K>> for Element<'a, M> {
    fn from(host: BrowserHost<M, K>) -> Self {
        Element::new(host)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn zoom_steps_through_and_stops_at_the_ends() {
        assert_eq!(next_zoom(1.0, Some(true)), 1.1);
        assert_eq!(next_zoom(1.0, Some(false)), 0.9);
        assert_eq!(next_zoom(3.0, Some(true)), 3.0);
        assert_eq!(next_zoom(0.5, Some(false)), 0.5);
        assert_eq!(next_zoom(1.75, None), 1.0);
    }

    #[test]
    fn address_bar_input_resolves_to_a_url() {
        assert_eq!(resolve("https://a.dev/x"), "https://a.dev/x");
        assert_eq!(resolve("example.com"), "https://example.com");
        assert_eq!(resolve("localhost:3000/app"), "http://localhost:3000/app");
        assert_eq!(resolve("127.0.0.1:8080"), "http://127.0.0.1:8080");
        assert_eq!(resolve("about:blank"), "about:blank");
        assert_eq!(
            resolve("data:text/html,<b>hi there</b>"),
            "data:text/html,<b>hi there</b>"
        );
        assert_eq!(
            resolve("rust iced & cef"),
            "https://www.google.com/search?q=rust+iced+%26+cef"
        );
    }

    #[test]
    fn physical_bounds_round_edges_not_sizes() {
        let b = physical(
            Rectangle::new((10.3, 20.6).into(), Size::new(100.4, 50.2)),
            1.5,
        );
        assert_eq!((b.x, b.y), (15, 31));
        assert_eq!(b.x + b.width, ((10.3 + 100.4) * 1.5f32).round() as i32);
    }
}
