//! Win+L for Winiri's binds.
//!
//! Windows locks the session on Win+L before any keyboard hook sees the keys, unless the
//! per-user `DisableLockWorkstation` policy is set. While a bind uses Win+L, Winiri sets
//! that policy, and `lock-session` lifts it just long enough to lock. The original value
//! is saved first, so an exit, or the next start after a crash, puts it back.
//!
//! Only administrators can write the per-user `Policies\System` key by default. Setup
//! (or `winiri system-overrides apply` from an elevated prompt) creates it and lets its
//! account set values there. Without that grant, Win+L stays with Windows.
use anyhow::{bail, Context, Result};
use parking_lot::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};
use windows::core::{w, PCWSTR, PWSTR};
use windows::Win32::Foundation::{
    CloseHandle, LocalFree, ERROR_ACCESS_DENIED, ERROR_FILE_NOT_FOUND, HANDLE, HLOCAL,
    WAIT_ABANDONED, WAIT_OBJECT_0, WAIT_TIMEOUT,
};
use windows::Win32::Security::Authorization::{
    GetSecurityInfo, SetEntriesInAclW, SetSecurityInfo, EXPLICIT_ACCESS_W, GRANT_ACCESS,
    NO_MULTIPLE_TRUSTEE, REVOKE_ACCESS, SE_REGISTRY_KEY, TRUSTEE_IS_SID, TRUSTEE_IS_USER,
    TRUSTEE_W,
};
use windows::Win32::Security::{
    GetTokenInformation, TokenUser, ACL, DACL_SECURITY_INFORMATION, NO_INHERITANCE,
    PSECURITY_DESCRIPTOR, TOKEN_QUERY, TOKEN_USER,
};
use windows::Win32::System::Registry::*;
use windows::Win32::System::Threading::{
    CreateMutexW, GetCurrentProcess, OpenProcessToken, ReleaseMutex, WaitForSingleObject,
};

const POLICY_KEY: PCWSTR = w!(r"Software\Microsoft\Windows\CurrentVersion\Policies\System");
const POLICY_VALUE: PCWSTR = w!("DisableLockWorkstation");
/// Winiri's own records: the saved policy value and what `system-overrides apply` changed.
const STATE_KEY: PCWSTR = w!(r"Software\Winiri\SystemOverrides");
const BACKUP_VALUE: PCWSTR = w!("OriginalDisableLockWorkstation");
const CREATED_VALUE: PCWSTR = w!("CreatedPolicyKey");
const GRANTED_VALUE: PCWSTR = w!("GrantedPolicyAccess");
/// A missing policy value and 0 both leave locking on, so 0 also stands for "absent".
const ABSENT: u32 = 0;
const VK_L: u32 = 0x4C;
/// The standard right to change a key's permissions.
const WRITE_DAC: REG_SAM_FLAGS = REG_SAM_FLAGS(0x0004_0000);
const MOD_WIN: u32 = 0x0008;
/// How long `lock-session` waits for the lock screen before setting the policy again.
const LOCK_WAIT: Duration = Duration::from_secs(10);

/// Whether Win+L currently reaches the keyboard hook instead of locking the session.
static FREED: AtomicBool = AtomicBool::new(false);
static HELD: Mutex<Option<Claim>> = Mutex::new(None);

/// Whether a bind table uses Win+L, alone or with other modifiers.
pub fn binds_win_l<T>(rows: &[(u32, u32, T)]) -> bool {
    rows.iter()
        .any(|(mods, vk, _)| mods & MOD_WIN != 0 && *vk == VK_L)
}

/// Whether Win+L reaches Winiri. False until [`configure`] frees it.
pub fn win_l_free() -> bool {
    FREED.load(Ordering::Relaxed)
}

/// Free Win+L while `wanted`, and give it back to Windows otherwise. Called on the hotkey
/// thread at startup and on every bind reload, before the binds are installed.
pub fn configure(wanted: bool) {
    let mut held = HELD.lock();
    if wanted && held.is_none() {
        match Claim::acquire() {
            Ok(Some(claim)) => {
                tracing::info!("Win+L is free for Winiri binds while Winiri runs");
                *held = Some(claim);
            }
            Ok(None) => {}
            Err(error) => tracing::warn!("Could not free Win+L: {error:#}"),
        }
    } else if !wanted {
        drop(held.take());
        if let Err(error) = recover() {
            tracing::warn!("Could not restore the Win+L lock policy: {error:#}");
        }
    }
    let freed = held.is_some() || policy_disables_lock();
    FREED.store(freed, Ordering::Relaxed);
    if wanted && !freed {
        tracing::info!(
            "Win+L stays with Windows (it locks the session). Setup lets Winiri free it; for a \
             portable build run `winiri system-overrides apply` from an elevated prompt once"
        );
    }
}

