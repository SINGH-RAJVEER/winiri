//! SHA-256 through Windows' CNG (BCrypt), so no hashing crate is needed.

use anyhow::{bail, Result};
use std::io::Read;
use windows::Win32::Security::Cryptography::{
    BCryptCloseAlgorithmProvider, BCryptCreateHash, BCryptDestroyHash, BCryptFinishHash,
    BCryptHashData, BCryptOpenAlgorithmProvider, BCRYPT_ALG_HANDLE, BCRYPT_HASH_HANDLE,
    BCRYPT_OPEN_ALGORITHM_PROVIDER_FLAGS, BCRYPT_SHA256_ALGORITHM,
};

fn check(status: windows::Win32::Foundation::NTSTATUS, what: &str) -> Result<()> {
    if status.is_err() {
        bail!("{what} failed (NTSTATUS {:#x})", status.0);
    }
    Ok(())
}

/// The SHA-256 of everything `reader` yields, as lowercase hex.
pub fn sha256_hex(reader: &mut dyn Read) -> Result<String> {
    // SAFETY: the handles are created, used and destroyed here, in order; every buffer
    // passed outlives the call that uses it.
    unsafe {
        let mut algorithm = BCRYPT_ALG_HANDLE::default();
        check(
            BCryptOpenAlgorithmProvider(
                &mut algorithm,
                BCRYPT_SHA256_ALGORITHM,
                windows::core::PCWSTR::null(),
                BCRYPT_OPEN_ALGORITHM_PROVIDER_FLAGS(0),
            ),
            "BCryptOpenAlgorithmProvider",
        )?;
        let mut hash = BCRYPT_HASH_HANDLE::default();
        let result = (|| -> Result<String> {
            check(
                BCryptCreateHash(algorithm, &mut hash, None, None, 0),
                "BCryptCreateHash",
            )?;
            let mut buffer = vec![0u8; 256 * 1024];
            loop {
                let n = reader.read(&mut buffer)?;
                if n == 0 {
                    break;
                }
                check(BCryptHashData(hash, &buffer[..n], 0), "BCryptHashData")?;
            }
            let mut digest = [0u8; 32];
            check(BCryptFinishHash(hash, &mut digest, 0), "BCryptFinishHash")?;
            Ok(digest.iter().map(|b| format!("{b:02x}")).collect())
        })();
        if !hash.is_invalid() {
            let _ = BCryptDestroyHash(hash);
        }
        let _ = BCryptCloseAlgorithmProvider(algorithm, 0);
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn known_digests() {
        assert_eq!(
            sha256_hex(&mut &b""[..]).unwrap(),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        assert_eq!(
            sha256_hex(&mut &b"abc"[..]).unwrap(),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        // Longer than one read buffer.
        let long = vec![b'a'; 1_000_000];
        assert_eq!(
            sha256_hex(&mut &long[..]).unwrap(),
            "cdc76e5c9914fb9281a1c7e284d73e67f1809a48a497200e046d39ccc7112cd0"
        );
    }
}
