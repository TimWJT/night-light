// Night Light (Tauri build): the WebView2 panel, tray and Tauri commands.
// The gamma controller lives in gamma.rs, the saved settings in engine.rs and
// the schedule maths in schedule.rs; the native build (native/) shares them.

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod engine;
mod gamma;
mod schedule;
mod ticks;

use engine::{persist_schedule, Engine};
use gamma::*;

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use tauri::{Emitter, Manager, RunEvent, State};


type Controller = GammaController<PlatformBackend>;
static CONTROLLER: OnceLock<Arc<Controller>> = OnceLock::new();

/// Closing the window hides it to the tray (the schedule keeps running)
/// instead of quitting. The page syncs the saved setting at startup.
static CLOSE_TO_TRAY: AtomicBool = AtomicBool::new(true);

/// Passed by the "Start with Windows" entry, so a sign-in start stays in the tray.
const AUTOSTART_ARG: &str = "--minimized";

/// True while the main webview exists. Closing to the tray destroys it
/// (WebView2 is ~95% of the app's memory and nearly all its idle CPU), and the
/// schedule then runs in Rust from the settings the page last pushed.
static WEBVIEW_ALIVE: AtomicBool = AtomicBool::new(false);
static WEBVIEW_CREATING: AtomicBool = AtomicBool::new(false);
/// Set when the window is closed with close-to-tray off: only then may the
/// last window closing quit the app.
static QUIT_ON_CLOSE: AtomicBool = AtomicBool::new(false);
/// A hidden start with no saved schedule builds a hidden webview once, so the
/// page can push its settings; it is destroyed right after.
static DESTROY_AFTER_PUSH: AtomicBool = AtomicBool::new(false);


static ENGINE: OnceLock<Engine> = OnceLock::new();

fn now_ms() -> f64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as f64)
        .unwrap_or(0.0)
}

/// The tray menu's on/off item; its text follows the schedule.
static TRAY_POWER: OnceLock<tauri::menu::MenuItem<tauri::Wry>> = OnceLock::new();

fn power_label(cfg: Option<&schedule::ScheduleConfig>) -> &'static str {
    match cfg {
        Some(c) if !c.enabled => "Turn on",
        Some(c) if c.pause_until > now_ms() => "Resume now",
        _ => "Turn off",
    }
}

fn refresh_tray(cfg: Option<&schedule::ScheduleConfig>) {
    if let Some(item) = TRAY_POWER.get() {
        let _ = item.set_text(power_label(cfg));
    }
}

/// A tray menu action. `schedule.json` is the one saved copy of the settings:
/// the change goes there, and an open panel is told so it shows the same.
fn tray_action(app: &tauri::AppHandle, action: &str) {
    let Some(engine) = ENGINE.get() else { return };
    let cfg = {
        let mut guard = engine.cfg.lock().unwrap_or_else(|e| e.into_inner());
        let cfg = guard.get_or_insert_with(schedule::ScheduleConfig::default);
        let now = now_ms();
        match action {
            "power" => {
                // Matches the panel's power button: off when on, on (and unpaused) otherwise.
                cfg.enabled = !(cfg.enabled && cfg.pause_until <= now);
                cfg.pause_until = 0.0;
            }
            "pause_hour" => {
                cfg.enabled = true;
                cfg.pause_until = now + 3_600_000.0;
            }
            "pause_morning" => {
                cfg.enabled = true;
                cfg.pause_until = schedule::next_morning(cfg, &schedule::system_clock());
            }
            _ => return,
        }
        cfg.clone()
    };
    refresh_tray(Some(&cfg));
    if WEBVIEW_ALIVE.load(Ordering::SeqCst) {
        let _ = app.emit("schedule-changed", &cfg);
    } else {
        run_engine(true);
    }
    std::thread::spawn(move || {
        let _ = persist_schedule(engine);
    });
}

/// When the panel was last closed by losing focus (epoch ms). The tray click
/// that took the focus must not reopen it straight away.
static LAST_DISMISS: AtomicU64 = AtomicU64::new(0);

