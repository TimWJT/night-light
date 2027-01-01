// Night Light, native build: Win32 + Direct2D + DirectWrite, no WebView2.
//
// The display code (gamma.rs), schedule maths (schedule.rs), saved settings
// (engine.rs) and timers (ticks.rs) are the same files the Tauri build uses.
// This file is the shell around them: one hidden window for the tray, the
// tray menu, single-instance handling and the schedule engine glue. The panel
// (panel.rs) is created when opened and destroyed, with every graphics object,
// when closed.
//
// Threads: the main thread runs everything. While the panel is open one more
// thread writes display previews (output.rs). Nothing wakes the process while
// Night Light is off in the tray with every display restored (ticks.rs).

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

#[path = "../../src-tauri/src/engine.rs"]
mod engine;
#[path = "../../src-tauri/src/gamma.rs"]
mod gamma;
mod gfx;
mod grayscale;
mod output;
mod screen;
mod panel;
#[path = "../../src-tauri/src/schedule.rs"]
mod schedule;
mod system;
#[path = "../../src-tauri/src/ticks.rs"]
mod ticks;
mod update;

use std::cell::{Cell, RefCell};
use std::mem::size_of;
use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::CreateMutexW;
use windows::Win32::UI::Controls::{LoadIconMetric, LIM_SMALL};
use windows::Win32::UI::Shell::*;
use windows::Win32::UI::WindowsAndMessaging::*;

use engine::{persist_schedule, Engine};
use gamma::{effect_multipliers, GammaController, PlatformBackend};
use gfx::{pcwstr, wide};

type Controller = GammaController<PlatformBackend>;
pub static CONTROLLER: OnceLock<Arc<Controller>> = OnceLock::new();
pub static ENGINE: OnceLock<Engine> = OnceLock::new();
/// True while the panel window exists; the panel then drives the display.
pub static PANEL_OPEN: AtomicBool = AtomicBool::new(false);
static MAIN: AtomicIsize = AtomicIsize::new(0);

const MAIN_CLASS: PCWSTR = w!("NightLightNative");
const INSTANCE_NAME: PCWSTR = w!("Local\\TimWJT.NightLight.Native");
const WM_TRAY: u32 = WM_APP + 1;
/// Posted by a second launch: open the panel.
pub const WM_APP_SHOW: u32 = WM_APP + 2;
/// Posted by `night-light.exe --quit` (scripts and benchmarks): quit cleanly.
const WM_APP_QUIT: u32 = WM_APP + 3;
/// The settings changed: update the tray tip.
const WM_APP_TIP: u32 = WM_APP + 4;
const TIMER_TRAY: usize = 1;
/// Frees a panel prepared on hover that no click opened.
const TIMER_SPARE: usize = 2;
const SPARE_MS: u32 = 5000;
/// A panel closed by the same press that is now on the tray icon closed at most
/// this long before the press was reported.
const SAME_PRESS_MS: u64 = 350;

const CMD_OPEN: usize = 1;
const CMD_POWER: usize = 2;
const CMD_HOUR: usize = 3;
const CMD_MORNING: usize = 4;
const CMD_QUIT: usize = 5;
const CMD_GRAY: usize = 6;
const CMD_UPDATE: usize = 7;

thread_local! {
    static TASKBAR_CREATED: Cell<u32> = const { Cell::new(0) };
    static TRAY_TRIES: Cell<u32> = const { Cell::new(0) };
    /// When the panel last closed by losing focus, so the tray click that took
    /// the focus does not reopen it at once. (Not wall-clock time: setting the
    /// clock back would leave the tray icon dead until it caught up.)
    static LAST_DISMISS: Cell<Option<std::time::Instant>> = const { Cell::new(None) };
    /// When the left button last went down on the tray icon.
    static TRAY_DOWN: Cell<Option<std::time::Instant>> = const { Cell::new(None) };
    /// The second press of a double-click on the tray icon has been seen.
    static TRAY_DOUBLE: Cell<bool> = const { Cell::new(false) };
    static TRAY_TIP: RefCell<String> = const { RefCell::new(String::new()) };
}

