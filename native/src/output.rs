//! Writes the panel's display previews off the UI thread.
//!
//! A ramp write can take several driver calls (a range-limited display is
//! searched), so dragging would stutter if the UI thread waited on it. Only
//! the newest request is kept: older ones are dropped, never written late.
//! The thread exists only while the panel is open.

use std::sync::{Arc, Condvar, Mutex};
use std::thread::JoinHandle;

use crate::gamma::{effect_multipliers, GammaApplyResult};

#[derive(Clone, Copy, PartialEq)]
pub enum Request {
    /// Kelvin (rounded) and brightness percent, on the curve tint.
    Warm(u32, f64),
    /// Back to the baseline (Night Light off or paused).
    Off,
}

struct Shared {
    slot: Mutex<(Option<Request>, bool)>,
    cv: Condvar,
    result: Mutex<Option<GammaApplyResult>>,
}

pub struct Writer {
    shared: Arc<Shared>,
    thread: Option<JoinHandle<()>>,
}

impl Writer {
    /// `done` runs on the writer thread after each write (post a message from it).
    pub fn start(done: impl Fn() + Send + 'static) -> Writer {
        let shared = Arc::new(Shared { slot: Mutex::new((None, false)), cv: Condvar::new(), result: Mutex::new(None) });
        let s = shared.clone();
        let thread = std::thread::Builder::new()
            .name("gamma-writer".into())
            .stack_size(256 * 1024)
            .spawn(move || {
                let mut applied: Option<Request> = None;
                loop {
                    let req = {
                        let mut g = s.slot.lock().unwrap_or_else(|e| e.into_inner());
                        loop {
                            if let Some(r) = g.0.take() {
                                break r;
                            }
                            if g.1 {
                                return;
                            }
                            g = s.cv.wait(g).unwrap_or_else(|e| e.into_inner());
                        }
                    };
                    if applied == Some(req) {
                        continue;
                    }
                    let Some(ctl) = crate::CONTROLLER.get() else { continue };
                    let seq = ctl.next_seq();
                    let res = match req {
                        Request::Warm(k, b) => ctl.apply(seq, effect_multipliers(k, "curve"), b),
                        Request::Off => ctl.restore(seq),
                    };
                    if res.stale {
                        continue;
                    }
                    applied = res.applied.then_some(req);
                    *s.result.lock().unwrap_or_else(|e| e.into_inner()) = Some(res);
                    done();
                }
            })
            .ok();
        Writer { shared, thread }
    }

    pub fn set(&self, req: Request) {
        self.shared.slot.lock().unwrap_or_else(|e| e.into_inner()).0 = Some(req);
        self.shared.cv.notify_one();
    }

    pub fn take_result(&self) -> Option<GammaApplyResult> {
        self.shared.result.lock().unwrap_or_else(|e| e.into_inner()).take()
    }

    /// Writes whatever is pending, then ends the thread.
    pub fn finish(mut self) {
        self.shared.slot.lock().unwrap_or_else(|e| e.into_inner()).1 = true;
        self.shared.cv.notify_one();
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}
