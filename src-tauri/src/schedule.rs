// The custom warmth curve, ported from `src/main.js` so it can run with no webview.
//
// While the window is open the page drives the display (it also does the
// previews). When Night Light sits in the tray the webview is destroyed, which
// frees ~95% of the app's memory, and this module keeps the schedule going
// from the settings the page last pushed (`set_schedule`, saved to disk so a
// sign-in start needs no webview at all).
//
// Keep the maths in step with `curveAt`, `easeValue` and `evaluateCurrentOutput`
// in main.js; the tests below pin values produced by the JS.

use serde::{Deserialize, Serialize};

/// One point on the curve: the display reaches `k` at minute `t`, fading over
/// the `fade` minutes before it along `ease`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct CurvePoint {
    pub t: f64,
    pub k: f64,
    pub fade: f64,
    pub ease: String,
}

impl Default for CurvePoint {
    fn default() -> Self {
        CurvePoint { t: 0.0, k: 6500.0, fade: 30.0, ease: "smooth".into() }
    }
}

/// What the page pushes. Field names match the page's `state` keys.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ScheduleConfig {
    pub enabled: bool,
    pub mode: String,
    pub points: Option<Vec<CurvePoint>>,
    pub manual_k: f64,
    pub brightness: f64,
    pub effect: String,
    /// Epoch ms; 0 = no movie timer.
    pub movie_until: f64,
    /// Epoch ms; 0 = not paused.
    pub pause_until: f64,
    pub keep_on_close: bool,
    pub close_to_tray: bool,
    /// Native build only (the Tauri page keeps its own copy in localStorage).
    pub update_on_start: bool,
    // Saved by 1.3.0 and earlier (sunset schedule). Only read to build a
    // curve when no `points` were saved yet.
    #[serde(skip_serializing)]
    pub day_k: Option<f64>,
    #[serde(skip_serializing)]
    pub sunset_k: Option<f64>,
    #[serde(skip_serializing)]
    pub night_k: Option<f64>,
    #[serde(skip_serializing)]
    pub wake_time: Option<f64>,
}

impl Default for ScheduleConfig {
    fn default() -> Self {
        ScheduleConfig {
            enabled: true,
            mode: "schedule".into(),
            points: None,
            manual_k: 3400.0,
            brightness: 100.0,
            effect: "normal".into(),
            movie_until: 0.0,
            pause_until: 0.0,
            keep_on_close: false,
            close_to_tray: true,
            update_on_start: true,
            day_k: None,
            sunset_k: None,
            night_k: None,
            wake_time: None,
        }
    }
}

impl ScheduleConfig {
    /// The curve to follow, cleaned up the same way the page does.
    pub fn curve(&self) -> Vec<CurvePoint> {
        match &self.points {
            Some(p) if self.mode == "curve" && !p.is_empty() => {
                let mut pts = p.clone();
                pts.retain(|q| q.t.is_finite() && q.k.is_finite());
                for q in &mut pts {
                    q.t = wrap(q.t);
                    q.k = q.k.clamp(1200.0, 6500.0);
                }
                pts.sort_by(|a,b| a.t.total_cmp(&b.t));
                pts.dedup_by(|a,b| a.t == b.t);
                pts.truncate(12);
                pts
            }
            Some(p) if !p.is_empty() => normalize_points(p),
            _ => make_points(
                clamp_num(self.day_k.unwrap_or(6500.0), 1200.0, 6500.0, 6500.0),
                clamp_num(self.sunset_k.unwrap_or(3400.0), 1200.0, 6500.0, 3400.0),
                clamp_num(self.night_k.unwrap_or(2300.0), 1200.0, 6500.0, 2300.0),
                js_round(clamp_num(self.wake_time.unwrap_or(7.0), 4.0, 11.0, 7.0) * 60.0),
            ),
        }
    }
}

/// Local wall-clock time.
#[derive(Clone, Copy, Debug)]
pub struct Clock {
    pub minutes: i32,
    pub now_ms: f64,
}

/// What the display should show.
#[derive(Clone, Debug, PartialEq)]
pub struct Target {
    pub kelvin: u32,
    pub brightness: f64,
    pub effect: String,
    pub paused: bool,
}

