//! The battery charge limit for the entire shell: the user's saved choice and
//! the ASUS driver that applies it (see [`winiri_shell_core::charge_limit`]).
//!
//! Changes apply and save on a background thread. The switch applies at once;
//! a slider drag is debounced, so the driver and the file see only where it
//! stops. The saved limit is applied again when the shell starts and after
//! resume. Power events and newly started ASUS utilities can override it.
//! A one-minute fallback runs only on AC, since the driver has no reliable readback.

use std::collections::HashSet;
use std::time::{Duration, Instant};

use gpui::{Context, Task};
use windows::Win32::Foundation::CloseHandle;
use windows::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W, TH32CS_SNAPPROCESS,
};
use winiri_shell_core::charge_limit::{self, Asus, Saved};

/// How long a slider must rest before its value is applied.
const SLIDER_DEBOUNCE: Duration = Duration::from_millis(300);

const SETTLE: Duration = Duration::from_secs(3);
const PROCESS_CHECK: Duration = Duration::from_secs(5);
const WATCHDOG: Duration = Duration::from_secs(60);

#[derive(Default)]
struct Guard {
    ac: Option<bool>,
    over_limit: bool,
    last_write: Option<Instant>,
    utilities: HashSet<u32>,
}

impl Guard {
    // Only react to edges. The open panel can publish a new wattage every two seconds.
    fn power(&mut self, ac: bool, charging: Option<u8>, target: u8) -> (bool, bool) {
        let changed = self.ac.replace(ac).is_some_and(|old| old != ac);
        let over = ac && charging.is_some_and(|percent| percent > target);
        let crossed = over && !self.over_limit;
        self.over_limit = over;
        (changed, crossed)
    }

    fn remaining(&self, now: Instant) -> Option<Duration> {
        if self.ac != Some(true) {
            return None;
        }
        Some(WATCHDOG.saturating_sub(now.duration_since(self.last_write?)))
    }

    fn started(&mut self, current: HashSet<u32>) -> bool {
        let new = !current.is_subset(&self.utilities);
        self.utilities = current;
        new
    }
}

// Only inspect executable names and PIDs. No application handles or elevated rights.
fn utilities() -> Option<HashSet<u32>> {
    let snapshot = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) }.ok()?;
    let mut entry = PROCESSENTRY32W {
        dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32,
        ..Default::default()
    };
    let mut ids = HashSet::new();
    let mut next = unsafe { Process32FirstW(snapshot, &mut entry) };
    while next.is_ok() {
        let len = entry
            .szExeFile
            .iter()
            .position(|&c| c == 0)
            .unwrap_or(entry.szExeFile.len());
        let name = String::from_utf16_lossy(&entry.szExeFile[..len]);
        if [
            "GHelper.exe",
            "G-Helper.exe",
            "MyASUS.exe",
            "AsusOptimization.exe",
            "ArmouryCrate.exe",
            "ArmouryCrate.Service.exe",
        ]
        .iter()
        .any(|exe| name.eq_ignore_ascii_case(exe))
        {
            ids.insert(entry.th32ProcessID);
        }
        next = unsafe { Process32NextW(snapshot, &mut entry) };
    }
    let _ = unsafe { CloseHandle(snapshot) };
    Some(ids)
}

pub struct ChargeLimit {
    saved: Saved,
    failed: bool,
    guard: Guard,
    writes: Option<async_channel::Sender<(Saved, bool)>>,
    _writer: Option<Task<()>>,
    slider: Option<Task<()>>,
    settle: Option<Task<()>>,
    monitor: Option<Task<()>>,
    watchdog: Option<Task<()>>,
}

impl ChargeLimit {
    pub fn new(cx: &mut Context<Self>) -> Self {
        let device = Asus::open();
        let path = charge_limit::file_path()
            .map_err(|e| tracing::warn!("charge limit file: {e:#}"))
            .ok();
        let saved = path
            .as_deref()
            .and_then(|path| {
                charge_limit::read(path)
                    .map_err(|e| tracing::warn!("{e:#}"))
                    .ok()
            })
            .unwrap_or_default();
        let mut this = Self {
            saved,
            failed: false,
            guard: Guard::default(),
            writes: None,
            _writer: None,
            slider: None,
            settle: None,
            monitor: None,
            watchdog: None,
        };
        if let Some(device) = device {
            // Serialize settings and firmware writes. A slow guard write must never
            // finish after a newer user choice, especially switching the limit off.
            let (tx, rx) = async_channel::unbounded::<(Saved, bool)>();
            this.writes = Some(tx);
            this._writer = Some(cx.spawn(async move |this, cx| {
                let mut device = device;
                while let Ok((saved, save)) = rx.recv().await {
                    let file = path.clone().filter(|_| save);
                    let (returned, result) = cx
                        .background_executor()
                        .spawn(async move {
                            if let Some(path) = file {
                                if let Err(e) = charge_limit::write(&path, &saved) {
                                    tracing::warn!("saving the charge limit: {e:#}");
                                }
                            }
                            let result = device.set(saved.target());
                            (device, result)
                        })
                        .await;
                    device = returned;
                    if this
                        .update(cx, |this, cx| {
                            if this.failed != result.is_err() {
                                if let Err(e) = &result {
                                    tracing::warn!("setting the battery charge limit: {e:#}");
                                }
                                this.failed = result.is_err();
                                cx.notify();
                            }
                        })
                        .is_err()
                    {
                        break;
                    }
                }
            }));
        }
        this.reapply(cx);
        this.watch(cx);
        this
    }

