//! The battery charge limit for the entire shell: the user's saved choice and
//! the ASUS driver that applies it (see [`winiri_shell_core::charge_limit`]).
//!
//! Changes apply and save on a background thread. The switch applies at once;
//! a slider drag is debounced, so the driver and the file see only where it
//! stops. The saved limit is applied again when the shell starts and after
//! resume, because the firmware forgets it.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use gpui::{Context, Task};
use winiri_shell_core::charge_limit::{self, Asus, Saved};

/// How long a slider must rest before its value is applied.
const SLIDER_DEBOUNCE: Duration = Duration::from_millis(300);

pub struct ChargeLimit {
    /// `None` when this laptop has no charge limit we can set.
    device: Option<Arc<Asus>>,
    saved: Saved,
    path: Option<PathBuf>,
    /// The last apply failed.
    failed: bool,
    /// The pending apply; replacing it cancels the previous one.
    pending: Option<Task<()>>,
}

impl ChargeLimit {
    pub fn new(cx: &mut Context<Self>) -> Self {
        let device = Asus::open().map(Arc::new);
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
        let mut this = ChargeLimit {
            device,
            saved,
            path,
            failed: false,
            pending: None,
        };
        this.reapply(cx);
        this
    }

    /// Whether this laptop's charge limit can be set.
    pub fn available(&self) -> bool {
        self.device.is_some()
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
        self.saved.enabled = enabled;
        self.apply(Duration::ZERO, true, cx);
    }

    pub fn set_limit(&mut self, limit: u8, cx: &mut Context<Self>) {
        let limit = charge_limit::clamp(limit);
        if limit == self.saved.limit {
            return;
        }
        self.saved.limit = limit;
        self.apply(SLIDER_DEBOUNCE, true, cx);
    }

    /// Apply the saved limit again (start, resume). Nothing to do while off:
    /// the shell then leaves the firmware's limit (or another app's) alone.
    pub fn reapply(&mut self, cx: &mut Context<Self>) {
        if self.saved.enabled {
            self.apply(Duration::ZERO, false, cx);
        }
    }

    fn apply(&mut self, delay: Duration, save: bool, cx: &mut Context<Self>) {
        cx.notify();
        let device = self.device.clone();
        let saved = self.saved;
        let path = self.path.clone().filter(|_| save);
        self.pending = Some(cx.spawn(async move |this, cx| {
            if !delay.is_zero() {
                cx.background_executor().timer(delay).await;
            }
            let ok = cx
                .background_executor()
                .spawn(async move {
                    if let Some(path) = path {
                        if let Err(e) = charge_limit::write(&path, &saved) {
                            tracing::warn!("saving the charge limit: {e:#}");
                        }
                    }
                    let device = device?;
                    let target = saved.target();
                    match device.set(target) {
                        Ok(()) => {
                            tracing::info!(percent = target, "battery charge limit set");
                            Some(true)
                        }
                        Err(e) => {
                            tracing::warn!("setting the battery charge limit: {e:#}");
                            Some(false)
                        }
                    }
                })
                .await;
            if let Some(ok) = ok {
                let _ = this.update(cx, |this, cx| {
                    if this.failed == ok {
                        this.failed = !ok;
                        cx.notify();
                    }
                });
            }
        }));
    }
}
