//! Finds a newer release on GitHub and installs it (ported from Stay Awake). The Inno Setup
//! releases carry `NightLight-<v>-setup.exe` plus `NightLight-<v>-setup.exe.sig` (hex of the raw
//! 64-byte r||s ECDSA P-256 signature of the file's SHA-256), checked against
//! `assets/update-key.pub` (P-256 X||Y as hex). Uses the plain `/releases/latest` redirect, not
//! GitHub's rate-limited API, and not `latest.json` (that stays pinned to the Tauri bridge
//! release for old Tauri copies). A newer release without those assets opens the release page.

use std::fmt;
use std::io::Write;
use std::path::{Path, PathBuf};

use windows::core::{w, PCWSTR};
use windows::Win32::Networking::WinHttp::{
    WinHttpCloseHandle, WinHttpConnect, WinHttpOpen, WinHttpOpenRequest, WinHttpQueryHeaders,
    WinHttpReadData, WinHttpReceiveResponse, WinHttpSendRequest, WinHttpSetOption,
    WinHttpSetTimeouts, INTERNET_DEFAULT_HTTPS_PORT, WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
    WINHTTP_FLAG_SECURE, WINHTTP_OPTION_REDIRECT_POLICY, WINHTTP_OPTION_REDIRECT_POLICY_NEVER,
    WINHTTP_QUERY_FLAG_NUMBER, WINHTTP_QUERY_LOCATION, WINHTTP_QUERY_STATUS_CODE,
};
use windows::Win32::Security::Cryptography::{
    BCryptCreateHash, BCryptDestroyHash, BCryptDestroyKey, BCryptFinishHash, BCryptHashData,
    BCryptImportKeyPair, BCryptVerifySignature, BCRYPT_ECCPUBLIC_BLOB, BCRYPT_ECDSA_P256_ALG_HANDLE,
    BCRYPT_ECDSA_PUBLIC_P256_MAGIC, BCRYPT_FLAGS, BCRYPT_HASH_HANDLE, BCRYPT_KEY_HANDLE,
    BCRYPT_SHA256_ALG_HANDLE,
};

use crate::gfx::wide;

const REPO: &str = "https://github.com/TimWJT/night-light";
pub const RELEASES_PAGE: &str = "https://github.com/TimWJT/night-light/releases/latest";
const MAX_INSTALLER_BYTES: u64 = 200 * 1024 * 1024;

/// The public half of the release signing key, built in from `assets/update-key.pub`.
const SIGNING_KEY: &str = include_str!("../assets/update-key.pub");

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Version(pub u32, pub u32, pub u32);

impl fmt::Display for Version {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.{}.{}", self.0, self.1, self.2)
    }
}

impl Version {
    /// Like .NET's `Version.TryParse` (2 to 4 numbers), trimmed to major.minor.build.
    pub fn parse(s: &str) -> Option<Version> {
        let parts: Vec<&str> = s.split('.').collect();
        if !(2..=4).contains(&parts.len()) {
            return None;
        }
        let mut n = [0u32; 4];
        for (i, p) in parts.iter().enumerate() {
            if p.is_empty() || !p.chars().all(|c| c.is_ascii_digit()) {
                return None;
            }
            n[i] = p.parse().ok()?;
        }
        Some(Version(n[0], n[1], n[2]))
    }
}

pub fn current() -> Version {
    Version::parse(env!("CARGO_PKG_VERSION")).unwrap_or(Version(0, 0, 0))
}

pub fn is_newer(latest: Version) -> bool {
    latest > current()
}

/// Why an install did not happen.
#[derive(Debug)]
pub enum Failure {
    /// The release has no signed `NightLight-*` installer (e.g. a Tauri-style release):
    /// send the user to the release page instead.
    NoAsset,
    Other(String),
}

impl From<String> for Failure {
    fn from(s: String) -> Failure {
        Failure::Other(s)
    }
}

impl From<&str> for Failure {
    fn from(s: &str) -> Failure {
        Failure::Other(s.to_string())
    }
}

