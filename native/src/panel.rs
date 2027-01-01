//! The 750 × 400 panel: a frameless Win32 window drawn with Direct2D and
//! DirectWrite, a port of src/index.html + app.css + main.js.
//!
//! Layout numbers are the browser's own boxes for the web panel at 750 × 400
//! (measured with getBoundingClientRect), in DIPs. Repaints happen only on
//! input, state changes, the 30 s schedule tick, resize and DPI change. The
//! window and every graphics object are destroyed when the panel closes.

use std::cell::RefCell;
use std::mem::size_of;
use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};
use std::sync::Mutex;

use windows::core::{w, Interface, PCWSTR};
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Direct2D::Common::*;
use windows::Win32::Graphics::Direct2D::*;
use windows::Win32::Graphics::DirectWrite::*;
use windows::Win32::Graphics::Dwm::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::Time::{FileTimeToSystemTime, SystemTimeToTzSpecificLocalTime};
use windows::Win32::UI::Controls::{
    MARGINS, TOOLTIPS_CLASSW, TTF_IDISHWND, TTF_SUBCLASS, TTM_ADDTOOLW, TTM_POP, TTM_SETMAXTIPWIDTH, TTM_UPDATETIPTEXTW,
    TTS_ALWAYSTIP, TTS_NOPREFIX, TTTOOLINFOW, WM_MOUSELEAVE,
};
use windows::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::gamma::GammaApplyResult;
use crate::gfx::{affine, col, gray, identity, pcwstr, rf, v2, wide, Align, Backend, Gfx};
use crate::output::{Request, Writer};
use crate::schedule::{self, CurvePoint};
use crate::{cfg, grayscale, hinstance, now_ms, system, update, update_cfg, PANEL_OPEN};

const CLASS: PCWSTR = w!("NightLightPanel");
const W: f32 = 750.0;
const H: f32 = 400.0;

// Colours (app.css).
const ACCENT: u32 = 0xffbd8b;
const TEXT: u32 = 0xf7f6fb;
const BG: u32 = 0x181920;
const LIFT: u32 = 0x30313f;
const LIFT_HOVER: u32 = 0x434554;
const ICON_HOVER: u32 = 0x383942;
const RULE: u32 = 0x303139;
const MUTED: u32 = 0xb6b8c9;
const ON_ACCENT: u32 = 0x241918;
const DISABLED: u32 = 0xadaeb6;
const LABEL: u32 = 0xbfc1cd;

// SVG icons (index.html), in their own viewBox units.
const LOGO_MOON: &str = "M15 2A14 14 0 1 0 30 18 12 12 0 0 1 15 2";
const LOGO_STAR: &str = "M23 1q0 7 7 7-7 0-7 7 0-7-7-7 7 0 7-7";
const POWER: &str = "M12 2v10M6.2 5.5a8.8 8.8 0 1 0 11.6 0";
const GEAR: &str = "M9.5 4.4 10.3 2h3.4l.8 2.4 2.8 1.6 2.5-.5 1.7 3-1.7 1.9v3.2l1.7 1.9-1.7 3-2.5-.5-2.8 1.6-.8 2.4h-3.4l-.8-2.4L6.7 18l-2.5.5-1.7-3 1.7-1.9v-3.2L2.5 8.5l1.7-3 2.5.5Z";
const CROSS: &str = "M5 5L19 19M19 5L5 19";
const BACK: &str = "m11 5-7 7 7 7M4 12h16";
const SUN: &str = "M12 2v2m0 16v2M2 12h2m16 0h2M5 5l1.5 1.5m11 11L19 19M5 19l1.5-1.5m11-11L19 5";

// Boxes (DIPs).
const POWER_R: R = R::new(612.0, 12.0, 32.0, 32.0);
const SETTINGS_R: R = R::new(654.0, 12.0, 32.0, 32.0);
const CLOSE_R: R = R::new(696.0, 12.0, 32.0, 32.0);
const BACK_R: R = R::new(22.0, 12.0, 32.0, 32.0);
const PLOT: R = R::new(82.0, 96.9, 622.0, 198.3);
const SLIDER: R = R::new(50.0, 348.0, 448.0, 36.0);
const PERCENT: R = R::new(504.0, 357.3, 36.0, 17.4);
const GRAY_R: R = R::new(555.0, 351.0, 96.0, 30.0);
const PAUSE: R = R::new(661.0, 351.0, 67.0, 30.0);
const MENU: R = R::new(500.0, 215.6, 235.0, 136.4);
const SNOOZE: [R; 3] = [
    R::new(514.9, 260.1, 64.4, 33.0),
    R::new(585.3, 260.1, 64.4, 33.0),
    R::new(655.7, 260.1, 64.4, 33.0),
];
const SNOOZE_HOURS: [f64; 3] = [1.0, 2.0, 4.0];
const HOURS_R: R = R::new(514.9, 304.1, 64.0, 33.0);
const TURN_OFF_R: R = R::new(633.2, 304.1, 86.9, 33.0);
const ITEM_H: f32 = 39.0;
const GROUP_Y: f32 = 90.3;
const RESET_R: [R; 2] = [R::new(22.0, 174.2, 346.0, 31.0), R::new(22.0, 210.2, 346.0, 31.0)];

const T_ANIM: usize = 1;
const T_NOTICE: usize = 2;
const T_RESET: usize = 3;
const T_RESUME: usize = 4;
const T_UPDATE: usize = 5;
const T_SLIDE: usize = 6;
const WM_APP_GAMMA: u32 = WM_APP + 10;
const WM_APP_UPDATE: u32 = WM_APP + 11;
const WM_APP_INSTALL: u32 = WM_APP + 12;

static HWND_PANEL: AtomicIsize = AtomicIsize::new(0);
static UPDATE_RESULT: Mutex<Option<Result<Option<String>, String>>> = Mutex::new(None);
static AUTO_CHECKED: AtomicBool = AtomicBool::new(false);
/// The newer version the last check found. The panel closes whenever it loses
/// the focus, so this outlives it.
static FOUND_UPDATE: Mutex<Option<String>> = Mutex::new(None);
/// An installer is being downloaded (also while the panel is closed).
static INSTALLING: AtomicBool = AtomicBool::new(false);
/// Why the last install attempt failed (a success quits the app instead).
static INSTALL_RESULT: Mutex<Option<update::Failure>> = Mutex::new(None);

#[derive(Clone, Copy, Debug, PartialEq)]
struct R {
    x: f32,
    y: f32,
    w: f32,
    h: f32,
}