pub fn now_ms() -> f64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as f64)
        .unwrap_or(0.0)
}

/// Appends a line to the file named by `NIGHT_LIGHT_LOG` (debugging and benchmarks only).
pub fn log(line: &str) {
    if let Some(path) = std::env::var_os("NIGHT_LIGHT_LOG") {
        use std::io::Write;
        if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(path) {
            let _ = writeln!(f, "{:.0} {line}", now_ms());
        }
    }
}

pub fn hinstance() -> HINSTANCE {
    unsafe { GetModuleHandleW(None).map(|m| m.into()).unwrap_or_default() }
}

pub fn main_hwnd() -> HWND {
    HWND(MAIN.load(Ordering::Relaxed) as *mut _)
}

// ---- settings ------------------------------------------------------------------------------

/// The starting curve, as `schedule()` in src/curve.js.
pub fn starter_points() -> Vec<schedule::CurvePoint> {
    [(300.0, 2300.0), (540.0, 6500.0), (960.0, 6500.0), (1170.0, 3400.0), (1350.0, 2300.0)]
        .iter()
        .map(|&(t, k)| schedule::CurvePoint { t, k, ..Default::default() })
        .collect()
}

/// A copy of the current settings.
pub fn cfg() -> schedule::ScheduleConfig {
    ENGINE
        .get()
        .and_then(|e| e.cfg.lock().unwrap_or_else(|e| e.into_inner()).clone())
        .unwrap_or_default()
}

/// Changes the settings and saves them (`schedule.json` is the one saved copy).
pub fn update_cfg(f: impl FnOnce(&mut schedule::ScheduleConfig)) {
    let Some(engine) = ENGINE.get() else { return };
    let snapshot = {
        let mut g = engine.cfg.lock().unwrap_or_else(|e| e.into_inner());
        let c = g.get_or_insert_with(schedule::ScheduleConfig::default);
        f(c);
        c.clone()
    };
    if let Some(ctl) = CONTROLLER.get() {
        ctl.set_keep_on_exit(snapshot.keep_on_close);
    }
    if persist_schedule(engine).is_err() {
        panel::notify("Schedule save failed");
    }
    // Posted, not called: the panel may be in the middle of handling input.
    unsafe {
        let _ = PostMessageW(Some(main_hwnd()), WM_APP_TIP, WPARAM(0), LPARAM(0));
    }
}

// ---- schedule engine (shared timer hooks, called by ticks.rs) -------------------------------

/// Applies the schedule when the panel is not driving the display.
fn run_engine(force: bool) {
    if PANEL_OPEN.load(Ordering::SeqCst) {
        return;
    }
    let Some(engine) = ENGINE.get() else { return };
    let Some(cfg) = engine.cfg.lock().unwrap_or_else(|e| e.into_inner()).clone() else { return };
    let target = schedule::evaluate(&cfg, &schedule::system_clock());
    let key = target.key();
    let mut last = engine.last_key.lock().unwrap_or_else(|e| e.into_inner());
    if !force && last.as_deref() == Some(key.as_str()) {
        return;
    }
    let res = if target.paused {
        screen::restore()
    } else {
        screen::apply(effect_multipliers(target.kelvin, &target.effect), target.brightness)
    };
    let Some(res) = res else { return };
    if !res.stale {
        *last = Some(key);
    }
    drop(last);
    sync_idle();
    refresh_tray_tip();
}

/// Suspends every timer when Night Light is off indefinitely, the panel is
/// closed, the colour matrix is off and every display is back on its own ramp.
fn sync_idle() {
    if PANEL_OPEN.load(Ordering::SeqCst) {
        ticks::set_idle(false);
        return;
    }
    let c = cfg();
    let off = !c.enabled && c.pause_until == 0.0;
    let clean = CONTROLLER.get().map_or(false, |ctl| ctl.is_clean_off());
    ticks::set_idle(off && clean && !grayscale::is_active());
}

