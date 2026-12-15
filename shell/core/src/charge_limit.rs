//! Battery charge limit: stop charging at a percentage below full, to slow
//! battery wear on a laptop that stays plugged in.
//!
//! Windows has no API for this. ASUS laptops take it through the ATK ACPI
//! driver (`\\.\ATKACPI`, installed with ASUS System Control Interface):
//! `DEVS` on the battery-limit device `0x00120057` with the percentage. The
//! driver accepts it from a normal user. The firmware forgets the limit at a
//! restart (and on some models after sleep), so the shell applies the saved
//! one again when it starts and after resume. Other makers are not supported;
//! [`Asus::open`] returns `None` there and the panel hides the control.
//!
//! The user's choice (on or off, and the last limit picked) is kept in
//! `%LOCALAPPDATA%\winiri\shell-charge-limit.json`.

use std::path::{Path, PathBuf};

use anyhow::{bail, Context as _};
use serde::{Deserialize, Serialize};
use windows::core::w;
use windows::Win32::Foundation::{CloseHandle, GENERIC_READ, GENERIC_WRITE, HANDLE};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, FILE_ATTRIBUTE_NORMAL, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
};
use windows::Win32::System::IO::DeviceIoControl;

/// The lowest limit the panel offers.
pub const MIN: u8 = 60;
/// The highest limit the panel offers.
pub const MAX: u8 = 95;
/// The limit before the user picks one.
pub const DEFAULT: u8 = 80;

/// File name under `%LOCALAPPDATA%\winiri`.
pub const FILE_NAME: &str = "shell-charge-limit.json";

/// The user's choice, as saved.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Saved {
    /// The limit is on.
    pub enabled: bool,
    /// The last limit picked, kept while the limit is off. [`MIN`]..=[`MAX`].
    pub limit: u8,
}

impl Default for Saved {
    fn default() -> Self {
        Saved {
            enabled: false,
            limit: DEFAULT,
        }
    }
}

impl Saved {
    /// The percentage the battery should charge to: the limit when on, 100
    /// when off.
    pub fn target(&self) -> u8 {
        if self.enabled {
            clamp(self.limit)
        } else {
            100
        }
    }
}

/// `limit` within [`MIN`]..=[`MAX`].
pub fn clamp(limit: u8) -> u8 {
    limit.clamp(MIN, MAX)
}

/// `%LOCALAPPDATA%\winiri\shell-charge-limit.json`.
pub fn file_path() -> anyhow::Result<PathBuf> {
    let base = std::env::var_os("LOCALAPPDATA").context("LOCALAPPDATA is not set")?;
    Ok(Path::new(&base).join("winiri").join(FILE_NAME))
}

/// The saved choice; the default when there is no file. The limit is clamped.
pub fn read(path: &Path) -> anyhow::Result<Saved> {
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Saved::default()),
        Err(e) => return Err(e).with_context(|| format!("reading {}", path.display())),
    };
    let mut saved: Saved =
        serde_json::from_str(&text).with_context(|| format!("parsing {}", path.display()))?;
    saved.limit = clamp(saved.limit);
    Ok(saved)
}

/// Save the choice, creating the directory. Written to a temporary file and
/// renamed over, so a crash mid-write never leaves a torn file.
pub fn write(path: &Path, saved: &Saved) -> anyhow::Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
    }
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, serde_json::to_string_pretty(saved)?)
        .with_context(|| format!("writing {}", tmp.display()))?;
    std::fs::rename(&tmp, path).with_context(|| format!("renaming to {}", path.display()))?;
    Ok(())
}

/// `IOCTL_ATK_ACPI_METHOD` of the ATK ACPI driver.
const ATK_IOCTL: u32 = 0x0022_240C;
/// The `DEVS` (set device) and `DSTS` (device status) WMNB methods, as their
/// ASCII tags read little-endian.
const DEVS: u32 = u32::from_le_bytes(*b"DEVS");
const DSTS: u32 = u32::from_le_bytes(*b"DSTS");
/// The battery charge limit device.
const DEVICE_BATTERY_LIMIT: u32 = 0x0012_0057;
/// The bit `DSTS` sets for a device the firmware has.
const DSTS_PRESENT: u32 = 0x0001_0000;