impl R {
    const fn new(x: f32, y: f32, w: f32, h: f32) -> R {
        R { x, y, w, h }
    }
    fn r(&self) -> f32 {
        self.x + self.w
    }
    fn b(&self) -> f32 {
        self.y + self.h
    }
    fn cx(&self) -> f32 {
        self.x + self.w / 2.0
    }
    fn cy(&self) -> f32 {
        self.y + self.h / 2.0
    }
    fn has(&self, x: f32, y: f32) -> bool {
        x >= self.x && x < self.r() && y >= self.y && y < self.b()
    }
    fn d2d(&self) -> D2D_RECT_F {
        rf(self.x, self.y, self.r(), self.b())
    }
    fn grow(&self, d: f32) -> R {
        R::new(self.x - d, self.y - d, self.w + 2.0 * d, self.h + 2.0 * d)
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Id {
    None,
    Power,
    Settings,
    Close,
    Dot(usize),
    Plateau(usize),
    Plot,
    Slider,
    Gray,
    Pause,
    Snooze(usize),
    Hours,
    TurnOff,
    Menu,
    Back,
    More,
    Startup,
    CloseTray,
    Reset(usize),
    Keep,
    Updates,
    Check,
}

#[derive(Clone, Copy, PartialEq)]
struct Pt {
    t: f64,
    k: f64,
}

enum Drag {
    Dot { i: usize, x0: f32, y0: f32, t0: f64, k0: f64, changed: bool },
    Plateau { i: usize, j: usize, y0: f32, k1: f64, k2: f64, mid: f64, changed: bool },
}

#[derive(Clone, Copy, PartialEq)]
enum Phase {
    Idle,
    Confirm,
    Undo,
}

struct Ui {
    prefs: bool,
    advanced: bool,
    points: Vec<Pt>,
    enabled: bool,
    resume_at: f64,
    brightness: f64,
    keep: bool,
    close_tray: bool,
    updates: bool,
    autostart: Option<bool>,
    drag: Option<Drag>,
    sliding: bool,
    history: Vec<Vec<Pt>>,
    future: Vec<Vec<Pt>>,
    hover: Id,
    pressed: Id,
    focus: Id,
    focus_visible: bool,
    menu: Option<Id>,
    hours: String,
    notice: Option<String>,
    reset_phase: [Phase; 2],
    pending_reset: Option<usize>,
    reset_deadline: f64,
    undo_brightness: f64,
    undo_schedule: bool,
    hardware: String,
    warning: bool,
    update: Option<String>,
    check_label: String,
    checking: bool,
    displayed: Option<f64>,
    anim: Option<(f64, f64, std::time::Instant)>,
}

struct Panel {
    hwnd: HWND,
    dpi: u32,
    backend: Backend,
    gfx: Gfx,
    rt: Option<ID2D1HwndRenderTarget>,
    brush: Option<ID2D1SolidColorBrush>,
    writer: Option<Writer>,
    tracking: bool,
    /// Hover tips (the Tauri page's `title` attributes): one tool over the whole panel whose
    /// text follows what is under the mouse. `tip_text` is the text shown now ("" = none).
    tip: HWND,
    tip_text: Vec<u16>,
    ui: Ui,
}

thread_local! {
    static PANEL: RefCell<Option<Box<Panel>>> = const { RefCell::new(None) };
    /// A hidden panel made ready by `prepare`, for the next `open`.
    static SPARE: RefCell<Option<Box<Panel>>> = const { RefCell::new(None) };
    /// Work that must run with the panel not borrowed (it re-enters the window procedure).
    static DEFERRED: RefCell<Vec<Deferred>> = const { RefCell::new(Vec::new()) };
    static PENDING_NOTICE: RefCell<Option<String>> = const { RefCell::new(None) };
}

enum Deferred {
    Close(bool),
    Quit,
    Gray,
    OpenUrl(&'static str),
}

fn defer(d: Deferred) {
    DEFERRED.with(|q| q.borrow_mut().push(d));
}

fn run_deferred() {
    loop {
        let next = DEFERRED.with(|q| {
            let mut q = q.borrow_mut();
            (!q.is_empty()).then(|| q.remove(0))
        });
        match next {
            Some(Deferred::Close(by_focus)) => close(by_focus),
            Some(Deferred::Quit) => crate::quit(),
            Some(Deferred::Gray) => crate::toggle_grayscale(),
            Some(Deferred::OpenUrl(url)) => unsafe {
                let u = wide(url);
                ShellExecuteW(None, w!("open"), pcwstr(&u), None, None, SW_SHOWNORMAL);
            },
            None => break,
        }
    }
}

/// Runs `f` on the open panel, unless it is closed or already in use.
fn with_panel<T>(f: impl FnOnce(&mut Panel) -> T) -> Option<T> {
    PANEL.with(|p| match p.try_borrow_mut() {
        Ok(mut g) => g.as_mut().map(|panel| f(panel)),
        Err(_) => None,
    })
}

// ---- entry points from main.rs ----------------------------------------------------------------

/// The DPI to draw at: the monitor's own, or less where the whole panel would
/// not fit its work area. The panel never scrolls and is never cut off.
fn fit_dpi(dpi: u32, work_w: i32, work_h: i32) -> u32 {
    let fit = (work_w as f32 / (W + 24.0)).min(work_h as f32 / (H + 24.0)) * 96.0;
    dpi.min(fit.floor().max(48.0) as u32)
}

/// Drawing DPI and window box (x, y, w, h): bottom right of the work area, 12 DIPs in.
fn place(dpi: u32, area: &RECT) -> (u32, i32, i32, i32, i32) {
    let dpi = fit_dpi(dpi, area.right - area.left, area.bottom - area.top);
    let px = |dip: f32| (dip * dpi as f32 / 96.0).round() as i32;
    (dpi, area.right - px(W + 12.0), area.bottom - px(H + 12.0), px(W), px(H))
}

unsafe fn work_area(mon: HMONITOR) -> RECT {
    let mut mi = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
    let _ = GetMonitorInfoW(mon, &mut mi);
    mi.rcWork
}

/// Opens the panel at the bottom-right of the monitor under the pointer, or
/// focuses it if open.
pub fn open() {
    crate::log("panel: open");
    let existing = HWND(HWND_PANEL.load(Ordering::SeqCst) as *mut _);
    if !existing.is_invalid() {
        crate::log("panel: already open");
        unsafe {
            let _ = SetForegroundWindow(existing);
        }
        return;
    }
    let Some(mut panel) = take_spare().or_else(build) else { return };
    let hwnd = panel.hwnd;
    let raw = hwnd.0 as isize;
    unsafe {
        // The spare may have been built for another monitor, scale or settings.
        let (dpi, area) = pointer_monitor();
        let (dpi, x, y, w, h) = place(dpi, &area);
        panel.dpi = dpi;
        let _ = SetWindowPos(hwnd, None, x, y, w, h, SWP_NOZORDER | SWP_NOACTIVATE);
        panel.resize();
        panel.ui = Ui::from_settings();
        panel.writer = Some(Writer::start(move || {
            let _ = PostMessageW(Some(HWND(raw as *mut _)), WM_APP_GAMMA, WPARAM(0), LPARAM(0));
        }));
        PANEL.with(|p| *p.borrow_mut() = Some(panel));
        HWND_PANEL.store(raw, Ordering::SeqCst);
        PANEL_OPEN.store(true, Ordering::SeqCst);
        crate::ticks::webview_changed(true);
        // Hidden by the compositor until the first frame is drawn: no blank flash.
        cloak(hwnd, true);
        let _ = ShowWindow(hwnd, SW_SHOWNA);
        let _ = UpdateWindow(hwnd);
        cloak(hwnd, false);
        let _ = SetForegroundWindow(hwnd);
        // The display write waits until the panel is up, so it cannot hold up the first frame.
        with_panel(|p| {
            p.arm_resume_timer();
            p.draw();
        });
        if let Some(p0) = with_panel(|p| p.ui.points.first().copied()).flatten() {
            let s = dpi as f32 / 96.0;
            crate::log(&format!("dot0 {} {}", (x_of(p0.t) * s).round(), (y_of(p0.k) * s).round()));
        }
        crate::log(&format!("panel: shown {w}x{h} at {x},{y} dpi {dpi} visible={}", IsWindowVisible(hwnd).as_bool()));
        // Only installed copies check by themselves (not dev builds or copied exes).
        if cfg().update_on_start && !AUTO_CHECKED.load(Ordering::SeqCst) && update::installed() {
            SetTimer(Some(hwnd), T_UPDATE, 4000, None);
        }
    }
    run_deferred();
}

unsafe fn cloak(hwnd: HWND, on: bool) {
    let on = windows::core::BOOL::from(on);
    let _ = DwmSetWindowAttribute(hwnd, DWMWA_CLOAK, &on as *const _ as *const _, 4);
}

/// Scale and work area of the monitor under the pointer.
unsafe fn pointer_monitor() -> (u32, RECT) {
    let mut cur = POINT::default();
    let _ = GetCursorPos(&mut cur);
    let mon = MonitorFromPoint(cur, MONITOR_DEFAULTTOPRIMARY);
    let (mut dpi, mut dpi_y) = (96u32, 96u32);
    let _ = GetDpiForMonitor(mon, MDT_EFFECTIVE_DPI, &mut dpi, &mut dpi_y);
    (dpi, work_area(mon))
}

/// A hidden panel window with its graphics, not yet driving the display.
fn build() -> Option<Box<Panel>> {
    register_class();
    unsafe {
        let (dpi, area) = pointer_monitor();
        let (dpi, x, y, w, h) = place(dpi, &area);
        let Ok(hwnd) = CreateWindowExW(
            WS_EX_TOOLWINDOW,
            CLASS,
            w!("Night Light"),
            WS_POPUP | WS_THICKFRAME,
            x,
            y,
            w,
            h,
            None,
            None,
            Some(hinstance()),
            None,
        ) else {
            crate::log(&format!("panel: CreateWindowExW failed: {:?}", windows::core::Error::from_thread()));
            return None;
        };
        // Native rounded corners and shadow (Windows 11), dark border.
        let round = DWMWCP_ROUND;
        let _ = DwmSetWindowAttribute(hwnd, DWMWA_WINDOW_CORNER_PREFERENCE, &round as *const _ as *const _, 4);
        let dark: windows::core::BOOL = TRUE;
        let _ = DwmSetWindowAttribute(hwnd, DWMWA_USE_IMMERSIVE_DARK_MODE, &dark as *const _ as *const _, 4);
        let m = MARGINS { cxLeftWidth: 0, cxRightWidth: 0, cyTopHeight: 1, cyBottomHeight: 0 };
        let _ = DwmExtendFrameIntoClientArea(hwnd, &m);
        let _ = SetWindowPos(hwnd, None, 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_FRAMECHANGED | SWP_NOACTIVATE);

        let gfx = match Gfx::new() {
            Ok(gfx) => gfx,
            Err(e) => {
                crate::log(&format!("panel: Gfx::new failed: {e:?}"));
                let _ = DestroyWindow(hwnd);
                return None;
            }
        };
        Some(Box::new(Panel {
            hwnd,
            dpi,
            backend: Backend::from_env(),
            gfx,
            rt: None,
            brush: None,
            writer: None,
            tracking: false,
            tip: make_tooltip(hwnd),
            tip_text: vec![0],
            ui: Ui::from_settings(),
        }))
    }
}

/// The pointer reached the tray icon: a click may follow. Builds the panel
/// hidden and draws it once, so the slow part (loading Direct2D and fonts, and
/// memory Windows paged out) is over before the click. False if there is
/// nothing to drop later.
pub fn prepare() -> bool {
    if PANEL_OPEN.load(Ordering::SeqCst) {
        return false;
    }
    if SPARE.with(|s| s.borrow().is_some()) {
        return true;
    }
    let Some(mut panel) = build() else { return false };
    panel.paint();
    SPARE.with(|s| *s.borrow_mut() = Some(panel));
    true
}

fn take_spare() -> Option<Box<Panel>> {
    let panel = SPARE.with(|s| s.borrow_mut().take())?;
    unsafe { IsWindow(Some(panel.hwnd)) }.as_bool().then_some(panel)
}

/// Frees a prepared panel that was not opened. True if there was one.
pub fn drop_spare() -> bool {
    let Some(panel) = take_spare() else { return false };
    let hwnd = panel.hwnd;
    drop(panel);
    unsafe {
        let _ = DestroyWindow(hwnd);
    }
    true
}

/// The tray menu's update item.
pub fn update_label() -> String {
    match &*FOUND_UPDATE.lock().unwrap_or_else(|e| e.into_inner()) {
        Some(v) => format!("Install version {v}"),
        None => "Check for updates".into(),
    }
}

/// Opens the panel where updates are shown and does what the button there does.
pub fn open_updates() {
    open();
    with_panel(|p| {
        p.settings(true);
        p.advanced(true);
        p.check_updates(false);
    });
    run_deferred();
}

/// Closes the panel (to the tray) and frees everything it held.
pub fn close(by_focus: bool) {
    crate::log(&format!("panel: close by_focus={by_focus}"));
    let Some(mut panel) = PANEL.with(|p| p.try_borrow_mut().ok().and_then(|mut g| g.take())) else { return };
    HWND_PANEL.store(0, Ordering::SeqCst);
    panel.cancel_drag();
    panel.ui.sliding = false;
    panel.persist();
    if let Some(w) = panel.writer.take() {
        w.finish();
    }
    let hwnd = panel.hwnd;
    drop(panel);
    unsafe {
        let _ = DestroyWindow(hwnd);
    }
    crate::panel_closed(by_focus);
}

/// The 30 s schedule tick while open: catch a pause that ended, move "now".
pub fn tick() {
    with_panel(|p| {
        p.check_resume();
        if p.ui.drag.is_none() {
            p.draw();
        }
    });
}

/// A display recovered or failed outside a write the panel made.
pub fn gamma_status(res: &GammaApplyResult) {
    with_panel(|p| p.report(res));
}

/// The tray menu changed on/off/pause while the panel is open.
pub fn follow_settings() {
    with_panel(|p| {
        let c = cfg();
        let end = if c.pause_until > now_ms() { c.pause_until } else { 0.0 };
        p.set_power(c.enabled && end == 0.0, end);
    });
}

/// Something shown in the panel changed outside it.
pub fn refresh() {
    with_panel(|p| p.invalidate());
}

pub fn notify(text: &str) {
    if with_panel(|p| p.notify(text)).is_none() {
        PENDING_NOTICE.with(|n| *n.borrow_mut() = Some(text.to_string()));
    }
}

// ---- state ------------------------------------------------------------------------------------

impl Ui {
    fn from_settings() -> Ui {
        let c = cfg();
        let now = now_ms();
        let paused = c.pause_until.is_finite() && c.pause_until > now && c.pause_until < 8.64e15;
        let points = load_points(&c);
        let update = FOUND_UPDATE.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let installing = INSTALLING.load(Ordering::SeqCst);
        let check_label = match &update {
            _ if installing => "Downloading…".into(),
            Some(v) => format!("Install version {v}"),
            None => "Check for updates".into(),
        };
        Ui {
            prefs: false,
            advanced: false,
            points,
            enabled: c.enabled && !paused,
            resume_at: if paused { c.pause_until } else { 0.0 },
            brightness: if c.brightness.is_finite() { c.brightness.clamp(20.0, 100.0) } else { 100.0 },
            keep: c.keep_on_close,
            close_tray: c.close_to_tray,
            updates: c.update_on_start,
            autostart: None,
            drag: None,
            sliding: false,
            history: Vec::new(),
            future: Vec::new(),
            hover: Id::None,
            pressed: Id::None,
            focus: Id::None,
            focus_visible: false,
            menu: None,
            hours: String::new(),
            notice: None,
            reset_phase: [Phase::Idle; 2],
            pending_reset: None,
            reset_deadline: 0.0,
            undo_brightness: 100.0,
            undo_schedule: false,
            hardware: String::new(),
            warning: false,
            update,
            check_label,
            checking: installing,
            displayed: None,
            anim: None,
        }
    }
}

/// `loadCurve` (curve.js): saved points, cleaned, or the starter curve.
fn load_points(c: &schedule::ScheduleConfig) -> Vec<Pt> {
    let mut pts: Vec<Pt> = Vec::new();
    if let Some(saved) = c.points.as_ref().filter(|_| c.mode == "curve") {
        for p in saved {
            if !p.t.is_finite() || !p.k.is_finite() {
                continue;
            }
            let t = p.t.clamp(0.0, 1439.0);
            if pts.iter().any(|q| (q.t - t).abs() < 1.0) {
                continue;
            }
            pts.push(Pt { t, k: p.k.clamp(1200.0, 6500.0) });
            if pts.len() == 12 {
                break;
            }
        }
    } else if c.points.is_some() {
        // Older saves (fade/ease points): keep their times and colours.
        pts = c.curve().iter().map(|p| Pt { t: p.t.clamp(0.0, 1439.0), k: p.k }).collect();
    }
    if pts.is_empty() {
        pts = crate::starter_points().iter().map(|p| Pt { t: p.t, k: p.k }).collect();
    }
    pts.sort_by(|a, b| a.t.total_cmp(&b.t));
    pts
}

fn curve_points(points: &[Pt]) -> Vec<CurvePoint> {
    points.iter().map(|p| CurvePoint { t: p.t, k: p.k, ..Default::default() }).collect()
}

/// The minute halfway between point `i` and the next one (or midnight), if
/// there is room for a point there.
fn gap_after(points: &[Pt], i: usize) -> Option<f64> {
    let from = points[i].t;
    let to = points.get(i + 1).map_or(1440.0, |p| p.t);
    (to - from >= 2.0).then(|| ((from + to) / 2.0).min(1439.0))
}

fn round_k(k: f64) -> i64 {
    ((k / 50.0).round() * 50.0) as i64
}

fn clock(min: f64) -> String {
    let m = (min.round() as i64).rem_euclid(1440);
    format!("{:02}:{:02}", m / 60, m % 60)
}

fn current_minutes() -> f64 {
    schedule::system_clock().minutes as f64
}

/// Local (year, month, day, hour, minute) of an epoch-ms instant.
fn local_parts(ms: f64) -> (u16, u16, u16, u16, u16) {
    let ticks = ((ms * 10_000.0) as u64).saturating_add(116_444_736_000_000_000);
    let ft = FILETIME { dwLowDateTime: ticks as u32, dwHighDateTime: (ticks >> 32) as u32 };
    unsafe {
        let mut utc = SYSTEMTIME::default();
        let mut local = SYSTEMTIME::default();
        let _ = FileTimeToSystemTime(&ft, &mut utc);
        let _ = SystemTimeToTzSpecificLocalTime(None, &utc, &mut local);
        (local.wYear, local.wMonth, local.wDay, local.wHour, local.wMinute)
    }
}

/// Where "Off until …" is drawn (see `paint_main`).
const UNTIL_R: R = R::new(298.0, 12.0, 300.0, 32.0);

/// "14/12/2026, 9:30 pm": the pause end in full, like `Date.toLocaleString()` did (en-AU).
fn full_time(end: f64) -> String {
    let (y, mo, d, h, mi) = local_parts(end);
    let (h12, ampm) = match h {
        0 => (12, "am"),
        1..=11 => (h, "am"),
        12 => (12, "pm"),
        _ => (h - 12, "pm"),
    };
    format!("{d:02}/{mo:02}/{y}, {h12}:{mi:02} {ampm}")
}

fn tool_info(hwnd: HWND, text: &[u16]) -> TTTOOLINFOW {
    TTTOOLINFOW {
        cbSize: size_of::<TTTOOLINFOW>() as u32,
        uFlags: TTF_IDISHWND | TTF_SUBCLASS,
        hwnd,
        uId: hwnd.0 as usize,
        lpszText: windows::core::PWSTR(text.as_ptr() as *mut u16),
        ..Default::default()
    }
}

/// One tooltip over the whole panel; its text is set as the mouse moves (`Panel::set_tip`).
/// Owned by the panel, so it goes when the panel is destroyed.
fn make_tooltip(owner: HWND) -> HWND {
    unsafe {
        let Ok(tip) = CreateWindowExW(
            WS_EX_TOPMOST,
            TOOLTIPS_CLASSW,
            PCWSTR::null(),
            WINDOW_STYLE(WS_POPUP.0 | TTS_ALWAYSTIP | TTS_NOPREFIX),
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            Some(owner),
            None,
            Some(hinstance()),
            None,
        ) else {
            return HWND::default();
        };
        SendMessageW(tip, TTM_SETMAXTIPWIDTH, None, Some(LPARAM(400)));
        let empty = [0u16];
        let info = tool_info(owner, &empty);
        SendMessageW(tip, TTM_ADDTOOLW, None, Some(LPARAM(&info as *const _ as isize)));
        tip
    }
}

pub fn until_text(end: f64) -> String {
    let (y, mo, d, h, mi) = local_parts(end);
    let (ny, nmo, nd, _, _) = local_parts(now_ms());
    const MONTHS: [&str; 12] = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];
    let day = if (y, mo, d) == (ny, nmo, nd) {
        String::new()
    } else {
        format!("{} {} ", d, MONTHS[(mo as usize).clamp(1, 12) - 1])
    };
    format!("Off until {day}{h:02}:{mi:02}")
}

fn x_of(t: f64) -> f32 {
    PLOT.x + (t / 1440.0) as f32 * PLOT.w
}

fn y_of(k: f64) -> f32 {
    PLOT.y + (1.0 - (k - 1200.0) / 5300.0) as f32 * PLOT.h
}

/// Plateau hit zones (`updatePlateaus`): `(first point, chunk rect, show pill)`.
fn plateaus(points: &[Pt]) -> Vec<(usize, R, bool)> {
    let mut out = Vec::new();
    let n = points.len();
    if n < 2 {
        return out;
    }
    for i in 0..n {
        let j = (i + 1) % n;
        let (p1, p2) = (points[i], points[j]);
        if (p1.k - p2.k).abs() > 150.0 {
            continue;
        }
        let py = y_of((p1.k + p2.k) / 2.0);
        let pct = |t: f64| (t / 14.4) as f32;
        let chunks: Vec<(f32, f32)> = if p2.t < p1.t {
            vec![(pct(p1.t), 100.0 - pct(p1.t)), (0.0, pct(p2.t))]
        } else {
            vec![(pct(p1.t), pct(p2.t) - pct(p1.t))]
        };
        for (ci, (l, w)) in chunks.into_iter().enumerate() {
            if w < 5.0 {
                continue;
            }
            let x = PLOT.x + (l + 1.5) / 100.0 * PLOT.w;
            let width = ((w - 3.0).max(0.0)) / 100.0 * PLOT.w;
            out.push((i, R::new(x, py - 11.0, width, 22.0), ci == 0 || w > 18.0));
        }
    }
    out
}

fn name_of(k: f64) -> &'static str {
    if k < 1550.0 {
        "Deep red"
    } else if k >= 6000.0 {
        "Daylight"
    } else if k >= 4500.0 {
        "Cool white"
    } else if k >= 3500.0 {
        "Soft white"
    } else if k >= 2600.0 {
        "Warm white"
    } else if k >= 1800.0 {
        "Candlelight"
    } else {
        "Ember"
    }
}

impl Panel {
    fn scale(&self) -> f32 {
        self.dpi as f32 / 96.0
    }