pub(crate) fn schedule_tick() {
    if PANEL_OPEN.load(Ordering::SeqCst) {
        panel::tick();
    } else {
        run_engine(false);
    }
}

pub(crate) fn reassert_tick() {
    let Some(ctl) = CONTROLLER.get() else { return };
    screen::reassert();
    if let Some(status) = ctl.take_status_change() {
        panel::gamma_status(&status.result);
    }
    sync_idle();
}

pub(crate) fn resumed() {
    if let Some(ctl) = CONTROLLER.get() {
        ctl.note_resume(std::time::Instant::now());
    }
    if let Err(e) = grayscale::reapply() {
        panel::notify(e.text());
        panel::refresh();
        // The warmth's share of the matrix went with it: write it again.
        if let Some(e) = ENGINE.get() {
            *e.last_key.lock().unwrap_or_else(|e| e.into_inner()) = None;
        }
    }
    schedule_tick();
    reassert_tick();
}

/// Grayscale for the whole screen on or off (panel button and tray menu).
/// It does not depend on Night Light being on.
pub fn toggle_grayscale() {
    if let Err(e) = grayscale::set(!grayscale::is_on()) {
        panel::notify(e.text());
        if !PANEL_OPEN.load(Ordering::SeqCst) {
            panel::open();
        }
    }
    panel::refresh();
    sync_idle();
}

/// The panel closed: the engine takes the display back.
pub fn panel_closed(by_focus: bool) {
    if by_focus {
        LAST_DISMISS.with(|t| t.set(Some(std::time::Instant::now())));
    }
    PANEL_OPEN.store(false, Ordering::SeqCst);
    ticks::webview_changed(false);
    if let Some(e) = ENGINE.get() {
        *e.last_key.lock().unwrap_or_else(|e| e.into_inner()) = None;
    }
    run_engine(true);
}

// ---- tray ----------------------------------------------------------------------------------

fn tray_data() -> NOTIFYICONDATAW {
    let mut nid = NOTIFYICONDATAW {
        cbSize: size_of::<NOTIFYICONDATAW>() as u32,
        hWnd: main_hwnd(),
        uID: 1,
        uFlags: NIF_TIP | NIF_SHOWTIP,
        ..Default::default()
    };
    for (d, s) in nid.szTip.iter_mut().zip(tray_tip(&cfg(), now_ms()).encode_utf16()) {
        *d = s;
    }
    nid
}

/// What hovering the tray icon says.
fn tray_tip(c: &schedule::ScheduleConfig, now: f64) -> String {
    if !c.enabled {
        "Night Light: Off".into()
    } else if c.pause_until > now {
        format!("Night Light: {}", panel::until_text(c.pause_until))
    } else {
        "Night Light: On".into()
    }
}

fn refresh_tray_tip() {
    let text = tray_tip(&cfg(), now_ms());
    if TRAY_TIP.with(|t| t.replace(text.clone()) != text) {
        unsafe {
            let _ = Shell_NotifyIconW(NIM_MODIFY, &tray_data());
        }
    }
}

fn add_tray() -> bool {
    let mut nid = tray_data();
    nid.uFlags |= NIF_ICON | NIF_MESSAGE;
    nid.uCallbackMessage = WM_TRAY;
    unsafe {
        nid.hIcon = LoadIconMetric(Some(hinstance()), PCWSTR(1 as _), LIM_SMALL).unwrap_or_default();
        let ok = Shell_NotifyIconW(NIM_ADD, &nid).as_bool() || Shell_NotifyIconW(NIM_MODIFY, &nid).as_bool();
        let _ = DestroyIcon(nid.hIcon);
        ok
    }
}

