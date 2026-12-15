//! The batteries' charge or discharge rate, which `GetSystemPowerStatus` does
//! not report: `IOCTL_BATTERY_QUERY_STATUS` on each battery device (the
//! `GUID_DEVICE_BATTERY` interfaces), as Windows' own battery report reads it.
//! Needs no administrator rights.

use std::mem::size_of;

use windows::core::{GUID, PCWSTR};
use windows::Win32::Devices::DeviceAndDriverInstallation::{
    SetupDiDestroyDeviceInfoList, SetupDiEnumDeviceInterfaces, SetupDiGetClassDevsW,
    SetupDiGetDeviceInterfaceDetailW, DIGCF_DEVICEINTERFACE, DIGCF_PRESENT,
    SP_DEVICE_INTERFACE_DATA, SP_DEVICE_INTERFACE_DETAIL_DATA_W,
};
use windows::Win32::Foundation::{CloseHandle, GENERIC_READ, GENERIC_WRITE, HANDLE};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, FILE_ATTRIBUTE_NORMAL, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
};
use windows::Win32::System::IO::DeviceIoControl;

/// `GUID_DEVICE_BATTERY` (poclass.h): the battery device interface.
const GUID_DEVICE_BATTERY: GUID = GUID::from_u128(0x72631e54_78a4_11d0_bcf7_00aa00b7b32a);
/// `CTL_CODE(FILE_DEVICE_BATTERY, 0x10, METHOD_BUFFERED, FILE_READ_ACCESS)`.
const IOCTL_BATTERY_QUERY_TAG: u32 = 0x0029_4040;
/// `CTL_CODE(FILE_DEVICE_BATTERY, 0x13, METHOD_BUFFERED, FILE_READ_ACCESS)`.
const IOCTL_BATTERY_QUERY_STATUS: u32 = 0x0029_404C;
/// `BATTERY_UNKNOWN_RATE`.
const UNKNOWN_RATE: i32 = i32::MIN;
/// More batteries than any laptop has; ends the enumeration.
const MAX_BATTERIES: u32 = 8;

/// The open battery devices.
pub struct Batteries(Vec<Device>);

struct Device {
    handle: HANDLE,
    /// The driver's tag for the battery in the slot; 0 when not read yet or
    /// the slot is empty.
    tag: u32,
}

impl Batteries {
    /// Open every battery device there is (none on a desktop).
    pub fn open() -> Self {
        let mut devices = Vec::new();
        for path in device_paths() {
            let handle = unsafe {
                CreateFileW(
                    PCWSTR(path.as_ptr()),
                    (GENERIC_READ | GENERIC_WRITE).0,
                    FILE_SHARE_READ | FILE_SHARE_WRITE,
                    None,
                    OPEN_EXISTING,
                    FILE_ATTRIBUTE_NORMAL,
                    None,
                )
            };
            match handle {
                Ok(handle) => devices.push(Device { handle, tag: 0 }),
                Err(e) => tracing::debug!("opening a battery device: {e}"),
            }
        }
        Batteries(devices)
    }

    /// The batteries' combined rate in milliwatts: positive while charging,
    /// negative while discharging. `None` when no battery reports one.
    pub fn rate_mw(&mut self) -> Option<i32> {
        let mut total: Option<i32> = None;
        for device in &mut self.0 {
            if let Some(rate) = device.rate_mw() {
                total = Some(total.unwrap_or(0).saturating_add(rate));
            }
        }
        total
    }
}

impl Device {
    fn rate_mw(&mut self) -> Option<i32> {
        // A tag goes stale when the battery is swapped; read it again once.
        for _ in 0..2 {
            if self.tag == 0 {
                self.tag = self.query_tag()?;
            }
            match self.query_rate() {
                Some(rate) => return (rate != UNKNOWN_RATE).then_some(rate),
                None => self.tag = 0,
            }
        }
        None
    }

    fn query_tag(&self) -> Option<u32> {
        let timeout = 0u32;
        let mut tag = 0u32;
        let ok = unsafe { ioctl(self.handle, IOCTL_BATTERY_QUERY_TAG, &timeout, &mut tag) };
        (ok && tag != 0).then_some(tag)
    }

