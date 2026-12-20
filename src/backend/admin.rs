//! One consented helper per manager. The manager owns a private, single-client
//! pipe. The elevated side opens it with anonymous SQOS, checks the OS-reported
//! server process and independently authorizes every window.
use super::privilege::AdminWindowAccess;
use crate::utils::Rect;
use anyhow::{ensure, Context, Result};
use parking_lot::Mutex;
use std::collections::HashMap;
use std::fs::{File, OpenOptions};
use std::io::{Read, Write};
use std::os::windows::ffi::OsStrExt;
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::windows::named_pipe::ServerOptions;
use windows::core::{w, PCWSTR, PWSTR};
use windows::Win32::Foundation::{HANDLE, HWND, RECT};
use windows::Win32::Graphics::Gdi::{
    GetMonitorInfoW, MonitorFromRect, MONITORINFO, MONITOR_DEFAULTTONEAREST,
};
use windows::Win32::Security::*;
use windows::Win32::System::Com::{CoCreateGuid, CoTaskMemFree};
use windows::Win32::System::Pipes::{GetNamedPipeClientProcessId, GetNamedPipeServerProcessId};
use windows::Win32::System::RemoteDesktop::ProcessIdToSessionId;
use windows::Win32::System::Threading::*;
use windows::Win32::UI::Shell::*;
use windows::Win32::UI::WindowsAndMessaging::*;

const MANAGER: &str = "winiri.exe";
const HELPER: &str = "winiri-elevated.exe";
const HELLO: u8 = 1;
const DEADLINE: Duration = Duration::from_millis(150);
const SIZE: usize = 29;
type Packet = [u8; SIZE];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Action {
    Place(Rect),
    Show,
    Hide,
    Focus,
}

impl Action {
    fn encode(self, hwnd: isize, pid: u32) -> Packet {
        let mut packet = [0; SIZE];
        packet[0] = match self {
            Self::Place(rect) => {
                for (bytes, value) in packet[13..].chunks_exact_mut(4).zip([
                    rect.loc.x,
                    rect.loc.y,
                    rect.size.w as i32,
                    rect.size.h as i32,
                ]) {
                    bytes.copy_from_slice(&value.to_le_bytes());
                }
                1
            }
            Self::Show => 2,
            Self::Hide => 3,
            Self::Focus => 4,
        };
        packet[1..9].copy_from_slice(&(hwnd as i64).to_le_bytes());
        packet[9..13].copy_from_slice(&pid.to_le_bytes());
        packet
    }

    fn decode(packet: Packet) -> Option<(isize, u32, Self)> {
        let hwnd = isize::try_from(i64::from_le_bytes(packet[1..9].try_into().ok()?)).ok()?;
        let pid = u32::from_le_bytes(packet[9..13].try_into().ok()?);
        if hwnd == 0 || pid == 0 {
            return None;
        }
        let action = match packet[0] {
            1 => {
                let mut fields = packet[13..]
                    .chunks_exact(4)
                    .map(|v| i32::from_le_bytes(v.try_into().unwrap()));
                let (x, y, w, h) = (
                    fields.next()?,
                    fields.next()?,
                    fields.next()?,
                    fields.next()?,
                );
                if !(-131072..=131072).contains(&x)
                    || !(-131072..=131072).contains(&y)
                    || !(1..=65536).contains(&w)
                    || !(1..=65536).contains(&h)
                {
                    return None;
                }
                Self::Place(Rect::new(x, y, w as u32, h as u32))
            }
            _ if packet[13..].iter().any(|&v| v != 0) => return None,
            2 => Self::Show,
            3 => Self::Hide,
            4 => Self::Focus,
            _ => return None,
        };
        Some((hwnd, pid, action))
    }
}

fn installation(name: &str) -> Result<PathBuf> {
    // Never resolve the privileged executable through PATH, a config value,
    // the working directory, or an inherited ProgramFiles environment variable.
    let root = unsafe {
        let ptr = SHGetKnownFolderPath(&FOLDERID_ProgramFiles, KF_FLAG_DEFAULT, None)?;
        let path = ptr.to_string();
        CoTaskMemFree(Some(ptr.0.cast()));
        PathBuf::from(path?)
    };
    let dir = root.join("Winiri");
    let protected = root.canonicalize()?.join("Winiri");
    let expected = dir.join(name);
    ensure!(
        std::env::current_exe()?.canonicalize()? == protected.join(name)
            && expected.canonicalize()? == protected.join(name),
        "Administrator windows require the default Program Files installation"
    );
    Ok(dir)
}

fn handle(h: &impl AsRawHandle) -> HANDLE {
    HANDLE(h.as_raw_handle())
}