/// Early in sign-in the taskbar may not exist yet: retry every 2 s for a minute.
fn add_tray_retrying() {
    unsafe {
        let _ = KillTimer(Some(main_hwnd()), TIMER_TRAY);
        if !add_tray() {
            TRAY_TRIES.with(|t| t.set(0));
            SetTimer(Some(main_hwnd()), TIMER_TRAY, 2000, None);
        }
    }
}

fn remove_tray() {
    let nid = tray_data();
    unsafe {
        let _ = Shell_NotifyIconW(NIM_DELETE, &nid);
    }
}

pub fn power_label(c: &schedule::ScheduleConfig) -> &'static str {
    if !c.enabled {
        "Turn on"
    } else if c.pause_until > now_ms() {
        "Resume"
    } else {
        "Turn off"
    }
}

fn tray_menu() {
    unsafe {
        let Ok(menu) = CreatePopupMenu() else { return };
        let add = |id: usize, text: &str| {
            let t = wide(text);
            let _ = AppendMenuW(menu, MF_STRING, id, pcwstr(&t));
        };
        add(CMD_OPEN, "Open Night Light");
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, None);
        add(CMD_POWER, power_label(&cfg()));
        add(CMD_HOUR, "Pause for 1 hour");
        add(CMD_MORNING, "Pause until morning");
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, None);
        let checked = if grayscale::is_on() { MF_CHECKED } else { MF_UNCHECKED };
        let _ = AppendMenuW(menu, MF_STRING | checked, CMD_GRAY, w!("Grayscale screen"));
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, None);
        add(CMD_UPDATE, &panel::update_label());
        add(CMD_QUIT, "Quit Night Light");
        let _ = SetMenuDefaultItem(menu, CMD_OPEN as u32, 0);
        let mut p = POINT::default();
        let _ = GetCursorPos(&mut p);
        let hwnd = main_hwnd();
        let _ = SetForegroundWindow(hwnd);
        let cmd = TrackPopupMenu(menu, TPM_RETURNCMD | TPM_RIGHTBUTTON | TPM_BOTTOMALIGN, p.x, p.y, None, hwnd, None);
        let _ = PostMessageW(Some(hwnd), WM_NULL, WPARAM(0), LPARAM(0));
        let _ = DestroyMenu(menu);
        match cmd.0 as usize {
            CMD_OPEN => panel::open(),
            CMD_POWER | CMD_HOUR | CMD_MORNING => tray_action(cmd.0 as usize),
            CMD_GRAY => toggle_grayscale(),
            CMD_UPDATE => panel::open_updates(),
            CMD_QUIT => quit(),
            _ => {}
        }
    }
}

/// A tray menu action: the change goes to `schedule.json`, and an open panel
/// follows it.
fn tray_action(cmd: usize) {
    let now = now_ms();
    update_cfg(|c| match cmd {
        CMD_POWER => {
            c.enabled = !(c.enabled && c.pause_until <= now);
            c.pause_until = 0.0;
        }
        CMD_HOUR => {
            c.enabled = true;
            c.pause_until = now + 3_600_000.0;
        }
        _ => {
            c.enabled = true;
            c.pause_until = schedule::next_morning(c, &schedule::system_clock());
        }
    });
    if PANEL_OPEN.load(Ordering::SeqCst) {
        panel::follow_settings();
    } else {
        run_engine(true);
    }
}

/// Pressing the tray icon takes the focus, which closes an open panel; the
/// release must not open it again. A close from an earlier click does not count,
/// so a quick click on the icon after it still opens the panel.
fn closed_by_this_click(closed: Option<std::time::Instant>, down: Option<std::time::Instant>) -> bool {
    let Some(closed) = closed else { return false };
    match down {
        Some(down) => closed + std::time::Duration::from_millis(SAME_PRESS_MS) > down,
        None => closed.elapsed().as_millis() < 600,
    }
}

/// Left-clicking the tray icon opens the panel, or closes it when open.
fn toggle_panel() {
    if PANEL_OPEN.load(Ordering::SeqCst) {
        panel::close(true);
        return;
    }
    if closed_by_this_click(LAST_DISMISS.with(|t| t.get()), TRAY_DOWN.with(|t| t.take())) {
        return;
    }
    panel::open();
}

