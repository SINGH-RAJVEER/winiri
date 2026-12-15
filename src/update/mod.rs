//! Update checks and installs (`updates { check-automatically; install-automatically }`).
//!
//! The manager looks for the latest GitHub release once a day.  When it is newer than this
//! build, a balloon says so once per version, and the tray menu offers to install it.  With
//! `install-automatically` the install starts as soon as the release is found:
//!
//! 1. the setup program for this architecture is downloaded to `%LOCALAPPDATA%\winiri\updates`
//!    and checked against the hash the release's `SHA256SUMS` lists for it ([`release`]);
//! 2. `winiri-settings.exe` is copied there as the helper ([`apply`]) and started with a plan,
//!    and the manager quits the usual way, putting every window back;
//! 3. the helper checks the download again, runs setup silently (Windows asks for
//!    administrator rights once) and starts Winiri again.
//!
//! Only a copy installed by setup installs updates: a portable or development copy is told
//! where to download the release instead.

pub mod apply;
pub mod hash;
mod net;
pub mod release;
pub mod state;

use crate::config::UpdatesConfig;
use anyhow::{anyhow, bail, Context, Result};
use parking_lot::Mutex;
use release::{Installer, Version};
use state::{OutcomeKind, State};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::Duration;
use tokio::sync::mpsc::{unbounded_channel, UnboundedReceiver, UnboundedSender};
use tracing::{info, warn};

/// The latest release's checksum list: a release download, not an API call.
const SUMS_URL: &str =
    "https://github.com/SINGH-RAJVEER/winiri/releases/latest/download/SHA256SUMS";
/// Where a release's files are (`<base>/v<version>/<name>`).
const DOWNLOAD_BASE: &str = "https://github.com/SINGH-RAJVEER/winiri/releases/download";
const RELEASES_URL: &str = "https://github.com/SINGH-RAJVEER/winiri/releases/latest";
/// How often an automatic check runs, and how soon after start the first one may.
const CHECK_EVERY: u64 = 24 * 60 * 60;
const FIRST_CHECK_AFTER: u64 = 2 * 60;
/// After a failed automatic check, the next try.
const RETRY_AFTER: u64 = 60 * 60;
/// The longest sleep: the schedule is re-read from the wall clock at least this often, so a
/// PC that slept through the due time checks soon after it wakes.
const MAX_SLEEP: u64 = 30 * 60;
/// Size limits for what is downloaded.
const SUMS_LIMIT: u64 = 64 * 1024;
const SETUP_LIMIT: u64 = 512 * 1024 * 1024;
const HELPER_NAME: &str = "winiri-update-helper.exe";

/// What the updater is asked to do.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Command {
    /// Check now and say what was found, even "up to date" (`check-for-updates`).
    Check,
    /// Check now and install a newer release (`install-update`).
    Install,
    /// The `updates { }` settings changed.
    Reconfigure,
}

static SETTINGS: Mutex<UpdatesConfig> = parking_lot::const_mutex(UpdatesConfig {
    check_automatically: true,
    install_automatically: false,
});
static COMMANDS: OnceLock<UnboundedSender<Command>> = OnceLock::new();
/// The newer version found by the last check, for the tray menu.
static AVAILABLE: Mutex<Option<String>> = parking_lot::const_mutex(None);

/// Apply the config's `updates { }` section (at start and on every reload).
pub fn configure(config: &UpdatesConfig) {
    let changed = {
        let mut settings = SETTINGS.lock();
        let changed = *settings != *config;
        *settings = *config;
        changed
    };
    if changed {
        let _ = request(Command::Reconfigure);
    }
}

/// Hand a command to the updater.
pub fn request(command: Command) -> std::result::Result<(), String> {
    COMMANDS
        .get()
        .ok_or_else(|| "the updater is not running".to_string())?
        .send(command)
        .map_err(|_| "the updater has stopped".to_string())
}

/// The newer version the last check found, if any.
pub fn available() -> Option<String> {
    AVAILABLE.lock().clone()
}

/// Start the updater.  `quit` asks the manager to quit (after the helper has started);
/// `args` are the manager's own arguments, for the restart.
pub fn start(quit: UnboundedSender<()>, args: Vec<String>) {
    let (tx, rx) = unbounded_channel();
    if COMMANDS.set(tx).is_err() {
        return;
    }
    tokio::spawn(run(rx, quit, args));
}

