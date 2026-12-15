//! The system tray (notification area icons) for the bar's tray dropdown.
//!
//! Windows has no API for another program to list or host tray icons: every
//! `Shell_NotifyIcon` call goes to the window of class `Shell_TrayWnd` that
//! `FindWindow` returns, which is Explorer's taskbar. And the bar hides that
//! taskbar, so its own "show hidden icons" flyout cannot be opened either.
//!
//! So, as other Windows bars do (yasb, Seelen UI), this provider creates a
//! second, invisible `Shell_TrayWnd` and keeps it above Explorer's in the
//! z-order, so `FindWindow` finds it first:
//!
//! - every `WM_COPYDATA` it receives (tray icons, `SHAppBarMessage`,
//!   `Shell_NotifyIconGetRect`) is passed on unchanged to Explorer's window and
//!   Explorer's answer is returned, so Explorer keeps working exactly as before;
//! - the tray icon messages (`NIM_ADD` / `NIM_MODIFY` / `NIM_DELETE` /
//!   `NIM_SETVERSION`) are also read, into the list the bar draws. An icon's
//!   pixels are read at once: the `HICON` belongs to the app and may be
//!   destroyed right after the call;
//! - on start it broadcasts `TaskbarCreated`, so running apps add their icons
//!   again (and this list gets them);
//! - a click in the dropdown is passed to the icon's app as its callback
//!   message, in the form of the icon's `NOTIFYICON_VERSION`, after letting the
//!   app take the foreground (so its menu can open).
//!
//! When the provider stops, its window goes and `FindWindow` finds Explorer's
//! again, which has every icon (each one was forwarded to it).
//!
//! The stand-in runs in a helper process (`winiri-shell --tray-host`,
//! [`run_host`]), never in the bar's: shell32 answers `SHAppBarMessage` calls
//! that a process makes to a tray window of its own with empty data, which
//! would break the bar's own app bar registration and gpui's taskbar lookup.
//! [`Tray`] is the bar's side: it runs the helper and relays its states (JSON
//! lines on the helper's stdout) and the clicks (on its stdin).

use std::cell::{Cell, RefCell};
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::time::Duration;

use windows::core::{w, GUID, PCWSTR};
use windows::Win32::Foundation::{CloseHandle, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    DeleteObject, GetDC, GetDIBits, GetObjectW, ReleaseDC, BITMAP, BITMAPINFO, BITMAPINFOHEADER,
    BI_RGB, DIB_RGB_COLORS, HBITMAP, HGDIOBJ,
};
use windows::Win32::System::DataExchange::COPYDATASTRUCT;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::{
    OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AllowSetForegroundWindow, CreateWindowExW, DefWindowProcW, DestroyWindow, FindWindowExW,
    GetCursorPos, GetIconInfo, GetWindowRect, GetWindowThreadProcessId, InSendMessage, IsWindow,
    PostMessageW, RegisterClassW, RegisterWindowMessageW, SendMessageTimeoutW, SendNotifyMessageW,
    SetWindowPos, HICON, HWND_BROADCAST, HWND_TOPMOST, ICONINFO, SMTO_ABORTIFHUNG, SMTO_NORMAL,
    SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, WINDOW_EX_STYLE, WM_APPCOMMAND, WM_COMMAND,
    WM_CONTEXTMENU, WM_COPYDATA, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_RBUTTONDOWN, WM_RBUTTONUP,
    WM_SYSCOMMAND, WM_USER, WNDCLASSW, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
};

use super::{Context, Service, Waker};
use crate::apps::Icon;

/// One tray icon, as the bar draws it.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct TrayIcon {
    pub key: TrayKey,
    /// The tooltip, first line; may be empty.
    pub tooltip: String,
    /// The icon's pixels; `None` when it could not be read.
    pub icon: Option<Icon>,
    /// A hash of the pixels, so the bar can cache its image.
    pub icon_id: u64,
}

/// What identifies an icon: its GUID when it has one, else its window and id.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub enum TrayKey {
    Guid(u128),
    Id { hwnd: isize, uid: u32 },
}

