//! Grayscale and deep warmth for the whole desktop, on every monitor.
//!
//! A gamma ramp maps each channel on its own, so it cannot remove colour. This
//! uses the Magnification API's full-screen colour matrix instead, which
//! Windows applies while composing the desktop; the warmth ramp then tints the
//! gray picture. Only the colour effect is touched, never the magnification
//! level or the input transform. The same matrix carries the part of the warmth
//! that Windows refuses in a gamma ramp (`set_tint`, see screen.rs).
//!
//! Magnification.dll is loaded the first time the matrix is needed. Grayscale
//! is never on at start and is not saved.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{channel, Sender};
use std::sync::{Mutex, OnceLock};
use std::thread::JoinHandle;

use windows::core::{s, w, BOOL};
use windows::Win32::Foundation::{LPARAM, WPARAM};
use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryExW, LOAD_LIBRARY_SEARCH_SYSTEM32};
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::UI::WindowsAndMessaging::{
    DispatchMessageW, GetMessageW, PeekMessageW, PostThreadMessageW, MSG, PM_NOREMOVE, WM_APP, WM_QUIT,
};

/// `MAGCOLOREFFECT`: a 5 × 5 matrix, row vector `[r g b a 1]` times matrix.
type Matrix = [f32; 25];

const IDENTITY: Matrix = [
    1.0, 0.0, 0.0, 0.0, 0.0, //
    0.0, 1.0, 0.0, 0.0, 0.0, //
    0.0, 0.0, 1.0, 0.0, 0.0, //
    0.0, 0.0, 0.0, 1.0, 0.0, //
    0.0, 0.0, 0.0, 0.0, 1.0,
];

/// Every output channel gets the same luma (Rec. 601 weights; they sum to 1,
/// so white stays white).
const GRAY: Matrix = [
    0.299, 0.299, 0.299, 0.0, 0.0, //
    0.587, 0.587, 0.587, 0.0, 0.0, //
    0.114, 0.114, 0.114, 0.0, 0.0, //
    0.0, 0.0, 0.0, 1.0, 0.0, //
    0.0, 0.0, 0.0, 0.0, 1.0,
];

/// Grayscale (or not), then each channel scaled by `tint`.
fn matrix(gray: bool, tint: [f32; 3]) -> Matrix {
    let mut m = if gray { GRAY } else { IDENTITY };
    for (c, t) in tint.iter().enumerate() {
        for row in 0..3 {
            m[row * 5 + c] *= t;
        }
    }
    m
}

/// True for any matrix this app could have set (or none at all).
fn ours(m: &Matrix) -> bool {
    let scale = |v: f32| v.clamp(0.0, 1.0);
    let plain = matrix(false, [scale(m[0]), scale(m[6]), scale(m[12])]);
    let gray = matrix(true, std::array::from_fn(|c| scale(m[5 + c] / GRAY[5])));
    same(m, &plain) || same(m, &gray) || same(m, &[0.0; 25])
}

fn same(a: &Matrix, b: &Matrix) -> bool {
    a.iter().zip(b).all(|(x, y)| (x - y).abs() < 0.01)
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Error {
    /// Windows refused, or has no Magnification API.
    Unavailable,
    /// Another program (e.g. Magnifier's inverted colours) already has an effect on.
    Busy,
    /// The effect could not be taken off again.
    StuckOn,
}

impl Error {
    pub fn text(self) -> &'static str {
        match self {
            Error::Unavailable => "Grayscale unavailable",
            Error::Busy => "Another color filter is on",
            Error::StuckOn => "Grayscale did not turn off",
        }
    }
}

trait Api {
    fn init(&mut self) -> bool;
    fn uninit(&mut self);
    fn set(&mut self, m: &Matrix) -> bool;
    /// The effect in force, if Windows will say.
    fn get(&mut self) -> Option<Matrix>;
}

struct Switch<A: Api> {
    api: A,
    /// Grayscale is on.
    on: bool,
    tint: [f32; 3],
    /// The API is initialised and our matrix is in force.
    active: bool,
}

impl<A: Api> Switch<A> {
    fn turn_on(&mut self) -> Result<(), Error> {
        self.change(true, self.tint)
    }

    fn turn_off(&mut self) -> Result<(), Error> {
        self.change(false, self.tint)
    }