/// Closes the panel to the tray, whatever the close-to-tray setting says.
fn dismiss_panel(window: &tauri::WebviewWindow) {
    LAST_DISMISS.store(now_ms() as u64, Ordering::SeqCst);
    let _ = window.destroy();
}

/// Left-clicking the tray icon opens the panel, or closes it if it is open.
fn toggle_panel(app: &tauri::AppHandle) {
    if let Some(window) = app.get_webview_window("main") {
        if window.is_visible().unwrap_or(false) {
            dismiss_panel(&window);
            return;
        }
    }
    if (now_ms() as u64).saturating_sub(LAST_DISMISS.load(Ordering::SeqCst)) < 600 {
        return;
    }
    show_main_window(app);
}

/// Applies the schedule from Rust when no webview is driving the display.
/// `force` rewrites even if the target is unchanged (the page may have left a
/// preview on screen).
fn run_engine(force: bool) {
    if WEBVIEW_ALIVE.load(Ordering::SeqCst) {
        return;
    }
    let (Some(engine), Some(ctl)) = (ENGINE.get(), CONTROLLER.get()) else { return };
    let Some(cfg) = engine.cfg.lock().unwrap_or_else(|e| e.into_inner()).clone() else { return };
    let target = schedule::evaluate(&cfg, &schedule::system_clock());
    let key = target.key();
    let mut last = engine.last_key.lock().unwrap_or_else(|e| e.into_inner());
    if !force && last.as_deref() == Some(key.as_str()) {
        return;
    }
    let seq = ctl.next_seq();
    let res = if target.paused {
        ctl.restore(seq)
    } else {
        ctl.apply(seq, effect_multipliers(target.kelvin, &target.effect), target.brightness)
    };
    if !res.stale {
        *last = Some(key);
    }
    drop(last);
    refresh_tray(Some(&cfg));
    sync_idle();
}

/// Suspends background timers and trims memory when Night Light is turned off
/// indefinitely in the tray and every display is restored.
fn sync_idle() {
    if WEBVIEW_ALIVE.load(Ordering::SeqCst) {
        ticks::set_idle(false);
        return;
    }
    let off = ENGINE
        .get()
        .and_then(|e| e.cfg.lock().unwrap_or_else(|e| e.into_inner()).clone())
        .map(|c| !c.enabled && c.pause_until == 0.0)
        .unwrap_or(false);
    let clean = CONTROLLER.get().map_or(false, |ctl| ctl.is_clean_off());
    ticks::set_idle(off && clean);
}

static APP: OnceLock<tauri::AppHandle> = OnceLock::new();

/// The 30 s schedule tick: the page re-evaluates while the window is open
/// (its own timers are throttled when hidden), Rust does it otherwise.
pub(crate) fn schedule_tick() {
    if WEBVIEW_ALIVE.load(Ordering::SeqCst) {
        if let Some(app) = APP.get() {
            let _ = app.emit("schedule-tick", ());
        }
    } else {
        run_engine(false);
    }
}

/// Puts back any ramp Windows reset and tells the page if that changed how
/// many displays show the warmth.
pub(crate) fn reassert_tick() {
    let Some(ctl) = CONTROLLER.get() else { return };
    ctl.reassert();
    if let Some(status) = ctl.take_status_change() {
        if let Some(app) = APP.get() {
            let _ = app.emit("gamma-status", status);
        }
    }
    sync_idle();
}

/// After a resume, unlock or display change: failed displays are retried
/// at once and the schedule catches up.
pub(crate) fn resumed() {
    if let Some(ctl) = CONTROLLER.get() {
        ctl.note_resume(std::time::Instant::now());
    }
    schedule_tick();
    reassert_tick();
}

