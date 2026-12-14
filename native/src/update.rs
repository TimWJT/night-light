//! Checking GitHub for a newer release (adapted from the Screenshot app).
//!
//! This build only checks: it reads the `latest.json` the Tauri release
//! pipeline already publishes. Downloading and verifying the signed installer
//! (minisign) is Phase 5 of the native plan and lands after sign-off; until
//! then "Install" opens the release page.

use windows::core::{w, PCWSTR};
use windows::Win32::Networking::WinHttp::*;

use crate::gfx::{pcwstr, wide};

pub const LATEST_JSON: &str = "https://github.com/TimWJT/night-light/releases/latest/download/latest.json";
pub const RELEASES_PAGE: &str = "https://github.com/TimWJT/night-light/releases/latest";

/// The newest published version if it is newer than this build, `Ok(None)`
/// if this build is current.
pub fn check() -> Result<Option<String>, String> {
    let body = get(LATEST_JSON)?;
    let v: serde_json::Value = serde_json::from_slice(&body).map_err(|_| "Bad update data".to_string())?;
    let latest = v.get("version").and_then(|v| v.as_str()).ok_or("Bad update data")?;
    let latest = latest.trim_start_matches('v').to_string();
    Ok(is_newer(&latest, env!("CARGO_PKG_VERSION")).then_some(latest))
}

/// Is `latest` ("1.4.1") newer than `current`?
pub fn is_newer(latest: &str, current: &str) -> bool {
    let parse = |v: &str| -> Vec<u64> {
        let mut parts: Vec<u64> = v.split('.').map(|p| p.parse().unwrap_or(0)).collect();
        while parts.last() == Some(&0) {
            parts.pop();
        }
        parts
    };
    parse(latest) > parse(current)
}

struct Handle(*mut std::ffi::c_void);

impl Drop for Handle {
    fn drop(&mut self) {
        unsafe {
            let _ = WinHttpCloseHandle(self.0);
        }
    }
}

/// HTTPS GET, following redirects. Small bodies only.
fn get(url: &str) -> Result<Vec<u8>, String> {
    let fail = |what: &str| format!("Update check failed ({what})");
    let rest = url.strip_prefix("https://").ok_or_else(|| fail("bad address"))?;
    let (host, path) = rest.split_at(rest.find('/').unwrap_or(rest.len()));
    let agent = wide(&format!("NightLight/{}", env!("CARGO_PKG_VERSION")));
    let (host, path) = (wide(host), wide(path));
    unsafe {
        let session = Handle(WinHttpOpen(pcwstr(&agent), WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, PCWSTR::null(), PCWSTR::null(), 0));
        if session.0.is_null() {
            return Err(fail("no session"));
        }
        let _ = WinHttpSetTimeouts(session.0, 10_000, 10_000, 15_000, 15_000);
        let conn = Handle(WinHttpConnect(session.0, pcwstr(&host), INTERNET_DEFAULT_HTTPS_PORT, 0));
        if conn.0.is_null() {
            return Err(fail("no connection"));
        }
        let req = Handle(WinHttpOpenRequest(conn.0, w!("GET"), pcwstr(&path), PCWSTR::null(), PCWSTR::null(), std::ptr::null(), WINHTTP_FLAG_SECURE));
        if req.0.is_null() {
            return Err(fail("no request"));
        }
        WinHttpSendRequest(req.0, None, None, 0, 0, 0).map_err(|_| fail("send"))?;
        WinHttpReceiveResponse(req.0, std::ptr::null_mut()).map_err(|_| fail("no response"))?;
        let mut status = 0u32;
        let mut len = 4u32;
        let flags = WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER;
        WinHttpQueryHeaders(req.0, flags, PCWSTR::null(), Some(&mut status as *mut _ as *mut _), &mut len, std::ptr::null_mut())
            .map_err(|_| fail("no status"))?;
        if status >= 400 {
            return Err(fail(&format!("HTTP {status}")));
        }
        let mut body = Vec::new();
        let mut buf = vec![0u8; 16 * 1024];
        loop {
            let mut n = 0u32;
            WinHttpReadData(req.0, buf.as_mut_ptr() as *mut _, buf.len() as u32, &mut n).map_err(|_| fail("cut off"))?;
            if n == 0 {
                break;
            }
            body.extend_from_slice(&buf[..n as usize]);
            if body.len() > 1 << 20 {
                return Err(fail("too big"));
            }
        }
        Ok(body)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compares_versions() {
        assert!(is_newer("1.4.1", "1.4.0"));
        assert!(is_newer("2.0", "1.9.9"));
        assert!(!is_newer("1.4.0", "1.4"));
        assert!(!is_newer("1.3.9", "1.4.0"));
    }
}