    fn change(&mut self, gray: bool, tint: [f32; 3]) -> Result<(), Error> {
        if (gray, tint) == (self.on, self.tint) {
            return Ok(());
        }
        if !gray && tint == [1.0; 3] {
            if self.active {
                if !self.api.set(&IDENTITY) {
                    return Err(Error::StuckOn);
                }
                self.api.uninit();
            }
        } else {
            if !self.active {
                if !self.api.init() {
                    return Err(Error::Unavailable);
                }
                if self.api.get().is_some_and(|m| !ours(&m)) {
                    self.api.uninit();
                    return Err(Error::Busy);
                }
            }
            if !self.write(&matrix(gray, tint)) {
                if self.active {
                    self.api.set(&matrix(self.on, self.tint));
                } else {
                    self.api.set(&IDENTITY);
                    self.api.uninit();
                }
                return Err(if self.on && !gray { Error::StuckOn } else { Error::Unavailable });
            }
        }
        self.active = gray || tint != [1.0; 3];
        (self.on, self.tint) = (gray, tint);
        Ok(())
    }

    /// True only if Windows took it and does not report something else.
    fn write(&mut self, want: &Matrix) -> bool {
        self.api.set(want) && self.api.get().map_or(true, |m| same(&m, want))
    }

    /// After sleep, unlock or a display change: put the effect on again.
    fn reapply(&mut self) -> Result<(), Error> {
        if !self.active || self.write(&matrix(self.on, self.tint)) {
            return Ok(());
        }
        self.change(false, [1.0; 3])?;
        Err(Error::Unavailable)
    }

    /// Puts the effect back if Windows dropped it; another program's is left alone.
    fn restore_dropped(&mut self) {
        if self.active && self.api.get().is_some_and(|m| same(&m, &IDENTITY) || same(&m, &[0.0; 25])) {
            self.api.set(&matrix(self.on, self.tint));
        }
    }

    /// Exit: whatever happens, ask for normal colours and let go.
    fn finish(&mut self) {
        if self.active {
            self.api.set(&IDENTITY);
            self.api.uninit();
            (self.on, self.tint, self.active) = (false, [1.0; 3], false);
        }
    }

    /// Start after a crash: clears our own effect if Windows kept it.
    fn clear_leftover(&mut self) {
        if self.api.init() {
            if self.api.get().is_some_and(|m| ours(&m)) {
                self.api.set(&IDENTITY);
            }
            self.api.uninit();
        }
    }
}

// ---- Windows -------------------------------------------------------------------------------

struct Dll {
    init: unsafe extern "system" fn() -> BOOL,
    uninit: unsafe extern "system" fn() -> BOOL,
    set: unsafe extern "system" fn(*const Matrix) -> BOOL,
    get: unsafe extern "system" fn(*mut Matrix) -> BOOL,
}

/// Loaded on first use, from System32 only, and kept until exit.
fn dll() -> Option<&'static Dll> {
    static DLL: OnceLock<Option<Dll>> = OnceLock::new();
    DLL.get_or_init(|| unsafe {
        let lib = LoadLibraryExW(w!("Magnification.dll"), None, LOAD_LIBRARY_SEARCH_SYSTEM32).ok()?;
        // SAFETY: the signatures are the documented ones; MAGCOLOREFFECT is float[5][5].
        Some(Dll {
            init: std::mem::transmute(GetProcAddress(lib, s!("MagInitialize"))?),
            uninit: std::mem::transmute(GetProcAddress(lib, s!("MagUninitialize"))?),
            set: std::mem::transmute(GetProcAddress(lib, s!("MagSetFullscreenColorEffect"))?),
            get: std::mem::transmute(GetProcAddress(lib, s!("MagGetFullscreenColorEffect"))?),
        })
    })
    .as_ref()
}

struct Magnification;

impl Api for Magnification {
    fn init(&mut self) -> bool {
        dll().is_some_and(|d| unsafe { (d.init)() }.as_bool())
    }
    fn uninit(&mut self) {
        if let Some(d) = dll() {
            let _ = unsafe { (d.uninit)() };
        }
    }
    fn set(&mut self, m: &Matrix) -> bool {
        dll().is_some_and(|d| unsafe { (d.set)(m) }.as_bool())
    }
    fn get(&mut self) -> Option<Matrix> {
        let mut m = [0.0; 25];
        dll().filter(|d| unsafe { (d.get)(&mut m) }.as_bool()).map(|_| m)
    }
}

type Job = Box<dyn FnOnce(&mut Switch<Magnification>) + Send>;

/// Windows only takes the matrix from the thread that initialised the API, and
/// it is asked for by both the UI and the gamma writer. So one thread owns it,
/// and that thread exists only while the matrix is in force.
struct Worker {
    jobs: Sender<Job>,
    thread_id: u32,
    thread: JoinHandle<()>,
}

