// The solar schedule, ported from `src/main.js` so it can run with no webview.
//
// While the window is open the page drives the display (it also does the
// previews). When Night Light sits in the tray the webview is destroyed, which
// frees ~95% of the app's memory, and this module keeps the schedule going
// from the settings the page last pushed (`set_schedule`, saved to disk so a
// sign-in start needs no webview at all).
//
// Keep the maths in step with `evaluateCurrentOutput`, `resolveCoordinates`,
// `computeSolarTimes` and `scheduleOnTimeline` in main.js; the tests below pin
// values produced by the JS.

use serde::{Deserialize, Serialize};

/// What the page pushes. Field names match the page's `state` keys.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ScheduleConfig {
    pub enabled: bool,
    pub mode: String,
    pub day_k: f64,
    pub sunset_k: f64,
    pub night_k: f64,
    pub manual_k: f64,
    pub brightness: f64,
    pub transition: String,
    pub wake_time: f64,
    pub location: String,
    pub effect: String,
    /// Epoch ms; 0 = no movie timer.
    pub movie_until: f64,
    /// Epoch ms; 0 = not paused.
    pub pause_until: f64,
    /// Set only when the location is a preset city whose timezone differs from
    /// the PC's; otherwise the PC's own offset (which follows DST) is used.
    pub fixed_tz_offset_min: Option<i32>,
    pub keep_on_close: bool,
    pub close_to_tray: bool,
}

impl Default for ScheduleConfig {
    fn default() -> Self {
        ScheduleConfig {
            enabled: true,
            mode: "solar".into(),
            day_k: 6500.0,
            sunset_k: 3400.0,
            night_k: 2300.0,
            manual_k: 3400.0,
            brightness: 100.0,
            transition: "medium".into(),
            wake_time: 7.0,
            location: "auto".into(),
            effect: "normal".into(),
            movie_until: 0.0,
            pause_until: 0.0,
            fixed_tz_offset_min: None,
            keep_on_close: false,
            close_to_tray: true,
        }
    }
}