    fn invalidate(&self) {
        if self.hwnd.is_invalid() {
            return; // tests; a null window would mean "repaint every window"
        }
        unsafe {
            let _ = InvalidateRect(Some(self.hwnd), None, false);
        }
    }

    fn curve(&self) -> impl Fn(f64) -> f64 {
        let pts = curve_points(&self.ui.points);
        move |t| schedule::smooth_curve(t, &pts)
    }

    /// `draw()` in main.js: retarget the display, save, repaint.
    fn draw(&mut self) {
        let k = match &self.ui.drag {
            Some(Drag::Dot { i, changed: true, .. }) => self.ui.points[*i].k,
            Some(Drag::Plateau { i, changed: true, .. }) => self.ui.points[*i].k,
            _ => (self.curve())(current_minutes()),
        };
        self.tint(k);
        self.persist();
        self.invalidate();
    }

    /// Sends the display its colour, easing to a new one over 380 ms.
    fn tint(&mut self, k: f64) {
        unsafe {
            let _ = KillTimer(Some(self.hwnd), T_ANIM);
        }
        self.ui.anim = None;
        let from = self.ui.displayed.unwrap_or(k);
        if !self.ui.enabled || from == k || self.ui.drag.is_some() {
            self.ui.displayed = self.ui.enabled.then_some(k);
            self.output(self.ui.enabled.then_some(k));
            return;
        }
        self.ui.anim = Some((from, k, std::time::Instant::now()));
        unsafe {
            SetTimer(Some(self.hwnd), T_ANIM, 16, None);
        }
        self.step_anim();
    }

    fn step_anim(&mut self) {
        let Some((from, to, start)) = self.ui.anim else { return };
        let u = (start.elapsed().as_secs_f64() / 0.38).clamp(0.0, 1.0);
        let k = if u >= 1.0 { to } else { from + (to - from) * (1.0 - (1.0 - u).powi(3)) };
        self.ui.displayed = Some(k);
        self.output(Some(k));
        if u >= 1.0 {
            self.ui.anim = None;
            unsafe {
                let _ = KillTimer(Some(self.hwnd), T_ANIM);
            }
        }
    }

    fn output(&self, k: Option<f64>) {
        if let Some(w) = &self.writer {
            w.set(match k {
                Some(k) => Request::Warm(k.round().clamp(1200.0, 6500.0) as u32, self.ui.brightness),
                None => Request::Off,
            });
        }
    }

    /// Saves to `schedule.json` (not mid-drag, mid-slide or while arrow keys are
    /// moving a point), like `persist()`.
    fn persist(&self) {
        if self.ui.drag.is_some() || self.ui.sliding {
            return;
        }
        let ui = &self.ui;
        let points = curve_points(&ui.points);
        let (enabled, pause, brightness) = (ui.enabled || ui.resume_at > 0.0, ui.resume_at, ui.brightness);
        let (keep, tray, updates) = (ui.keep, ui.close_tray, ui.updates);
        let same = {
            let c = cfg();
            c.mode == "curve"
                && c.points.as_deref() == Some(&points[..])
                && c.enabled == enabled
                && c.pause_until == pause
                && c.brightness == brightness
                && c.keep_on_close == keep
                && c.close_to_tray == tray
                && c.update_on_start == updates
                && c.effect == "normal"
        };
        if same {
            return;
        }
        update_cfg(|c| {
            c.mode = "curve".into();
            c.points = Some(points);
            c.brightness = brightness;
            c.enabled = enabled;
            c.pause_until = pause;
            c.effect = "normal".into();
            c.keep_on_close = keep;
            c.close_to_tray = tray;
            c.update_on_start = updates;
        });
    }

    fn report(&mut self, res: &GammaApplyResult) {
        let warning = if !res.applied {
            "Display adjustment failed"
        } else if res.displays_total > res.displays_updated {
            "Some displays unavailable"
        } else if res.strength < 0.999 {
            "Display limited the filter strength"
        } else {
            ""
        };
        self.ui.warning = !warning.is_empty();
        self.ui.hardware =
            if warning.is_empty() { format!("Connected displays: {}", res.displays_total) } else { warning.to_string() };
        self.invalidate();
    }

    fn notify(&mut self, text: &str) {
        self.ui.notice = Some(text.to_string());
        unsafe {
            SetTimer(Some(self.hwnd), T_NOTICE, 5000, None);
        }
        self.invalidate();
    }

    fn hide_notice(&mut self) {
        if self.ui.notice.take().is_some() {
            self.invalidate();
        }
    }

    // ---- power and pause ----

    fn set_power(&mut self, on: bool, end: f64) {
        self.hide_menu();
        self.ui.enabled = on;
        self.ui.resume_at = end;
        self.arm_resume_timer();
        if !on && self.ui.menu.is_none() && matches!(self.ui.focus, Id::Slider | Id::Pause) {
            self.ui.focus = Id::Power;
        }
        self.draw();
    }

    fn arm_resume_timer(&self) {
        unsafe {
            let _ = KillTimer(Some(self.hwnd), T_RESUME);
            if self.ui.resume_at > 0.0 {
                let ms = (self.ui.resume_at - now_ms()).clamp(0.0, 2_000_000_000.0) as u32;
                SetTimer(Some(self.hwnd), T_RESUME, ms.saturating_add(50), None);
            }
        }
    }

    fn check_resume(&mut self) {
        if self.ui.resume_at > 0.0 && now_ms() >= self.ui.resume_at {
            self.set_power(true, 0.0);
        } else {
            self.arm_resume_timer();
        }
    }

    fn open_menu(&mut self, trigger: Id, focus_first: bool) {
        if self.ui.menu.is_some() {
            self.hide_menu();
            return;
        }
        self.ui.hours.clear();
        self.ui.menu = Some(trigger);
        if focus_first {
            self.ui.focus = Id::Snooze(0);
            self.ui.focus_visible = true;
        }
        self.invalidate();
    }

    fn hide_menu(&mut self) {
        if self.ui.menu.take().is_some() {
            if matches!(self.ui.focus, Id::Snooze(_) | Id::Hours | Id::TurnOff) {
                self.ui.focus = Id::None;
            }
            self.invalidate();
        }
    }

    fn turn_off(&mut self, h: f64) {
        let end = now_ms() + (h * 3_600_000.0).round();
        if !(h > 0.0) || !end.is_finite() || end >= 8.64e15 || end <= now_ms() {
            self.notify("Enter a positive number of hours.");
            self.ui.focus = Id::Hours;
            return;
        }
        self.set_power(false, end);
        self.ui.focus = Id::Power;
    }

    fn submit_hours(&mut self) {
        let h: f64 = self.ui.hours.trim().replace(',', ".").parse().unwrap_or(f64::NAN);
        self.turn_off(h);
    }

    // ---- views ----

    fn settings(&mut self, open: bool) {
        self.advanced(false);
        self.cancel_reset();
        self.hide_menu();
        self.ui.notice = None;
        self.ui.prefs = open;
        self.ui.hover = Id::None;
        self.ui.focus = if open { Id::Back } else { Id::Settings };
        if open {
            self.ui.autostart = Some(system::autostart_enabled());
        }
        self.invalidate();
    }

    fn advanced(&mut self, on: bool) {
        self.ui.advanced = on;
        self.cancel_reset();
        self.invalidate();
    }

    /// The X button and Escape: to the tray, or quit when close-to-tray is off.
    fn dismiss(&mut self) {
        self.cancel_reset();
        defer(if self.ui.close_tray { Deferred::Close(false) } else { Deferred::Quit });
    }

    // ---- curve editing ----

    fn save(&mut self) {
        self.clear_reset(0);
        self.ui.future.clear();
        self.ui.history.push(self.ui.points.clone());
        if self.ui.history.len() > 60 {
            self.ui.history.remove(0);
        }
        self.ui.notice = None;
    }

    fn travel(&mut self, redo: bool) {
        if self.ui.drag.is_some() {
            return;
        }
        let from = if redo { self.ui.future.pop() } else { self.ui.history.pop() };
        let Some(prev) = from else { return };
        self.clear_reset(0);
        let cur = std::mem::replace(&mut self.ui.points, prev);
        if redo {
            self.ui.history.push(cur);
        } else {
            self.ui.future.push(cur);
        }
        self.ui.notice = None;
        self.rebuild();
    }

    fn rebuild(&mut self) {
        self.ui.points.sort_by(|a, b| a.t.total_cmp(&b.t));
        if let Id::Dot(i) = self.ui.focus {
            if i >= self.ui.points.len() {
                self.ui.focus = Id::None;
            }
        }
        self.ui.hover = Id::None;
        self.draw();
    }

    fn move_point(&mut self, i: usize, t: f64, k: f64) {
        let n = self.ui.points.len();
        let lo = if i > 0 { self.ui.points[i - 1].t + 1.0 } else { 0.0 };
        let hi = if i + 1 < n { self.ui.points[i + 1].t - 1.0 } else { 1439.0 };
        self.ui.points[i].t = t.clamp(lo, hi.max(lo));
        self.ui.points[i].k = k.clamp(1200.0, 6500.0);
        self.draw();
    }

    fn remove(&mut self, i: usize) {
        if self.ui.points.len() == 1 {
            self.notify("Keep one point");
            return;
        }
        self.save();
        self.ui.points.remove(i);
        self.rebuild();
        self.notify("Point removed");
    }

    fn add_point(&mut self, x: f32, y: f32) {
        if self.ui.points.len() == 12 {
            self.notify("12 point limit");
            return;
        }
        let t = (((x - PLOT.x) * 1440.0 / PLOT.w) as f64).clamp(0.0, 1439.0);
        let k = (6500.0 - 5300.0 * ((y - PLOT.y) / PLOT.h) as f64).clamp(1200.0, 6500.0);
        if self.ui.points.iter().any(|q| (q.t - t).abs() < 1.0) {
            self.notify("Time already used");
            return;
        }
        self.save();
        self.ui.points.push(Pt { t, k });
        self.rebuild();
    }

    /// Insert: a new point on the curve, halfway to the next one, with the focus on it.
    fn insert_after(&mut self, i: usize) {
        if self.ui.points.len() == 12 {
            self.notify("12 point limit");
            return;
        }
        let Some(t) = gap_after(&self.ui.points, i) else {
            self.notify("No room for a point here");
            return;
        };
        let k = (self.curve())(t).clamp(1200.0, 6500.0);
        self.save();
        self.ui.points.insert(i + 1, Pt { t, k });
        self.rebuild();
        self.ui.focus = Id::Dot(i + 1);
    }

    fn drag_to(&mut self, x: f32, y: f32) {
        let Some(drag) = self.ui.drag.as_mut() else { return };
        match drag {
            Drag::Plateau { i, j, y0, mid, changed, .. } => {
                let dy = y - *y0;
                let (i, j, mid) = (*i, *j, *mid);
                if !*changed {
                    if dy == 0.0 {
                        return;
                    }
                    *changed = true;
                    let snapshot = self.ui.points.clone();
                    self.push_history(snapshot);
                }
                let k = (mid - 5300.0 * (dy / PLOT.h) as f64).clamp(1200.0, 6500.0);
                self.ui.points[i].k = k;
                self.ui.points[j].k = k;
                self.draw();
            }
            Drag::Dot { i, x0, y0, t0, k0, changed } => {
                let (dx, dy) = (x - *x0, y - *y0);
                let (i, t0, k0) = (*i, *t0, *k0);
                if !*changed {
                    if dx == 0.0 && dy == 0.0 {
                        return;
                    }
                    *changed = true;
                    let snapshot = self.ui.points.clone();
                    self.push_history(snapshot);
                }
                self.move_point(i, t0 + 1440.0 * (dx / PLOT.w) as f64, k0 - 5300.0 * (dy / PLOT.h) as f64);
            }
        }
    }

    /// `save()` with a snapshot taken before the drag changed anything.
    fn push_history(&mut self, snapshot: Vec<Pt>) {
        self.clear_reset(0);
        self.ui.future.clear();
        self.ui.history.push(snapshot);
        if self.ui.history.len() > 60 {
            self.ui.history.remove(0);
        }
        self.ui.notice = None;
    }

