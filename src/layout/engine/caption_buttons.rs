//! `hide-caption-buttons`: the minimize, maximize and close buttons come off the native title
//! bar of a tiled window, which keeps its title bar.  winiri lays the window out, so the
//! buttons only fight the layout; the keyboard still closes, floats and maximizes it.
//!
//! The buttons are style bits (`WS_SYSMENU` carries the close button and the system menu,
//! `WS_MINIMIZEBOX` and `WS_MAXIMIZEBOX` the other two).  An application that draws its own
//! title bar (Chromium, Electron, WinUI, Windows Terminal) paints its buttons itself and is
//! left alone: only windows with a native caption are touched.
//!
//! The layout pass reconciles every visible tile with its workspace's setting, so a change in
//! Settings reaches the windows already open.  A window that floats or is minimized gets its
//! buttons back, and so does every window when winiri exits.  Only the bits winiri took are
//! given back.

use std::collections::hash_map::Entry;

use super::TilingEngine;
use crate::backend::BackendHandle;
use crate::utils::WindowId;

const WS_CAPTION: u32 = 0x00C0_0000;
const WS_SYSMENU: u32 = 0x0008_0000;
const WS_MINIMIZEBOX: u32 = 0x0002_0000;
const WS_MAXIMIZEBOX: u32 = 0x0001_0000;
/// The bits that put buttons on a native title bar.
const BUTTONS: u32 = WS_SYSMENU | WS_MINIMIZEBOX | WS_MAXIMIZEBOX;

/// The button bits winiri takes from a window with `style`: none unless it has a native caption.
fn buttons_to_hide(style: u32) -> u32 {
    if style & WS_CAPTION == WS_CAPTION {
        style & BUTTONS
    } else {
        0
    }
}

fn set_style_bits(window_id: WindowId, take: u32, give: u32) {
    use windows::Win32::Foundation::HWND;
    use windows::Win32::UI::WindowsAndMessaging::{
        GetWindowLongW, SetWindowLongW, SetWindowPos, GWL_STYLE, SWP_ASYNCWINDOWPOS,
        SWP_FRAMECHANGED, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER,
    };
    let hwnd = HWND(window_id.as_isize() as *mut std::ffi::c_void);
    unsafe {
        let style = GetWindowLongW(hwnd, GWL_STYLE) as u32;
        let wanted = (style & !take) | give;
        if wanted == style {
            return;
        }
        SetWindowLongW(hwnd, GWL_STYLE, wanted as i32);
        // The non-client area is painted again without (or with) the buttons.
        let _ = SetWindowPos(
            hwnd,
            HWND::default(),
            0,
            0,
            0,
            0,
            SWP_NOMOVE
                | SWP_NOSIZE
                | SWP_NOZORDER
                | SWP_NOACTIVATE
                | SWP_FRAMECHANGED
                | SWP_ASYNCWINDOWPOS,
        );
    }
}

impl TilingEngine {
    /// Hide (`hide`) or give back the caption buttons of `window_id`.  Cheap when nothing
    /// changes: the window's style is read once, when it is first hidden.
    pub(super) fn sync_caption_buttons(
        &mut self,
        window_id: WindowId,
        hide: bool,
        backend: &BackendHandle,
    ) {
        if hide {
            let Entry::Vacant(slot) = self.caption_buttons_hidden.entry(window_id) else {
                return;
            };
            let style = unsafe {
                use windows::Win32::Foundation::HWND;
                use windows::Win32::UI::WindowsAndMessaging::{GetWindowLongW, GWL_STYLE};
                GetWindowLongW(
                    HWND(window_id.as_isize() as *mut std::ffi::c_void),
                    GWL_STYLE,
                ) as u32
            };
            // Recorded even when there is nothing to take, so the style is not read again.
            let bits = buttons_to_hide(style);
            slot.insert(bits);
            if bits != 0 {
                backend.mark_self_applied(window_id.as_isize());
                set_style_bits(window_id, bits, 0);
            }
        } else if let Some(bits) = self.caption_buttons_hidden.remove(&window_id) {
            self.give_caption_buttons_back(window_id, bits);
            if bits != 0 {
                backend.mark_self_applied(window_id.as_isize());
            }
        }
    }

    fn give_caption_buttons_back(&mut self, window_id: WindowId, bits: u32) {
        if bits == 0 {
            return;
        }
        self.add_buttons_to_saved_style(window_id, bits);
        set_style_bits(window_id, 0, bits);
    }

    /// A style saved while the buttons were hidden (fullscreen, a tab's sizing) would take
    /// them away again when it is restored.
    fn add_buttons_to_saved_style(&mut self, window_id: WindowId, bits: u32) {
        if let Some(saved) = self.saved_styles.get_mut(&window_id) {
            *saved |= bits;
        }
    }

    /// Every window winiri took buttons from gets them back (winiri is exiting).
    pub(super) fn restore_all_caption_buttons(&mut self) {
        let hidden: Vec<(WindowId, u32)> = self.caption_buttons_hidden.drain().collect();
        for (window_id, bits) in hidden {
            self.give_caption_buttons_back(window_id, bits);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const WS_OVERLAPPEDWINDOW: u32 = 0x00CF_0000;
    const WS_THICKFRAME: u32 = 0x0004_0000;

    #[test]
    fn a_normal_window_loses_all_three_buttons_and_keeps_its_frame() {
        let bits = buttons_to_hide(WS_OVERLAPPEDWINDOW);
        assert_eq!(bits, BUTTONS);
        let after = WS_OVERLAPPEDWINDOW & !bits;
        assert_eq!(after & WS_CAPTION, WS_CAPTION, "the title bar stays");
        assert_eq!(after & WS_THICKFRAME, WS_THICKFRAME, "the frame stays");
        assert_eq!(after & BUTTONS, 0);
    }

    #[test]
    fn a_window_without_a_native_caption_is_left_alone() {
        // A popup that draws its own title bar.
        assert_eq!(
            buttons_to_hide(0x8000_0000 | WS_SYSMENU | WS_MINIMIZEBOX),
            0
        );
        // WS_BORDER alone is not a caption.
        assert_eq!(buttons_to_hide(0x0080_0000 | WS_SYSMENU), 0);
    }

    #[test]
    fn only_the_bits_the_window_had_are_taken() {
        // A dialog-like window with a close button and no minimize or maximize box.
        assert_eq!(buttons_to_hide(WS_CAPTION | WS_SYSMENU), WS_SYSMENU);
        assert_eq!(buttons_to_hide(WS_CAPTION), 0);
    }

    #[test]
    fn a_saved_style_gets_the_buttons_back_with_the_window() {
        let mut engine = TilingEngine::default();
        let id = WindowId::new(0x7c01);
        engine
            .saved_styles
            .insert(id, WS_OVERLAPPEDWINDOW & !BUTTONS);
        engine.add_buttons_to_saved_style(id, WS_SYSMENU | WS_MAXIMIZEBOX);
        // A window with no saved style gets none.
        engine.add_buttons_to_saved_style(WindowId::new(0x7c02), WS_SYSMENU);
        assert_eq!(engine.saved_styles.len(), 1);
        assert_eq!(
            engine.saved_styles[&id],
            (WS_OVERLAPPEDWINDOW & !BUTTONS) | WS_SYSMENU | WS_MAXIMIZEBOX
        );
    }
}
