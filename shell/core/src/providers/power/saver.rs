//! The manual override used by Windows' Battery Saver settings handler.
//! Microsoft documents the status notification, but provides no public setter.
//! The state name and DWORD values come from
//! `CBatteryStateSingleton::SetEnergySaverQuickActionsOverride` in
//! `SettingsHandlers_OneCore_BatterySaver.dll`.

use std::ffi::c_void;
use std::mem::size_of_val;
use std::ptr::{null, null_mut};
use std::sync::OnceLock;

use windows::core::{s, w, GUID};
use windows::Win32::Foundation::{
    LocalFree, ERROR_SUCCESS, HLOCAL, NTSTATUS, STATUS_ACCESS_DENIED, STATUS_NOT_SUPPORTED,
    STATUS_PRIVILEGE_NOT_HELD,
};
use windows::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress};
use windows::Win32::System::Power::{
    PowerGetActiveScheme, PowerReadACValueIndex, PowerReadDCValueIndex,
};
use windows::Win32::System::Registry::{RegGetValueW, HKEY_LOCAL_MACHINE, RRF_RT_REG_DWORD};
use windows::Win32::System::SystemServices::{
    GUID_ENERGY_SAVER_BATTERY_THRESHOLD, GUID_ENERGY_SAVER_SUBGROUP,
};

use super::SaverControl;

const WNF_PO_ENERGY_SAVER_OVERRIDE: u64 = 0x41c6013d_a3bc3075;
const WNF_PO_ENERGY_SAVER_STATE_V2: u64 = 0x41c6013d_a3bdc875;

type Query = unsafe extern "system" fn(
    state_name: *const u64,
    type_id: *const GUID,
    scope: *const c_void,
    change_stamp: *mut u32,
    buffer: *mut c_void,
    buffer_size: *mut u32,
) -> NTSTATUS;

type Publish = unsafe extern "system" fn(
    state_name: u64,
    type_id: *const GUID,
    buffer: *const c_void,
    buffer_size: u32,
    scope: *const c_void,
) -> NTSTATUS;

struct Wnf {
    query: Query,
    publish: Publish,
}

fn wnf() -> Option<&'static Wnf> {
    static WNF: OnceLock<Option<Wnf>> = OnceLock::new();
    // SAFETY: Resolve the two named exports using their system ABI. ntdll is
    // loaded for the lifetime of the process.
    WNF.get_or_init(|| unsafe {
        let ntdll = GetModuleHandleW(w!("ntdll.dll")).ok()?;
        let query = GetProcAddress(ntdll, s!("NtQueryWnfStateData"))?;
        let publish = GetProcAddress(ntdll, s!("RtlPublishWnfStateData"))?;
        Some(Wnf {
            query: std::mem::transmute::<_, Query>(query),
            publish: std::mem::transmute::<_, Publish>(publish),
        })
    })
    .as_ref()
}

fn query(state_name: u64) -> Option<u32> {
    let mut value = 0_u32;
    let mut stamp = 0;
    let mut size = size_of_val(&value) as u32;
    // SAFETY: These WNF states carry one DWORD. The kernel receives pointers
    // to appropriately sized, writable stack variables for its outputs.
    let status = unsafe {
        (wnf()?.query)(
            &state_name,
            null(),
            null(),
            &mut stamp,
            (&mut value as *mut u32).cast(),
            &mut size,
        )
    };
    (status.is_ok() && size == size_of_val(&value) as u32).then_some(value)
}

pub fn actual_state() -> Option<bool> {
    match query(WNF_PO_ENERGY_SAVER_STATE_V2)? {
        0 => Some(false),
        1 | 2 => Some(true),
        _ => None,
    }
}

pub fn availability(ac_line: u8, modern: bool) -> SaverControl {
    if managed() {
        SaverControl::Managed
    } else if ac_line == 1 && !modern {
        SaverControl::BatteryOnly
    } else if ac_line > 1 || !matches!(query(WNF_PO_ENERGY_SAVER_OVERRIDE), Some(0..=2)) {
        SaverControl::Unavailable
    } else {
        SaverControl::Ready
    }
}