// Use the monitor under the pointer and leave the taskbar clear.
fn reveal(window: &tauri::WebviewWindow) {
    let _ = window.unminimize();
    let monitor = window.cursor_position().ok()
        .and_then(|p| window.monitor_from_point(p.x, p.y).ok().flatten())
        .or_else(|| window.primary_monitor().ok().flatten());
    if let Some(monitor) = monitor {
        let area = monitor.work_area();
        let scale = monitor.scale_factor();
        // The window's logical size, so it lands right on a monitor with a different scale.
        let own = window.scale_factor().unwrap_or(1.0);
        let (w, h) = window
            .outer_size()
            .map(|s| (s.width as f64 / own, s.height as f64 / own))
            .unwrap_or((750.0, 400.0));
        let offset = |available: u32, logical: f64| {
            available.saturating_sub(((logical + 12.0) * scale).round() as u32) as i32
        };
        let _ = window.set_position(tauri::PhysicalPosition::new(
            area.position.x + offset(area.size.width, w),
            area.position.y + offset(area.size.height, h),
        ));
    }
    let _ = window.show();
    let _ = window.set_focus();
}

fn build_main_window(app: &tauri::AppHandle, visible: bool) -> tauri::Result<()> {
    let config = app
        .config()
        .app
        .windows
        .iter()
        .find(|w| w.label == "main")
        .cloned()
        .ok_or_else(|| tauri::Error::WindowNotFound)?;
    WEBVIEW_ALIVE.store(true, Ordering::SeqCst);
    let mut builder = tauri::WebviewWindowBuilder::from_config(app, &config)?.visible(false);
    #[cfg(target_os = "windows")]
    {
        builder = builder.additional_browser_args(
            "--disable-background-networking --disable-component-update --disable-extensions --disable-sync --no-pings --disable-features=msSmartScreenProtection,msWebOOUI,msPdfOOUI,Translate,OptimizationHints",
        );
    }
    let built = builder.build();
    match &built {
        Ok(window) => {
            ticks::webview_changed(true);
            if visible { reveal(window); }
        }
        Err(_) => WEBVIEW_ALIVE.store(false, Ordering::SeqCst),
    }
    built.map(|_| ())
}

fn show_main_window(app: &tauri::AppHandle) {
    if let Some(window) = app.get_webview_window("main") {
        reveal(&window);
        return;
    }
    // WebView2 deadlocks if built on the event-loop thread, so build it off it.
    if WEBVIEW_CREATING.swap(true, Ordering::SeqCst) {
        return;
    }
    let app = app.clone();
    std::thread::spawn(move || {
        let _ = build_main_window(&app, true);
        WEBVIEW_CREATING.store(false, Ordering::SeqCst);
    });
}

/// Lives in the app's resource table. The updater (before it runs the
/// installer and calls `std::process::exit`) and `relaunch` both call
/// `AppHandle::cleanup_before_exit`, which clears that table without emitting
/// `RunEvent::Exit`; dropping this guard is the only hook on those paths.
struct ExitGuard(Arc<Controller>);

impl tauri::Resource for ExitGuard {}

impl Drop for ExitGuard {
    fn drop(&mut self) {
        self.0.shutdown();
    }
}

// ---------------------------------------------------------------------------
// Tauri commands
// ---------------------------------------------------------------------------

#[tauri::command]
async fn apply_display_gamma(
    kelvin: u32,
    brightness: f64,
    effect: String,
    seq: u64,
    ctl: State<'_, Arc<Controller>>,
) -> Result<GammaApplyResult, String> {
    let ctl = ctl.inner().clone();
    tauri::async_runtime::spawn_blocking(move || {
        ctl.apply(seq, effect_multipliers(kelvin, &effect), brightness)
    })
    .await
    .map_err(|e| e.to_string())
}

#[tauri::command]
async fn restore_display_gamma(
    seq: u64,
    ctl: State<'_, Arc<Controller>>,
) -> Result<GammaApplyResult, String> {
    let ctl = ctl.inner().clone();
    tauri::async_runtime::spawn_blocking(move || ctl.restore(seq))
        .await
        .map_err(|e| e.to_string())
}

