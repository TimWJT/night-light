// Timers and wake-ups, run on the main (event-loop) thread so Night Light
// needs no threads of its own.
//
// - Every 30 s the schedule is re-evaluated (by the page if the window is
//   open, by Rust otherwise).
// - The display ramps are read back to catch Windows resetting them: every
//   5 s while the window is open, every 60 s in the tray. Each read wakes a
//   Windows worker thread that only exits after ~30 s idle, so a slow poll in
//   the tray lets the process sit at two threads.
// - The moments Windows actually resets gamma (resume from sleep, unlock,
//   display mode / monitor changes, screen power-on) are caught as messages
//   and checked at once, then again after 2, 7 and 22 s.
// - After the webview goes away, unused memory is handed back to Windows.

#[cfg(target_os = "windows")]
#[allow(unused_imports)]
pub use win::{set_idle, start, trim_soon, webview_changed};

#[cfg(not(target_os = "windows"))]
pub use fallback::{set_idle, start, webview_changed};

#[cfg(target_os = "windows")]
mod win {
    use crate::{reassert_tick, resumed, schedule_tick};
    use std::ffi::c_void;
    use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicU8, Ordering};
    use std::sync::Mutex;
    use std::time::{Duration, SystemTime};

    type Hwnd = isize;

    const SCHEDULE_MS: u32 = 30_000;
    const REASSERT_OPEN_MS: u32 = 5_000;
    const REASSERT_TRAY_MS: u32 = 60_000;
    const TRIM_DELAY_MS: u32 = 3_000;
    /// Follow-up checks after a reset-prone event (gaps between checks).
    const FOLLOW_UPS_MS: [u32; 3] = [2_000, 5_000, 15_000];

    const T_SCHEDULE: usize = 1;
    const T_REASSERT: usize = 2;
    const T_FOLLOW_UP: usize = 3;
    const T_TRIM: usize = 4;

    const WM_DISPLAYCHANGE: u32 = 0x007E;
    const WM_TIMER: u32 = 0x0113;
    const WM_POWERBROADCAST: u32 = 0x0218;
    const WM_WTSSESSION_CHANGE: u32 = 0x02B1;
    const WM_APP_WEBVIEW: u32 = 0x8000 + 1;
    const WM_APP_IDLE: u32 = 0x8000 + 2;
    const PBT_APMRESUMESUSPEND: usize = 0x7;
    const PBT_APMRESUMEAUTOMATIC: usize = 0x12;
    const PBT_POWERSETTINGCHANGE: usize = 0x8013;
    const WTS_CONSOLE_CONNECT: usize = 0x1;
    const WTS_SESSION_LOGON: usize = 0x5;
    const WTS_SESSION_UNLOCK: usize = 0x8;
    const WS_POPUP: u32 = 0x8000_0000;
    const WS_EX_TOOLWINDOW: u32 = 0x80;

    #[repr(C)]
    #[derive(Clone, Copy, PartialEq, Eq)]
    struct Guid(u32, u16, u16, [u8; 8]);
    /// GUID_CONSOLE_DISPLAY_STATE: the screen turned off, dimmed or on.
    const GUID_CONSOLE_DISPLAY_STATE: Guid =
        Guid(0x6FE6_9556, 0x704A, 0x47A0, [0x8F, 0x24, 0xC2, 0x8D, 0x93, 0x6F, 0xDA, 0x47]);

    #[repr(C)]
    struct WndClassExW {
        cb_size: u32,
        style: u32,
        wnd_proc: extern "system" fn(Hwnd, u32, usize, isize) -> isize,
        cls_extra: i32,
        wnd_extra: i32,
        instance: isize,
        icon: isize,
        cursor: isize,
        background: isize,
        menu_name: *const u16,
        class_name: *const u16,
        icon_sm: isize,
    }

    #[link(name = "user32")]
    extern "system" {
        fn RegisterClassExW(c: *const WndClassExW) -> u16;
        fn CreateWindowExW(
            ex: u32, class: *const u16, name: *const u16, style: u32,
            x: i32, y: i32, w: i32, h: i32,
            parent: Hwnd, menu: isize, instance: isize, param: *mut c_void,
        ) -> Hwnd;
        fn DefWindowProcW(h: Hwnd, msg: u32, w: usize, l: isize) -> isize;
        fn SetTimer(h: Hwnd, id: usize, ms: u32, f: *const c_void) -> usize;
        fn KillTimer(h: Hwnd, id: usize) -> i32;
        fn PostMessageW(h: Hwnd, msg: u32, w: usize, l: isize) -> i32;
        fn RegisterPowerSettingNotification(h: Hwnd, guid: *const Guid, flags: u32) -> isize;
    }
    #[link(name = "wtsapi32")]
    extern "system" {
        fn WTSRegisterSessionNotification(h: Hwnd, flags: u32) -> i32;
    }
    #[link(name = "kernel32")]
    extern "system" {
        fn GetModuleHandleW(name: *const u16) -> isize;
        fn GetCurrentProcess() -> isize;
        fn SetProcessWorkingSetSize(p: isize, min: usize, max: usize) -> i32;
        fn GetProcessHeap() -> isize;
        fn HeapCompact(heap: isize, flags: u32) -> usize;
    }

    static HWND: AtomicIsize = AtomicIsize::new(0);
    static FOLLOW_UP: AtomicU8 = AtomicU8::new(0);
    static ALIVE: AtomicBool = AtomicBool::new(false);
    static IDLE: AtomicBool = AtomicBool::new(false);
    static LAST_SCHEDULE: Mutex<Option<SystemTime>> = Mutex::new(None);

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(Some(0)).collect()
    }

    /// Call on the main thread (Tauri's `setup`), after the controller and
    /// engine exist. `webview_alive` picks the starting poll rate.
    pub fn start(webview_alive: bool) -> Result<(), String> {
        let class = wide("NightLightTicks");
        // SAFETY: plain Win32 calls with valid, NUL-terminated strings; the
        // window lives for the whole process on the event-loop thread, whose
        // message loop (tao's) dispatches its messages and timers.
        unsafe {
            let instance = GetModuleHandleW(std::ptr::null());
            let wc = WndClassExW {
                cb_size: std::mem::size_of::<WndClassExW>() as u32,
                style: 0,
                wnd_proc,
                cls_extra: 0,
                wnd_extra: 0,
                instance,
                icon: 0,
                cursor: 0,
                background: 0,
                menu_name: std::ptr::null(),
                class_name: class.as_ptr(),
                icon_sm: 0,
            };
            if RegisterClassExW(&wc) == 0 {
                return Err("RegisterClassExW failed".into());
            }
            // A hidden top-level window: unlike a message-only window it gets
            // the WM_DISPLAYCHANGE / WM_POWERBROADCAST broadcasts.
            let name = wide("Night Light ticks");
            let hwnd = CreateWindowExW(
                WS_EX_TOOLWINDOW, class.as_ptr(), name.as_ptr(), WS_POPUP,
                0, 0, 0, 0, 0, 0, instance, std::ptr::null_mut(),
            );
            if hwnd == 0 {
                return Err("CreateWindowExW failed".into());
            }
            HWND.store(hwnd, Ordering::SeqCst);
            WTSRegisterSessionNotification(hwnd, 0);
            RegisterPowerSettingNotification(hwnd, &GUID_CONSOLE_DISPLAY_STATE, 0);
            SetTimer(hwnd, T_SCHEDULE, SCHEDULE_MS, std::ptr::null());
        }
        *LAST_SCHEDULE.lock().unwrap_or_else(|e| e.into_inner()) = Some(SystemTime::now());
        set_mode(webview_alive);
        Ok(())
    }

    /// Safe from any thread: the window is told by message.
    pub fn webview_changed(alive: bool) {
        let hwnd = HWND.load(Ordering::SeqCst);
        if hwnd != 0 {
            // SAFETY: posting to our own window; harmless if it is gone.
            unsafe { PostMessageW(hwnd, WM_APP_WEBVIEW, alive as usize, 0) };
        }
    }

    /// Safe from any thread: tells the timer window to suspend all timers and
    /// trim memory while Night Light is turned off in the tray.
    pub fn set_idle(idle: bool) {
        let hwnd = HWND.load(Ordering::SeqCst);
        if hwnd != 0 {
            // SAFETY: posting to our own window; harmless if it is gone.
            unsafe { PostMessageW(hwnd, WM_APP_IDLE, idle as usize, 0) };
        }
    }

    /// Hands memory back in a few seconds, unless the panel is open by then.
    /// (The Tauri build, which shares this file, has no use for it.)
    #[allow(dead_code)]
    pub fn trim_soon() {
        let hwnd = HWND.load(Ordering::SeqCst);
        if hwnd != 0 && !ALIVE.load(Ordering::SeqCst) {
            // SAFETY: our own window.
            unsafe { SetTimer(hwnd, T_TRIM, TRIM_DELAY_MS, std::ptr::null()) };
        }
    }

    fn apply_idle(idle: bool) {
        let hwnd = HWND.load(Ordering::SeqCst);
        if hwnd == 0 {
            return;
        }
        let sleep = idle && !ALIVE.load(Ordering::SeqCst);
        // Called after every check: setting the timers again when nothing
        // changed would restart their countdowns and starve the slower one.
        if IDLE.swap(sleep, Ordering::SeqCst) == sleep {
            return;
        }
        // SAFETY: our own window, on its own thread.
        unsafe {
            if sleep {
                KillTimer(hwnd, T_SCHEDULE);
                KillTimer(hwnd, T_REASSERT);
                KillTimer(hwnd, T_FOLLOW_UP);
                trim(hwnd);
            } else {
                SetTimer(hwnd, T_SCHEDULE, SCHEDULE_MS, std::ptr::null());
                let ms = if ALIVE.load(Ordering::SeqCst) { REASSERT_OPEN_MS } else { REASSERT_TRAY_MS };
                SetTimer(hwnd, T_REASSERT, ms, std::ptr::null());
            }
        }
    }

    fn set_mode(alive: bool) {
        ALIVE.store(alive, Ordering::SeqCst);
        if alive {
            IDLE.store(false, Ordering::SeqCst);
        }
        let hwnd = HWND.load(Ordering::SeqCst);
        let ms = if alive { REASSERT_OPEN_MS } else { REASSERT_TRAY_MS };
        // SAFETY: our own window, on its own thread.
        unsafe {
            if alive {
                SetTimer(hwnd, T_SCHEDULE, SCHEDULE_MS, std::ptr::null());
                SetTimer(hwnd, T_REASSERT, ms, std::ptr::null());
                KillTimer(hwnd, T_TRIM);
            } else if !IDLE.load(Ordering::SeqCst) {
                SetTimer(hwnd, T_REASSERT, ms, std::ptr::null());
                SetTimer(hwnd, T_TRIM, TRIM_DELAY_MS, std::ptr::null());
            } else {
                SetTimer(hwnd, T_TRIM, TRIM_DELAY_MS, std::ptr::null());
            }
        }
    }

    /// Checks now, then again on the follow-up timer.
    fn check_burst() {
        resumed();
        FOLLOW_UP.store(0, Ordering::SeqCst);
        // SAFETY: our own window, on its own thread.
        unsafe { SetTimer(HWND.load(Ordering::SeqCst), T_FOLLOW_UP, FOLLOW_UPS_MS[0], std::ptr::null()) };
    }

    fn follow_up(hwnd: Hwnd) {
        reassert_tick();
        let next = FOLLOW_UP.fetch_add(1, Ordering::SeqCst) as usize + 1;
        // SAFETY: our own window, on its own thread.
        unsafe {
            match FOLLOW_UPS_MS.get(next) {
                Some(&ms) => {
                    SetTimer(hwnd, T_FOLLOW_UP, ms, std::ptr::null());
                }
                None => {
                    KillTimer(hwnd, T_FOLLOW_UP);
                }
            }
        }
    }

    /// Hands unused memory back to Windows once the webview is gone. Pages
    /// still needed come straight back from the standby list.
    fn trim(hwnd: Hwnd) {
        // SAFETY: documented calls on our own process and heap.
        unsafe {
            KillTimer(hwnd, T_TRIM);
            HeapCompact(GetProcessHeap(), 0);
            SetProcessWorkingSetSize(GetCurrentProcess(), usize::MAX, usize::MAX);
        }
    }

    fn on_schedule_timer() {
        let now = SystemTime::now();
        let gap = {
            let mut last = LAST_SCHEDULE.lock().unwrap_or_else(|e| e.into_inner());
            let gap = last.and_then(|t| now.duration_since(t).ok()).unwrap_or_default();
            *last = Some(now);
            gap
        };
        // Wall-clock time runs on while the PC sleeps: a long gap is a resume
        // that WM_POWERBROADCAST did not report.
        if gap > Duration::from_millis(SCHEDULE_MS as u64 * 3) {
            check_burst();
        } else {
            schedule_tick();
        }
    }

    extern "system" fn wnd_proc(hwnd: Hwnd, msg: u32, w: usize, l: isize) -> isize {
        match msg {
            WM_TIMER => {
                match w {
                    T_SCHEDULE => on_schedule_timer(),
                    T_REASSERT => reassert_tick(),
                    T_FOLLOW_UP => follow_up(hwnd),
                    T_TRIM => trim(hwnd),
                    _ => {}
                }
                0
            }
            WM_APP_WEBVIEW => {
                set_mode(w != 0);
                0
            }
            WM_APP_IDLE => {
                apply_idle(w != 0);
                0
            }
            WM_DISPLAYCHANGE => {
                if !IDLE.load(Ordering::SeqCst) {
                    check_burst();
                }
                0
            }
            WM_WTSSESSION_CHANGE => {
                if !IDLE.load(Ordering::SeqCst)
                    && matches!(w, WTS_SESSION_UNLOCK | WTS_CONSOLE_CONNECT | WTS_SESSION_LOGON)
                {
                    check_burst();
                }
                0
            }
            WM_POWERBROADCAST => {
                if !IDLE.load(Ordering::SeqCst) {
                    match w {
                        PBT_APMRESUMEAUTOMATIC | PBT_APMRESUMESUSPEND => check_burst(),
                        PBT_POWERSETTINGCHANGE if l != 0 => {
                            // POWERBROADCAST_SETTING { GUID, DWORD DataLength, UCHAR Data[] }
                            // SAFETY: Windows passes a valid struct for this message.
                            let (guid, len, on) = unsafe {
                                let p = l as *const u8;
                                let guid = std::ptr::read_unaligned(p as *const Guid);
                                let len = std::ptr::read_unaligned(p.add(16) as *const u32);
                                let data = if len >= 4 { std::ptr::read_unaligned(p.add(20) as *const u32) } else { 0 };
                                (guid, len, data)
                            };
                            // 1 = display on (0 off, 2 dimmed).
                            if guid == GUID_CONSOLE_DISPLAY_STATE && len >= 4 && on == 1 {
                                check_burst();
                            }
                        }
                        _ => {}
                    }
                }
                1
            }
            // SAFETY: default handling for everything else.
            _ => unsafe { DefWindowProcW(hwnd, msg, w, l) },
        }
    }
}

#[cfg(not(target_os = "windows"))]
mod fallback {
    use crate::{reassert_tick, schedule_tick};

    /// No gamma backend off Windows; one thread keeps the old cadence.
    pub fn start(_webview_alive: bool) -> Result<(), String> {
        std::thread::Builder::new()
            .name("ticks".into())
            .spawn(|| {
                let mut n = 0u32;
                loop {
                    std::thread::sleep(std::time::Duration::from_secs(5));
                    reassert_tick();
                    n += 1;
                    if n % 6 == 0 {
                        schedule_tick();
                    }
                }
            })
            .map(|_| ())
            .map_err(|e| e.to_string())
    }

    pub fn webview_changed(_alive: bool) {}
    pub fn set_idle(_idle: bool) {}
}