/// Give Win+L back to Windows on exit.
pub fn shutdown() {
    drop(HELD.lock().take());
    FREED.store(false, Ordering::Relaxed);
}

/// Lock the session. While Winiri holds the policy, lift it until the lock screen is up.
pub fn lock_session() -> Result<(), String> {
    if dry_run() {
        return Ok(());
    }
    let held = HELD.lock();
    let Some(claim) = held.as_ref().filter(|claim| claim.changed) else {
        return lock_workstation();
    };
    let original = claim.original;
    let key = PolicyKey::open_writable()
        .and_then(|key| key.context("the policy key is gone"))
        .map_err(|error| format!("{error:#}"))?;
    key.set_policy(original)
        .map_err(|error| format!("{error:#}"))?;
    if let Err(error) = lock_workstation() {
        let _ = key.set_policy(1);
        return Err(error);
    }
    drop(held);
    std::thread::Builder::new()
        .name("winiri-lock-policy".into())
        .spawn(|| {
            let start = Instant::now();
            while !session_locked() && start.elapsed() < LOCK_WAIT {
                std::thread::sleep(Duration::from_millis(50));
            }
            // Released meanwhile: the release already restored the original value.
            if HELD.lock().as_ref().is_some_and(|claim| claim.changed) {
                let result = PolicyKey::open_writable()
                    .and_then(|key| key.context("the policy key is gone")?.set_policy(1));
                if let Err(error) = result {
                    tracing::warn!("Could not free Win+L again after locking: {error:#}");
                }
            }
        })
        .map_err(|error| format!("starting the lock-policy thread: {error}"))?;
    Ok(())
}

fn lock_workstation() -> Result<(), String> {
    unsafe { windows::Win32::System::Shutdown::LockWorkStation() }
        .map_err(|error| format!("LockWorkStation: {error}"))
}

fn session_locked() -> bool {
    use windows::Win32::System::RemoteDesktop::{
        WTSFreeMemory, WTSQuerySessionInformationW, WTSSessionInfoEx, WTSINFOEXW,
        WTS_CURRENT_SERVER_HANDLE, WTS_CURRENT_SESSION, WTS_SESSIONSTATE_LOCK,
    };
    let mut buffer = PWSTR::null();
    let mut size = 0u32;
    unsafe {
        if WTSQuerySessionInformationW(
            WTS_CURRENT_SERVER_HANDLE,
            WTS_CURRENT_SESSION,
            WTSSessionInfoEx,
            &mut buffer,
            &mut size,
        )
        .is_err()
            || buffer.is_null()
        {
            return false;
        }
        let locked = size as usize >= size_of::<WTSINFOEXW>() && {
            let info = &*(buffer.0 as *const WTSINFOEXW);
            info.Level == 1
                && info.Data.WTSInfoExLevel1.SessionFlags == WTS_SESSIONSTATE_LOCK as i32
        };
        WTSFreeMemory(buffer.0.cast());
        locked
    }
}

/// Winiri's hold on the policy, for one daemon per session.
struct Claim {
    /// Whether Winiri set the policy (it was not already set).
    changed: bool,
    original: u32,
    _lock: SessionLock,
}

impl Claim {
    fn acquire() -> Result<Option<Self>> {
        if dry_run() {
            return Ok(None);
        }
        let Some(lock) = SessionLock::acquire()? else {
            return Ok(None);
        };
        restore_backup()?;
        let Some(key) = PolicyKey::open_writable()? else {
            return Ok(None);
        };
        let original = key.policy()?.unwrap_or(ABSENT);
        if original != ABSENT {
            return Ok(Some(Self {
                changed: false,
                original,
                _lock: lock,
            }));
        }
        // Save the original before changing the live policy, for crash recovery.
        StateKey::create()?.write(BACKUP_VALUE, original)?;
        key.set_policy(1)?;
        Ok(Some(Self {
            changed: true,
            original,
            _lock: lock,
        }))
    }
}