/// The version in a `.../releases/tag/v1.2.3` link, or None.
pub fn parse_tag(location: Option<&str>) -> Option<Version> {
    const MARKER: &str = "/releases/tag/v";
    let location = location?;
    let at = location.find(MARKER)?;
    Version::parse(&location[at + MARKER.len()..])
}

/// Installed by an installer (rather than a dev or copied build)? Tauri's NSIS installer leaves
/// `uninstall.exe` next to the exe, Inno Setup `unins000.exe`. Only installed copies check for
/// updates by themselves or run a downloaded installer.
pub fn installed() -> bool {
    let Some(dir) = std::env::current_exe().ok().and_then(|p| p.parent().map(Path::to_path_buf)) else {
        return false;
    };
    ["uninstall.exe", "unins000.exe"].iter().any(|n| dir.join(n).exists())
}

/// The newest published version if it is newer than this build, `Ok(None)` if this build is
/// current. Also tidies installers left from earlier updates.
pub fn check() -> Result<Option<String>, String> {
    clean_up();
    Ok(latest()?.filter(|v| is_newer(*v)).map(|v| v.to_string()))
}

/// The newest published version, or None if there is no release yet.
pub fn latest() -> Result<Option<Version>, String> {
    let r = request(&format!("{REPO}/releases/latest"), false, Sink::None)?;
    if r.status >= 400 {
        return Err(format!("GitHub returned {}.", r.status));
    }
    Ok(parse_tag(r.location.as_deref()))
}

fn folder() -> PathBuf {
    std::env::temp_dir().join("NightLight-update")
}

/// Downloads the installer, checks its signature and returns its path.
pub fn download(version: Version) -> Result<PathBuf, Failure> {
    if from_hex::<64>(SIGNING_KEY).is_none() {
        return Err(Failure::NoAsset);
    }
    let name = format!("NightLight-{version}-setup.exe");
    let url = format!("{REPO}/releases/download/v{version}/{name}");
    let sig = request(&format!("{url}.sig"), true, Sink::Memory(Vec::new()))?;
    if sig.status == 404 {
        return Err(Failure::NoAsset);
    }
    if sig.status != 200 {
        return Err(format!("GitHub returned {} for the signature.", sig.status).into());
    }
    let signature = String::from_utf8_lossy(&sig.body).trim().to_string();

    let dir = folder();
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let temp = dir.join(format!("{name}.{}.tmp", std::process::id()));
    let result = (|| -> Result<PathBuf, Failure> {
        let file = std::fs::File::create(&temp).map_err(|e| e.to_string())?;
        let r = request(&url, true, Sink::File(file, Sha256::new()?, 0))?;
        if r.status == 404 {
            return Err(Failure::NoAsset);
        }
        if r.status != 200 {
            return Err(format!("GitHub returned {} for the installer.", r.status).into());
        }
        let hash = r.hash.ok_or("The download failed.")?;
        if !verify_hash(&hash, &signature, SIGNING_KEY) {
            return Err("The update's signature doesn't match, so it was not installed.".into());
        }
        let path = dir.join(&name);
        std::fs::rename(&temp, &path).map_err(|e| e.to_string())?;
        // Kept so the file can be checked again right before it runs.
        std::fs::write(dir.join(format!("{name}.sig")), &signature).map_err(|e| e.to_string())?;
        Ok(path)
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&temp);
    }
    result
}