    fn end_drag(&mut self, x: f32, y: f32) {
        if self.ui.drag.is_none() {
            return;
        }
        self.drag_to(x, y);
        self.ui.drag = None;
        self.draw();
    }

    fn cancel_drag(&mut self) {
        let Some(drag) = self.ui.drag.take() else { return };
        match drag {
            Drag::Plateau { i, j, k1, k2, changed: true, .. } => {
                self.ui.points[i].k = k1;
                self.ui.points[j].k = k2;
                self.ui.history.pop();
            }
            Drag::Dot { i, t0, k0, changed: true, .. } => {
                self.ui.points[i] = Pt { t: t0, k: k0 };
                self.ui.history.pop();
            }
            _ => {}
        }
        self.draw();
    }

    // ---- brightness ----

    fn set_brightness(&mut self, v: f64, from_input: bool) {
        let v = ((v.clamp(20.0, 100.0) / 2.0).round() * 2.0).clamp(20.0, 100.0);
        self.clear_reset(1);
        if from_input {
            self.hold_save();
        }
        if v != self.ui.brightness {
            self.ui.brightness = v;
        }
        self.draw();
    }

    /// Holds saving until the input pauses for 2 s (or the panel closes), so a
    /// held key writes the file once.
    fn hold_save(&mut self) {
        self.ui.sliding = true;
        unsafe {
            SetTimer(Some(self.hwnd), T_SLIDE, 2000, None);
        }
    }

    fn slider_value_at(&self, x: f32) -> f64 {
        let frac = ((x - SLIDER.x - 10.0) / (SLIDER.w - 20.0)).clamp(0.0, 1.0) as f64;
        20.0 + frac * 80.0
    }

    fn finish_slider(&mut self) {
        unsafe {
            let _ = KillTimer(Some(self.hwnd), T_SLIDE);
        }
        self.ui.sliding = false;
        self.persist();
    }

    // ---- resets (confirm, then undo) ----

    fn clear_reset(&mut self, key: usize) {
        self.ui.reset_phase[key] = Phase::Idle;
        if key == 0 {
            self.ui.undo_schedule = false;
        }
    }

    fn cancel_reset(&mut self) {
        unsafe {
            let _ = KillTimer(Some(self.hwnd), T_RESET);
        }
        if let Some(k) = self.ui.pending_reset.take() {
            self.clear_reset(k);
        }
        self.invalidate();
    }

    fn click_reset(&mut self, key: usize) {
        if self.ui.pending_reset != Some(key) || now_ms() >= self.ui.reset_deadline {
            self.cancel_reset();
            if self.ui.reset_phase[key] == Phase::Undo {
                self.clear_reset(key);
                if key == 0 {
                    self.travel(false);
                } else {
                    let b = self.ui.undo_brightness;
                    self.set_brightness(b, false);
                }
                return;
            }
            self.ui.pending_reset = Some(key);
            self.ui.reset_deadline = now_ms() + 2500.0;
            self.ui.reset_phase[key] = Phase::Confirm;
            unsafe {
                SetTimer(Some(self.hwnd), T_RESET, 2500, None);
            }
            self.invalidate();
            return;
        }
        self.cancel_reset();
        if key == 0 {
            self.save();
            self.ui.points = crate::starter_points().iter().map(|p| Pt { t: p.t, k: p.k }).collect();
            self.rebuild();
        } else {
            self.ui.undo_brightness = self.ui.brightness;
            self.set_brightness(100.0, false);
        }
        self.ui.reset_phase[key] = Phase::Undo;
        self.invalidate();
    }

    // ---- updates ----

    fn check_updates(&mut self, automatic: bool) {
        if self.ui.checking {
            return;
        }
        if self.ui.update.is_some() && !automatic {
            self.install();
            return;
        }
        self.ui.checking = true;
        self.ui.check_label = "Checking…".into();
        let raw = self.hwnd.0 as isize;
        std::thread::spawn(move || {
            let res = update::check();
            if let Ok(v) = &res {
                *FOUND_UPDATE.lock().unwrap_or_else(|e| e.into_inner()) = v.clone();
            }
            *UPDATE_RESULT.lock().unwrap_or_else(|e| e.into_inner()) = Some(res);
            unsafe {
                let _ = PostMessageW(Some(HWND(raw as *mut _)), WM_APP_UPDATE, WPARAM(automatic as usize), LPARAM(0));
            }
        });
        self.invalidate();
    }

    /// "Install version x": download the signed installer, check it, run it and quit. A copy that
    /// was not installed, or a release without a signed `NightLight-*` installer, gets the release
    /// page instead.
    fn install(&mut self) {
        if INSTALLING.load(Ordering::SeqCst) {
            return;
        }
        let version = self.ui.update.as_deref().and_then(update::Version::parse);
        let Some(version) = version.filter(|_| update::installed()) else {
            defer(Deferred::OpenUrl(update::RELEASES_PAGE));
            return;
        };
        self.ui.checking = true;
        self.ui.check_label = "Downloading…".into();
        INSTALLING.store(true, Ordering::SeqCst);
        std::thread::spawn(move || {
            let res = update::download(version).and_then(|path| update::run_installer(&path).map_err(update::Failure::Other));
            match res {
                Ok(()) => {
                    crate::log(&format!("update: installer for {version} started, quitting"));
                    crate::post_quit();
                }
                Err(e) => {
                    crate::log(&format!("update: install of {version} failed: {e:?}"));
                    *INSTALL_RESULT.lock().unwrap_or_else(|e| e.into_inner()) = Some(e);
                    INSTALLING.store(false, Ordering::SeqCst);
                    // The panel open now, which may not be the one that started this.
                    // With none open, the next one offers the install again.
                    let panel = HWND_PANEL.load(Ordering::SeqCst);
                    if panel != 0 {
                        unsafe {
                            let _ = PostMessageW(Some(HWND(panel as *mut _)), WM_APP_INSTALL, WPARAM(0), LPARAM(0));
                        }
                    }
                }
            }
        });
        self.invalidate();
    }

    fn install_done(&mut self) {
        self.ui.checking = false;
        self.ui.check_label = "Retry update".into();
        match INSTALL_RESULT.lock().unwrap_or_else(|e| e.into_inner()).take() {
            Some(update::Failure::NoAsset) => {
                self.ui.check_label = self.ui.update.as_ref().map_or("Check for updates".into(), |v| format!("Install version {v}"));
                defer(Deferred::OpenUrl(update::RELEASES_PAGE));
            }
            Some(update::Failure::Other(e)) if e.contains("signature") => self.notify("Update not verified"),
            _ => self.notify("Update failed"),
        }
        self.invalidate();
    }

    fn update_done(&mut self, automatic: bool) {
        self.ui.checking = false;
        let res = UPDATE_RESULT.lock().unwrap_or_else(|e| e.into_inner()).take();
        match res {
            Some(Ok(v)) => {
                self.ui.check_label = match &v {
                    Some(v) => format!("Install version {v}"),
                    None => "Check for updates".into(),
                };
                if v.is_none() && !automatic {
                    self.notify("Up to date");
                }
                self.ui.update = v;
            }
            _ => {
                self.ui.check_label = if self.ui.update.is_some() { "Retry update".into() } else { "Check for updates".into() };
                if !automatic {
                    self.notify("Update unavailable");
                }
            }
        }
        self.invalidate();
    }

    // ---- hover tips ----

    /// The tip for what is under the mouse, as the Tauri page's `title` attributes gave it.
    fn tip_at(&self, id: Id, x: f32, y: f32) -> String {
        let ui = &self.ui;
        if ui.prefs || ui.drag.is_some() || ui.sliding {
            return String::new();
        }
        match id {
            Id::Power => format!(
                "{} · Right-click for timed options",
                if ui.enabled { "Turn Night Light off" } else { "Turn Night Light on" }
            ),
            Id::Settings => if ui.warning { ui.hardware.clone() } else { "Settings".into() },
            Id::Gray if grayscale::is_on() => "Bring the colors back".into(),
            Id::Gray => "Make the whole screen black and white".into(),
            Id::Pause => "Turn off for a set time".into(),
            Id::Slider => format!("{}%", ui.brightness as i64),
            Id::None | Id::Plot if ui.menu.is_none() => {
                let red = R::new(PLOT.x - 74.0, PLOT.y + PLOT.h - 8.05, 60.0, 16.1);
                if red.has(x, y) {
                    "Darkroom".into()
                } else if ui.resume_at > 0.0 && UNTIL_R.has(x, y) {
                    full_time(ui.resume_at)
                } else {
                    String::new()
                }
            }
            _ => String::new(),
        }
    }

    fn set_tip(&mut self, text: &str) {
        let wide: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
        if wide == self.tip_text || self.tip.is_invalid() {
            return;
        }
        self.tip_text = wide;
        unsafe {
            // Hide the old tip first so a new one waits for the normal hover delay.
            SendMessageW(self.tip, TTM_POP, None, None);
            let info = tool_info(self.hwnd, &self.tip_text);
            SendMessageW(self.tip, TTM_UPDATETIPTEXTW, None, Some(LPARAM(&info as *const _ as isize)));
        }
    }

    // ---- hit testing ----

    fn hit(&self, x: f32, y: f32) -> Id {
        let ui = &self.ui;
        if !ui.prefs {
            if ui.menu.is_some() && MENU.has(x, y) {
                for (i, r) in SNOOZE.iter().enumerate() {
                    if r.has(x, y) {
                        return Id::Snooze(i);
                    }
                }
                if HOURS_R.has(x, y) {
                    return Id::Hours;
                }
                if TURN_OFF_R.has(x, y) {
                    return Id::TurnOff;
                }
                return Id::Menu;
            }
            if POWER_R.has(x, y) {
                return Id::Power;
            }
            if SETTINGS_R.has(x, y) {
                return Id::Settings;
            }
            if CLOSE_R.has(x, y) {
                return Id::Close;
            }
            // Dots: their centre first, then plateaus (drawn above them), then the rest of the dot.
            let near = |r: f32| {
                ui.points.iter().enumerate().rev().find_map(|(i, p)| {
                    let (dx, dy) = (x - x_of(p.t), y - y_of(p.k));
                    (dx.abs() <= r && dy.abs() <= r && (r > 10.0 || dx * dx + dy * dy <= r * r)).then_some(i)
                })
            };
            if let Some(i) = near(9.0) {
                return Id::Dot(i);
            }
            if ui.enabled || ui.drag.is_some() {
                for (i, r, _) in plateaus(&ui.points) {
                    if r.has(x, y) {
                        return Id::Plateau(i);
                    }
                }
            }
            if let Some(i) = near(15.0) {
                return Id::Dot(i);
            }
            if PLOT.has(x, y) {
                return Id::Plot;
            }
            if SLIDER.has(x, y) {
                return Id::Slider;
            }
            if GRAY_R.has(x, y) {
                return Id::Gray;
            }
            if PAUSE.has(x, y) {
                return Id::Pause;
            }
            return Id::None;
        }
        if BACK_R.has(x, y) {
            return Id::Back;
        }
        if self.more_rect().has(x, y) {
            return Id::More;
        }
        if CLOSE_R.has(x, y) {
            return Id::Close;
        }
        if ui.advanced {
            for (i, id) in [Id::Keep, Id::Updates, Id::Check].into_iter().enumerate() {
                if R::new(32.0, GROUP_Y + ITEM_H * i as f32, 686.0, ITEM_H).has(x, y) {
                    return id;
                }
            }
        } else {
            for (i, id) in [Id::Startup, Id::CloseTray].into_iter().enumerate() {
                if R::new(32.0, GROUP_Y + ITEM_H * i as f32, 326.0, ITEM_H).has(x, y) {
                    return id;
                }
            }
            for (i, r) in RESET_R.iter().enumerate() {
                if r.has(x, y) {
                    return Id::Reset(i);
                }
            }
        }
        Id::None
    }

    fn more_rect(&self) -> R {
        let label = if self.ui.advanced { "General" } else { "More" };
        let w = self.gfx.measure(label, 13.0, 600) + 26.0;
        R::new(686.0 - w, 13.0, w, 30.0)
    }

    fn focus_order(&self) -> Vec<Id> {
        let ui = &self.ui;
        if ui.prefs {
            let mut v = vec![Id::Back, Id::More, Id::Close];
            if ui.advanced {
                v.extend([Id::Keep, Id::Updates, Id::Check]);
            } else {
                if ui.autostart.is_some() {
                    v.push(Id::Startup);
                }
                v.extend([Id::CloseTray, Id::Reset(0), Id::Reset(1)]);
            }
            return v;
        }
        let mut v = vec![Id::Power, Id::Settings, Id::Close];
        v.extend((0..ui.points.len()).map(Id::Dot));
        if ui.enabled {
            v.push(Id::Slider);
        }
        v.push(Id::Gray);
        if ui.enabled {
            v.push(Id::Pause);
        }
        if ui.menu.is_some() {
            v.extend([Id::Snooze(0), Id::Snooze(1), Id::Snooze(2), Id::Hours, Id::TurnOff]);
        }
        v
    }

    /// Box and corner radius of a focusable element (for the focus ring).
    fn rect_of(&self, id: Id) -> Option<(R, f32)> {
        Some(match id {
            Id::Power | Id::Settings => (if id == Id::Power { POWER_R } else { SETTINGS_R }, 16.0),
            Id::Close => (CLOSE_R, 16.0),
            Id::Back => (BACK_R, 16.0),
            Id::More => (self.more_rect(), 10.0),
            Id::Dot(i) => {
                let p = self.ui.points.get(i)?;
                (R::new(x_of(p.t) - 15.0, y_of(p.k) - 15.0, 30.0, 30.0), 15.0)
            }
            Id::Slider => (SLIDER, 4.0),
            Id::Gray => (GRAY_R, 9.0),
            Id::Pause => (PAUSE, 9.0),
            Id::Snooze(i) => (SNOOZE[i], 10.0),
            Id::Hours => (HOURS_R, 8.0),
            Id::TurnOff => (TURN_OFF_R, 10.0),
            Id::Startup | Id::Keep => (R::new(32.0, GROUP_Y, if id == Id::Keep { 686.0 } else { 326.0 }, ITEM_H), 0.0),
            Id::CloseTray | Id::Updates => {
                (R::new(32.0, GROUP_Y + ITEM_H, if id == Id::Updates { 686.0 } else { 326.0 }, ITEM_H), 0.0)
            }
            Id::Check => (R::new(32.0, GROUP_Y + 2.0 * ITEM_H, 686.0, ITEM_H), 0.0),
            Id::Reset(i) => (RESET_R[i], 10.0),
            _ => return None,
        })
    }