fn notify(title: &str, message: &str) {
    info!("updates: {title}: {message}");
    if !crate::hooks::tray::balloon(title, message) {
        warn!("updates: no tray icon for the balloon \"{title}\"");
    }
}

/// Seconds until the next automatic check is due.
fn due_in(state: &State, now: u64, started: u64) -> u64 {
    let earliest = started + FIRST_CHECK_AFTER;
    let due = (state.last_check + CHECK_EVERY).max(earliest);
    due.saturating_sub(now)
}

struct Updater {
    state: State,
    quit: UnboundedSender<()>,
    args: Vec<String>,
    /// Wall-clock time a failed automatic check may be tried again.
    retry_at: u64,
    /// An install is under way; the manager is about to quit.
    installing: bool,
}

async fn run(mut rx: UnboundedReceiver<Command>, quit: UnboundedSender<()>, args: Vec<String>) {
    let started = state::now_secs();
    let mut updater = Updater {
        state: State::load(),
        quit,
        args,
        retry_at: 0,
        installing: false,
    };
    updater.report_last_install();
    loop {
        let settings = *SETTINGS.lock();
        let now = state::now_secs();
        let wait = if settings.check_automatically {
            due_in(&updater.state, now, started).max(updater.retry_at.saturating_sub(now))
        } else {
            MAX_SLEEP
        };
        let command = tokio::select! {
            command = rx.recv() => match command {
                Some(command) => Some(command),
                None => return,
            },
            _ = tokio::time::sleep(Duration::from_secs(wait.min(MAX_SLEEP))) => None,
        };
        if updater.installing {
            continue;
        }
        match command {
            Some(Command::Reconfigure) => {}
            Some(Command::Check) => updater.check(Origin::Manual).await,
            Some(Command::Install) => updater.check(Origin::InstallRequest).await,
            None => {
                let settings = *SETTINGS.lock();
                let now = state::now_secs();
                if settings.check_automatically
                    && due_in(&updater.state, now, started) == 0
                    && updater.retry_at <= now
                {
                    updater.check(Origin::Automatic).await;
                }
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Origin {
    Automatic,
    Manual,
    InstallRequest,
}

impl Updater {
    /// Say once how the install the helper ran went.
    fn report_last_install(&mut self) {
        let Some(outcome) = self.state.outcome.take() else {
            return;
        };
        self.state.save();
        match outcome.result {
            OutcomeKind::Installed => notify(
                "Winiri was updated",
                &format!("You are running Winiri {}.", env!("CARGO_PKG_VERSION")),
            ),
            OutcomeKind::Declined => notify(
                "Winiri was not updated",
                &format!(
                    "Installing Winiri {} needs administrator rights. To install it later, \
                     right-click the Winiri tray icon and choose Install update.",
                    outcome.version
                ),
            ),
            OutcomeKind::Failed => notify(
                "Winiri could not be updated",
                &format!(
                    "Installing Winiri {} failed: {}",
                    outcome.version, outcome.detail
                ),
            ),
        }
    }

    async fn check(&mut self, origin: Origin) {
        let found = tokio::task::spawn_blocking(latest_installer)
            .await
            .map_err(|e| anyhow!("{e}"))
            .and_then(|r| r);
        let latest = match found {
            Ok(latest) => latest,
            Err(error) => {
                warn!("updates: the check failed: {error:#}");
                if origin == Origin::Automatic {
                    self.retry_at = state::now_secs() + RETRY_AFTER;
                } else {
                    notify("Winiri could not check for updates", &format!("{error:#}"));
                }
                return;
            }
        };
        self.retry_at = 0;
        self.state.last_check = state::now_secs();
        let current = Version::current();
        // A latest release that lists no installer for this architecture offers nothing.
        let Some(installer) = latest.filter(|i| i.version > current) else {
            *AVAILABLE.lock() = None;
            self.state.save();
            info!("updates: Winiri {current} is up to date");
            if origin != Origin::Automatic {
                notify(
                    "Winiri is up to date",
                    &format!("Winiri {current} is the latest version."),
                );
            }
            return;
        };
        let version_text = installer.version.to_string();
        *AVAILABLE.lock() = Some(version_text.clone());
        let managed = installed_by_setup();
        let settings = *SETTINGS.lock();
        let install = match origin {
            Origin::InstallRequest => true,
            Origin::Automatic => {
                settings.install_automatically
                    && managed
                    && self.state.declined.as_deref() != Some(version_text.as_str())
            }
            Origin::Manual => false,
        };
        if install {
            if managed {
                self.state.save();
                self.install(installer).await;
                return;
            }
            notify(
                &format!("Winiri {version_text} is available"),
                &format!(
                    "This copy of Winiri was not installed with setup, so it cannot update \
                     itself. Download the new version from {RELEASES_URL}"
                ),
            );
        } else if origin == Origin::Manual
            || self.state.notified.as_deref() != Some(version_text.as_str())
        {
            let how = if managed {
                "Right-click the Winiri tray icon and choose Install update."
            } else {
                RELEASES_URL
            };
            notify(
                &format!("Winiri {version_text} is available"),
                &format!("You have Winiri {current}. {how}"),
            );
        }
        self.state.notified = Some(version_text);
        self.state.save();
    }

    async fn install(&mut self, installer: Installer) {
        let version = installer.version.to_string();
        info!("updates: installing Winiri {version}");
        self.installing = true;
        let args = self.args.clone();
        let prepared = tokio::task::spawn_blocking(move || prepare(&installer, args))
            .await
            .map_err(|e| anyhow!("{e}"))
            .and_then(|r| r);
        match prepared {
            Ok(()) => {
                notify(
                    &format!("Installing Winiri {version}"),
                    "Windows asks for permission to install it. Winiri closes now and \
                     starts again when setup is done.",
                );
                // Give the balloon a moment before the icon goes away.
                tokio::time::sleep(Duration::from_secs(2)).await;
                let _ = self.quit.send(());
            }
            Err(error) => {
                self.installing = false;
                warn!("updates: could not prepare the install: {error:#}");
                notify(
                    &format!("Winiri {version} could not be installed"),
                    &format!("{error:#}"),
                );
            }
        }
    }
}

/// This architecture's installer in the latest release, if it lists one.
fn latest_installer() -> Result<Option<Installer>> {
    let sums = net::get_text(SUMS_URL, "text/plain", SUMS_LIMIT)
        .context("asking GitHub for the latest release")?;
    Ok(release::installer_from_sums(
        &sums,
        release::arch_word(),
        DOWNLOAD_BASE,
    ))
}

/// Download and check the installer, copy the helper, write the plan and start the helper.
fn prepare(installer: &Installer, args: Vec<String>) -> Result<()> {
    let dir = state::folder().ok_or_else(|| anyhow!("LOCALAPPDATA is not set"))?;
    std::fs::create_dir_all(&dir).with_context(|| format!("creating {}", dir.display()))?;

    let expected = installer.sha256.clone();
    let setup = dir.join(&installer.name);
    let partial = dir.join(format!("{}.partial", installer.name));
    {
        let mut file = std::fs::File::create(&partial)
            .with_context(|| format!("creating {}", partial.display()))?;
        net::get(
            &installer.url,
            "application/octet-stream",
            SETUP_LIMIT,
            &mut file,
        )
        .context("downloading setup")?;
        file.sync_all()?;
    }
    let actual = hash::sha256_hex(&mut std::fs::File::open(&partial)?)?;
    if actual != expected {
        let _ = std::fs::remove_file(&partial);
        bail!("the download does not match its checksum");
    }
    let _ = std::fs::remove_file(&setup);
    std::fs::rename(&partial, &setup)?;

    let exe = std::env::current_exe().context("current_exe")?;
    let install_dir = exe.parent().ok_or_else(|| anyhow!("no install folder"))?;
    let helper = dir.join(HELPER_NAME);
    std::fs::copy(install_dir.join("winiri-settings.exe"), &helper)
        .context("copying the update helper")?;

    let plan = apply::Plan {
        version: installer.version.to_string(),
        setup,
        sha256: expected,
        wait_pid: std::process::id(),
        restart: exe,
        args,
    };
    let plan_path = dir.join("plan.json");
    std::fs::write(&plan_path, serde_json::to_vec_pretty(&plan)?)?;
    spawn_helper(&helper, &plan_path)
}

fn spawn_helper(helper: &Path, plan: &Path) -> Result<()> {
    use std::os::windows::process::CommandExt;
    const CREATE_BREAKAWAY_FROM_JOB: u32 = 0x0100_0000;
    let command = |flags: u32| {
        let mut c = std::process::Command::new(helper);
        c.arg(apply::ARG).arg(plan).creation_flags(flags);
        c
    };
    // Out of any job winiri runs in, so the helper outlives the manager.
    command(CREATE_BREAKAWAY_FROM_JOB)
        .spawn()
        .or_else(|_| command(0).spawn())
        .context("starting the update helper")?;
    Ok(())
}

/// True when this manager is the copy setup installed (its folder is setup's install folder).
pub fn installed_by_setup() -> bool {
    let Ok(exe) = std::env::current_exe() else {
        return false;
    };
    let Some(dir) = exe.parent() else {
        return false;
    };
    setup_install_location().is_some_and(|location| same_folder(&location, dir))
}

fn same_folder(a: &Path, b: &Path) -> bool {
    let norm = |p: &Path| {
        p.to_string_lossy()
            .trim_end_matches(['\\', '/'])
            .to_lowercase()
    };
    !norm(a).is_empty() && norm(a) == norm(b)
}

/// `InstallLocation` of setup's uninstall entry (64-bit registry view).
fn setup_install_location() -> Option<PathBuf> {
    use windows::core::w;
    use windows::Win32::System::Registry::{
        RegGetValueW, HKEY_LOCAL_MACHINE, RRF_RT_REG_SZ, RRF_SUBKEY_WOW6464KEY,
    };
    let mut buffer = vec![0u16; 1024];
    let mut bytes = (buffer.len() * 2) as u32;
    // SAFETY: the buffer and its size describe the same allocation.
    let status = unsafe {
        RegGetValueW(
            HKEY_LOCAL_MACHINE,
            w!(r"SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall\Winiri.Native_is1"),
            w!("InstallLocation"),
            RRF_RT_REG_SZ | RRF_SUBKEY_WOW6464KEY,
            None,
            Some(buffer.as_mut_ptr() as *mut _),
            Some(&mut bytes),
        )
    };
    if status.is_err() {
        return None;
    }
    let len = (bytes as usize / 2).min(buffer.len());
    let text = String::from_utf16_lossy(&buffer[..len]);
    let text = text.trim_end_matches('\0').trim();
    (!text.is_empty()).then(|| PathBuf::from(text))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_first_check_waits_after_start_and_then_runs_daily() {
        let start = 1_000_000;
        let never = State::default();
        assert_eq!(due_in(&never, start, start), FIRST_CHECK_AFTER);
        assert_eq!(due_in(&never, start + FIRST_CHECK_AFTER, start), 0);
        let recent = State {
            last_check: start - 3600,
            ..State::default()
        };
        assert_eq!(due_in(&recent, start, start), CHECK_EVERY - 3600);
        let old = State {
            last_check: start - 3 * CHECK_EVERY,
            ..State::default()
        };
        assert_eq!(due_in(&old, start, start), FIRST_CHECK_AFTER);
    }

    /// Reaches GitHub: `cargo test --lib update::tests::live -- --ignored`.
    #[test]
    #[ignore = "downloads the latest release from GitHub"]
    fn live_the_latest_release_downloads_and_matches_its_checksum() {
        let installer = latest_installer()
            .unwrap()
            .expect("the latest release has an installer for this architecture");
        let mut body = Vec::new();
        net::get(
            &installer.url,
            "application/octet-stream",
            SETUP_LIMIT,
            &mut body,
        )
        .unwrap();
        assert_eq!(hash::sha256_hex(&mut &body[..]).unwrap(), installer.sha256);
        // A size limit below the real size is refused.
        assert!(net::get(
            &installer.url,
            "application/octet-stream",
            1024,
            &mut Vec::new()
        )
        .is_err());
    }

    #[test]
    fn folders_compare_without_case_or_a_trailing_separator() {
        assert!(same_folder(
            Path::new(r"C:\Program Files\Winiri\"),
            Path::new(r"c:\program files\winiri")
        ));
        assert!(!same_folder(
            Path::new(r"C:\Program Files\Winiri"),
            Path::new(r"C:\Program Files\Winiri2")
        ));
        assert!(!same_folder(Path::new(""), Path::new("")));
    }
}