/// Checks the installer on disk again (it sat in %TEMP% for a moment), then starts it silently.
/// It waits for this app to close, then starts the new version.
pub fn run_installer(path: &Path) -> Result<(), String> {
    use windows::Win32::System::Threading::{
        CreateProcessW, PROCESS_CREATION_FLAGS, PROCESS_INFORMATION, STARTUPINFOW,
    };
    let mut sig_path = path.as_os_str().to_owned();
    sig_path.push(".sig");
    let signature = std::fs::read_to_string(&sig_path).unwrap_or_default();
    // Held open without write or delete sharing until the installer has started,
    // so the file that was checked is the file that runs.
    let mut file = std::os::windows::fs::OpenOptionsExt::share_mode(std::fs::OpenOptions::new().read(true), 1)
        .open(path)
        .map_err(|e| e.to_string())?;
    let mut data = Vec::new();
    std::io::Read::read_to_end(&mut file, &mut data).map_err(|e| e.to_string())?;
    let hash = sha256(&data).ok_or("Could not check the update.")?;
    if !verify_hash(&hash, &signature, SIGNING_KEY) {
        return Err("The update's signature doesn't match, so it was not installed.".into());
    }
    let mut cmd = wide(&format!("\"{}\" /VERYSILENT /SUPPRESSMSGBOXES /NORESTART /SP-", path.display()));
    let app = wide(&path.display().to_string());
    let si = STARTUPINFOW { cb: std::mem::size_of::<STARTUPINFOW>() as u32, ..Default::default() };
    let mut pi = PROCESS_INFORMATION::default();
    unsafe {
        CreateProcessW(
            PCWSTR(app.as_ptr()),
            Some(windows::core::PWSTR(cmd.as_mut_ptr())),
            None,
            None,
            false,
            PROCESS_CREATION_FLAGS(0),
            None,
            PCWSTR::null(),
            &si,
            &mut pi,
        )
        .map_err(|_| "Could not start the update installer.".to_string())?;
        let _ = windows::Win32::Foundation::CloseHandle(pi.hThread);
        let _ = windows::Win32::Foundation::CloseHandle(pi.hProcess);
    }
    Ok(())
}

