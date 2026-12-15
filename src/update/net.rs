//! HTTPS GET through WinHTTP: the system proxy settings, TLS and redirects come from Windows,
//! so no HTTP or TLS crate is needed.  Blocking; call from a blocking task.

use anyhow::{anyhow, bail, Context, Result};
use std::ffi::c_void;
use std::io::Write;
use windows::core::PCWSTR;
use windows::Win32::Networking::WinHttp::{
    WinHttpCloseHandle, WinHttpConnect, WinHttpOpen, WinHttpOpenRequest, WinHttpQueryHeaders,
    WinHttpReadData, WinHttpReceiveResponse, WinHttpSendRequest, WinHttpSetTimeouts,
    WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, WINHTTP_FLAG_SECURE, WINHTTP_OPEN_REQUEST_FLAGS,
    WINHTTP_QUERY_FLAG_NUMBER, WINHTTP_QUERY_STATUS_CODE,
};

/// A WinHTTP handle, closed on drop.
struct Handle(*mut c_void);

impl Handle {
    fn new(raw: *mut c_void, what: &str) -> Result<Self> {
        if raw.is_null() {
            Err(windows::core::Error::from_win32()).with_context(|| what.to_string())
        } else {
            Ok(Self(raw))
        }
    }
}

impl Drop for Handle {
    fn drop(&mut self) {
        // SAFETY: the handle came from WinHTTP and is closed once.
        unsafe {
            let _ = WinHttpCloseHandle(self.0);
        }
    }
}

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(Some(0)).collect()
}

/// `https://host/path` split into its host and path; anything else is refused.
fn split_https(url: &str) -> Result<(&str, &str)> {
    let rest = url
        .strip_prefix("https://")
        .ok_or_else(|| anyhow!("not an https address: {url}"))?;
    let (host, path) = match rest.find('/') {
        Some(i) => (&rest[..i], &rest[i..]),
        None => (rest, "/"),
    };
    if host.is_empty()
        || !host
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'-')
    {
        bail!("unexpected host in {url}");
    }
    Ok((host, path))
}

/// GET `url` and hand the body to `sink`, refusing more than `limit` bytes.  `accept` is the
/// Accept header.  Fails on any status other than 200.
pub fn get(url: &str, accept: &str, limit: u64, sink: &mut dyn Write) -> Result<u64> {
    let (host, path) = split_https(url)?;
    let agent = wide(&format!("winiri-updater/{}", env!("CARGO_PKG_VERSION")));
    // SAFETY: every pointer passed below is a NUL-terminated buffer that outlives the call,
    // and every handle is used only while its owner is alive.
    unsafe {
        let session = Handle::new(
            WinHttpOpen(
                PCWSTR(agent.as_ptr()),
                WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
                PCWSTR::null(),
                PCWSTR::null(),
                0,
            ),
            "WinHttpOpen",
        )?;
        // Resolve, connect, send, receive (ms): a stalled server ends the attempt.  Connecting
        // keeps WinHTTP's 60 s: a host has several addresses, and when the first one tried is
        // unreachable, TCP gives up on it only after about 21 s before WinHTTP tries the next.
        WinHttpSetTimeouts(session.0, 30_000, 60_000, 30_000, 60_000)
            .context("WinHttpSetTimeouts")?;
        let host_w = wide(host);
        let connection = Handle::new(
            WinHttpConnect(session.0, PCWSTR(host_w.as_ptr()), 443, 0),
            "WinHttpConnect",
        )?;
        let verb = wide("GET");
        let path_w = wide(path);
        let request = Handle::new(
            WinHttpOpenRequest(
                connection.0,
                PCWSTR(verb.as_ptr()),
                PCWSTR(path_w.as_ptr()),
                PCWSTR::null(),
                PCWSTR::null(),
                std::ptr::null(),
                WINHTTP_OPEN_REQUEST_FLAGS(WINHTTP_FLAG_SECURE.0),
            ),
            "WinHttpOpenRequest",
        )?;
        let headers: Vec<u16> = format!("Accept: {accept}\r\n").encode_utf16().collect();
        WinHttpSendRequest(request.0, Some(&headers), None, 0, 0, 0)
            .with_context(|| format!("sending the request to {host}"))?;
        WinHttpReceiveResponse(request.0, std::ptr::null_mut())
            .with_context(|| format!("waiting for {host}"))?;

        let mut status = 0u32;
        let mut size = std::mem::size_of::<u32>() as u32;
        WinHttpQueryHeaders(
            request.0,
            WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
            PCWSTR::null(),
            Some(&mut status as *mut u32 as *mut c_void),
            &mut size,
            std::ptr::null_mut(),
        )
        .context("reading the status code")?;
        if status != 200 {
            bail!("{host} answered HTTP {status}");
        }

        let mut total = 0u64;
        let mut buffer = vec![0u8; 64 * 1024];
        loop {
            let mut read = 0u32;
            WinHttpReadData(
                request.0,
                buffer.as_mut_ptr() as *mut c_void,
                buffer.len() as u32,
                &mut read,
            )
            .context("reading the response")?;
            if read == 0 {
                break;
            }
            total += u64::from(read);
            if total > limit {
                bail!("the response from {host} is larger than expected");
            }
            sink.write_all(&buffer[..read as usize])?;
        }
        Ok(total)
    }
}

/// GET a small text response.
pub fn get_text(url: &str, accept: &str, limit: u64) -> Result<String> {
    let mut body = Vec::new();
    get(url, accept, limit, &mut body)?;
    String::from_utf8(body).context("the response is not text")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_https_addresses_with_a_plain_host_are_used() {
        assert_eq!(
            split_https("https://api.github.com/repos/a/b/releases/latest").unwrap(),
            ("api.github.com", "/repos/a/b/releases/latest")
        );
        assert_eq!(
            split_https("https://example.com").unwrap(),
            ("example.com", "/")
        );
        assert!(split_https("http://example.com/x").is_err());
        assert!(split_https("https://user@example.com/x").is_err());
        assert!(split_https("https://example.com:8443/x").is_err());
        assert!(split_https("https:///x").is_err());
    }
}