    fn query_rate(&self) -> Option<i32> {
        // BATTERY_WAIT_STATUS: tag, timeout, power state, low and high
        // capacity; zeros ask for the status now.
        let wait = [self.tag, 0, 0, 0, 0];
        // BATTERY_STATUS: power state, capacity, voltage, rate.
        let mut status = [0u32; 4];
        let ok = unsafe { ioctl(self.handle, IOCTL_BATTERY_QUERY_STATUS, &wait, &mut status) };
        ok.then_some(status[3] as i32)
    }
}

impl Drop for Device {
    fn drop(&mut self) {
        let _ = unsafe { CloseHandle(self.handle) };
    }
}

/// One buffered `DeviceIoControl`, reading `output` in full.
///
/// # Safety
/// `handle` is an open battery device.
unsafe fn ioctl<I, O>(handle: HANDLE, code: u32, input: &I, output: &mut O) -> bool {
    let mut returned = 0u32;
    let ok = unsafe {
        DeviceIoControl(
            handle,
            code,
            Some((input as *const I).cast()),
            size_of::<I>() as u32,
            Some((output as *mut O).cast()),
            size_of::<O>() as u32,
            Some(&mut returned),
            None,
        )
    };
    ok.is_ok() && returned as usize == size_of::<O>()
}

/// The device paths of the present battery interfaces, NUL-terminated.
fn device_paths() -> Vec<Vec<u16>> {
    let mut paths = Vec::new();
    let set = match unsafe {
        SetupDiGetClassDevsW(
            Some(&GUID_DEVICE_BATTERY),
            PCWSTR::null(),
            None,
            DIGCF_PRESENT | DIGCF_DEVICEINTERFACE,
        )
    } {
        Ok(set) => set,
        Err(e) => {
            tracing::debug!("listing battery devices: {e}");
            return paths;
        }
    };
    for index in 0..MAX_BATTERIES {
        let mut interface = SP_DEVICE_INTERFACE_DATA {
            cbSize: size_of::<SP_DEVICE_INTERFACE_DATA>() as u32,
            ..Default::default()
        };
        if unsafe {
            SetupDiEnumDeviceInterfaces(set, None, &GUID_DEVICE_BATTERY, index, &mut interface)
        }
        .is_err()
        {
            break;
        }
        let mut needed = 0u32;
        // Fails with ERROR_INSUFFICIENT_BUFFER and reports the size.
        let _ = unsafe {
            SetupDiGetDeviceInterfaceDetailW(set, &interface, None, 0, Some(&mut needed), None)
        };
        if (needed as usize) < size_of::<SP_DEVICE_INTERFACE_DETAIL_DATA_W>() {
            continue;
        }
        // u32 words: the detail struct is 4-byte aligned.
        let mut buffer = vec![0u32; (needed as usize).div_ceil(4)];
        let detail = buffer
            .as_mut_ptr()
            .cast::<SP_DEVICE_INTERFACE_DETAIL_DATA_W>();
        unsafe { (*detail).cbSize = size_of::<SP_DEVICE_INTERFACE_DETAIL_DATA_W>() as u32 };
        if unsafe {
            SetupDiGetDeviceInterfaceDetailW(set, &interface, Some(detail), needed, None, None)
        }
        .is_err()
        {
            continue;
        }
        // DevicePath runs from its offset to the end of the buffer.
        let offset = std::mem::offset_of!(SP_DEVICE_INTERFACE_DETAIL_DATA_W, DevicePath);
        let chars = (needed as usize - offset) / 2;
        let start = unsafe { detail.cast::<u8>().add(offset).cast::<u16>() };
        let text = unsafe { std::slice::from_raw_parts(start, chars) };
        let len = text.iter().position(|&c| c == 0).unwrap_or(text.len());
        let mut path = text[..len].to_vec();
        path.push(0);
        paths.push(path);
    }
    let _ = unsafe { SetupDiDestroyDeviceInfoList(set) };
    paths
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ioctl_codes() {
        let ctl = |function: u32| (0x29 << 16) | (1 << 14) | (function << 2);
        assert_eq!(IOCTL_BATTERY_QUERY_TAG, ctl(0x10));
        assert_eq!(IOCTL_BATTERY_QUERY_STATUS, ctl(0x13));
    }

    /// Runs against the real machine: a laptop reports a rate (0 when full
    /// on AC), a desktop none.
    #[test]
    fn reads_the_rate() {
        let mut batteries = Batteries::open();
        let rate = batteries.rate_mw();
        eprintln!("{} batteries, rate {rate:?} mW", batteries.0.len());
        if batteries.0.is_empty() {
            assert_eq!(rate, None);
        }
    }
}
