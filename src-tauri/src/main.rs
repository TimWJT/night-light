// Night Light — native circadian display gamma controller.
//
// Applies Planckian blackbody color temperature and brightness to the display
// hardware lookup table (LUT) via Win32 GDI `SetDeviceGammaRamp`.
//
// Design notes:
// - On startup each display's current ramp is snapshotted (`GetDeviceGammaRamp`)
//   and used as the baseline. Warmth is applied *on top of* that baseline, so an
//   ICC calibration survives, and the baseline is what gets put back on exit.
//   A snapshot that is far from linear (e.g. a warm ramp left behind by a crash)
//   is not trusted; the linear identity ramp is used instead.
// - Every LUT write goes through one mutex and carries a sequence number from
//   the UI, so a slow, older request can never land after a newer one, and
//   nothing can be written after shutdown has restored the baseline.
// - Windows rejects ramps that stray too far from linear unless the
//   `GdiIcmGammaRange` registry value is raised. When a ramp is rejected we
//   binary-search for the strongest blend between baseline and target that the
//   driver accepts, and report that strength to the UI instead of pretending
//   the full color was applied.
// - The baseline is restored on window close, on `RunEvent::Exit`, from a
//   panic hook, and when the updater or `relaunch` exits the process directly
//   (both call `cleanup_before_exit`, which drops `ExitGuard`). A hard kill
//   (Task Manager) cannot be intercepted; the next
//   launch detects the leftover ramp and does not adopt it as the baseline.

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod schedule;
mod ticks;

use serde::Serialize;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use tauri::{Emitter, Manager, RunEvent, State};

pub const LUT_LEN: usize = 256;

/// A snapshot whose entries all lie within this distance of linear is
/// treated as a genuine calibration curve and adopted as the baseline.
const BASELINE_TOLERANCE: u16 = 6554; // ~10% of full scale

/// Binary-search iterations when the driver rejects the requested ramp.
const LIMIT_SEARCH_STEPS: u32 = 7;

/// How long to wait before retrying a display whose driver rejected a ramp
/// (avoids hammering permanently unsupported/HDR displays every 5s while still
/// recovering from transient failures like UAC prompts or monitor sleep).
const FAILED_RETRY_COOLDOWN: std::time::Duration = std::time::Duration::from_secs(60);

/// A read-back ramp within this distance of what we wrote counts as unchanged
/// (drivers may round entries).
const REASSERT_TOLERANCE: u16 = 512;

/// After a resume from sleep or a change in the set of displays, failed
/// displays are retried on every reassert tick (not every 60s) for this long,
/// because that is exactly when transient failures clear up.
const SETTLE_WINDOW: std::time::Duration = std::time::Duration::from_secs(60);

// ---------------------------------------------------------------------------
// Color math
// ---------------------------------------------------------------------------

#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GammaRamp {
    pub red: [u16; LUT_LEN],
    pub green: [u16; LUT_LEN],
    pub blue: [u16; LUT_LEN],
}

impl GammaRamp {
    pub fn zeroed() -> Self {
        GammaRamp {
            red: [0; LUT_LEN],
            green: [0; LUT_LEN],
            blue: [0; LUT_LEN],
        }
    }

    /// The linear identity ramp (`i * 257`): 0 at index 0, 65535 at 255.
    pub fn identity() -> Self {
        let mut ramp = Self::zeroed();
        for i in 0..LUT_LEN {
            let v = (i as u16) * 257;
            ramp.red[i] = v;
            ramp.green[i] = v;
            ramp.blue[i] = v;
        }
        ramp
    }

    /// Scales each channel of `base` by a multiplier in `[0, 1]`.
    pub fn scaled(base: &GammaRamp, r: f64, g: f64, b: f64) -> Self {
        let scale = |v: u16, m: f64| ((v as f64) * m.clamp(0.0, 1.0)).round() as u16;
        let mut ramp = Self::zeroed();
        for i in 0..LUT_LEN {
            ramp.red[i] = scale(base.red[i], r);
            ramp.green[i] = scale(base.green[i], g);
            ramp.blue[i] = scale(base.blue[i], b);
        }
        ramp
    }

    /// Linear interpolation: `t = 0` is `from`, `t = 1` is `to`.
    pub fn blend(from: &GammaRamp, to: &GammaRamp, t: f64) -> Self {
        let t = t.clamp(0.0, 1.0);
        let mix = |a: u16, b: u16| ((a as f64) + ((b as f64) - (a as f64)) * t).round() as u16;
        let mut ramp = Self::zeroed();
        for i in 0..LUT_LEN {
            ramp.red[i] = mix(from.red[i], to.red[i]);
            ramp.green[i] = mix(from.green[i], to.green[i]);
            ramp.blue[i] = mix(from.blue[i], to.blue[i]);
        }
        ramp
    }

    /// Largest absolute distance of any entry from the identity ramp.
    pub fn max_deviation_from_identity(&self) -> u16 {
        let mut worst = 0u16;
        for i in 0..LUT_LEN {
            let id = (i as u16) * 257;
            for v in [self.red[i], self.green[i], self.blue[i]] {
                worst = worst.max(v.abs_diff(id));
            }
        }
        worst
    }

    /// A ramp is a plausible baseline if it is close to linear and
    /// non-decreasing on every channel.
    pub fn is_plausible_baseline(&self) -> bool {
        let monotonic = |c: &[u16; LUT_LEN]| c.windows(2).all(|w| w[1] >= w[0]);
        self.max_deviation_from_identity() <= BASELINE_TOLERANCE
            && monotonic(&self.red)
            && monotonic(&self.green)
            && monotonic(&self.blue)
    }
}

/// Converts a color temperature in Kelvin (1000..=10000) to normalized RGB
/// multipliers in `[0.0, 1.0]`, anchored so 6500K is exact `(1.0, 1.0, 1.0)`.
/// (Tanner Helland's fit to the Planckian locus, renormalized at 6500K.)
pub fn kelvin_to_rgb(kelvin: u32) -> (f64, f64, f64) {
    let k = kelvin.clamp(1000, 10000) as f64;
    if k >= 6500.0 {
        return (1.0, 1.0, 1.0);
    }
    let t = k / 100.0;

    let raw_g = 99.4708025861 * t.ln() - 161.1195681661;
    let max_g = 99.4708025861 * 65.0_f64.ln() - 161.1195681661;
    let g = (raw_g / max_g).clamp(0.0, 1.0);

    let b = if t <= 19.0 {
        0.0
    } else {
        let raw_b = 138.5177312231 * (t - 10.0).ln() - 305.0447927307;
        let max_b = 138.5177312231 * 55.0_f64.ln() - 305.0447927307;
        (raw_b / max_b).clamp(0.0, 1.0)
    };

    (1.0, g, b)
}

/// White-point channel multipliers (before brightness) for a request.
pub fn effect_multipliers(kelvin: u32, effect: &str) -> (f64, f64, f64) {
    match effect {
        "curve" => {
            let angle = (kelvin.clamp(1200, 6500) - 1200) as f64 / 5300.0 * std::f64::consts::FRAC_PI_2;
            (1.0, angle.sin(), 1.0 - angle.cos())
        }
        "darkroom" => (1.0, 0.0, 0.0),
        "movie" => kelvin_to_rgb(4200),
        _ => kelvin_to_rgb(kelvin),
    }
}

/// Builds a linear 256-entry ramp for `(r, g, b)` multipliers and a brightness
/// percentage (`20..=100`).
pub fn build_gamma_ramp(r: f64, g: f64, b: f64, brightness_pct: f64) -> GammaRamp {
    let pct = if brightness_pct.is_finite() { brightness_pct } else { 100.0 };
    let dim = pct.clamp(20.0, 100.0) / 100.0;
    GammaRamp::scaled(&GammaRamp::identity(), r * dim, g * dim, b * dim)
}

// ---------------------------------------------------------------------------
// Display backends
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DisplayId {
    /// A `\\.\DISPLAYn` device name (NUL-terminated UTF-16).
    Device([u16; 32]),
    /// The whole-screen DC, used when enumeration finds nothing.
    Screen,
}

#[derive(Clone, Debug)]
pub struct DisplayInfo {
    pub id: DisplayId,
    pub label: String,
}

pub trait DisplayBackend: Send + Sync + 'static {
    fn displays(&self) -> Vec<DisplayInfo>;
    fn get_ramp(&self, id: &DisplayId) -> Option<GammaRamp>;
    fn set_ramp(&self, id: &DisplayId, ramp: &GammaRamp) -> bool;
}

#[cfg(target_os = "windows")]
mod win32 {
    use super::{DisplayBackend, DisplayId, DisplayInfo, GammaRamp};
    use std::ffi::c_void;
    use std::ptr;

    #[repr(C)]
    struct DisplayDeviceW {
        cb: u32,
        device_name: [u16; 32],
        device_string: [u16; 128],
        state_flags: u32,
        device_id: [u16; 128],
        device_key: [u16; 128],
    }

    const DISPLAY_DEVICE_ACTIVE: u32 = 0x0000_0001;
    const DISPLAY_DEVICE_MIRRORING_DRIVER: u32 = 0x0000_0008;