impl Target {
    pub fn key(&self) -> String {
        if self.paused {
            "paused".into()
        } else {
            format!("{}:{}:{}", self.kelvin, self.brightness, self.effect)
        }
    }
}

/// `Math.round`: halves go toward +infinity.
fn js_round(x: f64) -> f64 {
    (x + 0.5).floor()
}

fn clamp_num(v: f64, min: f64, max: f64, fallback: f64) -> f64 {
    if v.is_finite() { v.clamp(min, max) } else { fallback }
}

fn wrap(m: f64) -> f64 {
    // `rem_euclid` of a tiny negative rounds up to exactly 1440.
    let w = m.rem_euclid(1440.0);
    if w >= 1440.0 { 0.0 } else { w }
}

fn valid_ease(e: &str) -> &'static str {
    match e {
        "linear" => "linear",
        "easeIn" => "easeIn",
        "easeOut" => "easeOut",
        _ => "smooth",
    }
}

/// Port of `makePoints`: the starter curve (wake, evening, bedtime).
pub fn make_points(day_k: f64, eve_k: f64, night_k: f64, wake_min: f64) -> Vec<CurvePoint> {
    let p = |t: f64, k: f64, fade: f64| CurvePoint { t, k, fade, ease: "smooth".into() };
    normalize_points(&[
        p(wake_min, day_k, 30.0),
        p(1170.0, eve_k, 60.0),
        p(wrap(wake_min - 480.0), night_k, 45.0),
    ])
}

/// Port of `normalizePoints`.
pub fn normalize_points(raw: &[CurvePoint]) -> Vec<CurvePoint> {
    let mut out: Vec<CurvePoint> = Vec::new();
    for p in raw {
        if !p.t.is_finite() || !p.k.is_finite() {
            continue;
        }
        let t = wrap(js_round(p.t));
        if out.iter().any(|o| o.t == t) {
            continue;
        }
        out.push(CurvePoint {
            t,
            k: js_round(clamp_num(p.k, 1200.0, 6500.0, 3400.0)),
            fade: js_round(clamp_num(p.fade, 0.0, 720.0, 30.0)),
            ease: valid_ease(&p.ease).into(),
        });
        if out.len() == 12 {
            break;
        }
    }
    out.sort_by(|a, b| a.t.total_cmp(&b.t));
    if out.is_empty() {
        return make_points(6500.0, 3400.0, 2300.0, 420.0);
    }
    out
}

/// Port of `easeValue`.
pub fn ease_value(ease: &str, u: f64) -> f64 {
    let x = u.clamp(0.0, 1.0);
    match ease {
        "linear" => x,
        "easeIn" => x * x,
        "easeOut" => 1.0 - (1.0 - x) * (1.0 - x),
        _ => 0.5 - 0.5 * (std::f64::consts::PI * x).cos(),
    }
}

/// Port of `curveAt`: the Kelvin at a minute of the day.
pub fn curve_kelvin(minutes: f64, points: &[CurvePoint]) -> f64 {
    let n = points.len();
    if n == 0 {
        return 6500.0;
    }
    if n == 1 {
        return points[0].k;
    }
    let m = wrap(minutes);
    let mut p = n - 1;
    for (i, pt) in points.iter().enumerate() {
        if pt.t <= m { p = i } else { break }
    }
    let (prev, next) = (&points[p], &points[(p + 1) % n]);
    let span = match wrap(next.t - prev.t) { s if s == 0.0 => 1440.0, s => s };
    let elapsed = wrap(m - prev.t);
    let fade = next.fade.min(span);
    let start = span - fade;
    if fade > 0.0 && elapsed > start {
        let u = (elapsed - start) / fade;
        js_round(prev.k + (next.k - prev.k) * ease_value(&next.ease, u))
    } else {
        prev.k
    }
}

