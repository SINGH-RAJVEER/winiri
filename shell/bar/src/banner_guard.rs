//! Keeping Windows' own notification banners off while the bar draws its
//! pop-ups (`notifications.on && notifications.replace_windows`), switched at
//! runtime, like `taskbar` does for the taskbar.
//!
//! The guard (`winiri_shell_core::banners::BannerGuard`) lives in a
//! [`BannerSlot`] (`Arc<Mutex<..>>`) that `main` owns through a
//! [`BannerOwner`] and the store's IPC task and the pop-ups share.  Creating
//! it (`suppress_all`) and dropping it (restoring) do registry I/O for every
//! app, so both run on a short-lived background thread, never on the UI
//! thread.  [`BannerSlot::suppress`] (an app seen for the first time) does too.
//!
//! The wish is only ever "on" for a config winiri actually sent: the defaults
//! the store uses before one arrives would otherwise rewrite every app's
//! banner setting on a run that is about to be told otherwise.
//!
//! Exit paths: dropping the [`BannerOwner`] restores synchronously (the
//! process is about to end) and closes the slot.  A crash leaves the guard's
//! state file, which the next start (or `--restore-notifications`) restores.

use std::sync::{Arc, Mutex};

use winiri_shell_core::banners::BannerGuard;
use winiri_shell_core::ShellState;

/// Whether Windows' banners should be off for this state: only for a config
/// winiri sent that turns both notification options on.
pub fn want_suppressed(shell: &ShellState) -> bool {
    shell
        .config
        .as_ref()
        .is_some_and(|c| c.notifications.on && c.notifications.replace_windows)
}

#[derive(Default)]
struct Slot {
    guard: Option<BannerGuard>,
    /// What the config asks for (`want_suppressed`).
    wanted: bool,
    /// The notification feed works and may read the toasts. Without it the
    /// bar has nothing to pop up, so Windows' own banners must stay on.
    feed_ok: bool,
    /// The owner is gone: never suppress again.
    closed: bool,
}

impl Slot {
    fn target(&self) -> bool {
        self.wanted && self.feed_ok && !self.closed
    }
}

/// A shared handle to the guard.
#[derive(Clone, Default)]
pub struct BannerSlot(Arc<Mutex<Slot>>, Arc<Mutex<()>>);

/// `main`'s handle: dropping it restores the banners for good.
pub struct BannerOwner(BannerSlot);

impl BannerSlot {
    pub fn new() -> (BannerSlot, BannerOwner) {
        let slot = BannerSlot::default();
        (slot.clone(), BannerOwner(slot))
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Slot> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Suppress (create the guard) or restore (drop it) when the config's
    /// wish changes.  Returns at once; the registry work runs on a thread.
    pub fn set_wanted(&self, want: bool) {
        let changed = {
            let mut slot = self.lock();
            !slot.closed && std::mem::replace(&mut slot.wanted, want) != want
        };
        if changed {
            self.reconcile();
        }
    }

    /// Whether the notification feed is healthy (access granted, listing
    /// works). Banners are only suppressed while it is.
    pub fn set_feed_ok(&self, ok: bool) {
        let changed = {
            let mut slot = self.lock();
            !slot.closed && std::mem::replace(&mut slot.feed_ok, ok) != ok
        };
        if changed {
            self.reconcile();
        }
    }

    /// Bring the guard in line with the latest wish, on a thread. Workers are
    /// serialized and each one reads the wish when it runs, so a quick
    /// off/on/off cannot leave an older worker undoing a newer one.
    fn reconcile(&self) {
        let slot = self.clone();
        let spawned = std::thread::Builder::new()
            .name("banner-guard".into())
            .spawn(move || {
                let _serial = slot.1.lock().unwrap_or_else(|e| e.into_inner());
                let (target, has_guard) = {
                    let s = slot.lock();
                    (s.target(), s.guard.is_some())
                };
                if target == has_guard {
                    return;
                }
                if !target {
                    let guard = slot.lock().guard.take();
                    if guard.is_some() {
                        drop(guard);
                        tracing::info!("notification banners: restored");
                    }
                    return;
                }
                match BannerGuard::suppress_all() {
                    Ok(guard) => {
                        let mut s = slot.lock();
                        // The shell may have quit while this ran; then the
                        // guard drops here and restores. A later change of
                        // wish has its own worker queued behind this one.
                        if !s.closed && s.guard.is_none() {
                            s.guard = Some(guard);
                            tracing::info!("notification banners: off");
                        }
                    }
                    Err(e) => tracing::error!("turning notification banners off: {e:#}"),
                }
            });
        if let Err(e) = spawned {
            tracing::warn!("banner guard thread: {e}");
        }
    }

    /// Turn off one more app's banner (an app the pop-ups saw first), if
    /// banners are being suppressed.  On a thread.
    pub fn suppress(&self, app_id: &str) {
        if !self.lock().target() {
            return;
        }
        let (slot, app_id) = (self.clone(), app_id.to_string());
        let _ = std::thread::Builder::new()
            .name("banner-guard".into())
            .spawn(move || {
                if let Some(guard) = slot.lock().guard.as_mut() {
                    if let Err(e) = guard.suppress(&app_id) {
                        tracing::warn!(%app_id, "turning a notification banner off: {e:#}");
                    }
                }
            });
    }
}

impl Drop for BannerOwner {
    fn drop(&mut self) {
        let guard = {
            let mut slot = self.0.lock();
            slot.closed = true;
            slot.guard.take()
        };
        if guard.is_some() {
            tracing::info!("notification banners: restoring on exit");
        }
        drop(guard);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use winiri_shell_core::config::NotificationsConfig;
    use winiri_shell_core::ShellConfig;

    #[test]
    fn only_a_received_config_with_both_options_suppresses() {
        let mut shell = ShellState::default();
        assert!(
            !want_suppressed(&shell),
            "no config yet: the defaults never suppress"
        );
        shell.config = Some(ShellConfig::default());
        assert!(want_suppressed(&shell), "both default to on");
        shell.config = Some(ShellConfig {
            notifications: NotificationsConfig {
                on: true,
                replace_windows: false,
            },
            ..ShellConfig::default()
        });
        assert!(!want_suppressed(&shell));
        shell.config = Some(ShellConfig {
            notifications: NotificationsConfig {
                on: false,
                replace_windows: true,
            },
            ..ShellConfig::default()
        });
        assert!(!want_suppressed(&shell));
    }
}