    /// Whether this laptop's charge limit can be set.
    pub fn available(&self) -> bool {
        self.writes.is_some()
    }

    pub fn enabled(&self) -> bool {
        self.saved.enabled
    }

    /// The limit while on, or the one the switch turns on with.
    pub fn limit(&self) -> u8 {
        self.saved.limit
    }

    /// The last change could not be applied.
    pub fn failed(&self) -> bool {
        self.failed
    }

    pub fn set_enabled(&mut self, enabled: bool, cx: &mut Context<Self>) {
        if self.saved.enabled == enabled {
            return;
        }
        self.saved.enabled = enabled;
        self.slider = None;
        self.settle = None;
        self.apply(true);
        self.watch(cx);
        cx.notify();
    }

    pub fn set_limit(&mut self, limit: u8, cx: &mut Context<Self>) {
        let limit = charge_limit::clamp(limit);
        if limit == self.saved.limit {
            return;
        }
        self.saved.limit = limit;
        cx.notify();
        self.slider = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(SLIDER_DEBOUNCE).await;
            let _ = this.update(cx, |this, _| this.apply(true));
        }));
    }

    pub fn reapply(&mut self, _cx: &mut Context<Self>) {
        if self.enabled() {
            self.apply(false);
        }
    }

    fn apply(&mut self, save: bool) {
        if let Some(tx) = &self.writes {
            if tx.try_send((self.saved, save)).is_ok() {
                self.guard.last_write = Some(Instant::now());
            }
        }
    }

    pub fn power_changed(&mut self, ac: bool, charging: Option<u8>, cx: &mut Context<Self>) {
        let previous = self.guard.ac;
        let (changed, crossed) = self.guard.power(ac, charging, self.saved.target());
        if !self.enabled() || !self.available() {
            return;
        }
        if previous != Some(ac) {
            self.watch_ac(cx);
        }
        if changed {
            self.after_settle(cx);
        }
        if crossed {
            self.reapply(cx);
        }
    }

    fn after_settle(&mut self, cx: &mut Context<Self>) {
        self.settle = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(SETTLE).await;
            let _ = this.update(cx, |this, cx| this.reapply(cx));
        }));
    }

    // Sleep until the next deadline. A manual or event-driven write postpones it.
    fn watch_ac(&mut self, cx: &mut Context<Self>) {
        self.watchdog = None;
        if !self.enabled() || !self.available() || self.guard.ac != Some(true) {
            return;
        }
        self.watchdog = Some(cx.spawn(async move |this, cx| loop {
            let Ok(Some(wait)) = this.update(cx, |this, cx| {
                let wait = this.guard.remaining(Instant::now())?;
                if wait.is_zero() {
                    this.reapply(cx);
                    Some(WATCHDOG)
                } else {
                    Some(wait)
                }
            }) else {
                break;
            };
            cx.background_executor().timer(wait).await;
        }));
    }

    fn watch(&mut self, cx: &mut Context<Self>) {
        self.monitor = None;
        self.guard.over_limit = false;
        self.guard.utilities.clear();
        self.watch_ac(cx);
        if !self.enabled() || !self.available() {
            return;
        }
        self.monitor = Some(cx.spawn(async move |this, cx| loop {
            cx.background_executor().timer(PROCESS_CHECK).await;
            let running = cx.background_executor().spawn(async { utilities() }).await;
            if this
                .update(cx, |this, cx| {
                    if running.is_some_and(|ids| this.guard.started(ids)) {
                        this.after_settle(cx);
                    }
                })
                .is_err()
            {
                break;
            }
        }));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn charger_changes_and_overruns_are_edge_triggered() {
        let mut g = Guard::default();
        assert_eq!(g.power(false, None, 80), (false, false));
        assert_eq!(g.power(true, Some(80), 80), (true, false));
        assert_eq!(g.power(true, Some(81), 80), (false, true));
        assert_eq!(g.power(true, Some(82), 80), (false, false));
        assert_eq!(g.power(true, None, 80), (false, false));
        assert_eq!(g.power(true, Some(82), 80), (false, true));
        assert_eq!(g.power(false, None, 80), (true, false));
    }

    #[test]
    fn watchdog_only_after_a_minute_on_ac() {
        let start = Instant::now();
        let mut g = Guard {
            last_write: Some(start),
            ..Default::default()
        };
        assert_eq!(g.remaining(start + WATCHDOG), None);
        g.power(true, None, 80);
        assert_eq!(
            g.remaining(start + WATCHDOG - Duration::from_millis(1)),
            Some(Duration::from_millis(1))
        );
        assert_eq!(g.remaining(start + WATCHDOG), Some(Duration::ZERO));
        g.last_write = Some(start + Duration::from_secs(40));
        assert_eq!(g.remaining(start + WATCHDOG), Some(Duration::from_secs(40)));
        g.power(false, None, 80);
        assert_eq!(g.remaining(start + WATCHDOG * 2), None);
    }

    #[test]
    fn only_new_utility_instances_trigger_a_reapply() {
        let mut g = Guard::default();
        assert!(g.started(HashSet::from([1])));
        assert!(!g.started(HashSet::from([1])));
        assert!(g.started(HashSet::from([1, 2])));
        assert!(!g.started(HashSet::from([2])));
        assert!(g.started(HashSet::from([3])));
    }
}