// Periodic monotone Hermite curve, matching makeCurve in src/curve.js.
// Legacy schedules retain their fade durations until the first panel open.
pub fn smooth_curve(minutes: f64, points: &[CurvePoint]) -> f64 {
    let n = points.len();
    if n < 2 { return points.first().map_or(6500.0, |p| p.k); }
    // Two points at the same minute span the whole day, as in curve.js.
    let span = |i: usize| match wrap(points[(i + 1) % n].t - points[i].t) {
        s if s > 0.0 => s,
        _ => 1440.0,
    };
    let slope = |i: usize| (points[(i + 1) % n].k - points[i].k) / span(i);
    let tangent = |i: usize| {
        let p = (i + n - 1) % n;
        let (prev, next) = (slope(p), slope(i));
        if prev * next <= 0.0 { return 0.0; }
        let a = 2.0 * span(i) + span(p);
        let b = span(i) + 2.0 * span(p);
        (a + b) / (a / prev + b / next)
    };
    let j = points.partition_point(|p| p.t <= wrap(minutes)) % n;
    let i = (j + n - 1) % n;
    let h = span(i);
    let u = wrap(minutes - points[i].t) / h;
    let v = 1.0 - u;
    points[i].k + (points[j].k - points[i].k) * u * u * (3.0 - 2.0 * u)
        + h * u * v * (v * tangent(i) - u * tangent(j))
}

/// Port of `evaluateCurrentOutput` (without the preview).
pub fn evaluate(cfg: &ScheduleConfig, clock: &Clock) -> Target {
    let paused = !cfg.enabled || cfg.pause_until > clock.now_ms;
    if paused {
        return Target { kelvin: 6500, brightness: 100.0, effect: "normal".into(), paused: true };
    }
    let brightness = clamp_num(cfg.brightness, 20.0, 100.0, 100.0);
    if cfg.mode == "curve" {
        return Target {
            kelvin: js_round(smooth_curve(clock.minutes as f64, &cfg.curve())) as u32,
            brightness,
            effect: "curve".into(),
            paused: false,
        };
    }
    let movie_expired = cfg.movie_until > 0.0 && clock.now_ms >= cfg.movie_until;
    let effect = match cfg.effect.as_str() {
        "movie" if movie_expired => "normal",
        e @ ("movie" | "darkroom" | "grayscale") => e,
        _ => "normal",
    };
    let kelvin = if effect == "movie" {
        4200.0
    } else if cfg.mode == "manual" {
        clamp_num(cfg.manual_k, 1200.0, 6500.0, 3400.0)
    } else {
        curve_kelvin(clock.minutes as f64, &cfg.curve())
    };
    Target {
        kelvin: js_round(kelvin).clamp(1000.0, 10000.0) as u32,
        brightness,
        effect: effect.into(),
        paused: false,
    }
}

/// When "Pause until morning" ends: the next time the curve climbs back to
/// its daytime (coolest) value, or 07:00 if the curve never changes.
pub fn next_morning(cfg: &ScheduleConfig, clock: &Clock) -> f64 {
    next_morning_at(cfg, clock, platform::local_minutes)
}

/// `local_minutes` gives the wall-clock minute of the day at an epoch-ms
/// instant, so the end lands on the right clock time when the clocks change
/// during the night.
fn next_morning_at(cfg: &ScheduleConfig, clock: &Clock, local_minutes: impl Fn(f64) -> i32) -> f64 {
    let pts = cfg.curve();
    let k = |m: i32| {
        let m = m.rem_euclid(1440) as f64;
        if cfg.mode == "curve" { smooth_curve(m, &pts) } else { curve_kelvin(m, &pts) }
    };
    let day = (0..1440).map(k).fold(f64::MIN, f64::max);
    let is_day = |m: i32| k(m) >= day - 1.0;
    let mut was_day = is_day(clock.minutes);
    let mut ahead = None;
    for d in 1..=1440 {
        let now_day = is_day(clock.minutes + d);
        if now_day && !was_day {
            ahead = Some(d);
            break;
        }
        was_day = now_day;
    }
    let ahead = ahead.unwrap_or(match (420 - clock.minutes).rem_euclid(1440) {
        0 => 1440,
        d => d,
    });
    let end = clock.now_ms - clock.now_ms.rem_euclid(60_000.0) + ahead as f64 * 60_000.0;
    let want = (clock.minutes + ahead).rem_euclid(1440);
    // How far the wall clock is ahead of (or behind) the wanted time by then.
    let off = |ms: f64| (local_minutes(ms) - want + 720).rem_euclid(1440) - 720;
    let shifted = end - off(end) as f64 * 60_000.0;
    // A wanted time the clock change skips has no exact match: keep the plain sum.
    if off(shifted) == 0 { shifted } else { end }
}