/// Local wall-clock time and the PC's timezone.
#[derive(Clone, Copy, Debug)]
pub struct Clock {
    pub year: i32,
    pub month: u32,
    pub day: u32,
    pub minutes: i32,
    /// Current UTC offset in minutes (east positive, like `-getTimezoneOffset()`).
    pub offset_min: i32,
    /// Standard-time offset (the smaller of the January and July offsets).
    pub std_offset_min: i32,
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

fn wrap_min(m: f64) -> i32 {
    (js_round(m) as i64).rem_euclid(1440) as i32
}

fn is_leap(y: i32) -> bool {
    (y % 4 == 0 && y % 100 != 0) || y % 400 == 0
}

/// 1-based day of the year (1 January = 1).
pub fn day_of_year(year: i32, month: u32, day: u32) -> u32 {
    const CUM: [u32; 12] = [0, 31, 59, 90, 120, 151, 181, 212, 243, 273, 304, 334];
    let m = month.clamp(1, 12) as usize;
    let leap = if m > 2 && is_leap(year) { 1 } else { 0 };
    CUM[m - 1] + day + leap
}

pub struct Coords {
    pub lat: f64,
    pub lon: f64,
    pub tz_offset_min: i32,
}

/// Port of `resolveCoordinates`.
pub fn resolve_coordinates(cfg: &ScheduleConfig, clock: &Clock) -> Coords {
    let loc = cfg.location.trim();
    if !loc.is_empty() && loc != "auto" && loc.contains(',') {
        let mut parts = loc.split(',').map(|p| {
            let p = p.trim();
            if p.is_empty() { Some(0.0) } else { p.parse::<f64>().ok() }
        });
        if let (Some(Some(lat)), Some(Some(lon))) = (parts.next(), parts.next()) {
            if lat.is_finite() && lon.is_finite() {
                return Coords {
                    lat: clamp_num(lat, -66.0, 66.0, 0.0),
                    lon: clamp_num(lon, -180.0, 180.0, 0.0),
                    tz_offset_min: cfg.fixed_tz_offset_min.unwrap_or(clock.offset_min),
                };
            }
        }
    }
    let std_hours = clock.std_offset_min as f64 / 60.0;
    let lon = clamp_num(std_hours * 15.0, -180.0, 180.0, 0.0);
    let lat = if (9.5..=10.5).contains(&std_hours) { -34.0 } else { 38.0 };
    Coords { lat, lon, tz_offset_min: clock.offset_min }
}

/// Port of `computeSolarTimes`: (sunrise, sunset) in local minutes.
pub fn solar_times(doy: u32, lat: f64, lon: f64, tz_offset_min: i32) -> (i32, i32) {
    use std::f64::consts::PI;
    let rad = PI / 180.0;
    let gamma = (2.0 * PI / 365.0) * (doy as f64 - 1.0);
    let eq_time = 229.18
        * (0.000075 + 0.001868 * gamma.cos() - 0.032077 * gamma.sin()
            - 0.014615 * (2.0 * gamma).cos()
            - 0.040849 * (2.0 * gamma).sin());
    let decl = 0.006918 - 0.399912 * gamma.cos() + 0.070257 * gamma.sin()
        - 0.006758 * (2.0 * gamma).cos()
        + 0.000907 * (2.0 * gamma).sin()
        - 0.002697 * (3.0 * gamma).cos()
        + 0.00148 * (3.0 * gamma).sin();
    let lat_rad = clamp_num(lat, -65.0, 65.0, 38.0) * rad;
    let zenith = 90.833 * rad;
    let cos_ha = zenith.cos() / (lat_rad.cos() * decl.cos()) - lat_rad.tan() * decl.tan();
    if !(-1.0..=1.0).contains(&cos_ha) {
        return (390, 1110);
    }
    let ha_deg = cos_ha.acos() / rad;
    let noon = 720.0 - 4.0 * lon - eq_time + tz_offset_min as f64;
    (wrap_min(noon - ha_deg * 4.0), wrap_min(noon + ha_deg * 4.0))
}

fn smooth_step_cosine(u: f64) -> f64 {
    0.5 - 0.5 * (std::f64::consts::PI * u.clamp(0.0, 1.0)).cos()
}

/// Port of `scheduleOnTimeline`: the scheduled Kelvin at a minute of the day.
pub fn schedule_kelvin(minutes: i32, sunrise: i32, sunset: i32, cfg: &ScheduleConfig) -> f64 {
    let span = match cfg.transition.as_str() {
        "fast" => 10.0,
        "slow" => 60.0,
        _ => 20.0,
    };
    let (sunrise, sunset) = (sunrise as f64, sunset as f64);
    let wake = js_round(clamp_num(cfg.wake_time, 4.0, 11.0, 7.0) * 60.0);
    let day_start = sunrise - span / 2.0;
    let mut m = (minutes as f64).rem_euclid(1440.0);
    if m < day_start {
        m += 1440.0;
    }
    let mut bedtime = (wake - 480.0 + 1440.0).rem_euclid(1440.0);
    if bedtime < sunrise {
        bedtime += 1440.0;
    }
    if bedtime <= sunset + span {
        bedtime = sunset + span + 60.0;
    }
    bedtime = bedtime.min(day_start + 1440.0 - span);

    let (day_k, sunset_k, night_k) = (cfg.day_k, cfg.sunset_k, cfg.night_k);
    let (sr0, sr1) = (sunrise - span / 2.0, sunrise + span / 2.0);
    let (ss0, ss1) = (sunset - span / 2.0, sunset + span / 2.0);
    let (bt0, bt1) = (bedtime - span / 2.0, bedtime + span / 2.0);
    let fade = |from: f64, to: f64, start: f64| {
        js_round(from + (to - from) * smooth_step_cosine((m - start) / span.max(1.0)))
    };
    if m >= sr0 && m <= sr1 {
        fade(night_k, day_k, sr0)
    } else if m > sr1 && m < ss0 {
        day_k
    } else if m >= ss0 && m <= ss1 {
        fade(day_k, sunset_k, ss0)
    } else if m > ss1 && m < bt0 {
        sunset_k
    } else if m >= bt0 && m <= bt1 {
        fade(sunset_k, night_k, bt0)
    } else {
        night_k
    }
}

/// Port of `evaluateCurrentOutput` (without the preview).
pub fn evaluate(cfg: &ScheduleConfig, clock: &Clock) -> Target {
    let paused = !cfg.enabled || cfg.pause_until > clock.now_ms;
    if paused {
        return Target { kelvin: 6500, brightness: 100.0, effect: "normal".into(), paused: true };
    }
    let brightness = clamp_num(cfg.brightness, 20.0, 100.0, 100.0);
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
        let c = resolve_coordinates(cfg, clock);
        let (sr, ss) = solar_times(day_of_year(clock.year, clock.month, clock.day), c.lat, c.lon, c.tz_offset_min);
        schedule_kelvin(clock.minutes, sr, ss, cfg)
    };
    Target {
        kelvin: js_round(kelvin).clamp(1000.0, 10000.0) as u32,
        brightness,
        effect: effect.into(),
        paused: false,
    }
}

/// The PC's local time and timezone right now.
pub fn system_clock() -> Clock {
    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as f64)
        .unwrap_or(0.0);
    platform::clock(now_ms)
}

#[cfg(target_os = "windows")]
mod platform {
    use super::Clock;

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

    #[repr(C)]
    struct TimeZoneInformation {
        bias: i32,
        standard_name: [u16; 32],
        standard_date: SystemTime,
        standard_bias: i32,
        daylight_name: [u16; 32],
        daylight_date: SystemTime,
        daylight_bias: i32,
    }

