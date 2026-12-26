//! Grayscale for the whole desktop, on every monitor.
//!
//! A gamma ramp maps each channel on its own, so it cannot remove colour. This
//! uses the Magnification API's full-screen colour matrix instead, which
//! Windows applies while composing the desktop; the warmth ramp then tints the
//! gray picture. Only the colour effect is touched, never the magnification
//! level or the input transform.
//!
//! Magnification.dll is loaded the first time grayscale is turned on. It is
//! never on at start and is not saved. Everything runs on the main thread
//! except `emergency_off` (the panic hook).

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};

use windows::core::{s, w, BOOL};
use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryExW, LOAD_LIBRARY_SEARCH_SYSTEM32};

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
    on: bool,
}

impl<A: Api> Switch<A> {
    fn turn_on(&mut self) -> Result<(), Error> {
        if self.on {
            return Ok(());
        }
        if !self.api.init() {
            return Err(Error::Unavailable);
        }
        // An all-zero answer is "nothing set", not a real effect.
        let foreign = |m: Matrix| !same(&m, &IDENTITY) && !same(&m, &GRAY) && !same(&m, &[0.0; 25]);
        if self.api.get().is_some_and(foreign) {
            self.api.uninit();
            return Err(Error::Busy);
        }
        if !self.write_gray() {
            self.api.set(&IDENTITY);
            self.api.uninit();
            return Err(Error::Unavailable);
        }
        self.on = true;
        Ok(())
    }

    /// True only if Windows took it and does not report something else.
    fn write_gray(&mut self) -> bool {
        self.api.set(&GRAY) && self.api.get().map_or(true, |m| same(&m, &GRAY))
    }

    fn turn_off(&mut self) -> Result<(), Error> {
        if !self.on {
            return Ok(());
        }
        if !self.api.set(&IDENTITY) {
            return Err(Error::StuckOn);
        }
        self.api.uninit();
        self.on = false;
        Ok(())
    }

    /// After sleep, unlock or a display change: put the effect on again.
    fn reapply(&mut self) -> Result<(), Error> {
        if !self.on || self.write_gray() {
            return Ok(());
        }
        self.turn_off()?;
        Err(Error::Unavailable)
    }

    /// Exit: whatever happens, ask for normal colours and let go.
    fn finish(&mut self) {
        if self.on {
            self.api.set(&IDENTITY);
            self.api.uninit();
            self.on = false;
        }
    }

    /// Start after a crash: clears our own effect if Windows kept it.
    fn clear_leftover(&mut self) {
        if self.api.init() {
            if self.api.get().is_some_and(|m| same(&m, &GRAY)) {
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

static SWITCH: Mutex<Switch<Magnification>> = Mutex::new(Switch { api: Magnification, on: false });
/// A copy of the state that can be read without the lock (painting, the panic hook).
static ON: AtomicBool = AtomicBool::new(false);

fn with<T>(f: impl FnOnce(&mut Switch<Magnification>) -> T) -> T {
    let mut s = SWITCH.lock().unwrap_or_else(|e| e.into_inner());
    let out = f(&mut s);
    ON.store(s.on, Ordering::SeqCst);
    out
}

/// Exists while grayscale is on, so a start after a crash knows to check.
fn marker() -> Option<PathBuf> {
    crate::system::schedule_path().map(|p| p.with_file_name("grayscale.on"))
}

fn sync_marker() {
    if let Some(p) = marker() {
        if is_on() {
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

pub fn set(on: bool) -> Result<(), Error> {
    let res = with(|s| if on { s.turn_on() } else { s.turn_off() });
    sync_marker();
    res
}

pub fn reapply() -> Result<(), Error> {
    if !is_on() {
        return Ok(());
    }
    let res = with(|s| s.reapply());
    if !is_on() {
        sync_marker();
    }
    res
}

pub fn shutdown() {
    if is_on() {
        with(|s| s.finish());
        sync_marker();
    }
}

/// From the panic hook: no locks, no clean-up, just normal colours.
pub fn emergency_off() {
    if is_on() {
        Magnification.set(&IDENTITY);
    }
}

/// At start: if the last run died with grayscale on, make sure it is gone.
pub fn recover() {
    if marker().is_some_and(|p| p.exists()) {
        with(|s| s.clear_leftover());
        sync_marker();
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
}