/// Deletes installers left from earlier updates (not one that may still be running).
pub fn clean_up() {
    let Ok(dir) = std::fs::read_dir(folder()) else { return };
    for entry in dir.flatten() {
        let old = entry
            .metadata()
            .and_then(|m| m.modified())
            .ok()
            .and_then(|t| t.elapsed().ok())
            .is_some_and(|age| age.as_secs() > 5 * 60);
        if old {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Signatures
// ---------------------------------------------------------------------------------------------

/// Checks an ECDSA P-256 signature (r and s, as hex) of a file's SHA-256.
#[cfg(test)]
pub fn verify(file: &[u8], signature_hex: &str, public_key_hex: &str) -> bool {
    sha256(file).is_some_and(|h| verify_hash(&h, signature_hex, public_key_hex))
}

pub fn verify_hash(hash: &[u8; 32], signature_hex: &str, public_key_hex: &str) -> bool {
    let (Some(key), Some(sig)) = (from_hex::<64>(public_key_hex), from_hex::<64>(signature_hex)) else {
        return false;
    };
    unsafe {
        let blob: Vec<u8> = [BCRYPT_ECDSA_PUBLIC_P256_MAGIC.to_le_bytes(), 32u32.to_le_bytes()]
            .concat()
            .into_iter()
            .chain(key)
            .collect();
        let mut handle = BCRYPT_KEY_HANDLE::default();
        if BCryptImportKeyPair(BCRYPT_ECDSA_P256_ALG_HANDLE, None, BCRYPT_ECCPUBLIC_BLOB, &mut handle, &blob, 0)
            .is_err()
        {
            return false;
        }
        let ok = BCryptVerifySignature(handle, None, hash, &sig, BCRYPT_FLAGS(0)).is_ok();
        let _ = BCryptDestroyKey(handle);
        ok
    }
}

fn from_hex<const N: usize>(s: &str) -> Option<[u8; N]> {
    let s = s.trim().as_bytes();
    if s.len() != N * 2 {
        return None;
    }
    let mut out = [0u8; N];
    for (o, pair) in out.iter_mut().zip(s.chunks(2)) {
        *o = u8::from_str_radix(std::str::from_utf8(pair).ok()?, 16).ok()?;
    }
    Some(out)
}

struct Sha256(BCRYPT_HASH_HANDLE);

impl Sha256 {
    fn new() -> Result<Sha256, String> {
        let mut h = BCRYPT_HASH_HANDLE::default();
        unsafe { BCryptCreateHash(BCRYPT_SHA256_ALG_HANDLE, &mut h, None, None, 0) }
            .ok()
            .map_err(|_| "Could not check the update.".to_string())?;
        Ok(Sha256(h))
    }

    fn update(&mut self, data: &[u8]) {
        unsafe {
            let _ = BCryptHashData(self.0, data, 0);
        }
    }

    fn finish(self) -> Option<[u8; 32]> {
        let mut out = [0u8; 32];
        unsafe { BCryptFinishHash(self.0, &mut out, 0) }.ok().ok()?;
        Some(out)
    }
}

impl Drop for Sha256 {
    fn drop(&mut self) {
        unsafe {
            let _ = BCryptDestroyHash(self.0);
        }
    }
}

pub fn sha256(data: &[u8]) -> Option<[u8; 32]> {
    let mut h = Sha256::new().ok()?;
    h.update(data);
    h.finish()
}

// ---------------------------------------------------------------------------------------------
// HTTP
// ---------------------------------------------------------------------------------------------

enum Sink {
    None,
    Memory(Vec<u8>),
    File(std::fs::File, Sha256, u64),
}

struct Response {
    status: u32,
    location: Option<String>,
    body: Vec<u8>,
    hash: Option<[u8; 32]>,
}

struct Internet(*mut std::ffi::c_void);

impl Drop for Internet {
    fn drop(&mut self) {
        unsafe {
            let _ = WinHttpCloseHandle(self.0);
        }
    }
}

fn request(url: &str, follow_redirects: bool, mut sink: Sink) -> Result<Response, String> {
    let fail = || "Could not reach GitHub. Check your internet connection.".to_string();
    let rest = url.strip_prefix("https://").ok_or_else(fail)?;
    let (host, path) = rest.split_at(rest.find('/').unwrap_or(rest.len()));
    let agent = wide(&format!("NightLight/{}", current()));
    let (host, path) = (wide(host), wide(path));
    unsafe {
        let session = Internet(WinHttpOpen(
            PCWSTR(agent.as_ptr()),
            WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
            PCWSTR::null(),
            PCWSTR::null(),
            0,
        ));
        if session.0.is_null() {
            return Err(fail());
        }
        let _ = WinHttpSetTimeouts(session.0, 10_000, 10_000, 20_000, 30_000);
        let conn = Internet(WinHttpConnect(session.0, PCWSTR(host.as_ptr()), INTERNET_DEFAULT_HTTPS_PORT, 0));
        if conn.0.is_null() {
            return Err(fail());
        }
        let req = Internet(WinHttpOpenRequest(
            conn.0,
            w!("GET"),
            PCWSTR(path.as_ptr()),
            PCWSTR::null(),
            PCWSTR::null(),
            std::ptr::null(),
            WINHTTP_FLAG_SECURE,
        ));
        if req.0.is_null() {
            return Err(fail());
        }
        if !follow_redirects {
            let never = WINHTTP_OPTION_REDIRECT_POLICY_NEVER.to_ne_bytes();
            let _ = WinHttpSetOption(Some(req.0), WINHTTP_OPTION_REDIRECT_POLICY, Some(&never));
        }
        WinHttpSendRequest(req.0, None, None, 0, 0, 0).map_err(|_| fail())?;
        WinHttpReceiveResponse(req.0, std::ptr::null_mut()).map_err(|_| fail())?;
        let mut status = 0u32;
        let mut len = 4u32;
        WinHttpQueryHeaders(
            req.0,
            WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
            PCWSTR::null(),
            Some(&mut status as *mut _ as *mut _),
            &mut len,
            std::ptr::null_mut(),
        )
        .map_err(|_| fail())?;
        let mut loc = [0u16; 2048];
        let mut len = (loc.len() * 2) as u32;
        let location = WinHttpQueryHeaders(
            req.0,
            WINHTTP_QUERY_LOCATION,
            PCWSTR::null(),
            Some(loc.as_mut_ptr() as *mut _),
            &mut len,
            std::ptr::null_mut(),
        )
        .ok()
        .map(|_| {
            let slice = &loc[..(len as usize / 2).min(loc.len())];
            let end = slice.iter().position(|&c| c == 0).unwrap_or(slice.len());
            String::from_utf16_lossy(&slice[..end])
        });
        let mut body = Vec::new();
        if !matches!(sink, Sink::None) && status == 200 {
            let mut buf = vec![0u8; 64 * 1024];
            loop {
                let mut n = 0u32;
                WinHttpReadData(req.0, buf.as_mut_ptr() as *mut _, buf.len() as u32, &mut n)
                    .map_err(|_| "The download was cut off.".to_string())?;
                if n == 0 {
                    break;
                }
                let chunk = &buf[..n as usize];
                match &mut sink {
                    Sink::None => {}
                    Sink::Memory(v) => {
                        v.extend_from_slice(chunk);
                        if v.len() > 1 << 20 {
                            return Err("GitHub sent an unexpected answer.".into());
                        }
                    }
                    Sink::File(file, hasher, total) => {
                        *total += n as u64;
                        if *total > MAX_INSTALLER_BYTES {
                            return Err("The download is far bigger than the installer should be, so it was stopped.".into());
                        }
                        file.write_all(chunk).map_err(|e| e.to_string())?;
                        hasher.update(chunk);
                    }
                }
            }
        }
        let mut hash = None;
        match sink {
            Sink::Memory(v) => body = v,
            Sink::File(file, hasher, _) => {
                file.sync_all().map_err(|e| e.to_string())?;
                drop(file);
                hash = hasher.finish();
            }
            Sink::None => {}
        }
        Ok(Response { status, location, body, hash })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_version_from_the_latest_release_link() {
        let cases = [
            (Some("https://github.com/TimWJT/night-light/releases/tag/v1.2.3"), Some("1.2.3")),
            (Some("https://github.com/TimWJT/night-light/releases/tag/v2.0"), Some("2.0.0")),
            (Some("https://github.com/TimWJT/night-light/releases"), None),
            (Some("https://github.com/TimWJT/night-light/releases/tag/vnope"), None),
            (None, None),
        ];
        for (location, expected) in cases {
            assert_eq!(parse_tag(location).map(|v| v.to_string()).as_deref(), expected, "{location:?}");
        }
    }

    #[test]
    fn only_a_higher_version_is_an_update() {
        let c = current();
        assert!(is_newer(Version(c.0 + 1, 0, 0)));
        assert!(is_newer(Version(c.0, c.1, c.2 + 1)));
        assert!(!is_newer(c));
        assert!(!is_newer(Version(0, 0, 1)));
        assert_eq!(c.to_string(), env!("CARGO_PKG_VERSION"));
    }

    #[test]
    fn the_built_in_key_is_the_release_key() {
        assert_eq!(
            SIGNING_KEY.trim(),
            "48e11c465982aa9faf8ad629a42ef747562e7a6d13768f727057136b28605dfdc0125be433dcc84f59191d8829ba308c58b5c2aef6b627026d1ac4269c81f1b5"
        );
        assert!(from_hex::<64>(SIGNING_KEY).is_some());
    }

    // Made with .NET's ECDsa.SignHash over SHA-256 (Stay Awake's tools/sign-release.ps1 format).
    const KEY: &str = "45ac419fee21fc25c5b6b0f0711c40425a902c94255ea7d9fb56ae38e94020fb84116b780d15e4ddc33d892f5d7dd7b326468394757f1172768bc12d1df71a8e";
    const SIG: &str = "591e5d5490169a92901e28130e2d0d91bd211f0d6d54b3a03d1b8191542c282bb6057c82fb17714a76013e944f74d95a3a428f1e2e67f07541f49adc279411cc";
    const DATA: &[u8] = b"installer bytes";

    #[test]
    fn accepts_a_correctly_signed_installer() {
        assert!(verify(DATA, SIG, KEY));
        assert!(verify(DATA, &SIG.to_uppercase(), &KEY.to_uppercase()));
        assert!(verify(DATA, &format!("{SIG}\n"), KEY));
    }

    #[test]
    fn refuses_a_changed_installer_or_another_key() {
        assert!(!verify(b"installer bytez", SIG, KEY));
        assert!(!verify(DATA, SIG, SIGNING_KEY));
        assert!(!verify(DATA, "not hex", KEY));
        assert!(!verify(DATA, &SIG[..10], KEY));
        assert!(!verify(DATA, "", KEY));
    }

    #[test]
    fn hashes_like_sha256() {
        let h = sha256(b"abc").unwrap();
        assert_eq!(h[..4], [0xba, 0x78, 0x16, 0xbf]);
    }
}
