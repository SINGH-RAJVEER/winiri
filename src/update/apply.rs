//! The install helper: a copy of `winiri-settings.exe` in the updates folder, started by the
//! manager as `--apply-update <plan.json>` just before it quits.  It runs outside Program Files
//! so setup can replace every file there.
//!
//! It waits for the manager to stop, checks the downloaded setup again against its checksum
//! (holding the file open so nothing can swap it), runs setup silently with one administrator
//! prompt, writes how that went to the update state and starts Winiri again: the new version
//! when setup worked, the old one when the prompt was declined or setup failed.

use super::state::{Outcome, OutcomeKind, State};
use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use std::io::Write;
use std::path::{Path, PathBuf};

/// The argument that makes `winiri-settings.exe` the helper.
pub const ARG: &str = "--apply-update";

/// What the manager asks the helper to do.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Plan {
    /// The version being installed (for the outcome and the declined marker).
    pub version: String,
    /// The downloaded setup program.
    pub setup: PathBuf,
    /// Its SHA-256 from the release, lowercase hex.
    pub sha256: String,
    /// The manager's process, which must have stopped before setup runs.
    pub wait_pid: u32,
    /// The manager to start afterwards, with the arguments it was started with.
    pub restart: PathBuf,
    pub args: Vec<String>,
}

/// How long the manager has to stop, and setup to finish.
const STOP_WAIT_MS: u32 = 60_000;
const SETUP_WAIT_MS: u32 = 30 * 60_000;

/// Setup's switches: no pages, no message boxes, no reboot, and a log beside the download.
fn setup_parameters(log: &Path) -> String {
    format!(
        "/VERYSILENT /SUPPRESSMSGBOXES /NORESTART /SP- /LOG=\"{}\"",
        log.display()
    )
}

struct Log(Option<std::fs::File>);

impl Log {
    fn open(dir: &Path) -> Self {
        Self(
            std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(dir.join("apply.log"))
                .ok(),
        )
    }
    fn line(&mut self, text: &str) {
        if let Some(file) = &mut self.0 {
            let _ = writeln!(file, "[{}] {text}", super::state::now_secs());
        }
    }
}

/// The helper's entry point.  Returns the process exit code.
pub fn run(plan_path: &Path) -> i32 {
    let dir = plan_path
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_else(|| PathBuf::from("."));
    let mut log = Log::open(&dir);
    let plan: Plan = match std::fs::read(plan_path)
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
    {
        Some(plan) => plan,
        None => {
            log.line(&format!("unreadable plan {}", plan_path.display()));
            return 2;
        }
    };
    let _ = std::fs::remove_file(plan_path);
    log.line(&format!(
        "installing Winiri {} from {}",
        plan.version,
        plan.setup.display()
    ));

    if !wait_for_exit(plan.wait_pid, STOP_WAIT_MS) {
        // Winiri is still running: leave it alone and install nothing.
        log.line("Winiri did not stop; nothing was installed");
        record(
            &dir,
            &plan.version,
            OutcomeKind::Failed,
            "Winiri did not stop in time.",
        );
        return 3;
    }

    let (kind, detail) = match install(&plan, &dir) {
        Ok(kind) => (kind, String::new()),
        Err(error) => (OutcomeKind::Failed, format!("{error:#}")),
    };
    log.line(&format!("result {kind:?} {detail}"));
    record(&dir, &plan.version, kind, &detail);
    if kind == OutcomeKind::Installed {
        let _ = std::fs::remove_file(&plan.setup);
    }

    match std::process::Command::new(&plan.restart)
        .args(&plan.args)
        .spawn()
    {
        Ok(_) => 0,
        Err(error) => {
            log.line(&format!(
                "could not start {}: {error}",
                plan.restart.display()
            ));
            4
        }
    }
}

fn record(dir: &Path, version: &str, result: OutcomeKind, detail: &str) {
    let path = dir.join("state.json");
    let mut state = State::load_from(&path);
    state.outcome = Some(Outcome {
        version: version.to_string(),
        result,
        detail: detail.to_string(),
    });
    if result == OutcomeKind::Declined {
        state.declined = Some(version.to_string());
    }
    let _ = state.save_to(&path);
}

/// Wait up to `ms` for process `pid` to end.  A process that cannot be opened has ended.
fn wait_for_exit(pid: u32, ms: u32) -> bool {
    use windows::Win32::Foundation::{CloseHandle, WAIT_OBJECT_0};
    use windows::Win32::System::Threading::{
        OpenProcess, WaitForSingleObject, PROCESS_SYNCHRONIZE,
    };
    // SAFETY: the handle is closed once, after the wait.
    unsafe {
        let Ok(process) = OpenProcess(PROCESS_SYNCHRONIZE, false, pid) else {
            return true;
        };
        let ended = WaitForSingleObject(process, ms) == WAIT_OBJECT_0;
        let _ = CloseHandle(process);
        ended
    }
}