impl Worker {
    fn start() -> Option<Worker> {
        let (jobs, inbox) = channel::<Job>();
        let (ready, started) = channel();
        let thread = std::thread::Builder::new()
            .name("colour-matrix".into())
            .stack_size(256 * 1024)
            .spawn(move || unsafe {
                let mut msg = MSG::default();
                // Creates the message queue, so that posts to this thread arrive.
                let _ = PeekMessageW(&mut msg, None, 0, 0, PM_NOREMOVE);
                let _ = ready.send(GetCurrentThreadId());
                let mut switch = Switch { api: Magnification, on: false, tint: [1.0; 3], active: false };
                while GetMessageW(&mut msg, None, 0, 0).0 > 0 {
                    DispatchMessageW(&msg);
                    while let Ok(job) = inbox.try_recv() {
                        job(&mut switch);
                    }
                }
            })
            .ok()?;
        Some(Worker { jobs, thread_id: started.recv().ok()?, thread })
    }

    fn send(&self, job: Job) -> bool {
        self.jobs.send(job).is_ok()
            && unsafe { PostThreadMessageW(self.thread_id, WM_APP, WPARAM(0), LPARAM(0)) }.is_ok()
    }

    fn stop(self) {
        if unsafe { PostThreadMessageW(self.thread_id, WM_QUIT, WPARAM(0), LPARAM(0)) }.is_ok() {
            let _ = self.thread.join();
        }
    }
}

static WORKER: Mutex<Option<Worker>> = Mutex::new(None);
/// A copy of the state that can be read without the lock (painting, the panic hook).
static ON: AtomicBool = AtomicBool::new(false);
/// The same for the matrix being in force (grayscale, warmth or both).
static ACTIVE: AtomicBool = AtomicBool::new(false);

/// Runs `f` on the matrix thread and waits for it. `None`: the thread is not there.
fn with<T: Send + 'static>(f: impl FnOnce(&mut Switch<Magnification>) -> T + Send + 'static) -> Option<T> {
    let mut slot = WORKER.lock().unwrap_or_else(|e| e.into_inner());
    if slot.is_none() {
        *slot = Worker::start();
    }
    let (tx, rx) = channel();
    let sent = slot.as_ref()?.send(Box::new(move |s| {
        let out = f(s);
        let _ = tx.send((out, s.on, s.active));
    }));
    let answer = if sent { rx.recv().ok() } else { None };
    let (on, active) = answer.as_ref().map_or((false, false), |a| (a.1, a.2));
    if !active {
        if let Some(w) = slot.take() {
            w.stop();
        }
    }
    ON.store(on, Ordering::SeqCst);
    if ACTIVE.swap(active, Ordering::SeqCst) != active {
        sync_marker(active);
    }
    answer.map(|a| a.0)
}

/// Exists while the matrix is in force, so a start after a crash knows to check.
fn marker() -> Option<PathBuf> {
    crate::system::schedule_path().map(|p| p.with_file_name("grayscale.on"))
}

fn sync_marker(active: bool) {
    if let Some(p) = marker() {
        if active {
            if let Some(dir) = p.parent() {
                let _ = std::fs::create_dir_all(dir);
            }
            let _ = std::fs::write(p, b"");
        } else {
            let _ = std::fs::remove_file(p);
        }
    }
}

pub fn is_on() -> bool {
    ON.load(Ordering::SeqCst)
}

pub fn is_active() -> bool {
    ACTIVE.load(Ordering::SeqCst)
}

pub fn has_tint() -> bool {
    is_active() && with(|s| s.tint != [1.0; 3]).unwrap_or(false)
}

pub fn set(on: bool) -> Result<(), Error> {
    if !on && !is_active() {
        return Ok(());
    }
    with(move |s| if on { s.turn_on() } else { s.turn_off() }).unwrap_or(Err(Error::Unavailable))
}

/// Scales the red, green and blue of the whole desktop; `[1.0; 3]` is off.
pub fn set_tint(tint: [f32; 3]) -> Result<(), Error> {
    if tint == [1.0; 3] && !is_active() {
        return Ok(());
    }
    with(move |s| s.change(s.on, tint)).unwrap_or(Err(Error::Unavailable))
}

pub fn reapply() -> Result<(), Error> {
    if !is_active() {
        return Ok(());
    }
    with(|s| s.reapply()).unwrap_or(Err(Error::Unavailable))
}

