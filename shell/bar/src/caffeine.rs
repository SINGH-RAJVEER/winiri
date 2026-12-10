//! One idle-sleep request for the entire shell, independent of the panel's lifetime.

use std::time::{Duration, Instant};

use gpui::{Context, Task};
use windows::core::{Result, PWSTR};
use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::System::Power::{
    PowerClearRequest, PowerCreateRequest, PowerRequestDisplayRequired, PowerRequestSystemRequired,
    PowerSetRequest,
};
use windows::Win32::System::Threading::{
    POWER_REQUEST_CONTEXT_SIMPLE_STRING, REASON_CONTEXT, REASON_CONTEXT_0,
};

struct SleepRequest(HANDLE);

impl SleepRequest {
    fn acquire() -> Result<Self> {
        let mut reason: Vec<u16> = "Winiri Shell Caffeine\0".encode_utf16().collect();
        let context = REASON_CONTEXT {
            Version: 0, // POWER_REQUEST_CONTEXT_VERSION
            Flags: POWER_REQUEST_CONTEXT_SIMPLE_STRING,
            Reason: REASON_CONTEXT_0 {
                SimpleReasonString: PWSTR(reason.as_mut_ptr()),
            },
        };
        // The reason buffer lives through PowerCreateRequest. The handle is
        // ours even if PowerSetRequest fails.
        let request = Self(unsafe { PowerCreateRequest(&context)? });
        unsafe {
            PowerSetRequest(request.0, PowerRequestSystemRequired)?;
            // On Modern Standby, screen-off starts the transition into standby.
            PowerSetRequest(request.0, PowerRequestDisplayRequired)?;
        }
        Ok(request)
    }
}

impl Drop for SleepRequest {
    fn drop(&mut self) {
        unsafe {
            let _ = PowerClearRequest(self.0, PowerRequestDisplayRequired);
            let _ = PowerClearRequest(self.0, PowerRequestSystemRequired);
            let _ = CloseHandle(self.0);
        }
    }
}

#[derive(Clone, Copy)]
pub enum Action {
    Off,
    /// Keep awake until turned off (`None`) or for this many minutes. While
    /// on, this changes the duration and restarts the countdown.
    On(Option<u16>),
}

#[derive(Clone, Copy)]
pub enum Status {
    Off,
    Indefinite,
    Countdown(u64),
    Unavailable,
}

struct Session {
    _request: SleepRequest,
    started: Instant,
    minutes: Option<u16>,
    deadline: Option<Instant>,
}

#[derive(Default)]
pub struct Caffeine {
    session: Option<Session>,
    /// The duration the switch turns on with: the last one picked.
    last: Option<u16>,
    failed: bool,
    panel_visible: bool,
    timer: Option<Task<()>>,
}

impl Caffeine {
    /// The durations the panel offers, in minutes; `None` is until turned off.
    pub const DURATIONS: [Option<u16>; 4] = [None, Some(30), Some(60), Some(120)];

    /// The duration the switch turns on with.
    pub fn last(&self) -> Option<u16> {
        self.last
    }

    /// The running session's duration (`Some(None)`: until turned off);
    /// `None` when off.
    pub fn running(&self) -> Option<Option<u16>> {
        self.session.as_ref().map(|session| session.minutes)
    }

    pub fn status(&self) -> Status {
        match &self.session {
            Some(Session { deadline: None, .. }) => Status::Indefinite,
            Some(Session {
                deadline: Some(deadline),
                ..
            }) => {
                let remaining = deadline.saturating_duration_since(Instant::now());
                let seconds = remaining.as_secs() + u64::from(remaining.subsec_nanos() != 0);
                Status::Countdown(seconds)
            }
            None if self.failed => Status::Unavailable,
            None => Status::Off,
        }
    }

    pub fn apply(&mut self, action: Action, cx: &mut Context<Self>) {
        match action {
            Action::Off => {
                self.session = None;
                self.failed = false;
            }
            Action::On(minutes) => {
                self.last = minutes;
                self.start(minutes);
            }
        }
        self.schedule(cx);
        cx.notify();
    }

    fn start(&mut self, minutes: Option<u16>) {
        let deadline = minutes.map(|m| Instant::now() + Duration::from_secs(u64::from(m) * 60));
        if let Some(session) = &mut self.session {
            session.minutes = minutes;
            session.deadline = deadline;
            return;
        }
        match SleepRequest::acquire() {
            Ok(request) => {
                self.session = Some(Session {
                    _request: request,
                    started: Instant::now(),
                    minutes,
                    deadline,
                });
                self.failed = false;
            }
            Err(error) => {
                tracing::warn!(%error, "Caffeine could not prevent idle sleep");
                self.failed = true;
            }
        }
    }

    pub fn suspending(&mut self, at: Instant, cx: &mut Context<Self>) {
        // Windows cancels power requests on explicit sleep. An event queued
        // during suspend must leave any newly acquired request alone.
        if self
            .session
            .as_ref()
            .is_some_and(|session| session.started <= at)
        {
            self.apply(Action::Off, cx);
        }
    }

    pub fn set_panel_visible(&mut self, visible: bool, cx: &mut Context<Self>) {
        if self.panel_visible != visible {
            self.panel_visible = visible;
            self.schedule(cx);
        }
    }

    fn schedule(&mut self, cx: &mut Context<Self>) {
        self.timer = None;
        let Some(deadline) = self.session.as_ref().and_then(|session| session.deadline) else {
            return;
        };
        let visible = self.panel_visible;
        self.timer = Some(cx.spawn(async move |this, cx| loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if !remaining.is_zero() {
                // Wake on each countdown boundary only while the dropdown is open.
                let delay = if visible && remaining.subsec_nanos() != 0 {
                    Duration::from_nanos(u64::from(remaining.subsec_nanos()))
                } else if visible {
                    Duration::from_secs(1)
                } else {
                    remaining
                };
                cx.background_executor().timer(delay).await;
            }
            let done = Instant::now() >= deadline;
            let updated = this.update(cx, |caffeine, cx| {
                if done {
                    caffeine.session = None;
                }
                cx.notify();
            });
            if done || updated.is_err() {
                break;
            }
        }));
    }
}