/// The page sends its schedule settings whenever they change; saved so a
/// sign-in start can run the schedule without building a webview.
#[tauri::command]
async fn set_schedule(
    config: schedule::ScheduleConfig,
    app: tauri::AppHandle,
    ctl: State<'_, Arc<Controller>>,
) -> Result<(), String> {
    ctl.set_keep_on_exit(config.keep_on_close);
    CLOSE_TO_TRAY.store(config.close_to_tray, Ordering::SeqCst);
    if let Some(engine) = ENGINE.get() {
        refresh_tray(Some(&config));
        *engine.cfg.lock().unwrap_or_else(|e| e.into_inner()) = Some(config);
        tauri::async_runtime::spawn_blocking(move || persist_schedule(engine))
            .await
            .map_err(|e| e.to_string())??;
    }
    if DESTROY_AFTER_PUSH.swap(false, Ordering::SeqCst) {
        if let Some(window) = app.get_webview_window("main") {
            if !window.is_visible().unwrap_or(true) {
                let _ = window.destroy();
            }
        }
    }
    Ok(())
}

/// The saved settings, which the page starts from (it only keeps its own copy
/// for the browser build).
#[tauri::command]
fn get_schedule() -> Option<schedule::ScheduleConfig> {
    ENGINE.get().and_then(|e| e.cfg.lock().unwrap_or_else(|e| e.into_inner()).clone())
}

#[tauri::command]
fn get_autostart(app: tauri::AppHandle) -> Result<bool, String> {
    use tauri_plugin_autostart::ManagerExt;
    app.autolaunch().is_enabled().map_err(|e| e.to_string())
}

#[tauri::command]
fn set_autostart(on: bool, app: tauri::AppHandle) -> Result<bool, String> {
    use tauri_plugin_autostart::ManagerExt;
    let launcher = app.autolaunch();
    let res = if on { launcher.enable() } else { launcher.disable() };
    res.map_err(|e| e.to_string())?;
    launcher.is_enabled().map_err(|e| e.to_string())
}

#[tauri::command]
fn close_panel(window: tauri::WebviewWindow) -> Result<(), String> {
    window.close().map_err(|e| e.to_string())
}