    #[link(name = "gdi32")]
    extern "system" {
        fn CreateDCW(
            driver: *const u16,
            device: *const u16,
            port: *const u16,
            devmode: *const c_void,
        ) -> *mut c_void;
        fn DeleteDC(hdc: *mut c_void) -> i32;
        fn SetDeviceGammaRamp(hdc: *mut c_void, ramp: *const c_void) -> i32;
        fn GetDeviceGammaRamp(hdc: *mut c_void, ramp: *mut c_void) -> i32;
    }

    #[link(name = "user32")]
    extern "system" {
        fn GetDC(hwnd: *mut c_void) -> *mut c_void;
        fn ReleaseDC(hwnd: *mut c_void, hdc: *mut c_void) -> i32;
        fn EnumDisplayDevicesW(
            device: *const u16,
            index: u32,
            out: *mut DisplayDeviceW,
            flags: u32,
        ) -> i32;
    }

    fn utf16_z_to_string(buf: &[u16]) -> String {
        let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
        String::from_utf16_lossy(&buf[..end])
    }

    /// Runs `f` with a device context for `id`, releasing it afterwards.
    fn with_dc<T>(id: &DisplayId, f: impl FnOnce(*mut c_void) -> T) -> Option<T> {
        // SAFETY: the DC is created and released here and never escapes `f`.
        unsafe {
            match id {
                DisplayId::Device(name) => {
                    let hdc = CreateDCW(ptr::null(), name.as_ptr(), ptr::null(), ptr::null());
                    if hdc.is_null() {
                        return None;
                    }
                    let out = f(hdc);
                    DeleteDC(hdc);
                    Some(out)
                }
                DisplayId::Screen => {
                    let hdc = GetDC(ptr::null_mut());
                    if hdc.is_null() {
                        return None;
                    }
                    let out = f(hdc);
                    ReleaseDC(ptr::null_mut(), hdc);
                    Some(out)
                }
            }
        }
    }

    pub struct Win32Backend;

    impl DisplayBackend for Win32Backend {
        fn displays(&self) -> Vec<DisplayInfo> {
            let mut out = Vec::new();
            for index in 0..64 {
                let mut dev = DisplayDeviceW {
                    cb: std::mem::size_of::<DisplayDeviceW>() as u32,
                    device_name: [0; 32],
                    device_string: [0; 128],
                    state_flags: 0,
                    device_id: [0; 128],
                    device_key: [0; 128],
                };
                // SAFETY: `dev` is a correctly sized, writable DISPLAY_DEVICEW.
                if unsafe { EnumDisplayDevicesW(ptr::null(), index, &mut dev, 0) } == 0 {
                    break;
                }
                let flags = dev.state_flags;
                if flags & DISPLAY_DEVICE_ACTIVE == 0 || flags & DISPLAY_DEVICE_MIRRORING_DRIVER != 0 {
                    continue;
                }
                let port = utf16_z_to_string(&dev.device_name).replace(r"\\.\", "");
                let adapter = utf16_z_to_string(&dev.device_string);
                let label = if adapter.is_empty() { port } else { format!("{port} ({adapter})") };
                out.push(DisplayInfo { id: DisplayId::Device(dev.device_name), label });
            }
            if out.is_empty() {
                out.push(DisplayInfo { id: DisplayId::Screen, label: "Primary display".into() });
            }
            out
        }

        fn get_ramp(&self, id: &DisplayId) -> Option<GammaRamp> {
            with_dc(id, |hdc| {
                let mut ramp = GammaRamp::zeroed();
                // SAFETY: `ramp` is a #[repr(C)] 3x256 u16 array, the layout GDI expects.
                let ok = unsafe { GetDeviceGammaRamp(hdc, &mut ramp as *mut GammaRamp as *mut c_void) };
                (ok != 0).then_some(ramp)
            })
            .flatten()
        }

        fn set_ramp(&self, id: &DisplayId, ramp: &GammaRamp) -> bool {
            with_dc(id, |hdc| {
                // SAFETY: as above; GDI only reads the buffer.
                unsafe { SetDeviceGammaRamp(hdc, ramp as *const GammaRamp as *const c_void) != 0 }
            })
            .unwrap_or(false)
        }
    }
}

/// Backend for platforms without a GDI gamma API: nothing is ever written.
#[allow(dead_code)]
pub struct NullBackend;

impl DisplayBackend for NullBackend {
    fn displays(&self) -> Vec<DisplayInfo> {
        Vec::new()
    }
    fn get_ramp(&self, _id: &DisplayId) -> Option<GammaRamp> {
        None
    }
    fn set_ramp(&self, _id: &DisplayId, _ramp: &GammaRamp) -> bool {
        false
    }
}

#[cfg(target_os = "windows")]
type PlatformBackend = win32::Win32Backend;
#[cfg(target_os = "windows")]
fn platform_backend() -> PlatformBackend {
    win32::Win32Backend
}

#[cfg(not(target_os = "windows"))]
type PlatformBackend = NullBackend;
#[cfg(not(target_os = "windows"))]
fn platform_backend() -> PlatformBackend {
    NullBackend
}

/// Writes `target`, or failing that the strongest blend from `base` toward
/// `target` that the driver accepts. Returns the strength actually installed
/// (`1.0` = exactly `target`), or `None` if nothing at all was accepted.
///
/// Accepted strengths only ever increase during the search, so the screen
/// moves monotonically toward the target rather than flickering.
pub fn write_with_limit<B: DisplayBackend>(
    backend: &B,
    id: &DisplayId,
    base: &GammaRamp,
    target: &GammaRamp,
) -> Option<f64> {
    if backend.set_ramp(id, target) {
        return Some(1.0);
    }
    let (mut lo, mut hi) = (0.0_f64, 1.0_f64);
    let mut installed = None;
    for _ in 0..LIMIT_SEARCH_STEPS {
        let mid = (lo + hi) / 2.0;
        if backend.set_ramp(id, &GammaRamp::blend(base, target, mid)) {
            lo = mid;
            installed = Some(mid);
        } else {
            hi = mid;
        }
    }
    if installed.is_none() && backend.set_ramp(id, base) {
        installed = Some(0.0);
    }
    installed
}

/// Steps tried below the previous strength when a new target is rejected there.
const LIMIT_STEP_DOWN: u32 = 32;
/// Bisection steps used to refine the strength found from a hint.
const LIMIT_REFINE_STEPS: u32 = 4;

/// Like `write_with_limit`, but starts from `hint`, the strength this display
/// accepted for the previous request. During a fade the next target is only a
/// little warmer, so the limit barely moves. The plain search starts at half
/// strength, which visibly flashes the screen less warm on every tick; this
/// version only ever installs ramps in rising order from near the hint, so the
/// screen never jumps back toward neutral before settling.
pub fn write_with_limit_from<B: DisplayBackend>(
    backend: &B,
    id: &DisplayId,
    base: &GammaRamp,
    target: &GammaRamp,
    hint: Option<f64>,
) -> Option<f64> {
    let Some(h) = hint.filter(|h| h.is_finite() && *h > 0.0) else {
        return write_with_limit(backend, id, base, target);
    };
    if backend.set_ramp(id, target) {
        return Some(1.0);
    }
    // A hint of 1.0 (the last request fit in full) still walks down from the
    // top, so the first limited tick of a fade doesn't flash to half strength.
    let h = h.min(1.0);
    // Bisect upward between an accepted `lo` and a rejected `hi`. Every write
    // that succeeds is stronger than the one before, so the screen only warms.
    let refine = |mut lo: f64, mut hi: f64| {
        for _ in 0..LIMIT_REFINE_STEPS {
            let mid = (lo + hi) / 2.0;
            if backend.set_ramp(id, &GammaRamp::blend(base, target, mid)) {
                lo = mid;
            } else {
                hi = mid;
            }
        }
        lo
    };
    if h < 1.0 && backend.set_ramp(id, &GammaRamp::blend(base, target, h)) {
        return Some(refine(h, 1.0));
    }
    // Rejected at the old strength: walk down until one is accepted. Rejected
    // writes leave the screen as it is, so the first success is the only change.
    let mut rejected = h;
    for k in 1..LIMIT_STEP_DOWN {
        let s = h * (1.0 - k as f64 / LIMIT_STEP_DOWN as f64);
        if backend.set_ramp(id, &GammaRamp::blend(base, target, s)) {
            return Some(refine(s, rejected));
        }
        rejected = s;
    }
    // Nothing near the hint fits (e.g. the display changed): full search.
    write_with_limit(backend, id, base, target)
}

// ---------------------------------------------------------------------------
// Controller
// ---------------------------------------------------------------------------

#[derive(Serialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct GammaApplyResult {
    /// At least one display shows (some of) the requested color.
    pub applied: bool,
    /// The request was superseded by a newer one and was not written.
    pub stale: bool,
    pub displays_total: usize,
    pub displays_updated: usize,
    /// Lowest installed strength across displays (1.0 = full request).
    pub strength: f64,
    /// White-point multipliers actually installed (including brightness).
    pub multipliers: [f64; 3],
    /// White-point multipliers that were requested (including brightness).
    pub requested: [f64; 3],
}

