# Night Light: native UI architecture

Branch `native-ui`. The Tauri build on `main` stays the shipping build until the
benchmarks in `native-ui-benchmarks.md` are signed off.

## Layout of the repo

| Path | What it is |
|---|---|
| `src-tauri/src/gamma.rs` | Shared. Colour maths, the Win32 GDI gamma backend, `GammaController` (limit search, reassert, restore, shutdown). Moved out of the old `main.rs` unchanged, tests included. |
| `src-tauri/src/schedule.rs` | Shared. Curve maths (`smooth_curve` is the port of `makeCurve`), `evaluate`, `next_morning`, `ScheduleConfig`. Gained `update_on_start` (native only; the Tauri page keeps that in localStorage). |
| `src-tauri/src/engine.rs` | Shared. The saved settings (`schedule.json`) and the save-without-overlap logic (`persist_schedule`). |
| `src-tauri/src/ticks.rs` | Shared. The 30 s schedule timer, gamma reassert, resume/unlock/display-change bursts, idle suspension, memory trim. |
| `src-tauri/src/main.rs` | Tauri only: WebView2 window, Tauri commands, tray via Tauri. |
| `native/` | The native build. Its own crate (no Tauri, no WebView2); the four shared files are included with `#[path]`, so both builds compile and test the same code. |

The native binary is `native/target/release/night-light.exe` (same file name as
the Tauri exe, so the installers can swap one for the other).

## Native modules

| Module | Job |
|---|---|
| `main.rs` | Single instance (named mutex; a second launch posts "open panel", `--quit` posts "quit"), the hidden tray window, `Shell_NotifyIcon` tray icon with TaskbarCreated re-add and sign-in retries, the tray menu, the schedule engine glue (`run_engine`, `sync_idle`) and the hooks `ticks.rs` calls. Panic hook does `emergency_restore`; `WM_ENDSESSION` and Quit do `shutdown`. |
| `panel.rs` | The 750 × 400 panel: window, layout, hit-testing, drag logic, keyboard, painting. A port of `index.html` + `app.css` + `main.js`. |
| `gfx.rs` | Direct2D/DirectWrite factories, the render target (software or hardware), text formats, a small SVG path parser for the icons (`M L H V Q A Z`). |
| `output.rs` | The display writer thread that exists only while the panel is open. Keeps only the newest request, so dragging never queues stale writes. |
| `system.rs` | Settings path and Start with Windows, identical to the Tauri build. |
| `update.rs` | Reads `latest.json` from GitHub (WinHTTP) and compares versions. Installing is Phase 5. |

## Message loop and threads

One thread runs everything: the tray window, the shared `ticks.rs` timer window and
the panel all get their messages from one `GetMessageW` loop. Nothing polls.

- Panel closed, Night Light on: `ticks.rs` timers only (30 s schedule, 60 s reassert).
- Panel closed, Night Light off and every display restored: `ticks::set_idle(true)`
  kills every timer. The process wakes only for window messages (tray clicks, display
  changes, sign-in events).
- Panel open: one extra thread (`gamma-writer`) blocked on a condvar between writes,
  reassert every 5 s, repaints only on input or state change. Colour fades (380 ms)
  run a 16 ms timer only for their duration.

The panel's window procedure never re-enters itself while it holds the panel state:
anything that sends messages synchronously (`DestroyWindow`, `ReleaseCapture`, quitting)
is deferred until the state is released (`Deferred` in `panel.rs`).

## The panel window

- `WS_POPUP | WS_THICKFRAME`, `WS_EX_TOOLWINDOW` (no taskbar button). `WM_NCCALCSIZE`
  returns 0 (no frame) and `WM_NCHITTEST` returns `HTCLIENT` (no resizing), which keeps
  the DWM shadow. `DWMWA_WINDOW_CORNER_PREFERENCE = ROUND` gives Windows 11's rounded
  corners; `DWMWA_USE_IMMERSIVE_DARK_MODE` keeps the border dark.
- Opens at the bottom right of the work area of the monitor under the pointer, 12 DIPs
  in from the edges (the same rule as the Tauri `reveal`).
- Closes to the tray when it loses activation (a tray flyout), like the Tauri build;
  a tray click within 600 ms of that does not reopen it.
- Destroyed on close: render target, brushes, D2D and DirectWrite factories, the writer
  thread. `ticks.rs` then trims the working set 3 s later.

## DPI

Per-Monitor DPI v2 from the manifest. All layout is in DIPs (the CSS pixel numbers);
the render target is created at the window's DPI, so Direct2D scales everything.
`WM_DPICHANGED` resizes the window to the suggested rectangle and resets the render
target's DPI. Mouse positions are divided by the scale before hit-testing.

## Renderer switch

`gfx::Backend` picks `D2D1_RENDER_TARGET_TYPE_SOFTWARE` or `_HARDWARE`. Everything
else (the `Painter` and all drawing code) is shared. Choose with `--renderer=hardware`
or `NIGHT_LIGHT_RENDERER=hardware`; software is the default until the benchmark decides.
A lost target (`EndDraw` error) is rebuilt on the next paint.

## UI parity: what maps to what

| Web panel | Native |
|---|---|
| CSS boxes | Constants in `panel.rs`, taken from `getBoundingClientRect` at 750 × 400 |
| SVG icons (logo, power, gear, close, back, sun) | Same path strings, parsed into D2D geometries, drawn with the SVG stroke widths |
| Curve (`makeCurve`) | `schedule::smooth_curve`, sampled every 6 minutes as in `draw()` |
| `filter: grayscale(1)` when off | `gfx::gray` (Rec. 709 luminance, the CSS matrix) |
| Plateaus, dots, tip, clock pill | `plateaus()`, hit zones and drawing in `panel.rs`, same numbers |
| Pause dropdown | Drawn inside the panel at the same box (500, 215.6, 235 × 136.4) |
| Undo/redo, reset confirm then undo, notices | Same rules and texts as `main.js` |
| Keyboard | Tab / Shift+Tab focus order as the DOM, Enter/Space, arrows on dots (±5 min / ±50 K) and the slider (±2), Delete, Ctrl+Z/Y, Escape chain, Shift+F10 / Menu key on power |

Not ported yet: tooltips (`title` attributes) and screen-reader support (UI
Automation). See "Open items" in `native-ui-benchmarks.md`.

## Settings and upgrade compatibility

- Same file: `%APPDATA%\com.nightlight.desktop\schedule.json`, same JSON shape (unknown
  fields are ignored by both builds).
- Same Start with Windows entry: `HKCU\...\Run\Night Light` = `"<exe>" --minimized`, and
  the `StartupApproved` check the Tauri autostart plugin uses.
- Same exe name. Installers (Phase 5, after sign-off): NSIS with the same install folder
  (`%LOCALAPPDATA%\Night Light`) and uninstall key so an upgrade replaces the Tauri files;
  MSI with the Tauri bundle's UpgradeCode so it upgrades in place.
- Updates (Phase 5): the existing installs' Tauri updater fetches `latest.json` and runs
  the signed NSIS installer, so the first native release must ship through that same
  pipeline (minisign signature, same key). The native build then reads the same
  `latest.json` and verifies the same minisign public key before installing.
- The standalone HTML builds (`dist-standalone/`, `Night Light Preview.html`) are left
  as they are: they are the design reference and the browser version.