/// The visible tray icons, in the order they were added.
#[derive(Debug, Clone, PartialEq, Default, serde::Serialize, serde::Deserialize)]
pub struct TrayState {
    pub icons: Vec<TrayIcon>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum TrayButton {
    Left,
    Right,
}

#[derive(Debug, Clone, Copy, serde::Serialize, serde::Deserialize)]
pub enum TrayCommand {
    /// Click an icon (at the pointer, which is over the dropdown).
    Click { key: TrayKey, button: TrayButton },
}

/// `TRAYNOTIFYDATA`'s signature.
const SIGNATURE: u32 = 0x3475_3423;
/// `COPYDATASTRUCT::dwData` of a `Shell_NotifyIcon` call.
const COPYDATA_NOTIFY_ICON: usize = 1;

const NIM_ADD: u32 = 0;
const NIM_MODIFY: u32 = 1;
const NIM_DELETE: u32 = 2;
const NIM_SETVERSION: u32 = 4;
const NIF_MESSAGE: u32 = 0x01;
const NIF_ICON: u32 = 0x02;
const NIF_TIP: u32 = 0x04;
const NIF_STATE: u32 = 0x08;
const NIF_GUID: u32 = 0x20;
const NIS_HIDDEN: u32 = 0x01;
/// `NOTIFYICON_VERSION_4`: the callback carries the message in `LOWORD(lParam)`.
const VERSION_4: u32 = 4;
/// `NIN_SELECT`: sent after a left click to a version 4 icon.
const NIN_SELECT: u32 = WM_USER;

/// Wake tags.
const WAKE_INBOX: usize = 1;
/// Timer tags.
const TIMER_TOPMOST: usize = 2;

/// `NOTIFYICONDATAW` as `Shell_NotifyIcon` sends it to the tray: the same in
/// 32- and 64-bit processes, so handles are 32 bits wide.
#[repr(C)]
#[derive(Clone, Copy)]
struct NotifyIconData32 {
    cb_size: u32,
    hwnd: u32,
    uid: u32,
    flags: u32,
    callback_message: u32,
    hicon: u32,
    tip: [u16; 128],
    state: u32,
    state_mask: u32,
    info: [u16; 256],
    timeout_or_version: u32,
    info_title: [u16; 64],
    info_flags: u32,
    guid: GUID,
    balloon_icon: u32,
}

/// `TRAYNOTIFYDATAW`: what `WM_COPYDATA` carries for `Shell_NotifyIcon`.
#[repr(C)]
#[derive(Clone, Copy)]
struct TrayNotifyData {
    signature: u32,
    message: u32,
    nid: NotifyIconData32,
}

/// One icon message, read out of `WM_COPYDATA` (the data is only valid during
/// the message), with the icon already turned into pixels.
struct Event {
    message: u32,
    nid: NotifyIconData32,
    icon: Option<Icon>,
}

thread_local! {
    /// Icon messages the window procedure read, for `wake` to apply.
    static INBOX: RefCell<Vec<Event>> = const { RefCell::new(Vec::new()) };
    /// Wakes the provider when the inbox gets something.
    static WAKER: Cell<Option<Waker>> = const { Cell::new(None) };
    /// This provider's window, to tell it apart from Explorer's.
    static OWN: Cell<isize> = const { Cell::new(0) };
}

struct Entry {
    key: TrayKey,
    hwnd: isize,
    uid: u32,
    callback: u32,
    version: u32,
    tooltip: String,
    /// The owning program's name, shown when the icon has no tooltip.
    app: String,
    icon: Option<Icon>,
    icon_id: u64,
    hidden: bool,
}

/// The stand-in tray itself; runs in the helper process (see [`run_host`]).
pub struct TrayHost {
    hwnd: HWND,
    entries: Vec<Entry>,
}

impl Service for TrayHost {
    type State = TrayState;
    type Command = TrayCommand;
    const NAME: &'static str = "tray-host";

