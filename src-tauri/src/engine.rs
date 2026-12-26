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

/// What was found when reading `schedule.json` at start.
#[derive(Debug, PartialEq)]
pub enum Loaded {
    /// No file yet (first run).
    Missing,
    /// The file is there but could not be read (locked, no access). It must not be replaced.
    Unreadable,
    Good(schedule::ScheduleConfig),
    /// Damaged: the settings that could still be read (None = nothing). The
    /// original was copied to `schedule.bad.json`.
    Damaged(Option<schedule::ScheduleConfig>),
}

/// Reads settings, dropping only the entries that make no sense. The flag is
/// true when everything was understood.
fn parse_schedule(bytes: &[u8]) -> Option<(schedule::ScheduleConfig, bool)> {
    // Notepad and PowerShell can save a byte-order mark in front.
    let bytes = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(bytes);
    if let Ok(cfg) = serde_json::from_slice(bytes) {
        return Some((cfg, true));
    }
    let serde_json::Value::Object(all) = serde_json::from_slice(bytes).ok()? else { return None };
    let good: serde_json::Map<_, _> = all
        .into_iter()
        .filter(|(k, v)| {
            let one = serde_json::Map::from_iter([(k.clone(), v.clone())]);
            serde_json::from_value::<schedule::ScheduleConfig>(one.into()).is_ok()
        })
        .collect();
    serde_json::from_value(good.into()).ok().map(|cfg| (cfg, false))
}

pub fn load_schedule(path: &std::path::Path) -> Loaded {
    // A backup or antivirus scan can hold the file for a moment.
    let mut tries = 0;
    let bytes = loop {
        match std::fs::read(path) {
            Ok(b) => break b,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Loaded::Missing,
            Err(_) if tries < 5 => {
                tries += 1;
                std::thread::sleep(std::time::Duration::from_millis(60));
            }
            Err(_) => return Loaded::Unreadable,
        }
    };
    match parse_schedule(&bytes) {
        Some((cfg, true)) => Loaded::Good(cfg),
        other => {
            let _ = std::fs::write(path.with_file_name("schedule.bad.json"), &bytes);
            Loaded::Damaged(other.map(|(cfg, _)| cfg))
        }
    }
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
    // On disk before the rename: a power cut must not leave an empty file.
    std::fs::File::create(&tmp)
        .and_then(|mut f| std::io::Write::write_all(&mut f, &json).and_then(|_| f.sync_all()))
        .and_then(|_| std::fs::rename(&tmp, path))
        .map_err(|e| e.to_string())?;
    *saved = Some(latest);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_damaged_settings_file_keeps_what_it_can_and_a_copy() {
        let dir = std::env::temp_dir().join(format!("night-light-load-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("schedule.json");
        let bad = dir.join("schedule.bad.json");
        assert_eq!(load_schedule(&path), Loaded::Missing);

        // One nonsense value costs only that value, not the curve.
        let text = r#"{"mode":"curve","points":[{"t":60,"k":2000}],"brightness":null,"keepOnClose":true}"#;
        std::fs::write(&path, text).unwrap();
        let Loaded::Damaged(Some(c)) = load_schedule(&path) else { panic!() };
        assert_eq!((c.curve()[0].t, c.curve()[0].k, c.brightness, c.keep_on_close), (60.0, 2000.0, 100.0, true));
        assert_eq!(std::fs::read_to_string(&bad).unwrap(), text);

        std::fs::write(&path, r#"{"mode":"cur"#).unwrap();
        assert_eq!(load_schedule(&path), Loaded::Damaged(None));
        assert_eq!(std::fs::read_to_string(&bad).unwrap(), r#"{"mode":"cur"#);

        // A byte-order mark is not damage.
        std::fs::write(&path, "\u{feff}{\"brightness\":80}").unwrap();
        let Loaded::Good(c) = load_schedule(&path) else { panic!() };
        assert_eq!(c.brightness, 80.0);
        // A folder in its place cannot be read, and is not "missing".
        std::fs::remove_file(&path).unwrap();
        std::fs::create_dir(&path).unwrap();
        assert_eq!(load_schedule(&path), Loaded::Unreadable);
        let _ = std::fs::remove_dir_all(&dir);
    }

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