pub fn restore_dropped() {
    if is_active() {
        with(|s| s.restore_dropped());
    }
}

pub fn shutdown() {
    if is_active() {
        with(|s| s.finish());
    }
}

/// From the panic hook: never blocks for long, no clean-up, just normal colours.
pub fn emergency_off() {
    // The direct call only works if it is the matrix thread that panicked.
    if is_active() && !Magnification.set(&IDENTITY) {
        if let Ok(slot) = WORKER.try_lock() {
            let (tx, rx) = channel();
            let job: Job = Box::new(move |s| {
                s.finish();
                let _ = tx.send(());
            });
            if slot.as_ref().is_some_and(|w| w.send(job)) {
                let _ = rx.recv_timeout(std::time::Duration::from_millis(500));
            }
        }
    }
}

/// At start: if the last run died with the matrix on, make sure it is gone.
pub fn recover() {
    if marker().is_some_and(|p| p.exists()) {
        with(|s| s.clear_leftover());
        sync_marker(false);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A pretend desktop. Nothing here touches the real screen.
    struct Mock {
        ready: bool,
        effect: Matrix,
        init_ok: bool,
        set_ok: bool,
        readable: bool,
        ignores_writes: bool,
        inits: i32,
    }

    fn mock() -> Switch<Mock> {
        Switch {
            api: Mock { ready: false, effect: IDENTITY, init_ok: true, set_ok: true, readable: true, ignores_writes: false, inits: 0 },
            on: false,
            tint: [1.0; 3],
            active: false,
        }
    }

    impl Api for Mock {
        fn init(&mut self) -> bool {
            self.ready = self.init_ok;
            self.inits += self.init_ok as i32;
            self.init_ok
        }
        fn uninit(&mut self) {
            assert!(self.ready, "uninit without init");
            self.ready = false;
            self.inits -= 1;
        }
        fn set(&mut self, m: &Matrix) -> bool {
            assert!(self.ready, "set without init");
            if self.set_ok && !self.ignores_writes {
                self.effect = *m;
            }
            self.set_ok
        }
        fn get(&mut self) -> Option<Matrix> {
            self.readable.then_some(self.effect)
        }
    }

    fn apply(m: &Matrix, rgb: [f32; 3]) -> [f32; 3] {
        let v = [rgb[0], rgb[1], rgb[2], 1.0, 1.0];
        std::array::from_fn(|c| (0..5).map(|r| v[r] * m[r * 5 + c]).sum())
    }

    #[test]
    fn the_matrix_removes_colour_and_keeps_black_and_white() {
        for rgb in [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0], [0.9, 0.4, 0.1]] {
            let [r, g, b] = apply(&GRAY, rgb);
            assert!((r - g).abs() < 1e-6 && (g - b).abs() < 1e-6 && r > 0.0 && r < 1.0, "{rgb:?}");
            assert_eq!(apply(&IDENTITY, rgb), rgb);
        }
        assert_eq!(apply(&GRAY, [0.0; 3]), [0.0; 3]);
        assert!(apply(&GRAY, [1.0; 3]).iter().all(|v| (v - 1.0).abs() < 1e-6));
        // Green looks brighter than red, red brighter than blue.
        let l = |rgb| apply(&GRAY, rgb)[0];
        assert!(l([0.0, 1.0, 0.0]) > l([1.0, 0.0, 0.0]) && l([1.0, 0.0, 0.0]) > l([0.0, 0.0, 1.0]));
    }

    #[test]
    fn on_and_off_put_the_colours_back_and_release_the_api() {
        let mut s = mock();
        for _ in 0..3 {
            s.turn_on().unwrap();
            s.turn_on().unwrap();
            assert!(s.on && same(&s.api.effect, &GRAY) && s.api.inits == 1);
            s.turn_off().unwrap();
            s.turn_off().unwrap();
            assert!(!s.on && s.api.effect == IDENTITY && s.api.inits == 0);
        }
    }

    #[test]
    fn a_failure_is_never_shown_as_on() {
        let mut s = mock();
        s.api.init_ok = false;
        assert_eq!(s.turn_on(), Err(Error::Unavailable));
        let mut s = mock();
        s.api.set_ok = false;
        assert_eq!(s.turn_on(), Err(Error::Unavailable));
        assert_eq!((s.on, s.api.inits), (false, 0));
        let mut s = mock();
        s.api.ignores_writes = true;
        assert_eq!(s.turn_on(), Err(Error::Unavailable));
        assert_eq!((s.on, s.api.inits), (false, 0));
        // No read-back: trust the return value.
        let mut s = mock();
        s.api.readable = false;
        assert_eq!((s.turn_on(), s.on), (Ok(()), true));
    }

    #[test]
    fn another_programs_effect_is_left_alone() {
        let mut inverted = IDENTITY;
        inverted[0] = -1.0;
        let mut s = mock();
        s.api.effect = inverted;
        assert_eq!(s.turn_on(), Err(Error::Busy));
        assert_eq!((s.on, s.api.effect, s.api.inits), (false, inverted, 0));
        s.clear_leftover();
        assert_eq!(s.api.effect, inverted);
    }

    #[test]
    fn a_failed_turn_off_still_shows_on_and_can_be_tried_again() {
        let mut s = mock();
        s.turn_on().unwrap();
        s.api.set_ok = false;
        assert_eq!((s.turn_off(), s.on), (Err(Error::StuckOn), true));
        s.api.set_ok = true;
        assert_eq!((s.turn_off(), s.on), (Ok(()), false));
        assert_eq!(s.api.effect, IDENTITY);
    }

    #[test]
    fn it_comes_back_after_sleep_and_goes_away_on_exit() {
        let mut s = mock();
        s.reapply().unwrap();
        assert_eq!(s.api.inits, 0, "off: nothing is loaded");
        s.turn_on().unwrap();
        s.api.effect = IDENTITY; // Windows dropped it
        s.reapply().unwrap();
        assert!(s.on && same(&s.api.effect, &GRAY));
        s.finish();
        assert_eq!((s.on, s.api.effect, s.api.inits), (false, IDENTITY, 0));
        s.finish();
    }

    #[test]
    fn a_leftover_from_a_crash_is_cleared_at_start() {
        let mut s = mock();
        s.api.effect = GRAY;
        s.clear_leftover();
        assert_eq!((s.on, s.api.effect, s.api.inits), (false, IDENTITY, 0));
    }

    #[test]
    fn warmth_and_grayscale_share_the_matrix() {
        let warm = [1.0, 0.6, 0.0];
        let mut s = mock();
        s.change(false, warm).unwrap();
        assert_eq!(apply(&s.api.effect, [1.0; 3]), warm);
        s.turn_on().unwrap();
        assert!(same(&s.api.effect, &matrix(true, warm)) && s.api.inits == 1);
        s.change(true, [1.0; 3]).unwrap();
        assert!(s.on && same(&s.api.effect, &GRAY));
        s.change(true, warm).unwrap();
        s.turn_off().unwrap();
        assert!(!s.on && s.active && same(&s.api.effect, &matrix(false, warm)));
        s.api.effect = IDENTITY; // Windows dropped it
        s.restore_dropped();
        assert!(same(&s.api.effect, &matrix(false, warm)));
        s.change(false, [1.0; 3]).unwrap();
        assert_eq!((s.active, s.api.effect, s.api.inits), (false, IDENTITY, 0));
    }

    #[test]
    fn only_our_own_matrices_are_recognised() {
        for tint in [[1.0; 3], [1.0, 0.3, 0.0], [0.4, 0.2, 0.1]] {
            assert!(ours(&matrix(false, tint)) && ours(&matrix(true, tint)));
        }
        let mut inverted = IDENTITY;
        inverted[0] = -1.0;
        assert!(!ours(&inverted));
    }

    /// Changes the real screen for a moment: `cargo test live_ -- --ignored`.
    /// Fails if a colour effect is already on.
    #[test]
    #[ignore]
    fn live_any_thread_can_set_the_matrix() {
        let warm = |blue: f32| matrix(false, [1.0, 0.6, blue]);
        let seen = || with(|s| s.api.get()).unwrap().unwrap();
        set_tint([1.0, 0.6, 0.3]).unwrap();
        assert!(is_active() && same(&seen(), &warm(0.3)));
        std::thread::spawn(|| set_tint([1.0, 0.6, 0.0]).unwrap()).join().unwrap();
        assert!(same(&seen(), &warm(0.0)));
        set(true).unwrap();
        assert!(same(&seen(), &matrix(true, [1.0, 0.6, 0.0])));
        set(false).unwrap();
        set_tint([1.0; 3]).unwrap();
        assert!(!is_active() && WORKER.lock().unwrap().is_none());
        with(|s| {
            assert!(s.api.init() && same(&s.api.get().unwrap(), &IDENTITY));
            s.api.uninit();
        })
        .unwrap();
    }
}