    fn start(cx: &Context<TrayState>) -> anyhow::Result<Self> {
        WAKER.with(|w| w.set(Some(cx.waker())));
        let hwnd = unsafe {
            let instance = GetModuleHandleW(None)?;
            let class = WNDCLASSW {
                lpfnWndProc: Some(window_proc),
                hInstance: instance.into(),
                lpszClassName: w!("Shell_TrayWnd"),
                ..Default::default()
            };
            // Fails harmlessly when the class is already registered (a restart).
            RegisterClassW(&class);
            CreateWindowExW(
                WINDOW_EX_STYLE(WS_EX_TOOLWINDOW.0 | WS_EX_TOPMOST.0),
                w!("Shell_TrayWnd"),
                PCWSTR::null(),
                WS_POPUP,
                0,
                0,
                0,
                0,
                None,
                None,
                Some(instance.into()),
                None,
            )?
        };
        OWN.with(|o| o.set(hwnd.0 as isize));
        crate::taskbar::mark_stand_in(hwnd);
        raise(hwnd);
        // Explorer's taskbar can come back above this window; keep it first.
        cx.set_timer(TIMER_TOPMOST, Duration::from_secs(2), true);
        // Running apps add their icons again on `TaskbarCreated`.
        unsafe {
            let created = taskbar_created();
            if created != 0 {
                let _ = SendNotifyMessageW(HWND_BROADCAST, created, WPARAM(0), LPARAM(0));
            }
        }
        cx.publish(TrayState::default());
        tracing::info!("tray: listening for notification area icons");
        Ok(TrayHost {
            hwnd,
            entries: Vec::new(),
        })
    }

    fn wake(&mut self, tag: usize, cx: &Context<TrayState>) {
        match tag {
            TIMER_TOPMOST => {
                raise(self.hwnd);
                // An app that died without removing its icon.
                let before = self.entries.len();
                self.entries
                    .retain(|e| unsafe { IsWindow(Some(HWND(e.hwnd as *mut _))) }.as_bool());
                if self.entries.len() != before {
                    self.publish(cx);
                }
            }
            WAKE_INBOX => {
                let events = INBOX.with(|inbox| std::mem::take(&mut *inbox.borrow_mut()));
                if events.is_empty() {
                    return;
                }
                for event in events {
                    self.apply(event);
                }
                self.publish(cx);
            }
            _ => {}
        }
    }

    fn command(&mut self, command: TrayCommand, _cx: &Context<TrayState>) {
        let TrayCommand::Click { key, button } = command;
        let Some(entry) = self.entries.iter().find(|e| e.key == key) else {
            return;
        };
        click(entry, button);
    }
}

impl Drop for TrayHost {
    fn drop(&mut self) {
        OWN.with(|o| o.set(0));
        unsafe {
            let _ = DestroyWindow(self.hwnd);
        }
    }
}

impl TrayHost {
    fn apply(&mut self, event: Event) {
        let nid = &event.nid;
        let key = key_of(nid);
        let position = self.entries.iter().position(|e| e.key == key);
        match event.message {
            NIM_DELETE => {
                if let Some(i) = position {
                    self.entries.remove(i);
                }
            }
            NIM_SETVERSION => {
                if let Some(i) = position {
                    self.entries[i].version = nid.timeout_or_version;
                }
            }
            NIM_ADD | NIM_MODIFY => {
                let i = match position {
                    Some(i) => i,
                    // A modify for an icon this provider never saw added (it
                    // started later) adds it, like Explorer after a restart.
                    None => {
                        self.entries.push(Entry {
                            key,
                            hwnd: nid.hwnd as i32 as isize,
                            uid: nid.uid,
                            callback: 0,
                            version: 0,
                            tooltip: String::new(),
                            app: app_name(nid.hwnd as i32 as isize),
                            icon: None,
                            icon_id: 0,
                            hidden: false,
                        });
                        self.entries.len() - 1
                    }
                };
                let entry = &mut self.entries[i];
                entry.hwnd = nid.hwnd as i32 as isize;
                entry.uid = nid.uid;
                if nid.flags & NIF_MESSAGE != 0 {
                    entry.callback = nid.callback_message;
                }
                if nid.flags & NIF_TIP != 0 {
                    entry.tooltip = first_line(&nid.tip);
                }
                if nid.flags & NIF_ICON != 0 {
                    entry.icon_id = event.icon.as_ref().map_or(0, hash_icon);
                    entry.icon = event.icon;
                }
                if nid.flags & NIF_STATE != 0 && nid.state_mask & NIS_HIDDEN != 0 {
                    entry.hidden = nid.state & NIS_HIDDEN != 0;
                }
            }
            _ => {}
        }
    }