    fn move_focus(&mut self, back: bool) {
        let order = self.focus_order();
        if order.is_empty() {
            return;
        }
        let pos = order.iter().position(|&f| f == self.ui.focus);
        let next = match (pos, back) {
            (None, false) => 0,
            (None, true) => order.len() - 1,
            (Some(p), false) => (p + 1) % order.len(),
            (Some(p), true) => (p + order.len() - 1) % order.len(),
        };
        let id = order[next];
        if self.ui.menu.is_some() && !matches!(id, Id::Snooze(_) | Id::Hours | Id::TurnOff | Id::Power | Id::Pause) {
            self.hide_menu();
        }
        self.ui.focus = id;
        self.ui.focus_visible = true;
        self.invalidate();
    }

    // ---- actions ----

    fn activate(&mut self, id: Id) {
        let enabled = self.ui.enabled;
        match id {
            Id::Power => {
                let on = !self.ui.enabled;
                self.set_power(on, 0.0);
            }
            Id::Settings => self.settings(true),
            Id::Back => self.settings(false),
            Id::Close => self.dismiss(),
            // Deferred: loading the Windows component may send messages here.
            Id::Gray => defer(Deferred::Gray),
            Id::More => {
                let on = !self.ui.advanced;
                self.advanced(on);
            }
            Id::Pause if enabled => self.open_menu(Id::Pause, false),
            Id::Snooze(i) => self.turn_off(SNOOZE_HOURS[i]),
            Id::TurnOff => self.submit_hours(),
            Id::Hours => {
                self.ui.focus = Id::Hours;
                self.invalidate();
            }
            Id::Startup => {
                if let Some(on) = self.ui.autostart {
                    let now = system::set_autostart(!on);
                    if now == on {
                        self.notify("Startup change failed");
                    }
                    self.ui.autostart = Some(now);
                    self.invalidate();
                }
            }
            Id::CloseTray => {
                self.ui.close_tray = !self.ui.close_tray;
                self.persist();
                self.invalidate();
            }
            Id::Keep => {
                self.ui.keep = !self.ui.keep;
                self.persist();
                self.invalidate();
            }
            Id::Updates => {
                self.ui.updates = !self.ui.updates;
                self.persist();
                self.invalidate();
            }
            Id::Check => self.check_updates(false),
            Id::Reset(i) => self.click_reset(i),
            _ => {}
        }
    }

    fn on_mouse_down(&mut self, x: f32, y: f32) {
        let id = self.hit(x, y);
        // Like the page's capture-phase pointerdown: a click outside the menu closes it.
        if self.ui.menu.is_some() && !matches!(id, Id::Snooze(_) | Id::Hours | Id::TurnOff | Id::Menu | Id::Power | Id::Pause) {
            self.hide_menu();
        }
        self.ui.focus_visible = false;
        self.ui.pressed = id;
        match id {
            Id::Dot(i) if self.ui.drag.is_none() => {
                let p = self.ui.points[i];
                self.ui.drag = Some(Drag::Dot { i, x0: x, y0: y, t0: p.t, k0: p.k, changed: false });
                self.capture();
            }
            Id::Plateau(i) if self.ui.drag.is_none() && self.ui.enabled => {
                let j = (i + 1) % self.ui.points.len();
                let (k1, k2) = (self.ui.points[i].k, self.ui.points[j].k);
                self.ui.drag = Some(Drag::Plateau { i, j, y0: y, k1, k2, mid: (k1 + k2) / 2.0, changed: false });
                self.capture();
                self.draw();
            }
            Id::Slider if self.ui.enabled => {
                self.ui.focus = Id::Slider;
                self.capture();
                let v = self.slider_value_at(x);
                self.set_brightness(v, true);
            }
            Id::Hours => {
                self.ui.focus = Id::Hours;
            }
            _ => {
                if self.rect_of(id).is_some() && !matches!(id, Id::Dot(_)) {
                    self.ui.focus = id;
                }
            }
        }
        self.invalidate();
    }

    fn on_mouse_up(&mut self, x: f32, y: f32) {
        let pressed = std::mem::replace(&mut self.ui.pressed, Id::None);
        if self.ui.drag.is_some() {
            self.end_drag(x, y);
            self.release();
            return;
        }
        if self.ui.sliding && pressed == Id::Slider {
            self.release();
            self.finish_slider();
            self.invalidate();
            return;
        }
        let id = self.hit(x, y);
        if id == pressed && !matches!(id, Id::Slider | Id::Plot | Id::Dot(_) | Id::Plateau(_)) {
            self.activate(id);
        }
        self.invalidate();
    }

    fn on_mouse_move(&mut self, x: f32, y: f32) {
        if self.ui.drag.is_some() {
            self.drag_to(x, y);
            return;
        }
        if self.ui.sliding && self.ui.pressed == Id::Slider {
            let v = self.slider_value_at(x);
            self.set_brightness(v, true);
            return;
        }
        let id = self.hit(x, y);
        if id != self.ui.hover {
            self.ui.hover = id;
            self.invalidate();
        }
        let text = self.tip_at(id, x, y);
        self.set_tip(&text);
        if !self.tracking {
            let mut tme = TRACKMOUSEEVENT {
                cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
                dwFlags: TME_LEAVE,
                hwndTrack: self.hwnd,
                dwHoverTime: 0,
            };
            unsafe {
                let _ = TrackMouseEvent(&mut tme);
            }
            self.tracking = true;
        }
    }

    fn on_right_click(&mut self, x: f32, y: f32) {
        match self.hit(x, y) {
            Id::Dot(i) if self.ui.drag.is_none() => self.remove(i),
            Id::Power => self.open_menu(Id::Power, false),
            _ => {}
        }
    }

    fn on_double_click(&mut self, x: f32, y: f32) {
        match self.hit(x, y) {
            Id::Plot | Id::Plateau(_) => self.add_point(x, y),
            other => self.on_mouse_down_again(other, x, y),
        }
    }

    /// A double-click's second press acts as a normal press on buttons.
    fn on_mouse_down_again(&mut self, _id: Id, x: f32, y: f32) {
        self.on_mouse_down(x, y);
    }

    fn capture(&self) {
        unsafe {
            SetCapture(self.hwnd);
        }
    }

    fn release(&self) {
        // ReleaseCapture re-enters the window procedure; nothing is pending by now.
        defer_release();
    }

    fn on_key(&mut self, vk: u16, repeat: bool) -> bool {
        let ctrl = unsafe { GetKeyState(VK_CONTROL.0 as i32) } < 0;
        let shift = unsafe { GetKeyState(VK_SHIFT.0 as i32) } < 0;
        let alt = unsafe { GetKeyState(VK_MENU.0 as i32) } < 0;
        let key = VIRTUAL_KEY(vk);
        // While the mouse holds a point only Escape works: Delete could remove
        // the very point being dragged.
        if self.ui.drag.is_some() && key != VK_ESCAPE {
            return !alt;
        }
        if key == VK_TAB {
            self.move_focus(shift);
            return true;
        }
        if self.ui.menu.is_some() {
            if key == VK_ESCAPE {
                self.ui.focus = self.ui.menu.unwrap_or(Id::Power);
                self.hide_menu();
                return true;
            }
            if self.ui.focus == Id::Hours && key == VK_RETURN {
                self.submit_hours();
                return true;
            }
        }
        if key == VK_ESCAPE {
            if self.ui.drag.is_some() {
                self.cancel_drag();
                self.release();
            } else if self.ui.pending_reset.is_some() {
                self.cancel_reset();
            } else if self.ui.prefs {
                self.settings(false);
            } else {
                self.dismiss();
            }
            return true;
        }
        if ctrl && !alt && !self.ui.prefs && self.ui.menu.is_none() {
            if key == VK_Z || key == VK_Y {
                self.travel(key == VK_Y || shift);
                return true;
            }
        }
        let focus = self.ui.focus;
        match focus {
            Id::Dot(i) => {
                if key == VK_DELETE || key == VK_BACK {
                    self.remove(i);
                    return true;
                }
                if key == VK_INSERT {
                    self.insert_after(i);
                    return true;
                }
                let (dt, dk) = match key {
                    VK_LEFT => (-5.0, 0.0),
                    VK_RIGHT => (5.0, 0.0),
                    VK_UP => (0.0, 50.0),
                    VK_DOWN => (0.0, -50.0),
                    _ => return false,
                };
                if !repeat {
                    self.save();
                }
                let p = self.ui.points[i];
                self.hold_save();
                self.move_point(i, p.t + dt, p.k + dk);
                return true;
            }
            Id::Slider if self.ui.enabled => {
                let b = self.ui.brightness;
                let v = match key {
                    VK_LEFT | VK_DOWN => b - 2.0,
                    VK_RIGHT | VK_UP => b + 2.0,
                    VK_PRIOR => b + 10.0,
                    VK_NEXT => b - 10.0,
                    VK_HOME => 20.0,
                    VK_END => 100.0,
                    _ => return false,
                };
                self.set_brightness(v, true);
                return true;
            }
            Id::Hours => {
                if key == VK_RETURN {
                    self.submit_hours();
                    return true;
                }
                return false;
            }
            Id::Power if key == VK_APPS || (shift && key == VK_F10) => {
                self.open_menu(Id::Power, true);
                return true;
            }
            _ => {}
        }
        if (key == VK_RETURN || key == VK_SPACE) && focus != Id::None && !repeat {
            self.ui.focus_visible = true;
            self.activate(focus);
            return true;
        }
        false
    }

    fn on_char(&mut self, c: char) {
        if self.ui.focus != Id::Hours {
            return;
        }
        match c {
            '\u{8}' => {
                self.ui.hours.pop();
            }
            c if (c.is_ascii_digit() || c == '.' || c == ',' || c == ' ') && self.ui.hours.len() < 6 => {
                self.ui.hours.push(c)
            }
            _ => return,
        }
        self.invalidate();
    }

    // ---- painting ----

    fn ensure_target(&mut self) -> bool {
        if self.rt.is_some() {
            return true;
        }
        let mut rc = RECT::default();
        unsafe {
            let _ = GetClientRect(self.hwnd, &mut rc);
        }
        let (w, h) = ((rc.right - rc.left).max(1) as u32, (rc.bottom - rc.top).max(1) as u32);
        match self.gfx.target(self.hwnd, w, h, self.dpi as f32, self.backend) {
            Ok(rt) => {
                unsafe {
                    rt.SetTextAntialiasMode(D2D1_TEXT_ANTIALIAS_MODE_CLEARTYPE);
                    self.brush = rt.CreateSolidColorBrush(&col(0, 1.0), None).ok();
                }
                if self.brush.is_none() {
                    return false;
                }
                self.rt = Some(rt);
                true
            }
            Err(_) => false,
        }
    }

    /// Puts the panel back in its corner of `mon`, sized for that monitor.
    fn move_to(&mut self, mon: HMONITOR, dpi: u32) {
        unsafe {
            let (dpi, x, y, w, h) = place(dpi, &work_area(mon));
            self.dpi = dpi;
            let _ = SetWindowPos(self.hwnd, None, x, y, w, h, SWP_NOZORDER | SWP_NOACTIVATE);
        }
        self.resize();
    }

    fn resize(&mut self) {
        let mut rc = RECT::default();
        unsafe {
            let _ = GetClientRect(self.hwnd, &mut rc);
        }
        if let Some(rt) = &self.rt {
            let size = D2D_SIZE_U { width: (rc.right - rc.left).max(1) as u32, height: (rc.bottom - rc.top).max(1) as u32 };
            unsafe {
                rt.SetDpi(self.dpi as f32, self.dpi as f32);
                if rt.Resize(&size).is_err() {
                    self.rt = None;
                }
            }
        }
        self.invalidate();
    }

    fn paint(&mut self) {
        let started = std::time::Instant::now();
        if !self.ensure_target() {
            return;
        }
        let rt = self.rt.clone().unwrap();
        unsafe {
            rt.BeginDraw();
            self.paint_view(&Painter { rt: &rt, gfx: &self.gfx, brush: self.brush.as_ref().unwrap() });
            if rt.EndDraw(None, None).is_err() {
                // D2DERR_RECREATE_TARGET and friends: rebuild on the next paint.
                self.rt = None;
                self.brush = None;
                self.invalidate();
            }
        }
        if logging() {
            crate::log(&format!("paint {:.3}ms", started.elapsed().as_secs_f64() * 1000.0));
        }
    }

    /// The view that is open now, on any render target.
    unsafe fn paint_view(&self, painter: &Painter) {
        painter.rt.SetTransform(&identity());
        painter.rt.Clear(Some(&col(BG, 1.0)));
        if self.ui.prefs {
            self.paint_prefs(painter);
        } else {
            self.paint_home(painter);
        }
        if let Some(n) = &self.ui.notice {
            painter.notice(n);
        }
        if self.ui.focus_visible {
            if let Some((r, rad)) = self.rect_of(self.ui.focus) {
                painter.stroke_round(r.grow(3.0), rad + 3.0, 2.0, 0xffffff, 1.0);
            }
        }
    }

    unsafe fn paint_header(&self, p: &Painter, title: &str, title_x: f32) {
        p.text_spaced(title, R::new(title_x, 14.5, 300.0, 27.0), 20.0, 600, -0.6, TEXT);
        p.rt.FillRectangle(&rf(22.0, 56.0, 728.0, 57.0), p.b(RULE, 1.0));
    }