fn managed() -> bool {
    let mut value = 0_u32;
    let mut size = size_of_val(&value) as u32;
    // SAFETY: RegGetValueW writes at most the supplied size into value.
    let result = unsafe {
        RegGetValueW(
            HKEY_LOCAL_MACHINE,
            w!("Software\\Policies\\Microsoft\\Power\\EnergySaver"),
            w!("EnableEnergySaver"),
            RRF_RT_REG_DWORD,
            None,
            Some((&mut value as *mut u32).cast()),
            Some(&mut size),
        )
    };
    result.is_ok() && value == 1
}

fn automatic_threshold(on_ac: bool) -> Option<u32> {
    let mut scheme = null_mut();
    let mut threshold = 0;
    // SAFETY: PowerGetActiveScheme owns the allocation until it returns it.
    // The read borrows that GUID and LocalFree releases it afterwards.
    unsafe {
        if PowerGetActiveScheme(None, &mut scheme) != ERROR_SUCCESS || scheme.is_null() {
            return None;
        }
        let subgroup = Some(&GUID_ENERGY_SAVER_SUBGROUP as *const GUID);
        let setting = Some(&GUID_ENERGY_SAVER_BATTERY_THRESHOLD as *const GUID);
        let result = if on_ac {
            PowerReadACValueIndex(None, Some(scheme), subgroup, setting, &mut threshold).0
        } else {
            PowerReadDCValueIndex(None, Some(scheme), subgroup, setting, &mut threshold)
        };
        let _ = LocalFree(Some(HLOCAL(scheme.cast())));
        (result == ERROR_SUCCESS.0).then_some(threshold)
    }
}

#[derive(Debug, PartialEq, Eq)]
#[repr(u32)]
enum Override {
    Off = 0,
    On = 1,
    Automatic = 2,
}

fn off_override(current_override: Option<u32>, charge: u8, threshold: Option<u32>) -> Override {
    // As in Quick Settings, release a manual override when automatic mode
    // would stay off. Otherwise tell Windows to suppress the current savings.
    if current_override == Some(Override::On as u32)
        && threshold.is_some_and(|threshold| threshold == 0 || u32::from(charge) > threshold)
    {
        Override::Automatic
    } else {
        Override::Off
    }
}

pub fn request(on: bool, on_ac: bool, charge: u8) -> Result<(), SaverControl> {
    let value = if on {
        Override::On
    } else {
        off_override(
            query(WNF_PO_ENERGY_SAVER_OVERRIDE),
            charge,
            automatic_threshold(on_ac),
        )
    } as u32;
    // SAFETY: WNF copies the DWORD before returning. No explicit scope or
    // type ID is used by the Windows settings handler for this state.
    let status = unsafe {
        (wnf().ok_or(SaverControl::Unavailable)?.publish)(
            WNF_PO_ENERGY_SAVER_OVERRIDE,
            null(),
            (&value as *const u32).cast(),
            size_of_val(&value) as u32,
            null(),
        )
    };
    if status.is_ok() {
        return Ok(());
    }
    tracing::warn!(
        status = format_args!("{:#010x}", status.0),
        "requesting Energy Saver"
    );
    Err(match status {
        STATUS_ACCESS_DENIED | STATUS_PRIVILEGE_NOT_HELD => SaverControl::AccessDenied,
        STATUS_NOT_SUPPORTED => SaverControl::Unavailable,
        _ => SaverControl::Rejected,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn turning_off_releases_manual_override_above_the_threshold() {
        assert_eq!(off_override(Some(1), 31, Some(30)), Override::Automatic);
        assert_eq!(off_override(Some(1), 30, Some(30)), Override::Off);
        assert_eq!(off_override(Some(2), 29, Some(30)), Override::Off);
        assert_eq!(off_override(Some(1), 0, Some(0)), Override::Automatic);
    }
}