    fn publish(&self, cx: &Context<TrayState>) {
        let icons = self
            .entries
            .iter()
            .filter(|e| !e.hidden && (e.icon.is_some() || !e.tooltip.is_empty()))
            .map(|e| TrayIcon {
                key: e.key,
                tooltip: if e.tooltip.is_empty() {
                    e.app.clone()
                } else {
                    e.tooltip.clone()
                },
                icon: e.icon.clone(),
                icon_id: e.icon_id,
            })
            .collect();
        cx.publish(TrayState { icons });
    }
}

fn key_of(nid: &NotifyIconData32) -> TrayKey {
    if nid.flags & NIF_GUID != 0 && nid.guid != GUID::zeroed() {
        TrayKey::Guid(nid.guid.to_u128())
    } else {
        TrayKey::Id {
            hwnd: nid.hwnd as i32 as isize,
            uid: nid.uid,
        }
    }
}

/// The text up to the first line break or NUL.
fn first_line(text: &[u16]) -> String {
    let end = text.iter().position(|&c| c == 0).unwrap_or(text.len());
    String::from_utf16_lossy(&text[..end])
        .lines()
        .next()
        .unwrap_or("")
        .trim()
        .to_string()
}

/// The name of the program that owns `hwnd`: its executable's file name
/// without `.exe`, or "" when it cannot be read.
fn app_name(hwnd: isize) -> String {
    let mut pid = 0u32;
    unsafe { GetWindowThreadProcessId(HWND(hwnd as *mut _), Some(&mut pid)) };
    if pid == 0 {
        return String::new();
    }
    let Ok(process) = (unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) })
    else {
        return String::new();
    };
    let mut buf = [0u16; 1024];
    let mut len = buf.len() as u32;
    let ok = unsafe {
        QueryFullProcessImageNameW(
            process,
            PROCESS_NAME_WIN32,
            windows::core::PWSTR(buf.as_mut_ptr()),
            &mut len,
        )
    }
    .is_ok();
    unsafe {
        let _ = CloseHandle(process);
    }
    if !ok {
        return String::new();
    }
    let path = String::from_utf16_lossy(&buf[..len as usize]);
    std::path::Path::new(&path)
        .file_stem()
        .map(|stem| stem.to_string_lossy().into_owned())
        .unwrap_or_default()
}

fn hash_icon(icon: &Icon) -> u64 {
    let mut hasher = DefaultHasher::new();
    (icon.width, icon.height).hash(&mut hasher);
    icon.bgra.hash(&mut hasher);
    hasher.finish()
}

/// Put the window at the top of the topmost band, so `FindWindow` meets it
/// before Explorer's taskbar, with the taskbar's rectangle: programs that find
/// "the taskbar" this way also read where it is (gpui does, to place popups).
/// The window is never shown, so it covers nothing.
fn raise(hwnd: HWND) {
    let mut rect = RECT::default();
    let explorer =
        explorer_tray().filter(|&explorer| unsafe { GetWindowRect(explorer, &mut rect) }.is_ok());
    let (flags, rect) = match explorer {
        Some(_) => (SWP_NOACTIVATE, rect),
        None => (SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE, RECT::default()),
    };
    unsafe {
        let _ = SetWindowPos(
            hwnd,
            Some(HWND_TOPMOST),
            rect.left,
            rect.top,
            rect.right - rect.left,
            rect.bottom - rect.top,
            flags,
        );
    }
}

/// Explorer's `Shell_TrayWnd`: the first one that is not this provider's.
fn explorer_tray() -> Option<HWND> {
    let own = OWN.with(|o| o.get());
    let mut after: Option<HWND> = None;
    loop {
        let found =
            unsafe { FindWindowExW(None, after, w!("Shell_TrayWnd"), PCWSTR::null()) }.ok()?;
        if found.0 as isize != own {
            return Some(found);
        }
        after = Some(found);
    }
}

