//! Autohide: noticing the pointer at a hidden bar's edge.
//!
//! A hidden bar is a one-pixel topmost sliver that reveals the bar when it gets
//! `WM_MOUSEMOVE` (see `appbar`). Any topmost window shown after it takes that
//! pixel instead: winiri's overview, an always-on-top app, an overlay, another
//! app bar on the edge. Then the pointer reaches the edge and nothing happens.
//!
//! A low-level mouse hook sees the pointer wherever it is, so the edge reveals
//! the bar whatever covers it, and nothing has to be drawn there. The hook runs
//! on a thread of its own, because every pointer move in the system waits for
//! it: a busy UI thread would make the mouse stutter. All it does is compare the
//! point with the hidden bars' edge rows and post `MSG_REVEAL` to the bar it hit.

use std::sync::{Mutex, Once};

use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, DispatchMessageW, GetMessageW, PostMessageW, SetWindowsHookExW,
    TranslateMessage, HC_ACTION, MSG, MSLLHOOKSTRUCT, WH_MOUSE_LL, WM_MOUSEMOVE,
};

use crate::monitors::Rect;

/// The hidden bars and their edge rows (the sliver's rect), by HWND.
static EDGES: Mutex<Vec<(isize, Rect)>> = Mutex::new(Vec::new());

/// Watch `edge` for the pointer and post `MSG_REVEAL` to `hwnd` when it gets
/// there, once; `None` stops watching (the bar is shown, hidden for a
/// full-screen app, not autohiding, or gone). Any thread.
pub fn watch(hwnd: HWND, edge: Option<Rect>) {
    let raw = hwnd.0 as isize;
    let mut edges = EDGES.lock().unwrap_or_else(|e| e.into_inner());
    edges.retain(|&(h, _)| h != raw);
    if let Some(rect) = edge {
        edges.push((raw, rect));
        drop(edges);
        install();
    }
}

/// Whether the pointer at `pt` is on the edge row `rect` (right and bottom
/// exclusive, like the window rect it comes from).
pub fn hits(rect: Rect, pt: POINT) -> bool {
    pt.x >= rect.left && pt.x < rect.right && pt.y >= rect.top && pt.y < rect.bottom
}

/// Start the hook thread the first time a bar autohides. It stays for the
/// process: idle, it costs one cheap call per pointer move.
fn install() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        let spawned = std::thread::Builder::new()
            .name("bar-edge-hook".into())
            .spawn(run);
        if let Err(e) = spawned {
            tracing::warn!(%e, "could not start the bar edge hook; the edge sliver still works");
        }
    });
}

fn run() {
    // SAFETY: the hook procedure is a plain function that lives for the process.
    let hook = unsafe { SetWindowsHookExW(WH_MOUSE_LL, Some(hook_proc), None, 0) };
    if let Err(e) = hook {
        tracing::warn!(%e, "WH_MOUSE_LL for the bar edge failed; the edge sliver still works");
        return;
    }
    tracing::info!("bar edge hook installed");
    // A low-level hook is called through this thread's message queue.
    let mut msg = MSG::default();
    while unsafe { GetMessageW(&mut msg, None, 0, 0) }.as_bool() {
        unsafe {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
}

unsafe extern "system" fn hook_proc(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code == HC_ACTION as i32 && wparam.0 as u32 == WM_MOUSEMOVE && lparam.0 != 0 {
        // SAFETY: for WH_MOUSE_LL with HC_ACTION, lparam points to an MSLLHOOKSTRUCT.
        let pt = unsafe { (*(lparam.0 as *const MSLLHOOKSTRUCT)).pt };
        // Never wait here: a contended lock only skips this one move.
        if let Ok(mut edges) = EDGES.try_lock() {
            edges.retain(|&(raw, rect)| {
                if !hits(rect, pt) {
                    return true;
                }
                // Posted, not handled here: the bar moves on its own thread,
                // and hiding it again (`reposition`) watches the edge again.
                let _ = unsafe {
                    PostMessageW(
                        Some(HWND(raw as *mut _)),
                        crate::appbar::MSG_REVEAL,
                        WPARAM(0),
                        LPARAM(0),
                    )
                };
                false
            });
        }
    }
    unsafe { CallNextHookEx(None, code, wparam, lparam) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_edge_row_hits() {
        let top = Rect {
            left: 0,
            top: 0,
            right: 1920,
            bottom: 1,
        };
        assert!(hits(top, POINT { x: 0, y: 0 }));
        assert!(hits(top, POINT { x: 1919, y: 0 }));
        assert!(!hits(top, POINT { x: 1920, y: 0 }), "the next monitor");
        assert!(!hits(top, POINT { x: 10, y: 1 }), "below the edge");
        assert!(!hits(top, POINT { x: 10, y: -1 }), "a monitor above");

        let bottom = Rect {
            left: -1280,
            top: 1023,
            right: 0,
            bottom: 1024,
        };
        assert!(hits(bottom, POINT { x: -1, y: 1023 }));
        assert!(!hits(bottom, POINT { x: -1, y: 1022 }));
    }
}
