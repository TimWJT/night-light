// The saved settings (`schedule.json`) and the schedule engine state.
// Shared by the Tauri build and the native build.

use crate::schedule;
use std::sync::Mutex;

pub struct Engine {
    pub cfg: Mutex<Option<schedule::ScheduleConfig>>,
    pub last_key: Mutex<Option<String>>,
    pub path: Option<std::path::PathBuf>,
    /// What `schedule.json` holds, as far as we know. Its lock is held while
    /// the file is written, so saves never overlap, and it only changes after
    /// a successful write, so a failed save is retried by the next push even
    /// if that push carries the same settings.
    pub persisted: Mutex<Option<schedule::ScheduleConfig>>,
}

/// Writes the newest settings to `schedule.json` (via a temp file and rename)
/// unless the file already holds them.
pub fn persist_schedule(engine: &Engine) -> Result<(), String> {
    let Some(path) = &engine.path else { return Ok(()) };
    let mut saved = engine.persisted.lock().unwrap_or_else(|e| e.into_inner());
    // Read the latest settings under the save lock: if two saves race, the
    // one that writes last still writes the newest settings.
    let latest = engine.cfg.lock().unwrap_or_else(|e| e.into_inner()).clone();
    let Some(latest) = latest else { return Ok(()) };
    if saved.as_ref() == Some(&latest) {
        return Ok(());
    }
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let json = serde_json::to_vec(&latest).map_err(|e| e.to_string())?;
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, json)
        .and_then(|_| std::fs::rename(&tmp, path))
        .map_err(|e| e.to_string())?;
    *saved = Some(latest);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_failed_schedule_save_is_retried_with_the_same_settings() {
        let dir = std::env::temp_dir().join(format!("night-light-persist-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        // A file where the folder should be makes the first save fail.
        let blocker = dir.join("cfg");
        std::fs::write(&blocker, b"").unwrap();
        let path = blocker.join("schedule.json");
        let cfg = schedule::ScheduleConfig { brightness: 80.0, ..Default::default() };
        let engine = Engine {
            cfg: Mutex::new(Some(cfg.clone())),
            last_key: Mutex::new(None),
            path: Some(path.clone()),
            persisted: Mutex::new(None),
        };
        assert!(persist_schedule(&engine).is_err());
        assert!(engine.persisted.lock().unwrap().is_none(), "a failed save is not recorded as saved");

        std::fs::remove_file(&blocker).unwrap();
        persist_schedule(&engine).expect("the identical retry saves");
        let back: schedule::ScheduleConfig = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        assert_eq!(back.brightness, 80.0);
        // Saved settings are not written again.
        let modified = std::fs::metadata(&path).unwrap().modified().unwrap();
        persist_schedule(&engine).unwrap();
        assert_eq!(std::fs::metadata(&path).unwrap().modified().unwrap(), modified);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
