//! Where settings live and "Start with Windows", kept identical to the Tauri
//! build so an upgrade keeps both.

use std::path::PathBuf;

use windows::core::{w, PCWSTR};
use windows::Win32::System::Registry::*;

use crate::gfx::wide;

/// Tauri's `app_config_dir()` for the identifier `com.nightlight.desktop`.
pub fn schedule_path() -> Option<PathBuf> {
    let appdata = std::env::var_os("APPDATA")?;
    Some(PathBuf::from(appdata).join("com.nightlight.desktop").join("schedule.json"))
}

const RUN_KEY: PCWSTR = w!("Software\\Microsoft\\Windows\\CurrentVersion\\Run");
const APPROVED_KEY: PCWSTR = w!("Software\\Microsoft\\Windows\\CurrentVersion\\Explorer\\StartupApproved\\Run");
/// tauri-plugin-autostart names the entry after the product name.
const RUN_VALUE: PCWSTR = w!("Night Light");
/// The argument the Tauri build registered; a sign-in start stays in the tray.
pub const AUTOSTART_ARG: &str = "--minimized";

/// The program a Run entry starts: the quoted part, or up to `.exe` (older
/// versions wrote the path without quotes, spaces and all).
fn run_target(cmd: &str) -> &str {
    let cmd = cmd.trim();
    match cmd.strip_prefix('"') {
        Some(rest) => rest.split('"').next().unwrap_or(""),
        None => cmd.to_ascii_lowercase().find(".exe").map_or(cmd, |i| &cmd[..i + 4]),
    }
}

/// On when the Run entry exists, points at a program that is still there, and
/// Task Manager has not disabled it.
pub fn autostart_enabled() -> bool {
    unsafe {
        let mut cmd = [0u16; 1024];
        let mut len = std::mem::size_of_val(&cmd) as u32;
        let data = Some(cmd.as_mut_ptr() as *mut _);
        if RegGetValueW(HKEY_CURRENT_USER, RUN_KEY, RUN_VALUE, RRF_RT_REG_SZ, None, data, Some(&mut len)).is_err() {
            return false;
        }
        let end = cmd.iter().position(|&c| c == 0).unwrap_or(cmd.len());
        if !std::path::Path::new(run_target(&String::from_utf16_lossy(&cmd[..end]))).is_file() {
            return false;
        }
        let mut buf = [0u8; 12];
        let mut len = buf.len() as u32;
        let approved = RegGetValueW(
            HKEY_CURRENT_USER,
            APPROVED_KEY,
            RUN_VALUE,
            RRF_RT_REG_BINARY,
            None,
            Some(buf.as_mut_ptr() as *mut _),
            Some(&mut len),
        );
        // Missing means approved; an odd first byte means disabled.
        approved.is_err() || len == 0 || buf[0] & 1 == 0
    }
}

pub fn set_autostart(on: bool) -> bool {
    unsafe {
        if on {
            let Ok(exe) = std::env::current_exe() else { return autostart_enabled() };
            let cmd = wide(&format!("\"{}\" {AUTOSTART_ARG}", exe.display()));
            let bytes = std::slice::from_raw_parts(cmd.as_ptr() as *const u8, cmd.len() * 2);
            let _ = RegSetKeyValueW(
                HKEY_CURRENT_USER,
                RUN_KEY,
                RUN_VALUE,
                REG_SZ.0,
                Some(bytes.as_ptr() as *const _),
                bytes.len() as u32,
            );
            let approved: [u8; 12] = [2, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0];
            let _ = RegSetKeyValueW(
                HKEY_CURRENT_USER,
                APPROVED_KEY,
                RUN_VALUE,
                REG_BINARY.0,
                Some(approved.as_ptr() as *const _),
                approved.len() as u32,
            );
        } else {
            let _ = RegDeleteKeyValueW(HKEY_CURRENT_USER, RUN_KEY, RUN_VALUE);
        }
    }
    autostart_enabled()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_program_out_of_a_run_entry() {
        assert_eq!(run_target(r#""C:\A b\night-light.exe" --minimized"#), r"C:\A b\night-light.exe");
        assert_eq!(run_target(r"C:\A b\Night-Light.EXE --minimized"), r"C:\A b\Night-Light.EXE");
        assert_eq!(run_target(r#""" --minimized"#), "");
        assert_eq!(run_target(""), "");
    }
}