    unsafe fn icon_button(&self, p: &Painter, r: R, id: Id, icon: &'static str, size: f32, stroke: f32, color: u32) {
        if self.ui.hover == id || self.ui.pressed == id {
            p.circle(r.cx(), r.cy(), r.w / 2.0, ICON_HOVER, 1.0);
        }
        p.icon(icon, r.cx() - size / 2.0, r.cy() - size / 2.0, size / 24.0, stroke, color, false);
    }

    unsafe fn paint_home(&self, p: &Painter) {
        let ui = &self.ui;
        let on = ui.enabled;
        // Header.
        p.icon(LOGO_MOON, 22.0, 16.0, 0.75, 0.0, ACCENT, true);
        p.icon(LOGO_STAR, 22.0, 16.0, 0.75, 0.0, ACCENT, true);
        self.paint_header(p, "Night Light", 56.0);
        if ui.resume_at > 0.0 {
            p.text(&until_text(ui.resume_at), UNTIL_R, 12.0, 400, Align::Right, ACCENT);
        }
        let hover = ui.hover == Id::Power;
        let lift = |c: u32| if hover { brighten(c, 1.12) } else { c };
        let (bg, fg) = if on { (ACCENT, ON_ACCENT) } else { (LIFT, 0xc8cbd6) };
        p.circle(POWER_R.cx(), POWER_R.cy(), 16.0, lift(bg), 1.0);
        p.icon(POWER, POWER_R.cx() - 10.5, POWER_R.cy() - 10.5, 21.0 / 24.0, 2.2, lift(fg), false);
        let gear_color = if ui.warning || ui.update.is_some() { ACCENT } else { TEXT };
        if ui.hover == Id::Settings {
            p.circle(SETTINGS_R.cx(), SETTINGS_R.cy(), 16.0, ICON_HOVER, 1.0);
        }
        let s = 21.0 / 24.0;
        let (gx, gy) = (SETTINGS_R.cx() - 10.5, SETTINGS_R.cy() - 10.5);
        p.icon(GEAR, gx, gy, s, 1.8, gear_color, false);
        p.rt.SetTransform(&affine(s, gx, gy));
        p.rt.DrawEllipse(
            &D2D1_ELLIPSE { point: v2(12.0, 12.0), radiusX: 3.2, radiusY: 3.2 },
            p.b(gear_color, 1.0),
            1.8,
            None,
        );
        p.rt.SetTransform(&identity());
        self.icon_button(p, CLOSE_R, Id::Close, CROSS, 18.0, 1.8, TEXT);

        self.paint_plot(p);

        // Footer.
        p.rt.FillRectangle(&rf(22.0, 339.1, 728.0, 340.1), p.b(RULE, 1.0));
        p.icon(SUN, 22.0, 357.0, 0.75, 1.7, 0xffce93, false);
        p.rt.SetTransform(&affine(0.75, 22.0, 357.0));
        p.rt.DrawEllipse(&D2D1_ELLIPSE { point: v2(12.0, 12.0), radiusX: 4.0, radiusY: 4.0 }, p.b(0xffce93, 1.0), 1.7, None);
        p.rt.SetTransform(&identity());
        let g = |c: u32| if on { c } else { gray(c) };
        let track = R::new(SLIDER.x, SLIDER.cy() - 5.0, SLIDER.w, 10.0);
        p.fill_round(track, 5.0, g(0x696d82), 1.0);
        let pct = ((ui.brightness - 20.0) * 1.25 / 100.0) as f32;
        if pct > 0.0 {
            p.rt.PushAxisAlignedClip(&rf(track.x, track.y, track.x + track.w * pct, track.b()), D2D1_ANTIALIAS_MODE_ALIASED);
            p.fill_round(track, 5.0, g(0xffb778), 1.0);
            p.rt.PopAxisAlignedClip();
        }
        let tx = SLIDER.x + 10.0 + (SLIDER.w - 20.0) * ((ui.brightness - 20.0) / 80.0) as f32;
        p.circle(tx, SLIDER.cy(), 10.0, g(0x22242f), 1.0);
        p.circle(tx, SLIDER.cy(), 8.0, 0xffffff, 1.0);
        let footer_text = if on { TEXT } else { 0xabaeb9 };
        p.text(&format!("{}%", ui.brightness as i64), PERCENT, 13.0, 600, Align::Right, footer_text);
        // Grayscale works with Night Light on or off, so it never looks disabled.
        let gs = grayscale::is_on();
        let gbg = if gs { ACCENT } else if ui.hover == Id::Gray { LIFT_HOVER } else { LIFT };
        p.fill_round(GRAY_R, 9.0, gbg, 1.0);
        let label = if gs { "✓ Grayscale" } else { "Grayscale" };
        p.text(label, GRAY_R, 12.0, 600, Align::Center, if gs { ON_ACCENT } else { TEXT });
        let open = ui.menu == Some(Id::Pause);
        let pbg = if open { ACCENT } else if on && (ui.hover == Id::Pause) { LIFT_HOVER } else { LIFT };
        let pfg = if open { ON_ACCENT } else if on { footer_text } else { DISABLED };
        p.fill_round(PAUSE, 9.0, pbg, 1.0);
        p.text("Pause ▾", PAUSE, 12.0, 600, Align::Center, pfg);

        if ui.menu.is_some() {
            self.paint_menu(p);
        }
    }

    unsafe fn paint_plot(&self, p: &Painter) {
        let ui = &self.ui;
        let on = ui.enabled;
        let g = |c: u32| if on { c } else { gray(c) };
        let warmth = self.curve();
        let pts: Vec<(f32, f32)> = (0..=240).map(|i| (i * 6) as f64).map(|t| (x_of(t), y_of(warmth(t)))).collect();
        if let Some(fill) = p.gfx.polyline(&pts, Some(PLOT.b())) {
            p.rt.FillGeometry(&fill, p.b(g(0x392e2a), 1.0), None);
        }
        // Grid: Cool / middle / Red rows, 06:00 12:00 18:00 columns.
        let grid = p.b(g(0x494046), 1.0);
        for f in [0.0f32, 0.5, 1.0] {
            let y = (PLOT.y + PLOT.h * f).round() + 0.5;
            p.rt.DrawLine(v2(PLOT.x, y), v2(PLOT.r(), y), grid, 1.0, &p.gfx.grid);
        }
        for f in [0.25f32, 0.5, 0.75] {
            let x = (PLOT.x + PLOT.w * f).round() + 0.5;
            p.rt.DrawLine(v2(x, PLOT.y), v2(x, PLOT.b()), grid, 1.0, &p.gfx.grid);
        }
        let now = current_minutes();
        let nx = x_of(now).round() + 0.5;
        p.rt.DrawLine(v2(nx, PLOT.y), v2(nx, PLOT.b()), p.b(g(0xb2a6a1), 1.0), 1.0, &p.gfx.now);
        if let Some(line) = p.gfx.polyline(&pts, None) {
            if let Some(grad) = p.gradient(g(0xffb57e), g(0xff4949)) {
                p.rt.DrawGeometry(&line, &grad, 3.0, &p.gfx.joined);
            }
        }
        // Flat-section highlight while one is dragged.
        if let Some(Drag::Plateau { i, j, .. }) = &ui.drag {
            let (p1, p2) = (ui.points[*i], ui.points[*j]);
            let y = y_of(p1.k);
            let white = p.b(0xffffff, 0.72);
            if p2.t > p1.t {
                p.rt.DrawLine(v2(x_of(p1.t), y), v2(x_of(p2.t), y), white, 4.5, None);
            } else {
                p.rt.DrawLine(v2(x_of(p1.t), y), v2(PLOT.r(), y), white, 4.5, None);
                p.rt.DrawLine(v2(PLOT.x, y), v2(x_of(p2.t), y), white, 4.5, None);
            }
        }
        // Axis labels.
        for i in 0..9 {
            let label = if i == 8 { "24:00".to_string() } else { clock(i as f64 * 180.0) };
            let cx = PLOT.x + PLOT.w * i as f32 / 8.0;
            p.text(&label, R::new(cx - 30.0, PLOT.b() + 11.0, 60.0, 16.1), 12.0, 400, Align::Center, LABEL);
        }
        for (label, f, color) in [("Cool", 0.0f32, LABEL), ("Warm", 0.56, LABEL), ("Red", 1.0, if on { 0xff8980 } else { LABEL })] {
            let cy = PLOT.y + PLOT.h * f;
            p.text(label, R::new(PLOT.x - 14.0 - 60.0, cy - 8.05, 60.0, 16.1), 12.0, 400, Align::Right, color);
        }
        // Plateau pills on hover, and on the one being dragged.
        let active = match &ui.drag {
            Some(Drag::Plateau { i, .. }) => Some(*i),
            _ => None,
        };
        let hovered = match ui.hover {
            Id::Plateau(i) if ui.drag.is_none() => Some(i),
            _ => None,
        };
        for (i, r, pill) in plateaus(&ui.points) {
            if !pill || (Some(i) != active && Some(i) != hovered) {
                continue;
            }
            let label = format!("↕ {}K", round_k(ui.points[i].k));
            let w = p.gfx.measure(&label, 10.5, 600) + 16.0;
            let pr = R::new(r.cx() - w / 2.0, r.cy() - 8.8, w, 17.6);
            p.fill_round(pr, 8.8, 0x181920, 0.9);
            p.stroke_round(R::new(pr.x + 0.5, pr.y + 0.5, pr.w - 1.0, pr.h - 1.0), 8.3, 1.0, ACCENT, 1.0);
            p.text(&label, pr, 10.5, 600, Align::Center, ACCENT);
        }
        // Dots.
        for (i, pt) in ui.points.iter().enumerate() {
            let big = ui.hover == Id::Dot(i)
                || matches!(&ui.drag, Some(Drag::Dot { i: d, .. }) if *d == i)
                || (ui.focus == Id::Dot(i) && ui.focus_visible);
            let (x, y) = (x_of(pt.t), y_of(pt.k));
            let r = if big { 9.0 } else { 7.0 };
            p.circle(x, y, r, 0x272429, 1.0);
            let fill = if !on { 0xd4d6dc } else if big { 0xffb374 } else { 0xffe0bf };
            p.circle(x, y, r - 2.5, fill, 1.0);
        }
        // The clock pill, or the tip that replaces it.
        let tip = match (&ui.drag, ui.hover, ui.focus) {
            (Some(Drag::Plateau { i, j, .. }), _, _) => Some((
                format!("{}–{} · {}K", clock(ui.points[*i].t), clock(ui.points[*j].t), round_k(ui.points[*i].k)),
                0.5f32,
            )),
            (Some(Drag::Dot { i, .. }), _, _) => Some((self.tip_text(*i), self.tip_x(*i))),
            (None, Id::Dot(i), _) => Some((self.tip_text(i), self.tip_x(i))),
            (None, _, Id::Dot(i)) if ui.focus_visible => Some((self.tip_text(i), self.tip_x(i))),
            _ => None,
        };
        match tip {
            Some((text, fx)) => {
                let w = (p.gfx.measure(&text, 12.0, 600) + 14.0).max(47.0);
                let cx = PLOT.x + PLOT.w * fx;
                let r = R::new(cx - w / 2.0, 68.8, w, 20.1);
                p.fill_round(r, 7.0, 0xf8e2cd, 1.0);
                p.text(&text, r, 12.0, 600, Align::Center, 0x262027);
            }
            None => {
                let text = clock(now);
                let w = p.gfx.measure(&text, 12.0, 600) + 14.0;
                let r = R::new(x_of(now) - w / 2.0, 68.8, w, 20.1);
                p.fill_round(r, 7.0, 0x373844, 1.0);
                p.text(&text, r, 12.0, 600, Align::Center, 0xffffff);
            }
        }
    }

    fn tip_text(&self, i: usize) -> String {
        let p = self.ui.points[i];
        format!("{} · {}K", clock(p.t), round_k(p.k))
    }

    fn tip_x(&self, i: usize) -> f32 {
        ((self.ui.points[i].t / 14.4) as f32).clamp(12.0, 88.0) / 100.0
    }

    unsafe fn paint_menu(&self, p: &Painter) {
        let ui = &self.ui;
        // Shadow: 0 7px 25px #090a10.
        for (grow, a) in [(10.0f32, 0.10f32), (6.0, 0.16), (3.0, 0.22)] {
            p.fill_round(R::new(MENU.x - grow, MENU.y + 7.0 - grow, MENU.w + 2.0 * grow, MENU.h + 2.0 * grow), 13.0 + grow, 0x090a10, a);
        }
        p.fill_round(MENU, 13.0, 0x393b4d, 1.0);
        p.fill_round(MENU.grow(-1.0), 12.0, 0x252732, 1.0);
        p.text("Turn off for", R::new(514.9, 230.5, 200.0, 18.7), 14.0, 700, Align::Left, TEXT);
        for (i, r) in SNOOZE.iter().enumerate() {
            let bg = if ui.hover == Id::Snooze(i) { LIFT_HOVER } else { LIFT };
            p.fill_round(*r, 10.0, bg, 1.0);
            p.text(["1 hour", "2 hours", "4 hours"][i], *r, 13.0, 600, Align::Center, TEXT);
        }
        p.fill_round(HOURS_R, 8.0, 0x131417, 1.0);
        let inner = R::new(HOURS_R.x + 9.0, HOURS_R.y, HOURS_R.w - 18.0, HOURS_R.h);
        if ui.hours.is_empty() {
            p.text("Other", inner, 13.0, 400, Align::Left, 0x757575);
        } else {
            p.text(&ui.hours, inner, 13.0, 400, Align::Left, MUTED);
        }
        if ui.focus == Id::Hours {
            let cx = inner.x + p.gfx.measure(&ui.hours, 13.0, 400) + 0.5;
            p.rt.FillRectangle(&rf(cx, HOURS_R.cy() - 8.0, cx + 1.0, HOURS_R.cy() + 8.0), p.b(MUTED, 1.0));
        }
        p.text("hours", R::new(588.9, HOURS_R.y, 40.0, HOURS_R.h), 13.0, 400, Align::Left, MUTED);
        let tbg = if ui.hover == Id::TurnOff { brighten(ACCENT, 1.05) } else { ACCENT };
        p.fill_round(TURN_OFF_R, 10.0, tbg, 1.0);
        p.text("Turn off", TURN_OFF_R, 13.0, 600, Align::Center, ON_ACCENT);
    }