unsafe extern "system" fn window_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if is_command_for_explorer(msg) {
        // Anything that finds "the taskbar" with FindWindow and posts it a command
        // (Start through SC_TASKLIST, the volume flyout through WM_APPCOMMAND,
        // Explorer's own WM_COMMAND ids) meant Explorer's: pass it on.
        if let Some(explorer) = explorer_tray() {
            unsafe {
                if InSendMessage().as_bool() {
                    let mut result = 0usize;
                    let _ = SendMessageTimeoutW(
                        explorer,
                        msg,
                        wp,
                        lp,
                        SMTO_ABORTIFHUNG | SMTO_NORMAL,
                        2000,
                        Some(&mut result),
                    );
                    return LRESULT(result as isize);
                }
                let _ = PostMessageW(Some(explorer), msg, wp, lp);
            }
            return LRESULT(0);
        }
    }
    if msg != WM_COPYDATA || lp.0 == 0 {
        return unsafe { DefWindowProcW(hwnd, msg, wp, lp) };
    }
    // SAFETY: for WM_COPYDATA, lParam points at a COPYDATASTRUCT that the
    // system keeps valid for the duration of this message.
    let data = unsafe { &*(lp.0 as *const COPYDATASTRUCT) };
    if data.dwData == COPYDATA_NOTIFY_ICON {
        read_notify_icon(data);
    }
    // Everything goes on to Explorer, whose answer is the caller's answer.
    let Some(explorer) = explorer_tray() else {
        // No Explorer: accept icons (they are listed here), refuse the rest.
        return LRESULT((data.dwData == COPYDATA_NOTIFY_ICON) as isize);
    };
    let mut result = 0usize;
    let sent = unsafe {
        SendMessageTimeoutW(
            explorer,
            WM_COPYDATA,
            wp,
            lp,
            SMTO_ABORTIFHUNG | SMTO_NORMAL,
            2000,
            Some(&mut result),
        )
    };
    if sent.0 == 0 {
        return LRESULT((data.dwData == COPYDATA_NOTIFY_ICON) as isize);
    }
    LRESULT(result as isize)
}

/// The messages other programs send "the taskbar" as commands. Not the
/// window's own housekeeping (creation, sizing, activation), and not
/// `TaskbarCreated`, which Explorer itself broadcasts.
fn is_command_for_explorer(msg: u32) -> bool {
    if matches!(msg, WM_COMMAND | WM_SYSCOMMAND | WM_APPCOMMAND) {
        return true;
    }
    msg >= WM_USER && msg != WM_COPYDATA && msg != taskbar_created()
}

fn taskbar_created() -> u32 {
    thread_local! {
        static ID: u32 = unsafe { RegisterWindowMessageW(w!("TaskbarCreated")) };
    }
    ID.with(|id| *id)
}

/// Copy a `Shell_NotifyIcon` call out of the message and queue it.
fn read_notify_icon(data: &COPYDATASTRUCT) {
    let header = std::mem::offset_of!(TrayNotifyData, nid);
    let len = data.cbData as usize;
    if data.lpData.is_null() || len < header + 8 {
        return;
    }
    // SAFETY: lpData holds cbData readable bytes for the duration of the message.
    let bytes = unsafe { std::slice::from_raw_parts(data.lpData as *const u8, len) };
    let signature = u32::from_ne_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]);
    if signature != SIGNATURE {
        return;
    }
    let message = u32::from_ne_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]);
    // Older callers send a shorter NOTIFYICONDATA: copy what is there, zero the rest.
    let mut nid: NotifyIconData32 = unsafe { std::mem::zeroed() };
    let take = (len - header).min(std::mem::size_of::<NotifyIconData32>());
    // SAFETY: `take` bytes fit both the source slice and the plain-data struct.
    unsafe {
        std::ptr::copy_nonoverlapping(
            bytes[header..].as_ptr(),
            (&mut nid as *mut NotifyIconData32).cast::<u8>(),
            take,
        );
    }
    let icon = (matches!(message, NIM_ADD | NIM_MODIFY) && nid.flags & NIF_ICON != 0)
        .then(|| icon_pixels(HICON(nid.hicon as i32 as isize as *mut _)))
        .flatten();
    INBOX.with(|inbox| {
        inbox.borrow_mut().push(Event { message, nid, icon });
    });
    if let Some(waker) = WAKER.with(|w| w.get()) {
        waker.wake(WAKE_INBOX);
    }
}

/// An icon's pixels: BGRA, straight alpha, top row first.
fn icon_pixels(icon: HICON) -> Option<Icon> {
    if icon.is_invalid() {
        return None;
    }
    let mut info = ICONINFO::default();
    unsafe { GetIconInfo(icon, &mut info) }.ok()?;
    let (color, mask) = (info.hbmColor, info.hbmMask);
    let result = (|| {
        if color.is_invalid() {
            // A monochrome icon: rare in the tray, not drawn.
            return None;
        }
        let (width, height, mut bgra) = dib_pixels(color)?;
        if bgra.chunks_exact(4).all(|p| p[3] == 0) {
            // No alpha channel: the mask says what is transparent (white).
            let (mw, mh, mask_px) = dib_pixels(mask)?;
            if (mw, mh) != (width, height) {
                return None;
            }
            for (p, m) in bgra.chunks_exact_mut(4).zip(mask_px.chunks_exact(4)) {
                p[3] = if m[0] == 0 { 255 } else { 0 };
            }
        }
        Some(Icon {
            width,
            height,
            bgra,
        })
    })();
    unsafe {
        if !color.is_invalid() {
            let _ = DeleteObject(HGDIOBJ(color.0));
        }
        if !mask.is_invalid() {
            let _ = DeleteObject(HGDIOBJ(mask.0));
        }
    }
    result
}