/// An open handle to the ASUS ATK ACPI driver, on a laptop whose firmware has
/// the charge limit.
pub struct Asus(HANDLE);

// SAFETY: a device handle may be used from any thread; DeviceIoControl calls
// on it are independent.
unsafe impl Send for Asus {}
unsafe impl Sync for Asus {}

impl Asus {
    /// The driver, when it is installed and the firmware has the charge limit.
    pub fn open() -> Option<Self> {
        let handle = unsafe {
            CreateFileW(
                w!(r"\\.\ATKACPI"),
                (GENERIC_READ | GENERIC_WRITE).0,
                FILE_SHARE_READ | FILE_SHARE_WRITE,
                None,
                OPEN_EXISTING,
                FILE_ATTRIBUTE_NORMAL,
                None,
            )
        };
        let asus = match handle {
            Ok(handle) => Asus(handle),
            Err(e) => {
                tracing::debug!("no ASUS ATK ACPI driver: {e}");
                return None;
            }
        };
        match asus.call(DSTS, DEVICE_BATTERY_LIMIT, None) {
            Ok(status) if status & DSTS_PRESENT != 0 => Some(asus),
            Ok(status) => {
                tracing::debug!(status, "the firmware has no battery charge limit");
                None
            }
            Err(e) => {
                tracing::debug!("reading the battery charge limit device: {e:#}");
                None
            }
        }
    }

    /// Charge up to `percent` (100 removes the limit).
    pub fn set(&self, percent: u8) -> anyhow::Result<()> {
        let percent = percent.min(100);
        let result = self.call(DEVS, DEVICE_BATTERY_LIMIT, Some(u32::from(percent)))?;
        tracing::debug!(percent, result, "set the battery charge limit");
        Ok(())
    }

    /// One WMNB method call: method tag, argument length, then the device id
    /// and its value. Returns the first `u32` of the reply.
    fn call(&self, method: u32, device: u32, value: Option<u32>) -> anyhow::Result<u32> {
        let mut input = [0u8; 16];
        input[0..4].copy_from_slice(&method.to_le_bytes());
        input[4..8].copy_from_slice(&8u32.to_le_bytes());
        input[8..12].copy_from_slice(&device.to_le_bytes());
        input[12..16].copy_from_slice(&value.unwrap_or(0).to_le_bytes());
        let mut output = [0u8; 16];
        let mut returned = 0u32;
        unsafe {
            DeviceIoControl(
                self.0,
                ATK_IOCTL,
                Some(input.as_ptr().cast()),
                input.len() as u32,
                Some(output.as_mut_ptr().cast()),
                output.len() as u32,
                Some(&mut returned),
                None,
            )
        }
        .context("DeviceIoControl on ATKACPI")?;
        if returned < 4 {
            bail!("ATKACPI returned {returned} bytes");
        }
        Ok(u32::from_le_bytes(output[0..4].try_into().unwrap()))
    }
}

impl Drop for Asus {
    fn drop(&mut self) {
        let _ = unsafe { CloseHandle(self.0) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn method_tags() {
        assert_eq!(DEVS, 0x5356_4544);
        assert_eq!(DSTS, 0x5354_5344);
    }

    #[test]
    fn target_is_100_when_off() {
        let mut saved = Saved::default();
        assert_eq!(saved.limit, DEFAULT);
        assert_eq!(saved.target(), 100);
        saved.enabled = true;
        assert_eq!(saved.target(), 80);
        saved.limit = 99;
        assert_eq!(saved.target(), MAX);
    }

    #[test]
    fn read_and_write() {
        let dir = std::env::temp_dir().join(format!("winiri-charge-limit-{}", std::process::id()));
        let path = dir.join(FILE_NAME);
        assert_eq!(read(&path).unwrap(), Saved::default());
        let saved = Saved {
            enabled: true,
            limit: 72,
        };
        write(&path, &saved).unwrap();
        assert_eq!(read(&path).unwrap(), saved);
        // Out of range or missing fields.
        std::fs::write(&path, r#"{"limit": 10}"#).unwrap();
        assert_eq!(
            read(&path).unwrap(),
            Saved {
                enabled: false,
                limit: MIN
            }
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