fn process(pid: u32) -> Result<OwnedHandle> {
    unsafe {
        let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid)?;
        Ok(OwnedHandle::from_raw_handle(h.0))
    }
}

fn token(process: HANDLE) -> Result<OwnedHandle> {
    unsafe {
        let mut h = HANDLE::default();
        OpenProcessToken(process, TOKEN_QUERY, &mut h)?;
        Ok(OwnedHandle::from_raw_handle(h.0))
    }
}

fn elevated(token: HANDLE) -> Result<bool> {
    let mut flag = TOKEN_ELEVATION::default();
    let mut size = 0;
    unsafe {
        GetTokenInformation(
            token,
            TokenElevation,
            Some((&mut flag as *mut TOKEN_ELEVATION).cast()),
            std::mem::size_of_val(&flag) as u32,
            &mut size,
        )?;
    }
    Ok(flag.TokenIsElevated != 0)
}

struct User(Vec<u64>);
impl User {
    fn read(token: HANDLE) -> Result<Self> {
        let mut size = 0;
        unsafe {
            let _ = GetTokenInformation(token, TokenUser, None, 0, &mut size);
            ensure!(size as usize >= std::mem::size_of::<TOKEN_USER>());
            let mut buf = vec![0u64; (size as usize).div_ceil(8)];
            GetTokenInformation(
                token,
                TokenUser,
                Some(buf.as_mut_ptr().cast()),
                size,
                &mut size,
            )?;
            Ok(Self(buf))
        }
    }
    fn sid(&self) -> PSID {
        unsafe { (*self.0.as_ptr().cast::<TOKEN_USER>()).User.Sid }
    }
}

fn session(pid: u32) -> Result<u32> {
    let mut id = 0;
    unsafe {
        ProcessIdToSessionId(pid, &mut id)?;
    }
    Ok(id)
}

struct Identity {
    user: User,
    session: u32,
}
impl Identity {
    fn authorize(&self, pid: u32, must_be_elevated: bool) -> Result<OwnedHandle> {
        ensure!(pid != std::process::id() && session(pid)? == self.session);
        let proc = process(pid)?;
        let tok = token(handle(&proc))?;
        ensure!(elevated(handle(&tok))? == must_be_elevated);
        let owner = User::read(handle(&tok))?;
        unsafe {
            EqualSid(owner.sid(), self.user.sid())?;
        }
        Ok(proc)
    }
}

fn window_pid(hwnd: HWND) -> u32 {
    let mut pid = 0;
    unsafe {
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
    }
    pid
}

fn target(identity: &Identity, raw: isize, pid: u32) -> Result<(HWND, OwnedHandle)> {
    let hwnd = HWND(raw as _);
    let proc = identity.authorize(pid, true)?;
    unsafe {
        ensure!(window_pid(hwnd) == pid && IsWindow(hwnd).as_bool());
        ensure!(
            GetAncestor(hwnd, GA_ROOT) == hwnd
                && hwnd != GetDesktopWindow()
                && hwnd != GetShellWindow()
        );
        ensure!(GetWindowLongW(hwnd, GWL_STYLE) as u32 & WS_CHILD.0 == 0);
        ensure!(
            GetWindowLongW(hwnd, GWL_EXSTYLE) as u32 & (WS_EX_TOOLWINDOW.0 | WS_EX_NOACTIVATE.0)
                == 0
        );
    }
    Ok((hwnd, proc))
}

struct Windows {
    identity: Identity,
    hidden: HashMap<isize, u32>,
    // Keep the first frame so a disconnect cannot strand a scrolled tile.
    original: HashMap<(isize, u32), RECT>,
}

fn fit_to_work_area(rect: RECT, work: RECT) -> Option<RECT> {
    let width = rect
        .right
        .checked_sub(rect.left)?
        .min(work.right.checked_sub(work.left)?);
    let height = rect
        .bottom
        .checked_sub(rect.top)?
        .min(work.bottom.checked_sub(work.top)?);
    if width <= 0 || height <= 0 {
        return None;
    }
    let left = rect.left.clamp(work.left, work.right - width);
    let top = rect.top.clamp(work.top, work.bottom - height);
    Some(RECT {
        left,
        top,
        right: left + width,
        bottom: top + height,
    })
}