fn install(plan: &Plan, dir: &Path) -> Result<OutcomeKind> {
    use std::os::windows::fs::OpenOptionsExt;
    // Share read only: while the file is open nobody can write, rename or delete it, so setup
    // runs exactly the bytes checked here.
    const FILE_SHARE_READ: u32 = 0x1;
    let mut file = std::fs::OpenOptions::new()
        .read(true)
        .share_mode(FILE_SHARE_READ)
        .open(&plan.setup)
        .with_context(|| format!("opening {}", plan.setup.display()))?;
    let actual = super::hash::sha256_hex(&mut file)?;
    if !actual.eq_ignore_ascii_case(&plan.sha256) {
        bail!("the downloaded setup does not match its checksum");
    }
    let kind = run_elevated(&plan.setup, &setup_parameters(&dir.join("setup.log")))?;
    drop(file);
    Ok(kind)
}

/// Run `program` with administrator rights (one UAC prompt) and wait for it.
fn run_elevated(program: &Path, parameters: &str) -> Result<OutcomeKind> {
    use windows::core::PCWSTR;
    use windows::Win32::Foundation::{CloseHandle, ERROR_CANCELLED, WAIT_OBJECT_0};
    use windows::Win32::System::Threading::{GetExitCodeProcess, WaitForSingleObject};
    use windows::Win32::UI::Shell::{
        ShellExecuteExW, SEE_MASK_NOASYNC, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW,
    };
    use windows::Win32::UI::WindowsAndMessaging::SW_HIDE;

    let wide = |s: &str| s.encode_utf16().chain(Some(0)).collect::<Vec<u16>>();
    let verb = wide("runas");
    let file = wide(&program.to_string_lossy());
    let params = wide(parameters);
    let mut info = SHELLEXECUTEINFOW {
        cbSize: std::mem::size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_NOCLOSEPROCESS | SEE_MASK_NOASYNC,
        lpVerb: PCWSTR(verb.as_ptr()),
        lpFile: PCWSTR(file.as_ptr()),
        lpParameters: PCWSTR(params.as_ptr()),
        nShow: SW_HIDE.0,
        ..Default::default()
    };
    // SAFETY: the strings outlive the call; the process handle is closed once.
    unsafe {
        if let Err(error) = ShellExecuteExW(&mut info) {
            if error.code() == ERROR_CANCELLED.to_hresult() {
                return Ok(OutcomeKind::Declined);
            }
            return Err(error).context("starting setup");
        }
        if info.hProcess.is_invalid() {
            bail!("setup started without a process to wait for");
        }
        let waited = WaitForSingleObject(info.hProcess, SETUP_WAIT_MS);
        let mut code = 0u32;
        let got = GetExitCodeProcess(info.hProcess, &mut code);
        let _ = CloseHandle(info.hProcess);
        if waited != WAIT_OBJECT_0 {
            bail!("setup is still running after 30 minutes");
        }
        got.context("reading setup's exit code")?;
        if code != 0 {
            bail!("setup ended with code {code}; see setup.log in the updates folder");
        }
    }
    Ok(OutcomeKind::Installed)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_plan_round_trips_and_setup_runs_silently_with_a_log() {
        let plan = Plan {
            version: "0.4.0".into(),
            setup: PathBuf::from(r"C:\Users\a b\AppData\Local\winiri\updates\WiniriSetup.exe"),
            sha256: "ab".repeat(32),
            wait_pid: 7,
            restart: PathBuf::from(r"C:\Program Files\Winiri\winiri.exe"),
            args: vec!["--config".into(), r"C:\cfg dir\config.kdl".into()],
        };
        let back: Plan = serde_json::from_str(&serde_json::to_string(&plan).unwrap()).unwrap();
        assert_eq!(back, plan);
        assert_eq!(
            setup_parameters(Path::new(r"C:\a b\setup.log")),
            r#"/VERYSILENT /SUPPRESSMSGBOXES /NORESTART /SP- /LOG="C:\a b\setup.log""#
        );
    }

    #[test]
    fn a_process_that_is_gone_counts_as_stopped() {
        // Pid 0 is the idle process, which cannot be opened for synchronization.
        assert!(wait_for_exit(0, 10));
        // This process is running.
        assert!(!wait_for_exit(std::process::id(), 10));
    }
}