/// The PC's local time right now.
pub fn system_clock() -> Clock {
    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as f64)
        .unwrap_or(0.0);
    Clock { minutes: platform::local_minutes_now(now_ms), now_ms }
}

#[cfg(target_os = "windows")]
mod platform {
    use std::ffi::c_void;

    #[repr(C)]
    #[derive(Default)]
    struct SystemTime {
        year: u16,
        month: u16,
        day_of_week: u16,
        day: u16,
        hour: u16,
        minute: u16,
        second: u16,
        ms: u16,
    }

    #[link(name = "kernel32")]
    extern "system" {
        fn GetLocalTime(st: *mut SystemTime);
        fn FileTimeToSystemTime(ft: *const u64, st: *mut SystemTime) -> i32;
        fn SystemTimeToTzSpecificLocalTime(tz: *const c_void, utc: *const SystemTime, local: *mut SystemTime) -> i32;
    }

    /// The local minute of the day at any epoch-ms instant.
    pub fn local_minutes(ms: f64) -> i32 {
        // FILETIME: 100 ns ticks since 1601 (two little-endian halves, i.e. a u64).
        let ticks = ((ms * 10_000.0) as u64).saturating_add(116_444_736_000_000_000);
        let (mut utc, mut local) = (SystemTime::default(), SystemTime::default());
        // SAFETY: correctly laid out structs; a null zone means the current one.
        unsafe {
            FileTimeToSystemTime(&ticks, &mut utc);
            SystemTimeToTzSpecificLocalTime(std::ptr::null(), &utc, &mut local);
        }
        local.hour as i32 * 60 + local.minute as i32
    }

    pub fn local_minutes_now(_now_ms: f64) -> i32 {
        let mut st = SystemTime::default();
        // SAFETY: a correctly laid out, writable struct.
        unsafe { GetLocalTime(&mut st) };
        st.hour as i32 * 60 + st.minute as i32
    }
}

#[cfg(not(target_os = "windows"))]
mod platform {
    /// No gamma backend off Windows, so UTC is good enough here.
    pub fn local_minutes(now_ms: f64) -> i32 {
        ((now_ms / 60_000.0).floor() as i64).rem_euclid(1440) as i32
    }

    pub use local_minutes as local_minutes_now;
}

#[cfg(test)]
mod tests {
    use super::*;

    fn clock(minutes: i32) -> Clock {
        Clock { minutes, now_ms: 1.0e12 }
    }

    fn pt(t: f64, k: f64, fade: f64, ease: &str) -> CurvePoint {
        CurvePoint { t, k, fade, ease: ease.into() }
    }

    /// Pinned from tools/gen-parity.mjs (the page's own functions).
    #[test]
    fn matches_the_page_curve() {
        for (ci, curve) in PARITY_CURVES.iter().enumerate() {
            let points: Vec<CurvePoint> = curve.iter().map(|&(t, k, f, e)| pt(t, k, f, e)).collect();
            let points = normalize_points(&points);
            for &(c, m, k) in PARITY.iter() {
                if c == ci {
                    assert_eq!(curve_kelvin(m as f64, &points) as u32, k, "curve {ci} minute {m}");
                }
            }
        }
    }

    #[test]
    fn smooth_curve_matches_editor() {
        #[derive(Deserialize)]
        struct Fixture { points: Vec<CurvePoint>, values: Vec<u32> }
        let fixtures: Vec<Fixture> = serde_json::from_str(include_str!("smooth-parity.json")).unwrap();
        for fixture in fixtures {
            for (index, value) in fixture.values.iter().enumerate() {
                let minute = index * 10;
                assert_eq!(js_round(smooth_curve(minute as f64, &fixture.points)) as u32, *value, "minute {minute}");
            }
        }
    }