    #[link(name = "kernel32")]
    extern "system" {
        fn GetLocalTime(st: *mut SystemTime);
        fn GetTimeZoneInformation(tz: *mut TimeZoneInformation) -> u32;
    }

    pub fn clock(now_ms: f64) -> Clock {
        let mut st = SystemTime::default();
        let mut tz = TimeZoneInformation {
            bias: 0,
            standard_name: [0; 32],
            standard_date: SystemTime::default(),
            standard_bias: 0,
            daylight_name: [0; 32],
            daylight_date: SystemTime::default(),
            daylight_bias: 0,
        };
        // SAFETY: both are correctly laid out, writable structs.
        let kind = unsafe {
            GetLocalTime(&mut st);
            GetTimeZoneInformation(&mut tz)
        };
        let standard = -(tz.bias + tz.standard_bias);
        let daylight = -(tz.bias + tz.daylight_bias);
        let has_dst = tz.daylight_date.month != 0;
        // TIME_ZONE_ID_DAYLIGHT = 2
        let offset_min = if kind == 2 { daylight } else { standard };
        let std_offset_min = if has_dst { standard.min(daylight) } else { standard };
        Clock {
            year: st.year as i32,
            month: st.month as u32,
            day: st.day as u32,
            minutes: st.hour as i32 * 60 + st.minute as i32,
            offset_min,
            std_offset_min,
            now_ms,
        }
    }
}

#[cfg(not(target_os = "windows"))]
mod platform {
    use super::Clock;

    /// No gamma backend off Windows, so UTC is good enough here.
    pub fn clock(now_ms: f64) -> Clock {
        let days = (now_ms / 86_400_000.0).floor() as i64;
        let minutes = ((now_ms / 60_000.0).floor() as i64).rem_euclid(1440) as i32;
        // Civil-from-days (Howard Hinnant).
        let z = days + 719_468;
        let era = z.div_euclid(146_097);
        let doe = z.rem_euclid(146_097);
        let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
        let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
        let mp = (5 * doy + 2) / 153;
        let day = (doy - (153 * mp + 2) / 5 + 1) as u32;
        let month = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
        let year = (yoe + era * 400 + if month <= 2 { 1 } else { 0 }) as i32;
        Clock { year, month, day, minutes, offset_min: 0, std_offset_min: 0, now_ms }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn clock(year: i32, month: u32, day: u32, minutes: i32, offset: i32, std: i32) -> Clock {
        Clock { year, month, day, minutes, offset_min: offset, std_offset_min: std, now_ms: 1.0e12 }
    }

    #[test]
    fn day_of_year_counts_from_one_and_handles_leap_years() {
        assert_eq!(day_of_year(2026, 1, 1), 1);
        assert_eq!(day_of_year(2026, 3, 21), 80);
        assert_eq!(day_of_year(2028, 3, 1), 61);
        assert_eq!(day_of_year(2026, 12, 31), 365);
    }

    /// Pinned from tests/js-parity.mjs (the page's own functions).
    #[test]
    fn matches_the_page_schedule() {
        for &(y, mo, d, mins, off, std, ref loc, ref tr, wake, fixed, sr, ss, k) in PARITY.iter() {
            let cfg = ScheduleConfig {
                location: (*loc).into(),
                transition: (*tr).into(),
                wake_time: wake,
                fixed_tz_offset_min: fixed,
                ..Default::default()
            };
            let c = clock(y, mo, d, mins, off, std);
            let co = resolve_coordinates(&cfg, &c);
            let (got_sr, got_ss) = solar_times(day_of_year(y, mo, d), co.lat, co.lon, co.tz_offset_min);
            assert_eq!((got_sr, got_ss), (sr, ss), "solar {y}-{mo}-{d} {loc}");
            let got = evaluate(&cfg, &c);
            assert_eq!(got.kelvin, k, "kelvin {y}-{mo}-{d} {mins} {loc} {tr} {wake}");
        }
    }

    #[test]
    fn pause_movie_and_manual_win_over_the_schedule() {
        let c = clock(2026, 12, 12, 23 * 60 + 30, 660, 600);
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
            r#"{"enabled":true,"mode":"manual","dayK":6000,"manualK":2900,"wakeTime":8.5,"location":"-33.87,151.21","fixedTzOffsetMin":null,"closeToTray":false}"#,
        )
        .unwrap();
        assert_eq!(cfg.mode, "manual");
        assert_eq!(cfg.manual_k, 2900.0);
        assert_eq!(cfg.night_k, 2300.0);
        assert!(!cfg.close_to_tray);
    }

    // (year, month, day, minutes, offset, std offset, location, transition, wake, city tz, sunrise, sunset, kelvin)
    include!("schedule_parity.rs");
}
