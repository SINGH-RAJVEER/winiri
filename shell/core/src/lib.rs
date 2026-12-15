//! winiri-shell's UI-free core.
//!
//! - [`model`]: the state a bar renders, kept from winiri's event stream.
//! - [`ipc`]: the named-pipe client that subscribes to the stream and sends commands.
//! - [`config`]: the `shell { }` config section winiri sends.
//! - [`clock`]: the clock's strftime-style format and wake-up schedule.
//! - [`taskbar`]: hiding and restoring the Windows taskbar.
//! - [`apps`]: the app launcher's index, launching, icons and matching
//!   (feature `apps`).
//! - [`providers`]: system state for widgets (audio, network, Bluetooth, power,
//!   media, brightness), one worker thread each, built per Cargo feature.
//! - [`charge_limit`]: the battery charge limit (ASUS laptops) and the user's
//!   saved choice (feature `provider-power`).
//!
//! Nothing here depends on a UI toolkit, so it builds and tests quickly.

#[cfg(all(windows, feature = "apps"))]
pub mod apps;
#[cfg(all(windows, feature = "provider-notifications"))]
pub mod banners;
#[cfg(all(windows, feature = "provider-power"))]
pub mod charge_limit;
pub mod clock;
pub mod config;
pub mod ipc;
pub mod model;
#[cfg(windows)]
pub mod power_actions;
#[cfg(windows)]
pub mod providers;
#[cfg(windows)]
pub mod taskbar;

pub use config::ShellConfig;
pub use model::{Claim, Command, ShellKey, ShellState, Window, Workspace};