/// Asks the main window (from any thread) to quit, e.g. once an update installer is running.
pub fn post_quit() {
    let main = MAIN.load(Ordering::SeqCst);
    if main != 0 {
        unsafe {
            let _ = PostMessageW(Some(HWND(main as *mut _)), WM_APP_QUIT, WPARAM(0), LPARAM(0));
        }
    }
}

/// Restores the displays (unless "keep warmth after quitting") and exits.
pub fn quit() {
    panel::close(false);
    panel::drop_spare();
    screen::shutdown(cfg().keep_on_close);
    remove_tray();
    unsafe { PostQuitMessage(0) };
}

unsafe extern "system" fn main_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_TRAY => {
            match lp.0 as u32 {
                WM_MOUSEMOVE => {
                    if panel::prepare() {
                        SetTimer(Some(hwnd), TIMER_SPARE, SPARE_MS, None);
                    }
                }
                WM_LBUTTONDOWN => TRAY_DOWN.with(|d| d.set(Some(std::time::Instant::now()))),
                // A double-click opens the panel; its second click must not close it again.
                WM_LBUTTONDBLCLK => TRAY_DOUBLE.with(|d| d.set(true)),
                WM_LBUTTONUP if TRAY_DOUBLE.with(|d| d.replace(false)) => panel::open(),
                WM_LBUTTONUP => toggle_panel(),
                WM_RBUTTONUP | WM_CONTEXTMENU => tray_menu(),
                _ => {}
            }
            LRESULT(0)
        }
        WM_APP_SHOW => {
            panel::open();
            LRESULT(0)
        }
        WM_APP_QUIT => {
            quit();
            LRESULT(0)
        }
        WM_APP_TIP => {
            refresh_tray_tip();
            LRESULT(0)
        }
        WM_TIMER if wp.0 == TIMER_TRAY => {
            let tries = TRAY_TRIES.with(|t| {
                t.set(t.get() + 1);
                t.get()
            });
            if add_tray() || tries >= 30 {
                let _ = KillTimer(Some(hwnd), TIMER_TRAY);
            }
            LRESULT(0)
        }
        WM_TIMER if wp.0 == TIMER_SPARE => {
            let _ = KillTimer(Some(hwnd), TIMER_SPARE);
            if panel::drop_spare() {
                ticks::trim_soon();
            }
            LRESULT(0)
        }
        WM_QUERYENDSESSION => LRESULT(1),
        WM_ENDSESSION => {
            if wp.0 != 0 {
                screen::shutdown(cfg().keep_on_close);
            }
            LRESULT(0)
        }
        _ if msg != 0 && msg == TASKBAR_CREATED.with(|t| t.get()) => {
            add_tray_retrying();
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wp, lp),
    }
}

