//! Keeping the saved session when Windows restarts, shuts down or signs out.
//!
//! Windows ends every program then, macaroni's shells included, in no fixed order. A shell that
//! ends first closes its tab, as any exiting shell does, and the next save writes the session
//! without it; whatever was killed before macaroni was gone on the next launch. [`register`]
//! asks Windows to tell macaroni before ordinary programs, and every window's subclass marks
//! the session as ending on `WM_QUERYENDSESSION`. From then on [`ending`] is true and the app
//! stops saving, so the file keeps the layout from just before. A shutdown that's cancelled
//! (`WM_ENDSESSION` with `FALSE`) clears the mark.

#![allow(unsafe_code)]

use std::sync::atomic::{AtomicBool, Ordering};

use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows_sys::Win32::System::Threading::SetProcessShutdownParameters;
use windows_sys::Win32::UI::Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    WM_ENDSESSION, WM_NCDESTROY, WM_QUERYENDSESSION,
};

/// The subclass's id; `move_loop` uses 1 and the accessibility adapter 2.
const SUBCLASS: usize = 3;

/// The shutdown level asked for: the start of the range Windows keeps for programs that should
/// end first. Ordinary programs, the shells among them, are at 0x280 and end after.
const SHUTDOWN_LEVEL: u32 = 0x300;

/// Set once Windows has said the session is ending.
static ENDING: AtomicBool = AtomicBool::new(false);

/// Asks Windows to end macaroni before ordinary programs, so its windows hear that the session
/// is ending while the shells are still running. Call once at startup.
pub fn register() {
    // SAFETY: only sets this process's shutdown order.
    unsafe { SetProcessShutdownParameters(SHUTDOWN_LEVEL, 0) };
}

/// Whether Windows is restarting, shutting down or signing out, so the session mustn't be
/// saved again.
pub fn ending() -> bool {
    ENDING.load(Ordering::Relaxed)
}

/// Subclasses a window to watch for the session ending. `window` is its `HWND`. Call once per
/// window, on the thread that owns it; the app does it on `WindowOpened`.
pub fn install(window: isize) {
    // SAFETY: `window` is a live window and this runs on its thread, as subclassing needs; the
    // subclass is removed on `WM_NCDESTROY`, before the window goes.
    unsafe { SetWindowSubclass(window as HWND, Some(proc), SUBCLASS, 0) };
}

/// The subclass procedure: marks the session as ending on `WM_QUERYENDSESSION` and clears the
/// mark when `WM_ENDSESSION` says it was cancelled. Every message still goes on to winit.
unsafe extern "system" fn proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    _: usize,
    _: usize,
) -> LRESULT {
    match msg {
        WM_QUERYENDSESSION => ENDING.store(true, Ordering::Relaxed),
        WM_ENDSESSION if wparam == 0 => ENDING.store(false, Ordering::Relaxed),
        WM_NCDESTROY => {
            // SAFETY: `hwnd` is the window being destroyed, still valid for this message.
            unsafe { RemoveWindowSubclass(hwnd, Some(proc), SUBCLASS) };
        }
        _ => {}
    }
    // SAFETY: Windows called this with valid arguments for `hwnd`'s message.
    unsafe { DefSubclassProc(hwnd, msg, wparam, lparam) }
}