    #[test]
    fn smooth_graph_wraps_and_resumes() {
        let cfg: ScheduleConfig = serde_json::from_str(r#"{"mode":"curve","pauseUntil":50,"points":[{"t":120.5,"k":1200},{"t":1320.5,"k":6500}]}"#).unwrap();
        assert_eq!(smooth_curve(0.5, &cfg.curve()), 3850.0);
        assert!(evaluate(&cfg, &Clock { minutes: 0, now_ms: 49.0 }).paused);
        let result = evaluate(&cfg, &Clock { minutes: 0, now_ms: 50.0 });
        assert_eq!((result.kelvin, result.effect.as_str()), (3867, "curve"));
    }

    #[test]
    fn holds_then_fades_into_each_point() {
        let pts = normalize_points(&[pt(420.0, 6500.0, 30.0, "linear"), pt(1200.0, 3500.0, 60.0, "linear")]);
        assert_eq!(curve_kelvin(1000.0, &pts), 6500.0);
        assert_eq!(curve_kelvin(1140.0, &pts), 6500.0);
        assert_eq!(curve_kelvin(1170.0, &pts), 5000.0);
        assert_eq!(curve_kelvin(1200.0, &pts), 3500.0);
        assert_eq!(curve_kelvin(300.0, &pts), 3500.0);
        assert_eq!(curve_kelvin(405.0, &pts), 5000.0);
        // Fade 0 is an instant step.
        let step = normalize_points(&[pt(420.0, 6500.0, 0.0, "smooth"), pt(1200.0, 3500.0, 0.0, "smooth")]);
        assert_eq!(curve_kelvin(1199.0, &step), 6500.0);
        assert_eq!(curve_kelvin(1200.0, &step), 3500.0);
    }

    #[test]
    fn old_settings_become_a_curve() {
        let cfg: ScheduleConfig = serde_json::from_str(
            r#"{"enabled":true,"mode":"solar","dayK":6000,"sunsetK":3000,"nightK":1900,"wakeTime":8,"location":"auto","transition":"slow"}"#,
        )
        .unwrap();
        let c = cfg.curve();
        assert_eq!(c.iter().map(|p| (p.t, p.k)).collect::<Vec<_>>(), vec![(0.0, 1900.0), (480.0, 6000.0), (1170.0, 3000.0)]);
        // Old fields are not written back.
        assert!(!serde_json::to_string(&cfg).unwrap().contains("dayK"));
    }

    #[test]
    fn pause_movie_and_manual_win_over_the_schedule() {
        let c = clock(23 * 60 + 30);
        let base = ScheduleConfig::default();
        let paused = evaluate(&ScheduleConfig { pause_until: c.now_ms + 1.0, ..base.clone() }, &c);
        assert!(paused.paused);
        let off = evaluate(&ScheduleConfig { enabled: false, ..base.clone() }, &c);
        assert!(off.paused);
        let resumed = evaluate(&ScheduleConfig { pause_until: c.now_ms - 1.0, ..base.clone() }, &c);
        assert!(!resumed.paused);
        let movie = evaluate(&ScheduleConfig { effect: "movie".into(), movie_until: c.now_ms + 1.0, ..base.clone() }, &c);
        assert_eq!((movie.kelvin, movie.effect.as_str()), (4200, "movie"));
        let ended = evaluate(&ScheduleConfig { effect: "movie".into(), movie_until: c.now_ms - 1.0, ..base.clone() }, &c);
        assert_eq!((ended.kelvin, ended.effect.as_str()), (2300, "normal"));
        let manual = evaluate(&ScheduleConfig { mode: "manual".into(), manual_k: 2700.0, brightness: 60.0, ..base.clone() }, &c);
        assert_eq!((manual.kelvin, manual.brightness), (2700, 60.0));
        let dark = evaluate(&ScheduleConfig { effect: "darkroom".into(), ..base }, &c);
        assert_eq!(dark.effect, "darkroom");
    }

    #[test]
    fn config_reads_the_page_json() {
        let cfg: ScheduleConfig = serde_json::from_str(
            r#"{"enabled":true,"mode":"manual","points":[{"t":600,"k":5000,"fade":20,"ease":"easeIn"}],"manualK":2900,"closeToTray":false}"#,
        )
        .unwrap();
        assert_eq!(cfg.mode, "manual");
        assert_eq!(cfg.manual_k, 2900.0);
        assert_eq!(cfg.curve(), vec![pt(600.0, 5000.0, 20.0, "easeIn")]);
        assert!(!cfg.close_to_tray);
    }

    fn starter() -> ScheduleConfig {
        let points = [(300.0, 2300.0), (540.0, 6500.0), (960.0, 6500.0), (1170.0, 3400.0), (1350.0, 2300.0)]
            .iter()
            .map(|&(t, k)| pt(t, k, 30.0, "smooth"))
            .collect();
        ScheduleConfig { mode: "curve".into(), points: Some(points), ..Default::default() }
    }

    #[test]
    fn pause_until_morning_ends_when_the_curve_is_back_to_daytime() {
        let cfg = starter();
        // 22:00 + 30 s: pause ends at 09:00, eleven hours from the start of this minute.
        const T0: f64 = 999_999_960_000.0; // a whole minute
        let c = Clock { minutes: 1320, now_ms: T0 + 30_000.0 };
        // The curve eases in, so it is within 1 K of daytime a minute or two before 09:00.
        let utc_offset = |c: Clock| move |ms: f64| (c.minutes as i64 + ((ms - T0) / 60_000.0).floor() as i64).rem_euclid(1440) as i32;
        let end = next_morning_at(&cfg, &c, utc_offset(c));
        assert!(end <= T0 + 11.0 * 3_600_000.0 && end >= T0 + 10.9 * 3_600_000.0, "{end}");
        // During the day it is the next morning, not now.
        let noon = Clock { minutes: 720, now_ms: T0 };
        assert_eq!(next_morning_at(&cfg, &noon, utc_offset(noon)), end + 10.0 * 3_600_000.0);
    }

    #[test]
    fn pause_until_morning_keeps_its_clock_time_when_the_clocks_change() {
        const T0: f64 = 999_999_960_000.0;
        const H: f64 = 3_600_000.0;
        let cfg = starter();
        let c = Clock { minutes: 1320, now_ms: T0 };
        // Local time from 22:00, with the clocks moving by `shift` minutes four hours later.
        let zone = |shift: i64| {
            move |ms: f64| {
                let gone = ((ms - T0) / 60_000.0).floor() as i64;
                (1320 + gone + if gone >= 240 { shift } else { 0 }).rem_euclid(1440) as i32
            }
        };
        let plain = next_morning_at(&cfg, &c, zone(0));
        assert_eq!(next_morning_at(&cfg, &c, zone(60)), plain - H, "clocks forward: an hour less to wait");
        assert_eq!(next_morning_at(&cfg, &c, zone(-60)), plain + H, "clocks back: an hour more");
    }

    #[test]
    fn local_minutes_agrees_with_the_system_clock() {
        let c = system_clock();
        let d = (platform::local_minutes(c.now_ms) - c.minutes).rem_euclid(1440);
        assert!(d <= 1 || d == 1439, "{d}");
    }

    #[test]
    fn pause_until_morning_on_a_flat_curve_ends_at_seven() {
        let cfg = ScheduleConfig {
            mode: "curve".into(),
            points: Some(vec![pt(0.0, 3000.0, 30.0, "smooth")]),
            ..Default::default()
        };
        let minute = 1.0e12 - 40_000.0; // clock()'s time, rounded down to the minute
        let zone = |start: i64| move |ms: f64| (start + ((ms - minute) / 60_000.0).floor() as i64).rem_euclid(1440) as i32;
        assert_eq!(next_morning_at(&cfg, &clock(1380), zone(1380)), minute + 8.0 * 3_600_000.0);
        assert_eq!(next_morning_at(&cfg, &clock(420), zone(420)), minute + 24.0 * 3_600_000.0);
    }

    #[test]
    fn a_point_saved_a_hair_below_midnight_does_not_break_the_curve() {
        let mut cfg = starter();
        cfg.points.as_mut().unwrap().push(pt(-1e-16, 2300.0, 30.0, "smooth"));
        cfg.points.as_mut().unwrap().push(pt(0.0, 2300.0, 30.0, "smooth"));
        for m in [0, 1, 299, 300, 720, 1439] {
            assert!(evaluate(&cfg, &clock(m)).kelvin >= 1200, "minute {m}");
        }
        assert!(cfg.curve().iter().all(|p| p.t < 1440.0));
    }

    include!("schedule_parity.rs");
}