/// A bitmap's pixels as 32-bit BGRA, top row first, alpha as stored.
fn dib_pixels(bitmap: HBITMAP) -> Option<(u32, u32, Vec<u8>)> {
    let mut bm = BITMAP::default();
    let got = unsafe {
        GetObjectW(
            HGDIOBJ(bitmap.0),
            std::mem::size_of::<BITMAP>() as i32,
            Some((&mut bm as *mut BITMAP).cast()),
        )
    };
    if got == 0 || bm.bmWidth <= 0 || bm.bmHeight == 0 || bm.bmWidth > 256 {
        return None;
    }
    let (width, height) = (bm.bmWidth as u32, bm.bmHeight.unsigned_abs().min(256));
    let mut info = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: width as i32,
            biHeight: -(height as i32),
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    };
    let mut bgra = vec![0u8; (width * height * 4) as usize];
    let lines = unsafe {
        let dc = GetDC(None);
        let lines = GetDIBits(
            dc,
            bitmap,
            0,
            height,
            Some(bgra.as_mut_ptr().cast()),
            &mut info,
            DIB_RGB_COLORS,
        );
        ReleaseDC(None, dc);
        lines
    };
    (lines == height as i32).then_some((width, height, bgra))
}

/// Pass a click to the icon's app, as Explorer would.
fn click(entry: &Entry, button: TrayButton) {
    if entry.callback == 0 {
        return;
    }
    let hwnd = HWND(entry.hwnd as *mut _);
    let mut at = POINT::default();
    unsafe {
        let _ = GetCursorPos(&mut at);
        let mut pid = 0u32;
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        if pid != 0 {
            // The app opens a menu or a window: let it take the foreground.
            let _ = AllowSetForegroundWindow(pid);
        }
    }
    let messages: &[u32] = match button {
        TrayButton::Left if entry.version >= VERSION_4 => {
            &[WM_LBUTTONDOWN, WM_LBUTTONUP, NIN_SELECT]
        }
        TrayButton::Left => &[WM_LBUTTONDOWN, WM_LBUTTONUP],
        TrayButton::Right if entry.version >= VERSION_4 => {
            &[WM_RBUTTONDOWN, WM_RBUTTONUP, WM_CONTEXTMENU]
        }
        TrayButton::Right => &[WM_RBUTTONDOWN, WM_RBUTTONUP],
    };
    for &message in messages {
        let (wparam, lparam) = callback_params(entry, message, at);
        unsafe {
            let _ = PostMessageW(Some(hwnd), entry.callback, wparam, lparam);
        }
    }
}

/// The callback message's parameters: version 4 puts the pointer position in
/// `wParam` and the message and id in `lParam`; older ones send the id and the
/// message.
fn callback_params(entry: &Entry, message: u32, at: POINT) -> (WPARAM, LPARAM) {
    if entry.version >= VERSION_4 {
        let wparam = ((at.x as u16) as usize) | (((at.y as u16) as usize) << 16);
        let lparam = (message & 0xFFFF) as isize | (((entry.uid & 0xFFFF) as isize) << 16);
        (WPARAM(wparam), LPARAM(lparam))
    } else {
        (WPARAM(entry.uid as usize), LPARAM(message as isize))
    }
}

/// The helper process's argument (`winiri-shell --tray-host`).
pub const HOST_ARG: &str = "--tray-host";