/// Sent to the page as `gamma-status` when `reassert` changes how many
/// displays show the warmth (a failed display recovered, or one was added).
/// `seq` is the newest request the controller had seen, so the page can drop
/// an event that arrives after a newer apply result.
#[derive(Serialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct GammaStatusEvent {
    pub seq: u64,
    pub result: GammaApplyResult,
}

struct Inner {
    last_seq: u64,
    closing: bool,
    /// Per-display ramp to apply warmth over and to restore on exit.
    baselines: Vec<(DisplayId, GammaRamp)>,
    /// True while a non-baseline ramp may be installed.
    dirty: bool,
    /// The last requested multipliers (brightness included), while warmth is on.
    active_request: Option<[f64; 3]>,
    /// The ramp each display last accepted (and its strength), used to detect
    /// Windows resetting it.
    installed: Vec<(DisplayId, GammaRamp, f64)>,
    /// Displays that rejected every ramp for the current `active_request`, paired
    /// with the timestamp of the last failure so `reassert` backs off for
    /// `FAILED_RETRY_COOLDOWN` instead of hammering them every 5s.
    failed: Vec<(DisplayId, std::time::Instant)>,
    /// The displays seen by the last apply/reassert; a change means a monitor
    /// was plugged in, unplugged or swapped.
    known_displays: Vec<DisplayId>,
    /// Until this moment failed displays skip `FAILED_RETRY_COOLDOWN`.
    settle_until: Option<std::time::Instant>,
    /// The strength each display last accepted, kept across requests (and
    /// pauses) so the next limit search starts near it.
    limit_hints: Vec<(DisplayId, f64)>,
    /// `(total, updated, strength bits)` the UI last heard about, so a status
    /// event is only sent when `reassert` changes it.
    reported: Option<(usize, usize, u64)>,
    /// A status change found by `reassert`, waiting to be sent to the UI.
    pending_status: Option<GammaStatusEvent>,
    /// Displays whose baseline could not be put back by the last restore,
    /// with the time of the last attempt. `reassert` retries them (backing off
    /// like `failed`) until they take it, and shutdown tries once more.
    pending_restore: Vec<(DisplayId, std::time::Instant)>,
}

impl Inner {
    fn set_installed(&mut self, id: &DisplayId, ramp: GammaRamp, strength: f64) {
        match self.installed.iter_mut().find(|(d, _, _)| d == id) {
            Some(slot) => {
                slot.1 = ramp;
                slot.2 = strength;
            }
            None => self.installed.push((id.clone(), ramp, strength)),
        }
    }

    fn mark_failed(&mut self, id: &DisplayId, at: std::time::Instant) {
        self.installed.retain(|(d, _, _)| d != id);
        match self.failed.iter_mut().find(|(d, _)| d == id) {
            Some(slot) => slot.1 = at,
            None => self.failed.push((id.clone(), at)),
        }
    }

    fn prune_disconnected(&mut self, current: &[DisplayInfo]) {
        let is_present = |id: &DisplayId| current.iter().any(|d| d.id == *id);
        self.baselines.retain(|(id, _)| is_present(id));
        self.installed.retain(|(id, _, _)| is_present(id));
        self.failed.retain(|(id, _)| is_present(id));
        self.limit_hints.retain(|(id, _)| is_present(id));
        self.pending_restore.retain(|(id, _)| is_present(id));
    }

    fn settling(&self, now: std::time::Instant) -> bool {
        matches!(self.settle_until, Some(until) if now < until)
    }

    /// True if `id` failed recently and is waiting out `FAILED_RETRY_COOLDOWN`.
    /// A resume or display change gives a display that failed before it one
    /// fresh attempt; if that fails too, edits back off again (reassert keeps
    /// retrying on its own timer through the settle window).
    fn backing_off(&self, id: &DisplayId, now: std::time::Instant) -> bool {
        let settle_start = self
            .settle_until
            .filter(|until| now < *until)
            .and_then(|until| until.checked_sub(SETTLE_WINDOW));
        self.failed.iter().any(|(d, at)| {
            d == id
                && now.saturating_duration_since(*at) < FAILED_RETRY_COOLDOWN
                && settle_start.map_or(true, |start| *at > start)
        })
    }
}

pub struct GammaController<B: DisplayBackend> {
    backend: B,
    inner: Mutex<Inner>,
    keep_on_exit: AtomicBool,
}