fn main() {
    let start_hidden = std::env::args().any(|a| a == AUTOSTART_ARG);
    let app = tauri::Builder::default()
        .plugin(tauri_plugin_single_instance::init(|app, _argv, _cwd| {
            show_main_window(app);
        }))
        .plugin(tauri_plugin_process::init())
        .plugin(tauri_plugin_autostart::init(
            tauri_plugin_autostart::MacosLauncher::LaunchAgent,
            Some(vec![AUTOSTART_ARG]),
        ))
        .on_window_event(|window, event| match event {
            tauri::WindowEvent::CloseRequested { .. } => {
                if CLOSE_TO_TRAY.load(Ordering::SeqCst) {
                    // Keep running in the tray: the window (and its webview) is
                    // destroyed and the schedule carries on in Rust.
                    return;
                }
                QUIT_ON_CLOSE.store(true, Ordering::SeqCst);
                // Restore while the window is still on screen, so the user never
                // sees the desktop flash warm after Night Light disappears.
                if let Some(ctl) = window.try_state::<Arc<Controller>>() {
                    ctl.shutdown();
                }
            }
            // Like a tray flyout, clicking elsewhere closes the panel. The pause
            // lets the page save on blur and ignores focus that only flickers.
            tauri::WindowEvent::Focused(false) if window.label() == "main" => {
                let app = window.app_handle().clone();
                std::thread::spawn(move || {
                    std::thread::sleep(std::time::Duration::from_millis(250));
                    if let Some(w) = app.get_webview_window("main") {
                        if w.is_visible().unwrap_or(false) && !w.is_focused().unwrap_or(true) {
                            dismiss_panel(&w);
                        }
                    }
                });
            }
            tauri::WindowEvent::Destroyed if window.label() == "main" => {
                WEBVIEW_ALIVE.store(false, Ordering::SeqCst);
                ticks::webview_changed(false);
                run_engine(true);
            }
            _ => {}
        })
        .setup(move |app| {
            #[cfg(desktop)]
            app.handle()
                .plugin(tauri_plugin_updater::Builder::new().build())?;

            {
                use tauri::menu::{Menu, MenuItem, PredefinedMenuItem};
                use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
                let open = MenuItem::with_id(app, "open", "Open Night Light", true, None::<&str>)?;
                let power = MenuItem::with_id(app, "power", "Turn off", true, None::<&str>)?;
                let hour = MenuItem::with_id(app, "pause_hour", "Pause for 1 hour", true, None::<&str>)?;
                let morning =
                    MenuItem::with_id(app, "pause_morning", "Pause until morning", true, None::<&str>)?;
                let sep = PredefinedMenuItem::separator(app)?;
                let sep2 = PredefinedMenuItem::separator(app)?;
                let quit = MenuItem::with_id(app, "quit", "Quit Night Light", true, None::<&str>)?;
                let menu =
                    Menu::with_items(app, &[&open, &sep, &power, &hour, &morning, &sep2, &quit])?;
                let _ = TRAY_POWER.set(power);
                let mut tray = TrayIconBuilder::with_id("main")
                    .tooltip("Night Light")
                    .menu(&menu)
                    .show_menu_on_left_click(false)
                    .on_menu_event(|app, event| match event.id.as_ref() {
                        "open" => show_main_window(app),
                        "power" | "pause_hour" | "pause_morning" => {
                            tray_action(app, event.id.as_ref())
                        }
                        // Exit runs `RunEvent::Exit`, which restores the displays
                        // unless "keep warmth after quitting" is on.
                        "quit" => app.exit(0),
                        _ => {}
                    })
                    .on_tray_icon_event(|tray, event| {
                        if let TrayIconEvent::Click {
                            button: MouseButton::Left,
                            button_state: MouseButtonState::Up,
                            ..
                        } = event
                        {
                            toggle_panel(tray.app_handle());
                        }
                    });
                if let Some(icon) = app.default_window_icon() {
                    tray = tray.icon(icon.clone());
                }
                tray.build(app)?;
            }

            // Created here (not in `manage` before the plugins) so a second
            // instance, which exits inside the single-instance plugin, never
            // snapshots or touches the displays.
            let ctl = Arc::new(Controller::new(platform_backend()));
            let _ = CONTROLLER.set(ctl.clone());
            app.resources_table().add(ExitGuard(ctl.clone()));
            app.manage(ctl);

            let previous = std::panic::take_hook();
            std::panic::set_hook(Box::new(move |info| {
                if let Some(ctl) = CONTROLLER.get() {
                    ctl.emergency_restore();
                }
                previous(info);
            }));

            let path = app.path().app_config_dir().ok().map(|d| d.join("schedule.json"));
            let saved = match path.as_deref().map(engine::load_schedule) {
                Some(engine::Loaded::Good(c) | engine::Loaded::Damaged(Some(c))) => Some(c),
                _ => None,
            };
            if let (Some(cfg), Some(ctl)) = (&saved, CONTROLLER.get()) {
                ctl.set_keep_on_exit(cfg.keep_on_close);
                CLOSE_TO_TRAY.store(cfg.close_to_tray, Ordering::SeqCst);
            }
            refresh_tray(saved.as_ref());
            let have_saved = saved.is_some();
            let _ = ENGINE.set(Engine {
                persisted: Mutex::new(saved.clone()),
                cfg: Mutex::new(saved),
                last_key: Mutex::new(None),
                path,
            });

            let _ = APP.set(app.handle().clone());
            if start_hidden && have_saved {
                // A sign-in start: no webview until the window is opened.
                run_engine(true);
            } else {
                DESTROY_AFTER_PUSH.store(start_hidden, Ordering::SeqCst);
                build_main_window(app.handle(), !start_hidden)?;
            }
            ticks::start(WEBVIEW_ALIVE.load(Ordering::SeqCst))?;
            sync_idle();
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            close_panel,
            apply_display_gamma,
            restore_display_gamma,
            set_schedule,
            get_schedule,
            get_autostart,
            set_autostart
        ])
        .build(tauri::generate_context!())
        .expect("failed to start Night Light");

    app.run(|_app, event| match event {
        // The last window closing (to the tray) must not quit; `app.exit`
        // from the tray menu carries a code and always goes through.
        RunEvent::ExitRequested { code: None, api, .. } if !QUIT_ON_CLOSE.load(Ordering::SeqCst) => {
            api.prevent_exit();
        }
        RunEvent::Exit => {
            if let Some(ctl) = CONTROLLER.get() {
                ctl.shutdown();
            }
        }
        _ => {}
    });
}