    unsafe fn paint_prefs(&self, p: &Painter) {
        let ui = &self.ui;
        self.icon_button(p, BACK_R, Id::Back, BACK, 18.0, 2.0, TEXT);
        self.paint_header(p, "Settings", 64.0);
        let more = self.more_rect();
        p.fill_round(more, 10.0, if ui.hover == Id::More { LIFT_HOVER } else { LIFT }, 1.0);
        p.text(if ui.advanced { "General" } else { "More" }, more, 13.0, 600, Align::Center, TEXT);
        self.icon_button(p, CLOSE_R, Id::Close, CROSS, 18.0, 1.8, TEXT);

        let h2 = |text: &str, x: f32| p.text(text, R::new(x, 66.9, 346.0, 17.4), 13.0, 600, Align::Left, 0xbfc0cd);
        let item_text = |id: Id, text: &str, r: R, enabled: bool| {
            let color = if !enabled { DISABLED } else if ui.hover == id { ACCENT } else { TEXT };
            p.text(text, R::new(r.x, r.y, r.w, r.h), 13.0, 400, Align::Left, color);
        };
        if ui.advanced {
            h2("Preferences", 22.0);
            p.fill_round(R::new(22.0, GROUP_Y, 706.0, ITEM_H * 3.0), 12.0, 0x23242e, 1.0);
            let rows = [
                (Id::Keep, "Keep warmth after quitting", Some(ui.keep)),
                (Id::Updates, "Check for updates on startup", Some(ui.updates)),
                (Id::Check, ui.check_label.as_str(), None),
            ];
            for (i, (id, text, sw)) in rows.into_iter().enumerate() {
                let r = R::new(32.0, GROUP_Y + ITEM_H * i as f32, 686.0, ITEM_H);
                if i > 0 {
                    p.rt.FillRectangle(&rf(r.x, r.y, r.r(), r.y + 1.0), p.b(0x333540, 1.0));
                }
                item_text(id, text, r, !(id == Id::Check && ui.checking));
                if let Some(on) = sw {
                    p.switch(r, on);
                }
            }
            p.text(&ui.hardware, R::new(22.0, 223.2, 706.0, 16.0), 12.0, 400, Align::Left, MUTED);
            return;
        }
        h2("General", 22.0);
        h2("Graph controls", 382.0);
        p.fill_round(R::new(22.0, GROUP_Y, 346.0, ITEM_H * 2.0), 12.0, 0x23242e, 1.0);
        for (i, (id, text, on)) in
            [(Id::Startup, "Start with Windows", ui.autostart.unwrap_or(false)), (Id::CloseTray, "Close to tray", ui.close_tray)]
                .into_iter()
                .enumerate()
        {
            let r = R::new(32.0, GROUP_Y + ITEM_H * i as f32, 326.0, ITEM_H);
            if i > 0 {
                p.rt.FillRectangle(&rf(r.x, r.y, r.r(), r.y + 1.0), p.b(0x333540, 1.0));
            }
            item_text(id, text, r, !(id == Id::Startup && ui.autostart.is_none()));
            p.switch(r, on);
        }
        for (i, r) in RESET_R.iter().enumerate() {
            let phase = ui.reset_phase[i];
            let bg = match phase {
                Phase::Confirm => ACCENT,
                _ if ui.hover == Id::Reset(i) => LIFT_HOVER,
                _ => LIFT,
            };
            let (label, fg) = match (phase, i) {
                (Phase::Confirm, _) => ("Confirm", ON_ACCENT),
                (Phase::Undo, 0) => ("↶ Undo schedule reset", ACCENT),
                (Phase::Undo, _) => ("↶ Undo brightness reset", ACCENT),
                (_, 0) => ("Reset schedule", TEXT),
                _ => ("Reset brightness", TEXT),
            };
            p.fill_round(*r, 10.0, bg, 1.0);
            p.text(label, *r, 13.0, 600, Align::Center, fg);
        }
        p.fill_round(R::new(382.0, GROUP_Y, 346.0, ITEM_H * 4.0), 12.0, 0x23242e, 1.0);
        for (i, (a, b)) in [
            ("Add a point", "Double-click"),
            ("Move point or flat", "Drag"),
            ("Remove a point", "Right-click"),
            ("Undo / Redo", "Ctrl Z / Ctrl Y"),
        ]
        .into_iter()
        .enumerate()
        {
            let r = R::new(392.0, GROUP_Y + ITEM_H * i as f32, 326.0, ITEM_H);
            if i > 0 {
                p.rt.FillRectangle(&rf(r.x, r.y, r.r(), r.y + 1.0), p.b(0x333540, 1.0));
            }
            p.text(a, r, 13.0, 400, Align::Left, TEXT);
            p.text(b, r, 12.0, 400, Align::Right, 0xc1c2cf);
        }
    }
}

fn logging() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("NIGHT_LIGHT_LOG").is_some())
}

fn brighten(c: u32, f: f32) -> u32 {
    let ch = |s: u32| ((((c >> s) & 0xff) as f32 * f).round().min(255.0) as u32) << s;
    ch(16) | ch(8) | ch(0)
}

fn defer_release() {
    // Runs after the panel borrow ends (see wndproc).
    RELEASE.with(|r| r.set(true));
}

thread_local! {
    static RELEASE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Drawing helpers over one frame's render target.
struct Painter<'a> {
    rt: &'a ID2D1RenderTarget,
    gfx: &'a Gfx,
    brush: &'a ID2D1SolidColorBrush,
}

impl Painter<'_> {
    fn b(&self, rgb: u32, a: f32) -> &ID2D1SolidColorBrush {
        unsafe { self.brush.SetColor(&col(rgb, a)) };
        self.brush
    }

    unsafe fn fill_round(&self, r: R, radius: f32, rgb: u32, a: f32) {
        self.rt.FillRoundedRectangle(&D2D1_ROUNDED_RECT { rect: r.d2d(), radiusX: radius, radiusY: radius }, self.b(rgb, a));
    }

    unsafe fn stroke_round(&self, r: R, radius: f32, width: f32, rgb: u32, a: f32) {
        self.rt.DrawRoundedRectangle(
            &D2D1_ROUNDED_RECT { rect: r.d2d(), radiusX: radius, radiusY: radius },
            self.b(rgb, a),
            width,
            None,
        );
    }

    unsafe fn circle(&self, x: f32, y: f32, r: f32, rgb: u32, a: f32) {
        self.rt.FillEllipse(&D2D1_ELLIPSE { point: v2(x, y), radiusX: r, radiusY: r }, self.b(rgb, a));
    }

    unsafe fn text(&self, s: &str, r: R, size: f32, weight: u32, align: Align, rgb: u32) {
        let t: Vec<u16> = s.encode_utf16().collect();
        let f = self.gfx.format(size, weight, align);
        self.rt.DrawText(&t, &f, &r.d2d(), self.b(rgb, 1.0), D2D1_DRAW_TEXT_OPTIONS_NONE, DWRITE_MEASURING_MODE_NATURAL);
    }

    /// Text with CSS letter-spacing (the titles).
    unsafe fn text_spaced(&self, s: &str, r: R, size: f32, weight: u32, spacing: f32, rgb: u32) {
        let t: Vec<u16> = s.encode_utf16().collect();
        let f = self.gfx.format(size, weight, Align::Left);
        let Ok(layout) = self.gfx.dw.CreateTextLayout(&t, &f, r.w, r.h) else { return };
        if let Ok(l1) = layout.cast::<IDWriteTextLayout1>() {
            let _ = l1.SetCharacterSpacing(0.0, spacing, 0.0, DWRITE_TEXT_RANGE { startPosition: 0, length: t.len() as u32 });
        }
        self.rt.DrawTextLayout(v2(r.x, r.y), &layout, self.b(rgb, 1.0), D2D1_DRAW_TEXT_OPTIONS_NONE);
    }

    /// An SVG icon at (x, y), scaled from its viewBox.
    unsafe fn icon(&self, d: &'static str, x: f32, y: f32, scale: f32, stroke: f32, rgb: u32, filled: bool) {
        let Some(g) = self.gfx.icon(d, filled) else { return };
        self.rt.SetTransform(&affine(scale, x, y));
        if filled {
            self.rt.FillGeometry(&g, self.b(rgb, 1.0), None);
        } else {
            self.rt.DrawGeometry(&g, self.b(rgb, 1.0), stroke, &self.gfx.round);
        }
        self.rt.SetTransform(&identity());
    }

    /// The curve's colour: warm orange, turning red in the bottom fifth.
    unsafe fn gradient(&self, top: u32, bottom: u32) -> Option<ID2D1LinearGradientBrush> {
        let stops = [
            D2D1_GRADIENT_STOP { position: 0.78, color: col(top, 1.0) },
            D2D1_GRADIENT_STOP { position: 1.0, color: col(bottom, 1.0) },
        ];
        let coll = self.rt.CreateGradientStopCollection(&stops, D2D1_GAMMA_2_2, D2D1_EXTEND_MODE_CLAMP).ok()?;
        let props = D2D1_LINEAR_GRADIENT_BRUSH_PROPERTIES { startPoint: v2(0.0, PLOT.y), endPoint: v2(0.0, PLOT.b()) };
        self.rt.CreateLinearGradientBrush(&props, None, &coll).ok()
    }

    /// The toggle switch at the right of a settings row.
    unsafe fn switch(&self, row: R, on: bool) {
        let r = R::new(row.r() - 42.0, row.cy() - 12.0, 42.0, 24.0);
        self.fill_round(r, 12.0, if on { ACCENT } else { 0x545466 }, 1.0);
        let kx = r.x + 4.0 + 8.0 + if on { 18.0 } else { 0.0 };
        self.circle(kx, r.cy(), 8.0, if on { 0x251917 } else { 0xffffff }, 1.0);
    }

    unsafe fn notice(&self, text: &str) {
        let w = (self.gfx.measure(text, 12.0, 400) + 20.0).min(220.0);
        let r = R::new(610.0 - w, 7.0, w, 30.0);
        self.fill_round(r, 14.0, 0x34364c, 1.0);
        self.text(text, R::new(r.x + 10.0, r.y, r.w - 20.0, r.h), 12.0, 400, Align::Left, TEXT);
    }
}

// ---- window procedure -------------------------------------------------------------------------

fn register_class() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| unsafe {
        let wc = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            style: CS_DBLCLKS,
            lpfnWndProc: Some(wndproc),
            hInstance: hinstance(),
            hbrBackground: CreateSolidBrush(COLORREF(0x0020_1918)),
            lpszClassName: CLASS,
            ..Default::default()
        };
        RegisterClassExW(&wc);
    });
}