impl Drop for Claim {
    fn drop(&mut self) {
        if self.changed {
            if let Err(error) = restore_backup() {
                tracing::warn!("Could not restore the Win+L lock policy: {error:#}");
            }
        }
    }
}

/// Undo a policy change that a crashed Winiri left behind.
fn recover() -> Result<()> {
    if dry_run() {
        return Ok(());
    }
    if let Some(_lock) = SessionLock::acquire()? {
        restore_backup()?;
    }
    Ok(())
}

fn restore_backup() -> Result<()> {
    let Some(state) = StateKey::open()? else {
        return Ok(());
    };
    let Some(original) = state.read(BACKUP_VALUE)? else {
        return Ok(());
    };
    if let Some(key) = PolicyKey::open_writable()? {
        // A value someone else set during the session wins.
        if key.policy()? == Some(1) {
            key.set_policy(original)?;
        }
    }
    state.remove(BACKUP_VALUE)
}

fn policy_disables_lock() -> bool {
    let read = |root: HKEY| {
        let mut value = 0u32;
        let mut size = size_of::<u32>() as u32;
        let status = unsafe {
            RegGetValueW(
                root,
                POLICY_KEY,
                POLICY_VALUE,
                RRF_RT_REG_DWORD,
                None,
                Some((&mut value as *mut u32).cast()),
                Some(&mut size),
            )
        };
        status.is_ok() && value != 0
    };
    read(HKEY_LOCAL_MACHINE) || read(HKEY_CURRENT_USER)
}

fn dry_run() -> bool {
    cfg!(test)
        || std::env::var_os(crate::input::pointer_settings::DRY_RUN_ENV)
            .is_some_and(|path| !path.is_empty())
}

/// What `winiri system-overrides apply` changed, for its report.
pub fn apply_system_overrides() -> Result<String> {
    let mut key = HKEY::default();
    let mut disposition = REG_CREATE_KEY_DISPOSITION::default();
    let status = unsafe {
        RegCreateKeyExW(
            HKEY_CURRENT_USER,
            POLICY_KEY,
            0,
            None,
            REG_OPTION_NON_VOLATILE,
            KEY_QUERY_VALUE | KEY_SET_VALUE | KEY_READ | WRITE_DAC,
            None,
            &mut key,
            Some(&mut disposition),
        )
    };
    if status == ERROR_ACCESS_DENIED {
        bail!(
            "Access denied. Run this from an elevated prompt with the account that runs Winiri \
             (Setup does it for the account that installs Winiri)."
        );
    }
    status
        .ok()
        .context("creating the per-user System policy key")?;
    let key = RegKey(key);
    let state = StateKey::create()?;
    if disposition == REG_CREATED_NEW_KEY {
        state.write(CREATED_VALUE, 1)?;
    }
    set_user_access(&key, GRANT_ACCESS)?;
    state.write(GRANTED_VALUE, 1)?;
    Ok(
        "Win+L can be bound in Winiri: Winiri may now set DisableLockWorkstation for this \
        account while it runs."
            .into(),
    )
}

/// Undo `apply_system_overrides`, and any policy change a crashed Winiri left behind.
pub fn revert_system_overrides() -> Result<String> {
    let Some(state) = StateKey::open()? else {
        return Ok("Nothing to revert.".into());
    };
    restore_backup().context("restoring DisableLockWorkstation")?;
    let mut key = HKEY::default();
    let status = unsafe {
        RegOpenKeyExW(
            HKEY_CURRENT_USER,
            POLICY_KEY,
            0,
            KEY_READ | WRITE_DAC,
            &mut key,
        )
    };
    if status == ERROR_FILE_NOT_FOUND {
        state.remove(GRANTED_VALUE)?;
        state.remove(CREATED_VALUE)?;
        return Ok("Nothing to revert.".into());
    }
    if status == ERROR_ACCESS_DENIED {
        bail!("Access denied. Run this from an elevated prompt.");
    }
    status
        .ok()
        .context("opening the per-user System policy key")?;
    let key = RegKey(key);
    if state.read(GRANTED_VALUE)?.is_some() {
        set_user_access(&key, REVOKE_ACCESS)?;
        state.remove(GRANTED_VALUE)?;
    }
    if state.read(CREATED_VALUE)?.is_some() {
        let (mut subkeys, mut values) = (0u32, 0u32);
        unsafe {
            RegQueryInfoKeyW(
                key.0,
                PWSTR::null(),
                None,
                None,
                Some(&mut subkeys),
                None,
                None,
                Some(&mut values),
                None,
                None,
                None,
                None,
            )
        }
        .ok()
        .context("inspecting the per-user System policy key")?;
        drop(key);
        if subkeys == 0 && values == 0 {
            let status = unsafe { RegDeleteKeyW(HKEY_CURRENT_USER, POLICY_KEY) };
            if status != ERROR_FILE_NOT_FOUND {
                status
                    .ok()
                    .context("removing the per-user System policy key")?;
            }
        }
        state.remove(CREATED_VALUE)?;
    }
    Ok("Win+L is back with Windows for this account.".into())
}