/// The helper process: run the stand-in tray, write each state as a JSON line
/// to stdout and read commands as JSON lines from stdin. Ends when stdin closes
/// (the bar quit or died), which also takes the stand-in window away.
pub fn run_host() -> std::process::ExitCode {
    use std::io::{BufRead, Write};
    let provider = match super::Provider::<TrayHost>::start() {
        Ok(provider) => provider,
        Err(e) => {
            tracing::error!("tray host: {e}");
            return std::process::ExitCode::FAILURE;
        }
    };
    let commander = provider.commander();
    std::thread::spawn(move || {
        for line in std::io::stdin().lock().lines() {
            let Ok(line) = line else { break };
            match serde_json::from_str::<TrayCommand>(&line) {
                Ok(command) => commander.send(command),
                Err(e) => tracing::warn!("tray host: unreadable command: {e}"),
            }
        }
        std::process::exit(0);
    });
    let mut out = std::io::stdout().lock();
    while let Ok(state) = provider.updates.recv_blocking() {
        let Ok(line) = serde_json::to_string(&state) else {
            continue;
        };
        if writeln!(out, "{line}").and_then(|()| out.flush()).is_err() {
            break;
        }
    }
    std::process::ExitCode::SUCCESS
}

/// Proxy wake tags.
const WAKE_STATE: usize = 1;
const WAKE_EXITED: usize = 2;
const TIMER_RESTART: usize = 3;
/// How many times in a row a helper that keeps dying is started again.
const MAX_RESTARTS: u32 = 5;

/// The bar's tray provider: runs the helper process ([`run_host`]) and
/// relays its states and the clicks.
pub struct Tray {
    child: Option<std::process::Child>,
    stdin: Option<std::process::ChildStdin>,
    latest: std::sync::Arc<std::sync::Mutex<Option<TrayState>>>,
    restarts: u32,
}

impl Service for Tray {
    type State = TrayState;
    type Command = TrayCommand;
    const NAME: &'static str = "tray";

    fn start(cx: &Context<TrayState>) -> anyhow::Result<Self> {
        let mut tray = Tray {
            child: None,
            stdin: None,
            latest: Default::default(),
            restarts: 0,
        };
        tray.spawn(cx)?;
        cx.publish(TrayState::default());
        Ok(tray)
    }

    fn wake(&mut self, tag: usize, cx: &Context<TrayState>) {
        match tag {
            WAKE_STATE => {
                let latest = self.latest.lock().unwrap_or_else(|e| e.into_inner()).take();
                if let Some(state) = latest {
                    self.restarts = 0;
                    cx.publish(state);
                }
            }
            WAKE_EXITED => {
                self.stop_helper();
                cx.publish(TrayState::default());
                if self.restarts < MAX_RESTARTS {
                    self.restarts += 1;
                    let after = Duration::from_secs(2 * u64::from(self.restarts));
                    tracing::warn!(?after, "tray: the helper stopped; starting it again");
                    cx.set_timer(TIMER_RESTART, after, false);
                } else {
                    tracing::error!("tray: the helper keeps stopping; giving up");
                }
            }
            TIMER_RESTART => {
                if let Err(e) = self.spawn(cx) {
                    tracing::warn!("tray: could not start the helper: {e:#}");
                }
            }
            _ => {}
        }
    }

    fn command(&mut self, command: TrayCommand, _cx: &Context<TrayState>) {
        use std::io::Write;
        let (Some(stdin), Ok(line)) = (self.stdin.as_mut(), serde_json::to_string(&command)) else {
            return;
        };
        let _ = writeln!(stdin, "{line}").and_then(|()| stdin.flush());
    }
}