fn main() {
    let start_hidden = std::env::args().any(|a| a == system::AUTOSTART_ARG);
    if std::env::args().any(|a| a == "--quit") && unsafe { FindWindowW(MAIN_CLASS, None) }.is_err() {
        return;
    }

    // One instance: a second launch opens the first one's panel.
    unsafe {
        let _mutex = CreateMutexW(None, false, INSTANCE_NAME);
        if GetLastError() == ERROR_ALREADY_EXISTS {
            let quitting = std::env::args().any(|a| a == "--quit");
            // A sign-in start (`--minimized`) while already running shows nothing.
            if quitting || !start_hidden {
                if let Ok(h) = FindWindowW(MAIN_CLASS, None) {
                    // Hand over the right to take the focus, or the panel opens behind.
                    let mut pid = 0;
                    GetWindowThreadProcessId(h, Some(&mut pid));
                    let _ = AllowSetForegroundWindow(pid);
                    let msg = if quitting { WM_APP_QUIT } else { WM_APP_SHOW };
                    let _ = PostMessageW(Some(h), msg, WPARAM(0), LPARAM(0));
                }
            }
            return;
        }
        std::mem::forget(_mutex);
    }

    // Snapshot the displays only after we know we are the one instance.
    let ctl = Arc::new(Controller::new(gamma::platform_backend()));
    let _ = CONTROLLER.set(ctl.clone());
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        grayscale::emergency_off();
        if let Some(ctl) = CONTROLLER.get() {
            ctl.emergency_restore();
        }
        previous(info);
    }));

    let path = system::schedule_path();
    let loaded = path.as_deref().map_or(engine::Loaded::Missing, engine::load_schedule);
    if matches!(loaded, engine::Loaded::Damaged(_)) {
        panel::notify("Settings file was damaged");
    }
    // An unreadable file is left as it is until the user changes something.
    let save_now = matches!(loaded, engine::Loaded::Missing | engine::Loaded::Damaged(_));
    let (cfg, saved) = match loaded {
        engine::Loaded::Good(c) => (Some(c.clone()), Some(c)),
        engine::Loaded::Damaged(c) => (c, None),
        _ => (None, None),
    };
    let cfg = cfg.unwrap_or_else(|| schedule::ScheduleConfig {
        mode: "curve".into(),
        points: Some(starter_points()),
        ..Default::default()
    });
    ctl.set_keep_on_exit(cfg.keep_on_close);
    let _ = ENGINE.set(Engine {
        persisted: Mutex::new(saved),
        cfg: Mutex::new(Some(cfg)),
        last_key: Mutex::new(None),
        path,
    });
    if save_now {
        if let Some(e) = ENGINE.get() {
            let _ = persist_schedule(e);
        }
    }

    unsafe {
        let wc = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(main_proc),
            hInstance: hinstance(),
            lpszClassName: MAIN_CLASS,
            ..Default::default()
        };
        RegisterClassExW(&wc);
        // A real hidden top-level window (not message-only) so it hears TaskbarCreated.
        let Ok(hwnd) = CreateWindowExW(
            WINDOW_EX_STYLE::default(),
            MAIN_CLASS,
            w!("Night Light"),
            WS_OVERLAPPED,
            0,
            0,
            0,
            0,
            None,
            None,
            Some(hinstance()),
            None,
        ) else {
            return;
        };
        MAIN.store(hwnd.0 as isize, Ordering::Relaxed);
        TASKBAR_CREATED.with(|t| t.set(RegisterWindowMessageW(w!("TaskbarCreated"))));
    }
    add_tray_retrying();
    grayscale::recover();

    run_engine(true);
    let _ = ticks::start(false);
    sync_idle();
    if !start_hidden {
        panel::open();
    }

    unsafe {
        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
    screen::shutdown(crate::cfg().keep_on_close);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_click_that_closed_the_panel_is_ignored() {
        let now = std::time::Instant::now();
        let ms = |n| std::time::Duration::from_millis(n);
        assert!(!closed_by_this_click(None, Some(now)));
        assert!(closed_by_this_click(Some(now), Some(now + ms(20))), "closed by the press itself");
        assert!(closed_by_this_click(Some(now + ms(20)), Some(now)), "close seen after the press");
        assert!(!closed_by_this_click(Some(now), Some(now + ms(400))), "a later click opens");
        assert!(closed_by_this_click(Some(now), None), "no press seen: the old time limit");
    }

    #[test]
    fn the_tray_tip_says_what_the_screen_is_doing() {
        let now = now_ms();
        let mut c = schedule::ScheduleConfig::default();
        assert_eq!(tray_tip(&c, now), "Night Light: On");
        c.pause_until = now - 1.0;
        assert_eq!(tray_tip(&c, now), "Night Light: On", "a pause that ended");
        c.pause_until = now + 3_600_000.0;
        assert!(tray_tip(&c, now).starts_with("Night Light: Off until "));
        c.enabled = false;
        assert_eq!(tray_tip(&c, now), "Night Light: Off");
    }
}