/// Grant or revoke the token user's query and set rights on `key`.
fn set_user_access(
    key: &RegKey,
    mode: windows::Win32::Security::Authorization::ACCESS_MODE,
) -> Result<()> {
    let user = TokenUserSid::current()?;
    unsafe {
        let mut dacl: *mut ACL = std::ptr::null_mut();
        let mut descriptor = PSECURITY_DESCRIPTOR::default();
        GetSecurityInfo(
            HANDLE(key.0 .0),
            SE_REGISTRY_KEY,
            DACL_SECURITY_INFORMATION,
            None,
            None,
            Some(&mut dacl),
            None,
            Some(&mut descriptor),
        )
        .ok()
        .context("reading the policy key's permissions")?;
        let entry = EXPLICIT_ACCESS_W {
            grfAccessPermissions: (KEY_QUERY_VALUE | KEY_SET_VALUE).0,
            grfAccessMode: mode,
            grfInheritance: NO_INHERITANCE,
            Trustee: TRUSTEE_W {
                pMultipleTrustee: std::ptr::null_mut(),
                MultipleTrusteeOperation: NO_MULTIPLE_TRUSTEE,
                TrusteeForm: TRUSTEE_IS_SID,
                TrusteeType: TRUSTEE_IS_USER,
                ptstrName: PWSTR(user.sid().0.cast()),
            },
        };
        let mut updated: *mut ACL = std::ptr::null_mut();
        let result = SetEntriesInAclW(Some(&[entry]), Some(dacl), &mut updated)
            .ok()
            .context("building the policy key's permissions")
            .and_then(|()| {
                SetSecurityInfo(
                    HANDLE(key.0 .0),
                    SE_REGISTRY_KEY,
                    DACL_SECURITY_INFORMATION,
                    None,
                    None,
                    Some(updated),
                    None,
                )
                .ok()
                .context("writing the policy key's permissions")
            });
        if !updated.is_null() {
            let _ = LocalFree(HLOCAL(updated.cast()));
        }
        let _ = LocalFree(HLOCAL(descriptor.0));
        result
    }
}

struct TokenUserSid(Vec<u64>);

impl TokenUserSid {
    fn current() -> Result<Self> {
        unsafe {
            let mut token = HANDLE::default();
            OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token)
                .context("opening the process token")?;
            let mut size = 0u32;
            let _ = GetTokenInformation(token, TokenUser, None, 0, &mut size);
            let mut buffer = vec![0u64; (size as usize).div_ceil(8).max(1)];
            let result = GetTokenInformation(
                token,
                TokenUser,
                Some(buffer.as_mut_ptr().cast()),
                size,
                &mut size,
            );
            let _ = CloseHandle(token);
            result.context("reading the token user")?;
            Ok(Self(buffer))
        }
    }

    fn sid(&self) -> windows::Win32::Security::PSID {
        unsafe { (*(self.0.as_ptr() as *const TOKEN_USER)).User.Sid }
    }
}

struct RegKey(HKEY);

impl RegKey {
    fn read(&self, name: PCWSTR) -> Result<Option<u32>> {
        let mut value = 0u32;
        let mut size = size_of::<u32>() as u32;
        let status = unsafe {
            RegGetValueW(
                self.0,
                None,
                name,
                RRF_RT_REG_DWORD,
                None,
                Some((&mut value as *mut u32).cast()),
                Some(&mut size),
            )
        };
        if status == ERROR_FILE_NOT_FOUND {
            return Ok(None);
        }
        status.ok().context("reading a registry value")?;
        Ok(Some(value))
    }