fn lparam_xy(lp: LPARAM, scale: f32) -> (f32, f32) {
    let x = (lp.0 & 0xffff) as u16 as i16 as f32;
    let y = ((lp.0 >> 16) & 0xffff) as u16 as i16 as f32;
    (x / scale, y / scale)
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    // Frameless, but keeps the DWM shadow and rounded corners: no non-client area,
    // and every point is client (no resize edges).
    match msg {
        WM_NCCALCSIZE if wp.0 != 0 => return LRESULT(0),
        WM_NCHITTEST => return LRESULT(HTCLIENT as isize),
        WM_ERASEBKGND => return LRESULT(1),
        _ => {}
    }
    let handled = with_panel(|p| {
        if p.hwnd != hwnd {
            return None;
        }
        let s = p.scale();
        Some(match msg {
            WM_PAINT => {
                let mut ps = PAINTSTRUCT::default();
                BeginPaint(hwnd, &mut ps);
                p.paint();
                let _ = EndPaint(hwnd, &ps);
                LRESULT(0)
            }
            WM_SIZE => {
                p.resize();
                LRESULT(0)
            }
            WM_DPICHANGED => {
                let r = &*(lp.0 as *const RECT);
                p.move_to(MonitorFromRect(r, MONITOR_DEFAULTTONEAREST), (wp.0 & 0xffff) as u32);
                LRESULT(0)
            }
            WM_DISPLAYCHANGE => {
                let mon = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
                let (mut dpi, mut dpi_y) = (96u32, 96u32);
                let _ = GetDpiForMonitor(mon, MDT_EFFECTIVE_DPI, &mut dpi, &mut dpi_y);
                p.move_to(mon, dpi);
                LRESULT(0)
            }
            WM_ACTIVATE => {
                if (wp.0 & 0xffff) as u32 == WA_INACTIVE && std::env::var_os("NIGHT_LIGHT_KEEP_OPEN").is_none() {
                    // Like a tray flyout: clicking elsewhere closes it.
                    defer(Deferred::Close(true));
                }
                LRESULT(0)
            }
            WM_MOUSEMOVE => {
                let (x, y) = lparam_xy(lp, s);
                p.on_mouse_move(x, y);
                LRESULT(0)
            }
            WM_MOUSELEAVE => {
                p.tracking = false;
                p.set_tip("");
                if p.ui.hover != Id::None {
                    p.ui.hover = Id::None;
                    p.invalidate();
                }
                LRESULT(0)
            }
            WM_LBUTTONDOWN => {
                let (x, y) = lparam_xy(lp, s);
                p.on_mouse_down(x, y);
                LRESULT(0)
            }
            WM_LBUTTONDBLCLK => {
                let (x, y) = lparam_xy(lp, s);
                p.on_double_click(x, y);
                LRESULT(0)
            }
            WM_LBUTTONUP => {
                let (x, y) = lparam_xy(lp, s);
                p.on_mouse_up(x, y);
                LRESULT(0)
            }
            WM_RBUTTONUP => {
                let (x, y) = lparam_xy(lp, s);
                p.on_right_click(x, y);
                LRESULT(0)
            }
            WM_CAPTURECHANGED => {
                // Lost the pointer mid-drag (not our own release): undo the drag.
                if HWND(lp.0 as *mut _) != hwnd {
                    p.cancel_drag();
                    if p.ui.sliding {
                        p.finish_slider();
                    }
                    p.ui.pressed = Id::None;
                }
                LRESULT(0)
            }
            WM_SETCURSOR if (lp.0 & 0xffff) as u32 == HTCLIENT => {
                let id = if p.ui.drag.is_some() { p.ui.pressed } else { p.ui.hover };
                let cursor = match id {
                    Id::Dot(_) => IDC_HAND,
                    Id::Plateau(_) => IDC_SIZENS,
                    Id::Plot => IDC_CROSS,
                    Id::Hours => IDC_IBEAM,
                    Id::Slider | Id::Pause if p.ui.enabled => IDC_HAND,
                    Id::Slider | Id::Pause | Id::None | Id::Menu => IDC_ARROW,
                    _ => IDC_HAND,
                };
                if let Ok(c) = LoadCursorW(None, cursor) {
                    SetCursor(Some(c));
                }
                LRESULT(1)
            }
            WM_KEYDOWN | WM_SYSKEYDOWN => {
                let repeat = lp.0 & (1 << 30) != 0;
                if p.on_key(wp.0 as u16, repeat) {
                    LRESULT(0)
                } else {
                    DefWindowProcW(hwnd, msg, wp, lp)
                }
            }
            WM_CHAR => {
                if let Some(c) = char::from_u32(wp.0 as u32) {
                    p.on_char(c);
                }
                LRESULT(0)
            }
            WM_TIMER => {
                match wp.0 {
                    T_ANIM => p.step_anim(),
                    T_NOTICE => {
                        let _ = KillTimer(Some(hwnd), T_NOTICE);
                        p.hide_notice();
                    }
                    T_RESET => p.cancel_reset(),
                    T_RESUME => {
                        let _ = KillTimer(Some(hwnd), T_RESUME);
                        p.check_resume();
                    }
                    T_UPDATE => {
                        let _ = KillTimer(Some(hwnd), T_UPDATE);
                        // Only now: a panel closed within 4 s leaves the check to the next one.
                        AUTO_CHECKED.store(true, Ordering::SeqCst);
                        p.check_updates(true);
                    }
                    T_SLIDE => p.finish_slider(),
                    _ => {}
                }
                LRESULT(0)
            }
            WM_APP_GAMMA => {
                if let Some(res) = p.writer.as_ref().and_then(|w| w.take_result()) {
                    p.report(&res);
                }
                LRESULT(0)
            }
            WM_APP_UPDATE => {
                p.update_done(wp.0 != 0);
                LRESULT(0)
            }
            WM_APP_INSTALL => {
                p.install_done();
                LRESULT(0)
            }
            WM_CLOSE => {
                defer(Deferred::Close(false));
                LRESULT(0)
            }
            _ => DefWindowProcW(hwnd, msg, wp, lp),
        })
    })
    .flatten();
    if RELEASE.with(|r| r.replace(false)) {
        let _ = ReleaseCapture();
    }
    if let Some(n) = PENDING_NOTICE.with(|n| n.borrow_mut().take()) {
        with_panel(|p| p.notify(&n));
    }
    run_deferred();
    handled.unwrap_or_else(|| DefWindowProcW(hwnd, msg, wp, lp))
}

/// The tip text for a point (its accessible name in the web panel).
#[allow(dead_code)]
fn describe(p: Pt) -> String {
    format!("{} {}K {}", clock(p.t), round_k(p.k), name_of(p.k))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pts(v: &[(f64, f64)]) -> Vec<Pt> {
        v.iter().map(|&(t, k)| Pt { t, k }).collect()
    }

    #[test]
    fn plateaus_match_the_web_panel() {
        // The starter curve: one flat day span and one flat night span that wraps.
        let p = pts(&[(300.0, 2300.0), (540.0, 6500.0), (960.0, 6500.0), (1170.0, 3400.0), (1350.0, 2300.0)]);
        let z = plateaus(&p);
        // Measured in the browser: 324.6,85.9,162.8 / 674.5,243.0,20.2 / 91.3,243.0,110.9.
        let want = [(1, 324.6, 85.9, 162.8), (4, 674.5, 243.0, 20.2), (4, 91.3, 243.0, 110.9)];
        assert_eq!(z.len(), want.len());
        for ((i, r, _), (wi, wx, wy, ww)) in z.iter().zip(want) {
            assert_eq!(*i, wi);
            assert!((r.x - wx).abs() < 0.6 && (r.y - wy).abs() < 0.6 && (r.w - ww).abs() < 0.6, "{r:?}");
        }
    }

    #[test]
    fn the_whole_panel_fits_every_work_area() {
        // Screen size, scale %, taskbar height in DIPs.
        for (w, h) in [(1366, 768), (1280, 720), (1920, 1080), (2560, 1440), (3840, 2160), (1080, 1920)] {
            for scale in [100, 125, 150, 175, 200, 250, 300] {
                let area = RECT { left: -w, top: 0, right: 0, bottom: h - 48 * scale / 100 };
                let want = 96 * scale as u32 / 100;
                let (dpi, x, y, pw, ph) = place(want, &area);
                assert!(x >= area.left && y >= area.top, "{w}x{h} at {scale}%: {x},{y}");
                assert!(x + pw <= area.right && y + ph <= area.bottom, "{w}x{h} at {scale}%");
                assert!(dpi <= want);
            }
        }
        // Where it fits, the monitor's own scale is used.
        let laptop = RECT { left: 0, top: 0, right: 1366, bottom: 720 };
        assert_eq!(place(96, &laptop), (96, 604, 308, 750, 400));
    }

    #[test]
    fn insert_goes_halfway_to_the_next_point() {
        let p = pts(&[(300.0, 2300.0), (301.5, 2300.0), (1400.0, 6500.0), (1439.0, 6500.0)]);
        assert_eq!(gap_after(&p, 0), None);
        assert_eq!(gap_after(&p, 1), Some(850.75));
        assert_eq!(gap_after(&p, 2), Some(1419.5));
        assert_eq!(gap_after(&p, 3), None);
    }

    /// A panel with no window: it can be driven and painted, but never shown,
    /// and it has no writer, so no display is touched.
    fn windowless() -> Panel {
        Panel {
            hwnd: HWND::default(),
            dpi: 96,
            backend: Backend::Software,
            gfx: Gfx::new().unwrap(),
            rt: None,
            brush: None,
            writer: None,
            tracking: false,
            tip: HWND::default(),
            tip_text: vec![0],
            ui: Ui::from_settings(),
        }
    }

    #[test]
    fn delete_while_dragging_a_point_is_ignored() {
        let mut p = windowless();
        let last = p.ui.points.len() - 1;
        let at = p.ui.points[last];
        p.ui.focus = Id::Dot(last);
        p.ui.drag = Some(Drag::Dot { i: last, x0: 0.0, y0: 0.0, t0: at.t, k0: at.k, changed: false });
        assert!(p.on_key(VK_DELETE.0, false));
        assert_eq!(p.ui.points.len(), last + 1);
        p.drag_to(5.0, 5.0); // used to index past the end and crash the app
    }

    #[test]
    fn grayscale_is_reachable_with_night_light_on_or_off() {
        let mut p = windowless();
        for on in [true, false] {
            p.ui.enabled = on;
            assert_eq!(p.hit(GRAY_R.cx(), GRAY_R.cy()), Id::Gray);
            assert!(p.focus_order().contains(&Id::Gray));
            assert!(!p.tip_at(Id::Gray, GRAY_R.cx(), GRAY_R.cy()).is_empty());
        }
    }

    #[test]
    fn labels_fit_their_boxes() {
        let g = Gfx::new().unwrap();
        for (text, size, weight, room) in [
            ("✓ Grayscale", 12.0, 600, GRAY_R.w - 12.0),
            ("Pause ▾", 12.0, 600, PAUSE.w - 8.0),
            ("100%", 13.0, 600, PERCENT.w),
            ("8888.8", 13.0, 400, HOURS_R.w - 18.0),
            ("Turn off", 13.0, 600, TURN_OFF_R.w - 12.0),
            ("Settings file was damaged", 12.0, 400, 200.0),
            ("Another color filter is on", 12.0, 400, 200.0),
            ("Enter a positive number of hours.", 12.0, 400, 200.0),
            ("Off until 28 Sep 00:00", 12.0, 400, UNTIL_R.w),
        ] {
            assert!(g.measure(text, size, weight) <= room, "{text}: {} > {room}", g.measure(text, size, weight));
        }
        for (a, b) in [(SLIDER, PERCENT), (PERCENT, GRAY_R), (GRAY_R, PAUSE)] {
            assert!(a.r() < b.x);
        }
    }

    /// Paints every view into memory at 100, 150 and 200% and saves bitmaps:
    /// `NIGHT_LIGHT_VIEWS=<folder> cargo test paint_views -- --ignored`.
    #[test]
    #[ignore]
    fn paint_views() {
        let dir = std::path::PathBuf::from(std::env::var("NIGHT_LIGHT_VIEWS").unwrap());
        let mut p = windowless();
        for scale in [100u32, 150, 200] {
            for view in ["main", "off", "menu", "settings", "more"] {
                p.ui = Ui::from_settings();
                p.ui.points = pts(&[(300.0, 2300.0), (540.0, 6500.0), (960.0, 6500.0), (1170.0, 3400.0), (1439.0, 2300.0)]);
                match view {
                    "main" => p.ui.hover = Id::Dot(4),
                    "off" => {
                        p.ui.enabled = false;
                        p.ui.resume_at = now_ms() + 9.0e7;
                        (p.ui.focus, p.ui.focus_visible) = (Id::Gray, true);
                    }
                    "menu" => {
                        p.ui.menu = Some(Id::Pause);
                        p.ui.focus = Id::Hours;
                        p.ui.hours = "8888.8".into();
                        p.ui.notice = Some("Enter a positive number of hours.".into());
                    }
                    "settings" => {
                        p.ui.prefs = true;
                        p.ui.reset_phase = [Phase::Undo, Phase::Confirm];
                    }
                    _ => {
                        (p.ui.prefs, p.ui.advanced) = (true, true);
                        p.ui.hardware = "Display limited the filter strength".into();
                    }
                }
                let bmp = unsafe { snapshot(&p, scale) };
                std::fs::write(dir.join(format!("{view}-{scale}.bmp")), bmp).unwrap();
            }
        }
    }

    /// Paints into a memory bitmap and returns it as a .bmp file.
    unsafe fn snapshot(p: &Panel, scale: u32) -> Vec<u8> {
        let (w, h) = (W as i32 * scale as i32 / 100, H as i32 * scale as i32 / 100);
        let head = BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: w,
            biHeight: -h,
            biPlanes: 1,
            biBitCount: 32,
            ..Default::default()
        };
        let info = BITMAPINFO { bmiHeader: head, ..Default::default() };
        let mut bits = std::ptr::null_mut();
        let dc = CreateCompatibleDC(None);
        let bmp = CreateDIBSection(Some(dc), &info, DIB_RGB_COLORS, &mut bits, None, 0).unwrap();
        let old = SelectObject(dc, bmp.into());
        let props = D2D1_RENDER_TARGET_PROPERTIES {
            r#type: D2D1_RENDER_TARGET_TYPE_SOFTWARE,
            pixelFormat: D2D1_PIXEL_FORMAT {
                format: windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM,
                alphaMode: D2D1_ALPHA_MODE_IGNORE,
            },
            dpiX: 96.0 * scale as f32 / 100.0,
            dpiY: 96.0 * scale as f32 / 100.0,
            ..Default::default()
        };
        let rt = p.gfx.d2d.CreateDCRenderTarget(&props).unwrap();
        rt.BindDC(dc, &RECT { left: 0, top: 0, right: w, bottom: h }).unwrap();
        let brush = rt.CreateSolidColorBrush(&col(0, 1.0), None).unwrap();
        rt.BeginDraw();
        p.paint_view(&Painter { rt: &rt, gfx: &p.gfx, brush: &brush });
        rt.EndDraw(None, None).unwrap();
        let _ = GdiFlush();
        let len = (w * h * 4) as usize;
        let mut out = b"BM".to_vec();
        out.extend((54 + len as u32).to_le_bytes());
        out.extend(0u32.to_le_bytes());
        out.extend(54u32.to_le_bytes());
        out.extend(std::slice::from_raw_parts(&head as *const _ as *const u8, 40));
        out.extend(std::slice::from_raw_parts(bits as *const u8, len));
        SelectObject(dc, old);
        let _ = DeleteObject(bmp.into());
        let _ = DeleteDC(dc);
        out
    }

    #[test]
    fn plot_maps_like_the_svg() {
        assert!((x_of(720.0) - (PLOT.x + PLOT.w / 2.0)).abs() < 1e-3);
        assert!((y_of(6500.0) - PLOT.y).abs() < 1e-3);
        assert!((y_of(1200.0) - PLOT.b()).abs() < 1e-3);
    }

    #[test]
    fn clock_and_names() {
        assert_eq!(clock(-1.0), "23:59");
        assert_eq!(clock(1440.0), "00:00");
        assert_eq!(round_k(3424.0), 3400);
        assert_eq!(describe(Pt { t: 300.0, k: 2300.0 }), "05:00 2300K Candlelight");
    }

    #[test]
    fn loads_and_cleans_saved_points() {
        let c = schedule::ScheduleConfig {
            mode: "curve".into(),
            points: Some(vec![
                CurvePoint { t: 600.0, k: 9000.0, ..Default::default() },
                CurvePoint { t: 600.4, k: 3000.0, ..Default::default() },
                CurvePoint { t: -5.0, k: 1000.0, ..Default::default() },
            ]),
            ..Default::default()
        };
        let p = load_points(&c);
        assert_eq!(p.len(), 2);
        assert_eq!((p[0].t, p[0].k), (0.0, 1200.0));
        assert_eq!((p[1].t, p[1].k), (600.0, 6500.0));
    }
}
