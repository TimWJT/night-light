//! Puts warmth on the screen: the gamma ramp as far as Windows allows, and the
//! desktop colour matrix (see grayscale.rs) for the rest.
//!
//! Without a registry change Windows refuses ramps that cut a channel below
//! about half, which leaves a warm screen pink and dim with half its blue. So
//! the ramp only goes down to `RAMP_FLOOR` and the matrix scales what is left.
//! Mild warmth never needs the matrix.

use std::sync::{Mutex, MutexGuard};

use crate::gamma::GammaApplyResult;
use crate::{grayscale, CONTROLLER};

/// Safely inside the ramp range every driver accepts.
const RAMP_FLOOR: f64 = 0.55;

type Rgb = (f64, f64, f64);

/// The last full request while warmth is on. Holding the lock also keeps the
/// ramp and the matrix of two requests from mixing.
static REQUEST: Mutex<Option<(Rgb, f64)>> = Mutex::new(None);

fn lock() -> MutexGuard<'static, Option<(Rgb, f64)>> {
    REQUEST.lock().unwrap_or_else(|e| e.into_inner())
}

/// Splits a request into the ramp's share and the matrix's share.
/// Multiplied together they give the request.
fn split(rgb: Rgb, brightness: f64) -> (Rgb, [f32; 3]) {
    let pct = if brightness.is_finite() { brightness } else { 100.0 };
    let dim = pct.clamp(20.0, 100.0) / 100.0;
    let part = |m: f64| {
        let want = (m * dim).clamp(0.0, 1.0);
        let ramp = want.max(RAMP_FLOOR);
        (ramp, (want / ramp) as f32)
    };
    let (r, g, b) = (part(rgb.0), part(rgb.1), part(rgb.2));
    ((r.0, g.0, b.0), [r.1, g.1, b.1])
}

pub fn apply(rgb: Rgb, brightness: f64) -> Option<GammaApplyResult> {
    let ctl = CONTROLLER.get()?;
    let mut last = lock();
    let (ramp, tint) = split(rgb, brightness);
    let res = if grayscale::set_tint(tint).is_ok() {
        ctl.apply(ctl.next_seq(), ramp, 100.0)
    } else {
        // No matrix (another colour filter is on): as much as the ramp can do.
        let _ = grayscale::set_tint([1.0; 3]);
        ctl.apply(ctl.next_seq(), rgb, brightness)
    };
    if !res.stale {
        *last = Some((rgb, brightness));
    }
    Some(res)
}

/// Warmth off. Grayscale, if on, stays.
pub fn restore() -> Option<GammaApplyResult> {
    let ctl = CONTROLLER.get()?;
    let mut last = lock();
    let _ = grayscale::set_tint([1.0; 3]);
    let res = ctl.restore(ctl.next_seq());
    if !res.stale {
        *last = None;
    }
    Some(res)
}

/// Every few seconds: puts back what Windows dropped, or clears what it kept.
pub fn reassert() {
    let Some(ctl) = CONTROLLER.get() else { return };
    let last = lock();
    ctl.reassert();
    if last.is_none() {
        let _ = grayscale::set_tint([1.0; 3]);
    } else {
        grayscale::restore_dropped();
    }
}

/// On exit. The matrix ends with the process, so warmth that is kept after
/// quitting goes back to what the ramp alone can show.
pub fn shutdown(keep_warmth: bool) {
    let last = lock();
    let Some(ctl) = CONTROLLER.get() else { return grayscale::shutdown() };
    if let (true, true, Some((rgb, brightness))) = (keep_warmth, grayscale::has_tint(), *last) {
        ctl.apply(ctl.next_seq(), rgb, brightness);
    }
    grayscale::shutdown();
    ctl.shutdown();
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gamma::effect_multipliers;

    #[test]
    fn the_two_shares_make_the_whole_request() {
        for k in (1200..=6500).step_by(50) {
            for b in [20.0, 60.0, 100.0] {
                let rgb = effect_multipliers(k, "curve");
                let (ramp, tint) = split(rgb, b);
                for (want, (r, t)) in
                    [rgb.0, rgb.1, rgb.2].iter().zip([ramp.0, ramp.1, ramp.2].iter().zip(tint))
                {
                    assert!((want * b / 100.0 - r * t as f64).abs() < 1e-6, "{k} {b}");
                    assert!(*r >= RAMP_FLOOR && (0.0..=1.0).contains(&t));
                }
            }
        }
    }

    #[test]
    fn mild_warmth_needs_no_matrix_and_the_warmest_has_no_blue() {
        assert_eq!(split((1.0, 0.8, 0.6), 100.0).1, [1.0; 3]);
        assert_eq!(split(effect_multipliers(1200, "curve"), 100.0).1[2], 0.0);
    }
}