    fn write(&self, name: PCWSTR, value: u32) -> Result<()> {
        unsafe { RegSetValueExW(self.0, name, 0, REG_DWORD, Some(&value.to_ne_bytes())) }
            .ok()
            .context("writing a registry value")
    }

    fn remove(&self, name: PCWSTR) -> Result<()> {
        let status = unsafe { RegDeleteValueW(self.0, name) };
        if status != ERROR_FILE_NOT_FOUND {
            status.ok().context("removing a registry value")?;
        }
        Ok(())
    }
}

impl Drop for RegKey {
    fn drop(&mut self) {
        unsafe {
            let _ = RegCloseKey(self.0);
        }
    }
}

struct PolicyKey(RegKey);

impl PolicyKey {
    /// `None` when the key is missing or this account may not set values in it.
    fn open_writable() -> Result<Option<Self>> {
        let mut key = HKEY::default();
        let status = unsafe {
            RegOpenKeyExW(
                HKEY_CURRENT_USER,
                POLICY_KEY,
                0,
                KEY_QUERY_VALUE | KEY_SET_VALUE,
                &mut key,
            )
        };
        if status == ERROR_FILE_NOT_FOUND || status == ERROR_ACCESS_DENIED {
            return Ok(None);
        }
        status
            .ok()
            .context("opening the per-user System policy key")?;
        Ok(Some(Self(RegKey(key))))
    }

    fn policy(&self) -> Result<Option<u32>> {
        self.0.read(POLICY_VALUE)
    }

    fn set_policy(&self, value: u32) -> Result<()> {
        if value == ABSENT {
            self.0.remove(POLICY_VALUE)
        } else {
            self.0.write(POLICY_VALUE, value)
        }
    }
}

struct StateKey;

impl StateKey {
    fn open() -> Result<Option<RegKey>> {
        let mut key = HKEY::default();
        let status = unsafe {
            RegOpenKeyExW(
                HKEY_CURRENT_USER,
                STATE_KEY,
                0,
                KEY_QUERY_VALUE | KEY_SET_VALUE,
                &mut key,
            )
        };
        if status == ERROR_FILE_NOT_FOUND {
            return Ok(None);
        }
        status.ok().context("opening Winiri's override records")?;
        Ok(Some(RegKey(key)))
    }

    fn create() -> Result<RegKey> {
        let mut key = HKEY::default();
        unsafe {
            RegCreateKeyExW(
                HKEY_CURRENT_USER,
                STATE_KEY,
                0,
                None,
                REG_OPTION_NON_VOLATILE,
                KEY_QUERY_VALUE | KEY_SET_VALUE,
                None,
                &mut key,
                None,
            )
        }
        .ok()
        .context("creating Winiri's override records")?;
        Ok(RegKey(key))
    }
}

/// One Winiri daemon per session owns the policy; alternate IPC endpoints can run more.
struct SessionLock(HANDLE);

impl SessionLock {
    fn acquire() -> Result<Option<Self>> {
        unsafe {
            let handle = CreateMutexW(None, false, w!(r"Local\WiniriLockKeyPolicy"))?;
            let result = WaitForSingleObject(handle, 0);
            match result {
                WAIT_OBJECT_0 | WAIT_ABANDONED => Ok(Some(Self(handle))),
                _ => {
                    let error = windows::core::Error::from_win32();
                    let _ = CloseHandle(handle);
                    if result == WAIT_TIMEOUT {
                        Ok(None)
                    } else {
                        Err(error.into())
                    }
                }
            }
        }
    }
}

impl Drop for SessionLock {
    fn drop(&mut self) {
        unsafe {
            let _ = ReleaseMutex(self.0);
            let _ = CloseHandle(self.0);
        }
    }
}

// The hook thread and the lock-policy thread share the claim.
unsafe impl Send for SessionLock {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn any_win_l_chord_needs_the_policy() {
        let rows = |mods| [(mods, VK_L, ())];
        assert!(binds_win_l(&rows(MOD_WIN)));
        assert!(binds_win_l(&rows(MOD_WIN | 0x0004)));
        assert!(!binds_win_l(&rows(0x0002 | 0x0001)));
        // RemappedWin keys are F24/F22, which Windows never treats as Win.
        assert!(!binds_win_l(&rows(
            crate::input::keynames::MOD_REMAPPED_WIN
        )));
        assert!(!binds_win_l(&[(MOD_WIN, 0x48u32, ())]));
    }
}
