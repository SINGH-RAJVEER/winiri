//! What Windows lets winiri do with the windows of other programs.
//!
//! Winiri runs at the user's normal integrity.  Windows' User Interface Privilege
//! Isolation (UIPI) then stops it from moving, sizing or focusing the windows of
//! programs run as administrator, unless the process has *UI access*: a build of
//! `winiri.exe` that asks for `uiAccess` in its manifest, is signed with a trusted
//! certificate and is installed under Program Files (see docs/ELEVATION.md).

use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::Security::{
    GetTokenInformation, TokenElevation, TokenUIAccess, TOKEN_ELEVATION, TOKEN_QUERY,
};
use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

/// How winiri stands against the windows of programs run as administrator.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AdminWindowAccess {
    /// Winiri has UI access: it manages administrator windows like any other.
    UiAccess,
    /// Winiri itself runs as administrator.
    Elevated,
    /// Neither: administrator windows can't be moved or focused by winiri.
    None,
}

impl AdminWindowAccess {
    /// The access of this process, read from its token.
    pub fn current() -> Self {
        let Some(token) = Token::open() else {
            return AdminWindowAccess::None;
        };
        if token.flag(TokenUIAccess) {
            AdminWindowAccess::UiAccess
        } else if token.elevated() {
            AdminWindowAccess::Elevated
        } else {
            AdminWindowAccess::None
        }
    }

    /// One line for the log at startup.
    pub fn describe(self) -> &'static str {
        match self {
            AdminWindowAccess::UiAccess => {
                "UI access: on - windows of programs run as administrator are managed"
            }
            AdminWindowAccess::Elevated => {
                "running as administrator - windows of programs run as administrator are managed"
            }
            AdminWindowAccess::None => {
                "UI access: off - windows of programs run as administrator can't be moved or \
                 focused (see docs/ELEVATION.md)"
            }
        }
    }
}

struct Token(HANDLE);

impl Token {
    fn open() -> Option<Self> {
        let mut token = HANDLE::default();
        // SAFETY: the pseudo handle of the current process needs no closing; the token
        // handle is owned by the returned value and closed when it drops.
        unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) }.ok()?;
        Some(Token(token))
    }

    /// A `DWORD` token information class read as a flag (`TokenUIAccess`).
    fn flag(&self, class: windows::Win32::Security::TOKEN_INFORMATION_CLASS) -> bool {
        let mut value = 0u32;
        let mut returned = 0u32;
        // SAFETY: `value` is a DWORD-sized buffer whose size is passed along.
        unsafe {
            GetTokenInformation(
                self.0,
                class,
                Some(&mut value as *mut u32 as *mut _),
                std::mem::size_of::<u32>() as u32,
                &mut returned,
            )
        }
        .is_ok()
            && value != 0
    }

    fn elevated(&self) -> bool {
        let mut elevation = TOKEN_ELEVATION::default();
        let mut returned = 0u32;
        // SAFETY: the buffer is a TOKEN_ELEVATION whose size is passed along.
        unsafe {
            GetTokenInformation(
                self.0,
                TokenElevation,
                Some(&mut elevation as *mut TOKEN_ELEVATION as *mut _),
                std::mem::size_of::<TOKEN_ELEVATION>() as u32,
                &mut returned,
            )
        }
        .is_ok()
            && elevation.TokenIsElevated != 0
    }
}

impl Drop for Token {
    fn drop(&mut self) {
        // SAFETY: the handle was opened by `Token::open` and is closed once.
        let _ = unsafe { CloseHandle(self.0) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_test_process_reads_its_own_access() {
        // `cargo test` binaries never ask for uiAccess.
        assert_ne!(AdminWindowAccess::current(), AdminWindowAccess::UiAccess);
        for access in [
            AdminWindowAccess::UiAccess,
            AdminWindowAccess::Elevated,
            AdminWindowAccess::None,
        ] {
            assert!(!access.describe().is_empty());
        }
    }
}