impl<B: DisplayBackend> GammaController<B> {
    pub fn new(backend: B) -> Self {
        let ctl = GammaController {
            backend,
            inner: Mutex::new(Inner {
                last_seq: 0,
                closing: false,
                baselines: Vec::new(),
                dirty: false,
                active_request: None,
                installed: Vec::new(),
                failed: Vec::new(),
                known_displays: Vec::new(),
                settle_until: None,
                limit_hints: Vec::new(),
                reported: None,
                pending_status: None,
                pending_restore: Vec::new(),
            }),
            keep_on_exit: AtomicBool::new(false),
        };
        {
            let mut inner = ctl.lock();
            for d in ctl.backend.displays() {
                ctl.baseline_for(&mut inner, &d.id);
                inner.known_displays.push(d.id);
            }
        }
        ctl
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        // A poisoned lock only means a previous writer panicked mid-write;
        // the data (a list of baselines) is still valid.
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Returns the baseline for `id`, snapshotting it on first sight.
    fn baseline_for(&self, inner: &mut Inner, id: &DisplayId) -> GammaRamp {
        if let Some((_, ramp)) = inner.baselines.iter().find(|(d, _)| d == id) {
            return *ramp;
        }
        let ramp = self
            .backend
            .get_ramp(id)
            .filter(GammaRamp::is_plausible_baseline)
            .unwrap_or_else(GammaRamp::identity);
        inner.baselines.push((id.clone(), ramp));
        ramp
    }

    pub fn set_keep_on_exit(&self, keep: bool) {
        self.keep_on_exit.store(keep, Ordering::SeqCst);
    }

    /// True when warmth is off and every display has its baseline back.
    pub fn is_clean_off(&self) -> bool {
        let inner = self.lock();
        !inner.dirty && inner.active_request.is_none()
    }

    /// A sequence number newer than any write so far (for the tray schedule).
    pub fn next_seq(&self) -> u64 {
        self.lock().last_seq.saturating_add(1)
    }

    /// Claims `seq` for a write. Returns false if it is stale or we are closing.
    fn claim(inner: &mut Inner, seq: u64) -> bool {
        if inner.closing || seq < inner.last_seq {
            return false;
        }
        inner.last_seq = seq;
        true
    }

    fn stale_result(requested: [f64; 3]) -> GammaApplyResult {
        GammaApplyResult {
            applied: false,
            stale: true,
            displays_total: 0,
            displays_updated: 0,
            strength: 0.0,
            multipliers: [1.0, 1.0, 1.0],
            requested,
        }
    }

    /// Applies white-point multipliers `(r, g, b)` at `brightness_pct`.
    pub fn apply(&self, seq: u64, rgb: (f64, f64, f64), brightness_pct: f64) -> GammaApplyResult {
        let pct = if brightness_pct.is_finite() { brightness_pct } else { 100.0 };
        let dim = pct.clamp(20.0, 100.0) / 100.0;
        let req = [
            (rgb.0 * dim).clamp(0.0, 1.0),
            (rgb.1 * dim).clamp(0.0, 1.0),
            (rgb.2 * dim).clamp(0.0, 1.0),
        ];

        let mut inner = self.lock();
        if !Self::claim(&mut inner, seq) {
            return Self::stale_result(req);
        }

        let displays = self.backend.displays();
        let now = std::time::Instant::now();
        inner.prune_disconnected(&displays);
        inner.active_request = Some(req);
        // New warmth supersedes any restore still waiting for a retry.
        inner.pending_restore.clear();
        inner.known_displays = displays.iter().map(|d| d.id.clone()).collect();
        for d in &displays {
            // A display that rejected everything moments ago would otherwise
            // run the whole limit search (~40 driver calls) on every slider
            // step. Until its cooldown ends it gets one plain attempt; a
            // resume or display change (settle window) lifts the backoff.
            let backing_off = inner.backing_off(&d.id, now);
            let strength = if backing_off {
                self.probe_display(&mut inner, &d.id, req)
            } else {
                self.write_display(&mut inner, &d.id, req)
            };
            match strength {
                Some(s) if s > 0.0 => inner.failed.retain(|(id, _)| *id != d.id),
                // Keep the original failure time so the cooldown still ends.
                _ if backing_off => inner.installed.retain(|(id, _, _)| *id != d.id),
                _ => inner.mark_failed(&d.id, now),
            }
        }
        let result = Self::summarize(&inner, &displays, req);
        // The caller gets this result directly; no status event is needed for it.
        inner.reported = Some(Self::status_key(&result));
        inner.pending_status = None;
        result
    }

    /// Describes what is installed on `displays` right now for request `req`.
    fn summarize(inner: &Inner, displays: &[DisplayInfo], req: [f64; 3]) -> GammaApplyResult {
        let mut updated = 0usize;
        let mut min_strength: Option<f64> = None;
        for d in displays {
            if let Some((_, _, s)) = inner.installed.iter().find(|(id, _, _)| *id == d.id) {
                updated += 1;
                min_strength = Some(min_strength.map_or(*s, |prev| prev.min(*s)));
            }
        }
        let mult_strength = min_strength.unwrap_or(0.0);
        let strength = if updated == 0 || updated < displays.len() { 0.0 } else { mult_strength };
        let eff = |m: f64| if mult_strength >= 1.0 { m } else { 1.0 + (m - 1.0) * mult_strength };
        GammaApplyResult {
            applied: updated > 0,
            stale: false,
            displays_total: displays.len(),
            displays_updated: updated,
            strength,
            multipliers: [eff(req[0]), eff(req[1]), eff(req[2])],
            requested: req,
        }
    }

    fn status_key(r: &GammaApplyResult) -> (usize, usize, u64) {
        (r.displays_total, r.displays_updated, r.strength.to_bits())
    }

    /// Call after a resume from sleep: failed displays are retried on every
    /// reassert tick for `SETTLE_WINDOW` instead of waiting out the cooldown.
    pub fn note_resume(&self, now: std::time::Instant) {
        self.lock().settle_until = Some(now + SETTLE_WINDOW);
    }

    /// Returns (once) the status `reassert` produced if it differs from what
    /// the UI last heard about, e.g. a failed display that has recovered.
    pub fn take_status_change(&self) -> Option<GammaStatusEvent> {
        self.lock().pending_status.take()
    }

    /// Writes `req` over one display's baseline, records what the driver
    /// accepted, and returns the installed strength.
    fn write_display(&self, inner: &mut Inner, id: &DisplayId, req: [f64; 3]) -> Option<f64> {
        let base = self.baseline_for(inner, id);
        let target = GammaRamp::scaled(&base, req[0], req[1], req[2]);
        let hint = inner.limit_hints.iter().find(|(d, _)| d == id).map(|(_, s)| *s);
        let strength = write_with_limit_from(&self.backend, id, &base, &target, hint)?;
        inner.dirty = true;
        if strength > 0.0 {
            match inner.limit_hints.iter_mut().find(|(d, _)| d == id) {
                Some(slot) => slot.1 = strength,
                None => inner.limit_hints.push((id.clone(), strength)),
            }
        }
        let installed = if strength >= 1.0 { target } else { GammaRamp::blend(&base, &target, strength) };
        inner.set_installed(id, installed, strength);
        Some(strength)
    }

    /// One write of the full request, no limit search: for a display that is
    /// backing off after rejecting everything.
    fn probe_display(&self, inner: &mut Inner, id: &DisplayId, req: [f64; 3]) -> Option<f64> {
        let base = self.baseline_for(inner, id);
        let target = GammaRamp::scaled(&base, req[0], req[1], req[2]);
        if !self.backend.set_ramp(id, &target) {
            return None;
        }
        inner.dirty = true;
        match inner.limit_hints.iter_mut().find(|(d, _)| d == id) {
            Some(slot) => slot.1 = 1.0,
            None => inner.limit_hints.push((id.clone(), 1.0)),
        }
        inner.set_installed(id, target, 1.0);
        Some(1.0)
    }

    /// Re-writes any display whose ramp no longer matches what we installed
    /// (Windows resets gamma after sleep, lock, display-mode changes and
    /// driver restarts), and warms displays connected since the last apply.
    /// Only ramps the driver already accepted are re-written, so this never
    /// re-runs the visible limit search for a known display. Returns how many
    /// displays were written.
    pub fn reassert(&self) -> usize {
        self.reassert_at(std::time::Instant::now())
    }

    pub fn reassert_at(&self, now: std::time::Instant) -> usize {
        let mut inner = self.lock();
        if inner.closing {
            return 0;
        }
        let Some(req) = inner.active_request else {
            return self.retry_restores(&mut inner, now);
        };
        let displays = self.backend.displays();
        if displays.iter().map(|d| &d.id).ne(inner.known_displays.iter()) {
            // A monitor was plugged in, unplugged or swapped: prune stale
            // entries so a new monitor on the same slot gets a fresh baseline,
            // and retry failures now.
            inner.prune_disconnected(&displays);
            inner.known_displays = displays.iter().map(|d| d.id.clone()).collect();
            inner.settle_until = Some(now + SETTLE_WINDOW);
        }
        let cooldown = if inner.settling(now) { std::time::Duration::ZERO } else { FAILED_RETRY_COOLDOWN };
        let mut written = 0;
        for d in &displays {
            if inner
                .failed
                .iter()
                .any(|(id, at)| *id == d.id && now.saturating_duration_since(*at) < cooldown)
            {
                continue;
            }
            let known = inner.installed.iter().find(|(id, _, _)| *id == d.id).map(|(_, r, _)| *r);
            match known {
                Some(expected) => {
                    match self.backend.get_ramp(&d.id) {
                        Some(current) => {
                            let drifted = (0..LUT_LEN).any(|i| {
                                current.red[i].abs_diff(expected.red[i]) > REASSERT_TOLERANCE
                                    || current.green[i].abs_diff(expected.green[i]) > REASSERT_TOLERANCE
                                    || current.blue[i].abs_diff(expected.blue[i]) > REASSERT_TOLERANCE
                            });
                            if drifted {
                                if self.backend.set_ramp(&d.id, &expected) {
                                    written += 1;
                                } else {
                                    inner.mark_failed(&d.id, now);
                                }
                            }
                        }
                        // Some drivers can't read the ramp back but still accept
                        // writes: leave those alone rather than mark them failed.
                        None => {}
                    }
                }
                None => match self.write_display(&mut inner, &d.id, req) {
                    Some(s) if s > 0.0 => {
                        inner.failed.retain(|(id, _)| *id != d.id);
                        written += 1;
                    }
                    _ => inner.mark_failed(&d.id, now),
                },
            }
        }
        let status = Self::summarize(&inner, &displays, req);
        let key = Self::status_key(&status);
        if inner.reported != Some(key) {
            inner.reported = Some(key);
            inner.pending_status = Some(GammaStatusEvent { seq: inner.last_seq, result: status });
        }
        written
    }

    /// Puts every display back on its baseline ramp.
    pub fn restore(&self, seq: u64) -> GammaApplyResult {
        let mut inner = self.lock();
        if !Self::claim(&mut inner, seq) {
            return Self::stale_result([1.0, 1.0, 1.0]);
        }
        let (total, updated) = self.restore_locked(&mut inner);
        Self::restore_result(total, updated)
    }

    /// Writes every display's baseline. Warmth stops at once (no reassert of
    /// the old request); a display that refuses its baseline is remembered in
    /// `pending_restore` for `reassert` to retry. `failed` is kept, so a
    /// display that rejects everything stays backed off across a pause.
    fn restore_locked(&self, inner: &mut Inner) -> (usize, usize) {
        let displays = self.backend.displays();
        let now = std::time::Instant::now();
        inner.prune_disconnected(&displays);
        inner.pending_restore.clear();
        let mut updated = 0;
        for d in &displays {
            let base = self.baseline_for(inner, &d.id);
            if self.backend.set_ramp(&d.id, &base) {
                updated += 1;
            } else {
                inner.pending_restore.push((d.id.clone(), now));
            }
        }
        inner.dirty = !inner.pending_restore.is_empty();
        inner.active_request = None;
        inner.installed.clear();
        inner.known_displays = displays.iter().map(|d| d.id.clone()).collect();
        inner.reported = Some(Self::status_key(&Self::restore_result(displays.len(), updated)));
        inner.pending_status = None;
        (displays.len(), updated)
    }

    fn restore_result(total: usize, updated: usize) -> GammaApplyResult {
        GammaApplyResult {
            applied: updated > 0,
            stale: false,
            displays_total: total,
            displays_updated: updated,
            strength: 1.0,
            multipliers: [1.0, 1.0, 1.0],
            requested: [1.0, 1.0, 1.0],
        }
    }

    /// While warmth is off: retries baselines a restore could not write, with
    /// the same backoff as failed warm writes. Reports to the page when the
    /// number of restored displays changes. Returns how many were written.
    fn retry_restores(&self, inner: &mut Inner, now: std::time::Instant) -> usize {
        if inner.pending_restore.is_empty() {
            return 0;
        }
        let displays = self.backend.displays();
        if displays.iter().map(|d| &d.id).ne(inner.known_displays.iter()) {
            inner.prune_disconnected(&displays);
            inner.known_displays = displays.iter().map(|d| d.id.clone()).collect();
            inner.settle_until = Some(now + SETTLE_WINDOW);
        }
        let cooldown = if inner.settling(now) { std::time::Duration::ZERO } else { FAILED_RETRY_COOLDOWN };
        let mut written = 0;
        for (id, at) in std::mem::take(&mut inner.pending_restore) {
            if now.saturating_duration_since(at) < cooldown {
                inner.pending_restore.push((id, at));
                continue;
            }
            let base = self.baseline_for(inner, &id);
            if self.backend.set_ramp(&id, &base) {
                written += 1;
            } else {
                inner.pending_restore.push((id, now));
            }
        }
        inner.dirty = !inner.pending_restore.is_empty();
        let status = Self::restore_result(displays.len(), displays.len().saturating_sub(inner.pending_restore.len()));
        let key = Self::status_key(&status);
        if inner.reported != Some(key) {
            inner.reported = Some(key);
            inner.pending_status = Some(GammaStatusEvent { seq: inner.last_seq, result: status });
        }
        written
    }

    /// Final cleanup: refuses all later writes and, unless the user asked to
    /// keep the warmth, restores the baselines. Safe to call repeatedly.
    pub fn shutdown(&self) {
        let mut inner = self.lock();
        inner.closing = true;
        // "Keep warmth after quitting" keeps warmth that is on. A pause whose
        // restore didn't reach every display is finished regardless.
        let pausing = inner.active_request.is_none();
        if inner.dirty && (pausing || !self.keep_on_exit.load(Ordering::SeqCst)) {
            self.restore_locked(&mut inner);
        }
    }

    /// Best-effort restore from a panic hook. Never blocks: if the lock is
    /// held (possibly by the panicking thread) it writes baselines it can
    /// read without the lock, falling back to identity.
    pub fn emergency_restore(&self) {
        if self.keep_on_exit.load(Ordering::SeqCst) {
            return;
        }
        match self.inner.try_lock() {
            Ok(mut inner) => {
                inner.closing = true;
                if inner.dirty {
                    self.restore_locked(&mut inner);
                }
            }
            Err(std::sync::TryLockError::Poisoned(p)) => {
                let mut inner = p.into_inner();
                inner.closing = true;
                self.restore_locked(&mut inner);
            }
            Err(std::sync::TryLockError::WouldBlock) => {
                let identity = GammaRamp::identity();
                for d in self.backend.displays() {
                    self.backend.set_ramp(&d.id, &identity);
                }
            }
        }
    }
}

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

struct Engine {
    cfg: Mutex<Option<schedule::ScheduleConfig>>,
    last_key: Mutex<Option<String>>,
    path: Option<std::path::PathBuf>,
    /// What `schedule.json` holds, as far as we know. Its lock is held while
    /// the file is written, so saves never overlap, and it only changes after
    /// a successful write, so a failed save is retried by the next push even
    /// if that push carries the same settings.
    persisted: Mutex<Option<schedule::ScheduleConfig>>,
}

/// Writes the newest settings to `schedule.json` (via a temp file and rename)
/// unless the file already holds them.
fn persist_schedule(engine: &Engine) -> Result<(), String> {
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
            let saved: Option<schedule::ScheduleConfig> = path
                .as_ref()
                .and_then(|p| std::fs::read(p).ok())
                .and_then(|b| serde_json::from_slice(&b).ok());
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

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex as StdMutex;

    /// A fake display that rejects ramps straying more than `limit` from
    /// linear, mimicking GDI's range check, and records what is installed.
    struct MockBackend {
        limit: u16,
        initial: GammaRamp,
        installed: StdMutex<Option<GammaRamp>>,
        writes: StdMutex<usize>,
        /// Every ramp the mock accepted, in order.
        history: StdMutex<Vec<GammaRamp>>,
    }

    impl MockBackend {
        fn new(limit: u16, initial: GammaRamp) -> Self {
            MockBackend {
                limit,
                initial,
                installed: StdMutex::new(None),
                writes: StdMutex::new(0),
                history: StdMutex::new(Vec::new()),
            }
        }
        fn current(&self) -> GammaRamp {
            self.installed.lock().unwrap().unwrap_or(self.initial)
        }
    }

    impl DisplayBackend for MockBackend {
        fn displays(&self) -> Vec<DisplayInfo> {
            vec![DisplayInfo { id: DisplayId::Screen, label: "Mock".into() }]
        }
        fn get_ramp(&self, _id: &DisplayId) -> Option<GammaRamp> {
            Some(self.current())
        }
        fn set_ramp(&self, _id: &DisplayId, ramp: &GammaRamp) -> bool {
            if ramp.max_deviation_from_identity() > self.limit {
                return false;
            }
            *self.installed.lock().unwrap() = Some(*ramp);
            *self.writes.lock().unwrap() += 1;
            self.history.lock().unwrap().push(*ramp);
            true
        }
    }

    /// A fade on a range-limited display: each tick asks for slightly more
    /// warmth than the driver allows. The screen must never flash back toward
    /// neutral (the old search restarted at half strength every tick).
    #[test]
    fn limited_fade_never_flashes_less_warm() {
        let ctl = GammaController::new(MockBackend::new(20000, GammaRamp::identity()));
        ctl.apply(1, (1.0, 0.5, 0.5), 100.0);
        for (i, g) in [0.48, 0.46, 0.44, 0.42, 0.40].into_iter().enumerate() {
            let before = ctl.backend.current().green[255];
            ctl.backend.history.lock().unwrap().clear();
            let res = ctl.apply(2 + i as u64, (1.0, g, g), 100.0);
            assert!(res.applied && res.strength > 0.0 && res.strength < 1.0);
            let greens: Vec<u16> = ctl.backend.history.lock().unwrap().iter().map(|r| r.green[255]).collect();
            assert!(!greens.is_empty());
            // At most a ~3% dip on the first accepted write, then only warmer.
            assert!(greens[0] <= before + 1200, "tick {i}: flashed from {before} to {}", greens[0]);
            assert!(greens.windows(2).all(|w| w[1] <= w[0]), "tick {i}: not monotonic {greens:?}");
            assert!(ctl.backend.current().max_deviation_from_identity() <= 20000);
        }
    }

    #[test]
    fn hinted_search_finds_the_same_limit_as_the_full_search() {
        let backend = MockBackend::new(20000, GammaRamp::identity());
        let base = GammaRamp::identity();
        let target = GammaRamp::scaled(&base, 1.0, 0.3, 0.3);
        let full = write_with_limit(&backend, &DisplayId::Screen, &base, &target).unwrap();
        for hint in [0.05, 0.3, 0.6, 0.9, 1.0] {
            let s = write_with_limit_from(&backend, &DisplayId::Screen, &base, &target, Some(hint)).unwrap();
            assert!((s - full).abs() < 0.03, "hint {hint}: {s} vs {full}");
        }
    }

    #[test]
    fn daylight_6500k_is_exact_unit_white() {
        assert_eq!(kelvin_to_rgb(6500), (1.0, 1.0, 1.0));
    }

    #[test]
    fn warmer_temperatures_monotonically_reduce_green_and_blue() {
        let (_, g_day, b_day) = kelvin_to_rgb(6500);
        let (_, g_sun, b_sun) = kelvin_to_rgb(3400);
        let (_, g_night, b_night) = kelvin_to_rgb(2300);
        let (_, g_ember, b_ember) = kelvin_to_rgb(1800);
        assert!(g_day > g_sun && g_sun > g_night && g_night > g_ember);
        assert!(b_day > b_sun && b_sun > b_night);
        assert_eq!(b_ember, 0.0);
    }

    #[test]
    fn identity_ramp_spans_full_range() {
        let ramp = GammaRamp::identity();
        assert_eq!(ramp.red[0], 0);
        assert_eq!(ramp.blue[255], 65535);
        assert_eq!(ramp.max_deviation_from_identity(), 0);
        assert!(ramp.is_plausible_baseline());
    }

    #[test]
    fn build_gamma_ramp_scales_channels_and_brightness() {
        let ramp = build_gamma_ramp(1.0, 0.5, 0.25, 50.0);
        assert_eq!(ramp.red[0], 0);
        assert_eq!(ramp.red[255], 32768);
        assert_eq!(ramp.green[255], 16384);
        assert_eq!(ramp.blue[255], 8192);
    }

    #[test]
    fn warm_leftover_ramp_is_not_trusted_as_baseline() {
        let (r, g, b) = kelvin_to_rgb(3400);
        assert!(!build_gamma_ramp(r, g, b, 100.0).is_plausible_baseline());
        // A gentle calibration tweak is kept.
        assert!(build_gamma_ramp(1.0, 0.97, 0.95, 100.0).is_plausible_baseline());
    }

    #[test]
    fn controller_applies_full_ramp_when_driver_allows_it() {
        let ctl = GammaController::new(MockBackend::new(u16::MAX, GammaRamp::identity()));
        let res = ctl.apply(1, kelvin_to_rgb(2300), 100.0);
        assert!(res.applied && !res.stale);
        assert_eq!(res.strength, 1.0);
        assert_eq!(res.multipliers, res.requested);
    }

    #[test]
    fn rejected_ramp_is_limited_and_reported_honestly() {
        let backend = MockBackend::new(20000, GammaRamp::identity());
        let ctl = GammaController::new(backend);
        let res = ctl.apply(1, (1.0, 0.0, 0.0), 100.0);
        assert!(res.applied);
        assert!(res.strength > 0.0 && res.strength < 1.0, "strength {}", res.strength);
        // Reported multipliers are what was installed, not what was asked for.
        assert!(res.multipliers[1] > 0.6, "green {}", res.multipliers[1]);
        assert_eq!(res.requested[1], 0.0);
        assert!(ctl.backend.current().max_deviation_from_identity() <= 20000);
    }

    #[test]
    fn stale_sequence_numbers_are_dropped() {
        let ctl = GammaController::new(MockBackend::new(u16::MAX, GammaRamp::identity()));
        assert!(!ctl.apply(5, kelvin_to_rgb(3000), 100.0).stale);
        let installed = ctl.backend.current();
        let late = ctl.apply(4, kelvin_to_rgb(6500), 100.0);
        assert!(late.stale);
        assert_eq!(ctl.backend.current(), installed);
    }

    #[test]
    fn shutdown_restores_original_calibration_and_blocks_later_writes() {
        let calibrated = build_gamma_ramp(1.0, 0.98, 0.96, 100.0);
        let ctl = GammaController::new(MockBackend::new(u16::MAX, calibrated));
        ctl.apply(1, kelvin_to_rgb(2300), 100.0);
        assert_ne!(ctl.backend.current(), calibrated);
        ctl.shutdown();
        assert_eq!(ctl.backend.current(), calibrated);
        assert!(ctl.apply(2, kelvin_to_rgb(2300), 100.0).stale);
        assert_eq!(ctl.backend.current(), calibrated);
    }

    #[test]
    fn shutdown_keeps_warmth_when_asked() {
        let ctl = GammaController::new(MockBackend::new(u16::MAX, GammaRamp::identity()));
        ctl.set_keep_on_exit(true);
        ctl.apply(1, kelvin_to_rgb(2300), 100.0);
        let warm = ctl.backend.current();
        ctl.shutdown();
        assert_eq!(ctl.backend.current(), warm);
    }

    #[test]
    fn warmth_is_applied_over_the_calibration_curve() {
        let calibrated = build_gamma_ramp(1.0, 0.98, 0.96, 100.0);
        let ctl = GammaController::new(MockBackend::new(u16::MAX, calibrated));
        ctl.apply(1, (1.0, 0.5, 0.5), 100.0);
        let now = ctl.backend.current();
        assert_eq!(now.green[255], (calibrated.green[255] as f64 * 0.5).round() as u16);
    }

    #[test]
    fn reassert_rewrites_a_ramp_windows_reset_and_stops_after_restore() {
        let ctl = GammaController::new(MockBackend::new(u16::MAX, GammaRamp::identity()));
        assert_eq!(ctl.reassert(), 0, "nothing to reassert before any apply");
        ctl.apply(1, kelvin_to_rgb(2300), 100.0);
        let warm = ctl.backend.current();
        assert_eq!(ctl.reassert(), 0, "unchanged ramp is left alone");

        // Simulate Windows resetting the LUT after sleep.
        *ctl.backend.installed.lock().unwrap() = Some(GammaRamp::identity());
        assert_eq!(ctl.reassert(), 1);
        assert_eq!(ctl.backend.current(), warm);

        ctl.restore(2);
        *ctl.backend.installed.lock().unwrap() = Some(warm);
        assert_eq!(ctl.reassert(), 0, "no reassert once warmth is off");
    }

    #[test]
    fn reassert_reuses_the_limited_ramp_without_searching_again() {
        let ctl = GammaController::new(MockBackend::new(20000, GammaRamp::identity()));
        ctl.apply(1, (1.0, 0.0, 0.0), 100.0);
        let limited = ctl.backend.current();
        let writes_before = *ctl.backend.writes.lock().unwrap();
        *ctl.backend.installed.lock().unwrap() = Some(GammaRamp::identity());
        assert_eq!(ctl.reassert(), 1);
        assert_eq!(ctl.backend.current(), limited);
        assert_eq!(*ctl.backend.writes.lock().unwrap(), writes_before + 1);
    }

    #[test]
    fn multi_display_partial_failure_reports_updated_multipliers_and_zero_min_strength() {
        struct TwoDisplayBackend {
            first: GammaRamp,
        }
        impl TwoDisplayBackend {
            fn dev(n: u16) -> DisplayId {
                let mut name = [0u16; 32];
                name[0] = n;
                DisplayId::Device(name)
            }
        }
        impl DisplayBackend for TwoDisplayBackend {
            fn displays(&self) -> Vec<DisplayInfo> {
                vec![
                    DisplayInfo { id: Self::dev(1), label: "D1".into() },
                    DisplayInfo { id: Self::dev(2), label: "D2".into() },
                ]
            }
            fn get_ramp(&self, id: &DisplayId) -> Option<GammaRamp> {
                if *id == Self::dev(1) { Some(self.first) } else { None }
            }
            fn set_ramp(&self, id: &DisplayId, _ramp: &GammaRamp) -> bool {
                *id == Self::dev(1)
            }
        }

        let ctl = GammaController::new(TwoDisplayBackend { first: GammaRamp::identity() });
        let res = ctl.apply(1, (1.0, 0.6, 0.4), 100.0);
        assert!(res.applied);
        assert_eq!(res.displays_total, 2);
        assert_eq!(res.displays_updated, 1);
        assert_eq!(res.strength, 0.0);
        assert_eq!(res.multipliers, [1.0, 0.6, 0.4]);
    }

    #[test]
    fn reassert_backs_off_failed_displays_and_recovers_after_cooldown() {
        struct FlakyBackend {
            allow_d1: AtomicBool,
            allow_d2: AtomicBool,
            failed_attempts: StdMutex<usize>,
        }
        impl FlakyBackend {
            fn dev(n: u16) -> DisplayId {
                let mut name = [0u16; 32];
                name[0] = n;
                DisplayId::Device(name)
            }
        }
        impl DisplayBackend for FlakyBackend {
            fn displays(&self) -> Vec<DisplayInfo> {
                vec![
                    DisplayInfo { id: Self::dev(1), label: "D1".into() },
                    DisplayInfo { id: Self::dev(2), label: "D2".into() },
                ]
            }
            fn get_ramp(&self, _id: &DisplayId) -> Option<GammaRamp> {
                Some(GammaRamp::identity())
            }
            fn set_ramp(&self, id: &DisplayId, _ramp: &GammaRamp) -> bool {
                let ok = if *id == Self::dev(1) {
                    self.allow_d1.load(Ordering::SeqCst)
                } else {
                    self.allow_d2.load(Ordering::SeqCst)
                };
                if !ok {
                    *self.failed_attempts.lock().unwrap() += 1;
                }
                ok
            }
        }

        // Case 1: All displays fail transiently (e.g. UAC prompt), then recover.
        let all_fail = GammaController::new(FlakyBackend {
            allow_d1: AtomicBool::new(false),
            allow_d2: AtomicBool::new(false),
            failed_attempts: StdMutex::new(0),
        });
        let res = all_fail.apply(1, kelvin_to_rgb(2300), 100.0);
        assert!(!res.applied);
        let t0 = std::time::Instant::now();
        let after_apply = *all_fail.backend.failed_attempts.lock().unwrap();
        // Within cooldown: skipped, no 5s hammering.
        assert_eq!(all_fail.reassert_at(t0 + std::time::Duration::from_secs(5)), 0);
        assert_eq!(*all_fail.backend.failed_attempts.lock().unwrap(), after_apply);
        // After cooldown with displays accepting ramps again: both recover.
        all_fail.backend.allow_d1.store(true, Ordering::SeqCst);
        all_fail.backend.allow_d2.store(true, Ordering::SeqCst);
        assert_eq!(all_fail.reassert_at(t0 + FAILED_RETRY_COOLDOWN + std::time::Duration::from_secs(1)), 2);

        // Case 2: Partial failure (D1 works, D2 fails transiently).
        let partial = GammaController::new(FlakyBackend {
            allow_d1: AtomicBool::new(true),
            allow_d2: AtomicBool::new(false),
            failed_attempts: StdMutex::new(0),
        });
        let res = partial.apply(1, kelvin_to_rgb(2300), 100.0);
        assert!(res.applied && res.displays_updated == 1);
        let t1 = std::time::Instant::now();
        let d2_attempts = *partial.backend.failed_attempts.lock().unwrap();
        // Within cooldown: D1 is reasserted, D2 is skipped.
        assert_eq!(partial.reassert_at(t1 + std::time::Duration::from_secs(5)), 1);
        assert_eq!(*partial.backend.failed_attempts.lock().unwrap(), d2_attempts, "D2 must not be retried within cooldown");
        // After cooldown: D2 recovers when it starts accepting ramps again.
        partial.backend.allow_d2.store(true, Ordering::SeqCst);
        assert_eq!(partial.reassert_at(t1 + FAILED_RETRY_COOLDOWN + std::time::Duration::from_secs(1)), 2);
    }

    /// Up to three displays; each can be told to reject ramps, and D3 can be
    /// plugged in or out.
    struct SwitchBackend {
        allow: [AtomicBool; 3],
        d3_connected: AtomicBool,
        attempts: [StdMutex<usize>; 3],
    }

    impl SwitchBackend {
        fn new(allow: [bool; 3]) -> Self {
            SwitchBackend {
                allow: allow.map(AtomicBool::new),
                d3_connected: AtomicBool::new(false),
                attempts: [StdMutex::new(0), StdMutex::new(0), StdMutex::new(0)],
            }
        }
        fn dev(n: u16) -> DisplayId {
            let mut name = [0u16; 32];
            name[0] = n;
            DisplayId::Device(name)
        }
        fn index(id: &DisplayId) -> usize {
            (1..=3).find(|n| *id == Self::dev(*n as u16)).unwrap() - 1
        }
        fn attempts(&self, n: usize) -> usize {
            *self.attempts[n - 1].lock().unwrap()
        }
    }

    impl DisplayBackend for SwitchBackend {
        fn displays(&self) -> Vec<DisplayInfo> {
            let count = if self.d3_connected.load(Ordering::SeqCst) { 3 } else { 2 };
            (1..=count).map(|n| DisplayInfo { id: Self::dev(n), label: format!("D{n}") }).collect()
        }
        fn get_ramp(&self, _id: &DisplayId) -> Option<GammaRamp> {
            Some(GammaRamp::identity())
        }
        fn set_ramp(&self, id: &DisplayId, _ramp: &GammaRamp) -> bool {
            let i = Self::index(id);
            *self.attempts[i].lock().unwrap() += 1;
            self.allow[i].load(Ordering::SeqCst)
        }
    }

    #[test]
    fn recovered_display_produces_one_status_change_for_the_page() {
        let ctl = GammaController::new(SwitchBackend::new([true, false, true]));
        let res = ctl.apply(7, kelvin_to_rgb(2300), 100.0);
        assert_eq!((res.displays_total, res.displays_updated, res.strength), (2, 1, 0.0));
        assert_eq!(ctl.take_status_change(), None, "apply's own result needs no event");

        let t0 = std::time::Instant::now();
        ctl.reassert_at(t0 + std::time::Duration::from_secs(5));
        assert_eq!(ctl.take_status_change(), None, "nothing changed, nothing to send");

        ctl.backend.allow[1].store(true, Ordering::SeqCst);
        ctl.reassert_at(t0 + FAILED_RETRY_COOLDOWN + std::time::Duration::from_secs(1));
        let ev = ctl.take_status_change().expect("recovery is reported");
        assert_eq!(ev.seq, 7);
        assert!(ev.result.applied && !ev.result.stale);
        assert_eq!((ev.result.displays_total, ev.result.displays_updated), (2, 2));
        assert_eq!(ev.result.strength, 1.0);
        assert_eq!(ev.result.multipliers, ev.result.requested);
        assert_eq!(ctl.take_status_change(), None, "taken only once");

        ctl.reassert_at(t0 + FAILED_RETRY_COOLDOWN + std::time::Duration::from_secs(6));
        assert_eq!(ctl.take_status_change(), None, "no event every tick once settled");

        ctl.restore(8);
        ctl.reassert_at(t0 + FAILED_RETRY_COOLDOWN + std::time::Duration::from_secs(11));
        assert_eq!(ctl.take_status_change(), None, "no events while warmth is off");
    }

    #[test]
    fn display_set_change_retries_failed_displays_without_waiting_for_cooldown() {
        let ctl = GammaController::new(SwitchBackend::new([true, false, true]));
        ctl.apply(1, kelvin_to_rgb(2300), 100.0);
        let t0 = std::time::Instant::now();
        let d2_before = ctl.backend.attempts(2);

        ctl.backend.allow[1].store(true, Ordering::SeqCst);
        ctl.reassert_at(t0 + std::time::Duration::from_secs(5));
        assert_eq!(ctl.backend.attempts(2), d2_before, "same displays: cooldown applies");

        // A monitor is plugged in: D2 is retried at once and D3 is warmed.
        ctl.backend.d3_connected.store(true, Ordering::SeqCst);
        ctl.reassert_at(t0 + std::time::Duration::from_secs(10));
        assert!(ctl.backend.attempts(2) > d2_before);
        let ev = ctl.take_status_change().expect("new display count is reported");
        assert_eq!((ev.result.displays_total, ev.result.displays_updated), (3, 3));
        assert_eq!(ev.result.strength, 1.0);
    }

    #[test]
    fn resume_from_sleep_retries_failed_displays_without_waiting_for_cooldown() {
        let ctl = GammaController::new(SwitchBackend::new([true, false, true]));
        ctl.apply(1, kelvin_to_rgb(2300), 100.0);
        let t0 = std::time::Instant::now();
        ctl.note_resume(t0);
        // Still failing just after wake: retried on each tick, not once a minute.
        let before = ctl.backend.attempts(2);
        ctl.reassert_at(t0 + std::time::Duration::from_secs(5));
        assert!(ctl.backend.attempts(2) > before);
        ctl.backend.allow[1].store(true, Ordering::SeqCst);
        ctl.reassert_at(t0 + std::time::Duration::from_secs(10));
        let ev = ctl.take_status_change().expect("recovery is reported");
        assert_eq!(ev.result.displays_updated, 2);
    }

    #[test]
    fn settle_window_ends_and_the_normal_cooldown_returns() {
        let ctl = GammaController::new(SwitchBackend::new([true, false, true]));
        let now = std::time::Instant::now();
        // A resume long ago (skip on the rare clock that can't go back that far).
        let Some(old) = now.checked_sub(SETTLE_WINDOW * 2) else { return };
        ctl.note_resume(old);
        ctl.apply(1, kelvin_to_rgb(2300), 100.0);
        let before = ctl.backend.attempts(2);
        ctl.reassert_at(std::time::Instant::now() + std::time::Duration::from_secs(5));
        assert_eq!(ctl.backend.attempts(2), before);
    }

    // The same numbers are asserted against the JavaScript copy of this math in
    // tests/color-schedule.test.mjs ("kelvin math matches the Rust side"). If
    // you change either side, both tests must change together.
    const PARITY_KELVIN: [(u32, f64, f64); 11] = [
        (1000, 0.267287, 0.000000),
        (1200, 0.338657, 0.000000),
        (1900, 0.518540, 0.000000),
        (2000, 0.538618, 0.055607),
        (2300, 0.593328, 0.200951),
        (2700, 0.656093, 0.349563),
        (3400, 0.746331, 0.540597),
        (4200, 0.829048, 0.699967),
        (5000, 0.897298, 0.823584),
        (6000, 0.968667, 0.947200),
        (6400, 0.993931, 0.989835),
    ];

    #[test]
    fn kelvin_math_matches_the_javascript_side() {
        for (k, g, b) in PARITY_KELVIN {
            let (r2, g2, b2) = kelvin_to_rgb(k);
            assert_eq!(r2, 1.0, "{k}K red");
            assert!((g2 - g).abs() < 5e-7, "{k}K green {g2} vs {g}");
            assert!((b2 - b).abs() < 5e-7, "{k}K blue {b2} vs {b}");
        }
        // Full LUT entries (index 64, 128, 255) for kelvin/brightness/effect.
        let cases: [(u32, f64, &str, [[u16; 3]; 3]); 3] = [
            (2300, 80.0, "normal", [[13158, 7807, 2644], [26317, 15614, 5288], [52428, 31107, 10535]]),
            (3400, 100.0, "movie", [[16448, 13636, 11513], [32896, 27272, 23026], [65535, 54332, 45872]]),
            (2700, 50.0, "normal", [[8224, 5396, 2875], [16448, 10791, 5750], [32768, 21499, 11454]]),
        ];
        for (k, pct, effect, want) in cases {
            let (r, g, b) = effect_multipliers(k, effect);
            let ramp = build_gamma_ramp(r, g, b, pct);
            for (j, i) in [64usize, 128, 255].into_iter().enumerate() {
                assert_eq!([ramp.red[i], ramp.green[i], ramp.blue[i]], want[j], "{k}K {pct}% {effect} [{i}]");
            }
        }
    }

    #[test]
    fn reassert_marks_display_failed_when_rewrite_fails_and_emits_status() {
        let ctl = GammaController::new(SwitchBackend::new([true, true, true]));
        let res = ctl.apply(1, kelvin_to_rgb(2300), 100.0);
        assert_eq!((res.displays_total, res.displays_updated), (2, 2));

        // Display 2 suddenly stops accepting ramps (e.g. HDR enabled).
        ctl.backend.allow[1].store(false, Ordering::SeqCst);
        let t0 = std::time::Instant::now();
        ctl.reassert_at(t0 + std::time::Duration::from_secs(5));

        let ev = ctl.take_status_change().expect("failure is reported to UI");
        assert_eq!((ev.result.displays_total, ev.result.displays_updated), (2, 1));
        assert_eq!(ev.result.strength, 0.0);

        // Cooldown prevents hammering D2 on the next 5s tick.
        let attempts_after_fail = ctl.backend.attempts(2);
        ctl.reassert_at(t0 + std::time::Duration::from_secs(10));
        assert_eq!(ctl.backend.attempts(2), attempts_after_fail);
    }

    #[test]
    fn disconnected_display_is_pruned_so_hot_swap_re_snapshots_baseline() {
        struct HotSwapBackend {
            d2_connected: AtomicBool,
            d2_ramp: StdMutex<GammaRamp>,
        }
        impl HotSwapBackend {
            fn dev(n: u16) -> DisplayId {
                let mut name = [0u16; 32];
                name[0] = n;
                DisplayId::Device(name)
            }
        }
        impl DisplayBackend for HotSwapBackend {
            fn displays(&self) -> Vec<DisplayInfo> {
                let mut out = vec![DisplayInfo { id: Self::dev(1), label: "D1".into() }];
                if self.d2_connected.load(Ordering::SeqCst) {
                    out.push(DisplayInfo { id: Self::dev(2), label: "D2".into() });
                }
                out
            }
            fn get_ramp(&self, id: &DisplayId) -> Option<GammaRamp> {
                if *id == Self::dev(2) {
                    Some(*self.d2_ramp.lock().unwrap())
                } else {
                    Some(GammaRamp::identity())
                }
            }
            fn set_ramp(&self, id: &DisplayId, ramp: &GammaRamp) -> bool {
                if *id == Self::dev(2) {
                    *self.d2_ramp.lock().unwrap() = *ramp;
                }
                true
            }
        }

        let old_cal = build_gamma_ramp(1.0, 0.99, 0.99, 100.0);
        let new_cal = build_gamma_ramp(1.0, 0.95, 0.94, 100.0);
        let ctl = GammaController::new(HotSwapBackend {
            d2_connected: AtomicBool::new(true),
            d2_ramp: StdMutex::new(old_cal),
        });
        ctl.apply(1, kelvin_to_rgb(2300), 100.0);

        // Unplug D2, reassert sees disconnect and prunes old baseline.
        ctl.backend.d2_connected.store(false, Ordering::SeqCst);
        let t0 = std::time::Instant::now();
        ctl.reassert_at(t0 + std::time::Duration::from_secs(5));

        // Plug a different monitor with `new_cal` into slot D2.
        *ctl.backend.d2_ramp.lock().unwrap() = new_cal;
        ctl.backend.d2_connected.store(true, Ordering::SeqCst);
        ctl.reassert_at(t0 + std::time::Duration::from_secs(10));

        // Restoring must put `new_cal` back, not `old_cal`.
        ctl.restore(2);
        assert_eq!(*ctl.backend.d2_ramp.lock().unwrap(), new_cal);
    }

    #[test]
    fn partial_restore_is_retried_until_every_display_is_back() {
        let ctl = GammaController::new(SwitchBackend::new([true, true, true]));
        ctl.apply(1, kelvin_to_rgb(2300), 100.0);
        // D2 refuses its baseline once.
        ctl.backend.allow[1].store(false, Ordering::SeqCst);
        let res = ctl.restore(2);
        assert_eq!((res.displays_total, res.displays_updated), (2, 1), "partial restore is reported");
        assert!(ctl.lock().dirty, "a display still shows warmth");
        assert!(ctl.lock().active_request.is_none(), "warmth is not re-asserted while paused");

        let t0 = std::time::Instant::now();
        let d1 = ctl.backend.attempts(1);
        let d2 = ctl.backend.attempts(2);
        assert_eq!(ctl.reassert_at(t0 + std::time::Duration::from_secs(5)), 0);
        assert_eq!(ctl.backend.attempts(2), d2, "backs off inside the cooldown");
        assert_eq!(ctl.backend.attempts(1), d1, "the restored display is left alone");

        ctl.backend.allow[1].store(true, Ordering::SeqCst);
        assert_eq!(ctl.reassert_at(t0 + FAILED_RETRY_COOLDOWN + std::time::Duration::from_secs(1)), 1);
        let ev = ctl.take_status_change().expect("full restore is reported");
        assert_eq!((ev.result.displays_total, ev.result.displays_updated), (2, 2));
        assert!(!ctl.lock().dirty);

        // Nothing left to do: later ticks and shutdown write nothing.
        let after = ctl.backend.attempts(2);
        ctl.reassert_at(t0 + FAILED_RETRY_COOLDOWN * 3);
        ctl.shutdown();
        assert_eq!(ctl.backend.attempts(2), after);
    }

    #[test]
    fn failed_restore_gets_a_final_attempt_on_exit() {
        let ctl = GammaController::new(SwitchBackend::new([true, true, true]));
        ctl.apply(1, kelvin_to_rgb(2300), 100.0);
        ctl.backend.allow[0].store(false, Ordering::SeqCst);
        ctl.backend.allow[1].store(false, Ordering::SeqCst);
        let res = ctl.restore(2);
        assert!(!res.applied && res.displays_updated == 0);
        ctl.backend.allow[0].store(true, Ordering::SeqCst);
        ctl.backend.allow[1].store(true, Ordering::SeqCst);
        let (d1, d2) = (ctl.backend.attempts(1), ctl.backend.attempts(2));
        ctl.shutdown();
        assert_eq!((ctl.backend.attempts(1), ctl.backend.attempts(2)), (d1 + 1, d2 + 1));
        assert!(!ctl.lock().dirty);
    }

    #[test]
    fn new_warmth_supersedes_a_pending_restore() {
        let ctl = GammaController::new(SwitchBackend::new([true, true, true]));
        ctl.apply(1, kelvin_to_rgb(2300), 100.0);
        ctl.backend.allow[1].store(false, Ordering::SeqCst);
        ctl.restore(2);
        assert_eq!(ctl.lock().pending_restore.len(), 1);
        ctl.backend.allow[1].store(true, Ordering::SeqCst);
        let res = ctl.apply(3, kelvin_to_rgb(3000), 100.0);
        assert_eq!(res.displays_updated, 2);
        assert!(ctl.lock().pending_restore.is_empty(), "the restore is no longer wanted");
    }

    #[test]
    fn a_display_that_rejects_everything_is_not_searched_on_every_edit() {
        let ctl = GammaController::new(SwitchBackend::new([true, false, true]));
        ctl.apply(1, kelvin_to_rgb(2300), 100.0);
        let first = ctl.backend.attempts(2);
        assert!(first > 1, "the first failure runs the full search");

        // A slider sweep: ten new targets inside the cooldown.
        for (i, k) in (2400..3400).step_by(100).enumerate() {
            let res = ctl.apply(2 + i as u64, kelvin_to_rgb(k), 100.0);
            assert_eq!(res.displays_updated, 1);
        }
        assert_eq!(ctl.backend.attempts(2), first + 10, "one attempt per edit while backing off");

        // It recovers as soon as it accepts the plain request again.
        ctl.backend.allow[1].store(true, Ordering::SeqCst);
        let res = ctl.apply(20, kelvin_to_rgb(3500), 100.0);
        assert_eq!((res.displays_updated, res.strength), (2, 1.0));
        assert!(ctl.lock().failed.is_empty());
    }

    #[test]
    fn resume_lifts_the_backoff_so_a_failed_display_gets_a_full_search() {
        let ctl = GammaController::new(SwitchBackend::new([true, false, true]));
        ctl.apply(1, kelvin_to_rgb(2300), 100.0);
        let before = ctl.backend.attempts(2);
        ctl.note_resume(std::time::Instant::now());
        ctl.apply(2, kelvin_to_rgb(2400), 100.0);
        let after_resume = ctl.backend.attempts(2);
        assert!(after_resume > before + 1, "one full search after resume");
        // Still failing: later edits in the settle window back off again.
        for (i, k) in (2500..3500).step_by(100).enumerate() {
            ctl.apply(3 + i as u64, kelvin_to_rgb(k), 100.0);
        }
        assert_eq!(ctl.backend.attempts(2), after_resume + 10);
    }

    #[test]
    fn keep_on_quit_still_finishes_a_pause_on_exit() {
        let ctl = GammaController::new(SwitchBackend::new([true, true, true]));
        ctl.set_keep_on_exit(true);
        ctl.apply(1, kelvin_to_rgb(2300), 100.0);
        ctl.backend.allow[1].store(false, Ordering::SeqCst);
        ctl.restore(2);
        ctl.backend.allow[1].store(true, Ordering::SeqCst);
        let d2 = ctl.backend.attempts(2);
        ctl.shutdown();
        assert_eq!(ctl.backend.attempts(2), d2 + 1, "the pause is completed");
        assert!(!ctl.lock().dirty);

        // With warmth on, keep-on-quit still leaves it alone.
        let warm = GammaController::new(SwitchBackend::new([true, true, true]));
        warm.set_keep_on_exit(true);
        warm.apply(1, kelvin_to_rgb(2300), 100.0);
        let before = (warm.backend.attempts(1), warm.backend.attempts(2));
        warm.shutdown();
        assert_eq!((warm.backend.attempts(1), warm.backend.attempts(2)), before);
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

    #[test]
    fn write_with_limit_from_uses_fast_search_when_hint_is_full() {
        let backend = MockBackend::new(15000, GammaRamp::identity());
        let base = GammaRamp::identity();
        let target = GammaRamp::scaled(&base, 1.0, 0.2, 0.2);
        let s = write_with_limit_from(&backend, &DisplayId::Screen, &base, &target, Some(1.0)).unwrap();
        assert!(s > 0.0 && s < 1.0);
        assert!(*backend.writes.lock().unwrap() <= (LIMIT_SEARCH_STEPS as usize) + 1);
    }
}