impl Tray {
    fn spawn(&mut self, cx: &Context<TrayState>) -> anyhow::Result<()> {
        use anyhow::Context as _;
        use std::io::BufRead;
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        let exe = std::env::current_exe().context("current_exe")?;
        let mut child = std::process::Command::new(exe)
            .arg(HOST_ARG)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null())
            .creation_flags(CREATE_NO_WINDOW)
            .spawn()
            .context("starting the tray helper")?;
        let stdout = child.stdout.take().context("the tray helper's stdout")?;
        self.stdin = child.stdin.take();
        self.child = Some(child);
        let (latest, waker) = (self.latest.clone(), cx.waker());
        std::thread::Builder::new()
            .name("tray-helper".into())
            .spawn(move || {
                for line in std::io::BufReader::new(stdout).lines() {
                    let Ok(line) = line else { break };
                    if let Ok(state) = serde_json::from_str::<TrayState>(&line) {
                        *latest.lock().unwrap_or_else(|e| e.into_inner()) = Some(state);
                        waker.wake(WAKE_STATE);
                    }
                }
                waker.wake(WAKE_EXITED);
            })
            .context("the tray helper's reader thread")?;
        Ok(())
    }

    fn stop_helper(&mut self) {
        // Closing stdin ends the helper; kill it in case it hangs.
        self.stdin = None;
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

impl Drop for Tray {
    fn drop(&mut self) {
        self.stop_helper();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn states_and_commands_survive_the_pipe() {
        let state = TrayState {
            icons: vec![TrayIcon {
                key: TrayKey::Guid(u128::MAX - 7),
                tooltip: "Sync".into(),
                icon: Some(Icon {
                    width: 1,
                    height: 1,
                    bgra: vec![1, 2, 3, 255],
                }),
                icon_id: 42,
            }],
        };
        let line = serde_json::to_string(&state).unwrap();
        assert!(!line.contains('\n'));
        assert_eq!(serde_json::from_str::<TrayState>(&line).unwrap(), state);
        let command = TrayCommand::Click {
            key: TrayKey::Id { hwnd: -5, uid: 9 },
            button: TrayButton::Right,
        };
        let back: TrayCommand =
            serde_json::from_str(&serde_json::to_string(&command).unwrap()).unwrap();
        let TrayCommand::Click { key, button } = back;
        assert_eq!(
            (key, button),
            (TrayKey::Id { hwnd: -5, uid: 9 }, TrayButton::Right)
        );
    }

    #[test]
    fn the_wire_layout_matches_windows() {
        // NOTIFYICONDATAW with 32-bit handles: 956 bytes; with the header, 964.
        assert_eq!(std::mem::size_of::<NotifyIconData32>(), 956);
        assert_eq!(std::mem::size_of::<TrayNotifyData>(), 964);
    }

    #[test]
    fn a_tooltip_keeps_its_first_line() {
        let mut tip = [0u16; 128];
        for (i, c) in "Battery: 80%\nCharging".encode_utf16().enumerate() {
            tip[i] = c;
        }
        assert_eq!(first_line(&tip), "Battery: 80%");
        assert_eq!(first_line(&[0u16; 4]), "");
    }

    fn entry(version: u32) -> Entry {
        Entry {
            key: TrayKey::Id { hwnd: 1, uid: 7 },
            hwnd: 1,
            uid: 7,
            callback: WM_USER + 1,
            version,
            tooltip: String::new(),
            app: String::new(),
            icon: None,
            icon_id: 0,
            hidden: false,
        }
    }

    #[test]
    fn callbacks_follow_the_icon_version() {
        let at = POINT { x: 300, y: 40 };
        let (w, l) = callback_params(&entry(4), WM_CONTEXTMENU, at);
        assert_eq!(w.0, 300 | (40 << 16));
        assert_eq!(l.0, WM_CONTEXTMENU as isize | (7 << 16));
        let (w, l) = callback_params(&entry(0), WM_RBUTTONUP, at);
        assert_eq!(w.0, 7);
        assert_eq!(l.0, WM_RBUTTONUP as isize);
    }

    #[test]
    fn icons_apply_add_modify_hide_and_delete() {
        let mut tray = TrayHost {
            hwnd: HWND(std::ptr::null_mut()),
            entries: Vec::new(),
        };
        let mut nid: NotifyIconData32 = unsafe { std::mem::zeroed() };
        nid.hwnd = 0x1234;
        nid.uid = 3;
        nid.flags = NIF_MESSAGE | NIF_TIP;
        nid.callback_message = WM_USER + 5;
        for (i, c) in "Sync".encode_utf16().enumerate() {
            nid.tip[i] = c;
        }
        tray.apply(Event {
            message: NIM_ADD,
            nid,
            icon: None,
        });
        assert_eq!(tray.entries.len(), 1);
        assert_eq!(tray.entries[0].tooltip, "Sync");

        let mut hide = nid;
        hide.flags = NIF_STATE;
        hide.state = NIS_HIDDEN;
        hide.state_mask = NIS_HIDDEN;
        tray.apply(Event {
            message: NIM_MODIFY,
            nid: hide,
            icon: None,
        });
        assert!(tray.entries[0].hidden);
        assert_eq!(
            tray.entries[0].tooltip, "Sync",
            "a modify keeps what it does not set"
        );

        let mut version = nid;
        version.timeout_or_version = 4;
        tray.apply(Event {
            message: NIM_SETVERSION,
            nid: version,
            icon: None,
        });
        assert_eq!(tray.entries[0].version, 4);

        tray.apply(Event {
            message: NIM_DELETE,
            nid,
            icon: None,
        });
        assert!(tray.entries.is_empty());
    }
}