fn recover_frame(hwnd: HWND, original: RECT) {
    let mut info = MONITORINFO {
        cbSize: std::mem::size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    unsafe {
        if IsIconic(hwnd).as_bool() || IsZoomed(hwnd).as_bool() {
            return;
        }
        let monitor = MonitorFromRect(&original, MONITOR_DEFAULTTONEAREST);
        if !GetMonitorInfoW(monitor, &mut info).as_bool() {
            return;
        }
        if let Some(rect) = fit_to_work_area(original, info.rcWork) {
            let _ = SetWindowPos(
                hwnd,
                HWND::default(),
                rect.left,
                rect.top,
                rect.right - rect.left,
                rect.bottom - rect.top,
                SWP_ASYNCWINDOWPOS | SWP_NOZORDER | SWP_NOACTIVATE,
            );
        }
    }
}

impl Windows {
    fn apply(&mut self, packet: Packet) -> Result<()> {
        let (raw, pid, action) = Action::decode(packet).context("Invalid window operation")?;
        let (hwnd, _proc) = target(&self.identity, raw, pid)?;
        unsafe {
            match action {
                Action::Place(rect) => {
                    if let std::collections::hash_map::Entry::Vacant(entry) =
                        self.original.entry((raw, pid))
                    {
                        let mut original = RECT::default();
                        GetWindowRect(hwnd, &mut original)?;
                        entry.insert(original);
                    }
                    SetWindowPos(
                        hwnd,
                        HWND::default(),
                        rect.loc.x,
                        rect.loc.y,
                        rect.size.w as i32,
                        rect.size.h as i32,
                        SWP_ASYNCWINDOWPOS | SWP_NOZORDER | SWP_NOACTIVATE | SWP_NOCOPYBITS,
                    )?;
                }
                Action::Focus => {
                    ensure!(IsWindowVisible(hwnd).as_bool() && !IsIconic(hwnd).as_bool());
                    ensure!(SetForegroundWindow(hwnd).as_bool());
                }
                Action::Hide => {
                    ensure!(IsWindowVisible(hwnd).as_bool() && !IsIconic(hwnd).as_bool());
                    ensure!(ShowWindowAsync(hwnd, SW_HIDE).as_bool());
                    self.hidden.insert(raw, pid);
                }
                Action::Show => {
                    ensure!(self.hidden.get(&raw) == Some(&pid));
                    ensure!(ShowWindowAsync(hwnd, SW_SHOWNA).as_bool());
                    self.hidden.remove(&raw);
                }
            }
        }
        Ok(())
    }
}

impl Drop for Windows {
    fn drop(&mut self) {
        for (&(raw, pid), &original) in &self.original {
            if let Ok((hwnd, _proc)) = target(&self.identity, raw, pid) {
                recover_frame(hwnd, original);
            }
        }
        // On disable or a manager crash, undo only this session's own hides.
        for (&raw, &pid) in &self.hidden {
            if let Ok((hwnd, _proc)) = target(&self.identity, raw, pid) {
                unsafe {
                    let _ = ShowWindowAsync(hwnd, SW_SHOWNA);
                }
            }
        }
    }
}

fn pipe_name(id: &str) -> Result<String> {
    ensure!(id.len() == 32 && id.bytes().all(|b| b.is_ascii_hexdigit()));
    Ok(format!(r"\\.\pipe\winiri-admin-{id}"))
}

/// Entry point for the separate elevated binary. No config, general IPC,
/// program launch, arbitrary window messages, key injection, or file operations.
pub fn run_helper() -> Result<()> {
    let dir = installation(HELPER)?;
    let own = token(unsafe { GetCurrentProcess() })?;
    ensure!(elevated(handle(&own))?);
    let identity = Identity {
        user: User::read(handle(&own))?,
        session: session(std::process::id())?,
    };
    let mut args = std::env::args().skip(1);
    let name = pipe_name(&args.next().context("Missing pipe ID")?)?;
    ensure!(args.next().is_none());
    // Explicit SECURITY_ANONYMOUS prevents the server impersonating this client.
    let pipe = OpenOptions::new()
        .read(true)
        .write(true)
        .security_qos_flags(0)
        .open(name)?;
    let mut pid = 0;
    unsafe {
        GetNamedPipeServerProcessId(handle(&pipe), &mut pid)?;
    }
    let manager = identity.authorize(pid, false)?;
    let mut buf = [0u16; 32768];
    let mut len = buf.len() as u32;
    unsafe {
        QueryFullProcessImageNameW(
            handle(&manager),
            PROCESS_NAME_FORMAT(0),
            PWSTR(buf.as_mut_ptr()),
            &mut len,
        )?;
    }
    let image = PathBuf::from(String::from_utf16(&buf[..len as usize])?);
    ensure!(image.canonicalize()? == dir.join(MANAGER).canonicalize()?);
    serve(pipe, identity)
}

fn serve(mut pipe: File, identity: Identity) -> Result<()> {
    let mut windows = Windows {
        identity,
        hidden: HashMap::new(),
        original: HashMap::new(),
    };
    pipe.write_all(&[HELLO])?;
    let mut packet = [0; SIZE];
    while pipe.read_exact(&mut packet).is_ok() {
        pipe.write_all(&[u8::from(windows.apply(packet).is_ok())])?;
    }
    Ok(())
}

type Request = (Packet, mpsc::SyncSender<bool>);
type Sender = tokio::sync::mpsc::Sender<Request>;
static CONNECTION: Mutex<Option<Sender>> = Mutex::new(None);
static FAILURE: Mutex<Option<String>> = Mutex::new(None);

pub fn status() -> String {
    match CONNECTION.lock().as_ref() {
        Some(sender) if !sender.is_closed() => "Helper active".into(),
        Some(_) => "Helper disconnected. Restart Winiri to retry.".into(),
        None => FAILURE
            .lock()
            .clone()
            .unwrap_or_else(|| "Helper inactive".into()),
    }
}

pub fn stop() {
    CONNECTION.lock().take();
    FAILURE.lock().take();
}

fn launch(exe: &Path, id: &str) -> Result<OwnedHandle> {
    let file: Vec<_> = exe.as_os_str().encode_wide().chain([0]).collect();
    let params: Vec<_> = id.encode_utf16().chain([0]).collect();
    unsafe {
        let mut info = SHELLEXECUTEINFOW {
            cbSize: std::mem::size_of::<SHELLEXECUTEINFOW>() as u32,
            fMask: SEE_MASK_NOCLOSEPROCESS | SEE_MASK_NOASYNC | SEE_MASK_FLAG_NO_UI,
            lpVerb: w!("runas"),
            lpFile: PCWSTR(file.as_ptr()),
            lpParameters: PCWSTR(params.as_ptr()),
            nShow: SW_HIDE.0,
            ..Default::default()
        };
        ShellExecuteExW(&mut info).context("Windows declined or could not start the helper")?;
        ensure!(!info.hProcess.is_invalid());
        Ok(OwnedHandle::from_raw_handle(info.hProcess.0))
    }
}

/// Only daemon startup can ask for consent. A reload never opens a UAC prompt.
pub fn start() -> Result<()> {
    if AdminWindowAccess::current() != AdminWindowAccess::None {
        return Ok(());
    }
    let (ready, result) = mpsc::sync_channel(1);
    std::thread::Builder::new()
        .name("winiri-admin".into())
        .spawn(move || {
            let run = || -> Result<()> {
                let runtime = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()?;
                runtime.block_on(worker(&ready))
            };
            if let Err(err) = run() {
                let _ = ready.try_send(Err(err));
            }
        })?;
    match result.recv()? {
        Ok(sender) => {
            *CONNECTION.lock() = Some(sender);
            Ok(())
        }
        Err(error) => {
            *FAILURE.lock() = Some(format!("{error:#}"));
            Err(error)
        }
    }
}

async fn worker(ready: &mpsc::SyncSender<Result<Sender>>) -> Result<()> {
    let dir = installation(MANAGER)?;
    let exe = dir.join(HELPER);
    ensure!(
        exe.canonicalize().context("Helper is missing")? == dir.canonicalize()?.join(HELPER),
        "Unexpected helper path"
    );
    let id = format!("{:032x}", unsafe { CoCreateGuid()? }.to_u128());
    let mut server = ServerOptions::new()
        .first_pipe_instance(true)
        .max_instances(1)
        .reject_remote_clients(true)
        .create(pipe_name(&id)?)?;
    let child = launch(&exe, &id)?;
    tokio::time::timeout(Duration::from_secs(10), async {
        server.connect().await?;
        let mut pid = 0;
        unsafe {
            GetNamedPipeClientProcessId(handle(&server), &mut pid)?;
            ensure!(
                pid != 0 && pid == GetProcessId(handle(&child)),
                "Unexpected pipe client"
            );
        }
        ensure!(server.read_u8().await? == HELLO);
        Ok::<_, anyhow::Error>(())
    })
    .await
    .context("Helper startup timed out")??;

    let (tx, mut rx) = tokio::sync::mpsc::channel::<Request>(8);
    ready
        .send(Ok(tx))
        .map_err(|_| anyhow::anyhow!("Manager stopped"))?;
    loop {
        let request = tokio::select! {
            request = rx.recv() => request,
            _ = server.read_u8() => break, // disconnected or unsolicited data
        };
        let Some((packet, reply)) = request else {
            break;
        };
        let accepted = tokio::time::timeout(DEADLINE, async {
            server.write_all(&packet).await?;
            server.read_u8().await
        })
        .await??;
        let _ = reply.send(accepted == 1);
    }
    Ok(())
}

/// Normal windows stay on the existing path. Token queries can fail across
/// integrity levels, so let the helper make the final decision in that case.
pub(super) fn request(raw: isize, action: Action) -> bool {
    let Some(sender) = CONNECTION.lock().clone() else {
        return false;
    };
    if sender.is_closed() {
        return false;
    }
    let pid = window_pid(HWND(raw as _));
    if pid == 0 || pid == std::process::id() {
        return false;
    }
    if matches!(
        process(pid)
            .and_then(|p| token(handle(&p)))
            .and_then(|t| elevated(handle(&t))),
        Ok(false)
    ) {
        return false;
    }
    let (reply, rx) = mpsc::sync_channel(1);
    if sender.try_send((action.encode(raw, pid), reply)).is_err() {
        return false;
    }
    rx.recv_timeout(DEADLINE).unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recover_frame_returns_a_real_hidden_window_to_the_work_area() {
        // Use an invisible native window owned by this thread, so no running
        // application is moved and SetWindowPos is synchronous.
        unsafe {
            let hwnd = CreateWindowExW(
                WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
                w!("STATIC"),
                w!("Winiri frame recovery test"),
                WS_POPUP,
                -24000,
                -20000,
                320,
                200,
                None,
                None,
                None,
                None,
            )
            .unwrap();
            let mut work = RECT::default();
            SystemParametersInfoW(
                SPI_GETWORKAREA,
                0,
                Some((&mut work as *mut RECT).cast()),
                SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
            )
            .unwrap();
            let original = RECT {
                left: work.left + 10,
                top: work.top + 10,
                right: work.left + 250,
                bottom: work.top + 170,
            };
            recover_frame(hwnd, original);
            let mut actual = RECT::default();
            let result = GetWindowRect(hwnd, &mut actual);
            let visible = IsWindowVisible(hwnd).as_bool();
            DestroyWindow(hwnd).unwrap();
            result.unwrap();
            assert!(!visible);
            assert_eq!(actual, original);
        }
    }

    #[test]
    fn disconnect_recovers_offscreen_windows_on_their_monitor() {
        let work = RECT {
            left: -1920,
            top: 0,
            right: 0,
            bottom: 1040,
        };
        let original = RECT {
            left: -2800,
            top: -24,
            right: -1800,
            bottom: 676,
        };
        let recovered = fit_to_work_area(original, work).unwrap();
        assert_eq!((recovered.left, recovered.top), (-1920, 0));
        assert_eq!((recovered.right, recovered.bottom), (-920, 700));
        assert!(fit_to_work_area(RECT::default(), work).is_none());
    }

    #[test]
    fn fixed_protocol_rejects_unknown_operations_and_bad_targets() {
        for op in [
            Action::Show,
            Action::Hide,
            Action::Focus,
            Action::Place(Rect::new(-1600, 10, 1024, 768)),
        ] {
            assert_eq!(Action::decode(op.encode(12, 34)), Some((12, 34, op)));
            assert!(Action::decode(op.encode(0, 34)).is_none());
            assert!(Action::decode(op.encode(12, 0)).is_none());
        }
        for tag in 5..=255 {
            let mut packet = Action::Show.encode(12, 34);
            packet[0] = tag;
            assert!(Action::decode(packet).is_none());
        }
        assert!(Action::decode(Action::Place(Rect::new(0, 0, 0, 100)).encode(12, 34)).is_none());
        let mut packet = Action::Hide.encode(12, 34);
        packet[25] = 1;
        assert!(Action::decode(packet).is_none());
    }

    #[test]
    fn pipe_id_cannot_select_a_path_or_remote_host() {
        assert_eq!(
            pipe_name(&"a".repeat(32)).unwrap(),
            format!(r"\\.\pipe\winiri-admin-{}", "a".repeat(32))
        );
        for bad in [
            "",
            r"\\server\pipe\test",
            "../../winiri",
            "zzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzz",
        ] {
            assert!(pipe_name(bad).is_err());
        }
    }

    #[test]
    fn never_target_the_helper_or_a_normal_window() {
        let own = token(unsafe { GetCurrentProcess() }).unwrap();
        let identity = Identity {
            user: User::read(handle(&own)).unwrap(),
            session: session(std::process::id()).unwrap(),
        };
        assert!(identity.authorize(std::process::id(), true).is_err());
        assert!(target(&identity, 0, 0).is_err());
        assert!(!request(0, Action::Focus));
    }
}
