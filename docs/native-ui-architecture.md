# Night Light: native UI architecture

The native build is the shipping app since 1.4.0 (on `main`). The Tauri shell is kept
only for its installer and updater pipeline; see the last section.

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
| `grayscale.rs` | Whole-desktop grayscale (Magnification API colour matrix). Loads `Magnification.dll` on first use. |
| `system.rs` | Settings path and Start with Windows, identical to the Tauri build. |
| `update.rs` | Finds the newest version through the `/releases/latest` redirect (WinHTTP), then downloads, checks and runs the signed installer. |

## Message loop and threads

One thread runs everything: the tray window, the shared `ticks.rs` timer window and
the panel all get their messages from one `GetMessageW` loop. Nothing polls.

- Panel closed, Night Light on: `ticks.rs` timers only (30 s schedule, 60 s reassert).
- Panel closed, Night Light and grayscale off and every display restored: `ticks::set_idle(true)`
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

## Grayscale

A gamma ramp cannot remove colour, so `grayscale.rs` sets a luminance matrix with
`MagSetFullscreenColorEffect`. Windows applies it to the whole desktop while composing, and the
warmth ramp tints the result. It is separate from power, pause and the schedule, is not saved,
and starts off.

- Refuses (with a notice) when another colour effect is already active, or when Windows rejects
  the call or reads back something else. It is only shown as on when Windows accepted it.
- Set again after sleep, unlock, screen-on and display changes (`resumed()`); the timers stay on
  while it is on.
- Quit, sign-out, the updater and the panic hook all set the identity matrix.
- Microsoft does not document what happens to the effect when a process is killed. A
  `grayscale.on` file beside `schedule.json` exists while it is on; a start that finds it clears
  our matrix if it is still in force.
- The input transform and magnification level are never touched.

## Damaged settings

`engine::load_schedule` drops only the values it cannot read, copies the original to
`schedule.bad.json`, and never replaces a file it could not open.

## DPI

Per-Monitor DPI v2 from the manifest. All layout is in DIPs (the CSS pixel numbers);
the render target is created at the window's DPI, so Direct2D scales everything.
Where 750 × 400 plus margins does not fit the work area, `fit_dpi` draws at a lower DPI, so
the whole panel is always visible and never scrolls. `WM_DPICHANGED` and `WM_DISPLAYCHANGE` put
the panel back in its corner and reset the render target's DPI. Mouse positions are divided by the scale before hit-testing.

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
| Keyboard | Tab / Shift+Tab focus order as the DOM (plus Grayscale), Insert adds a point, Enter/Space, arrows on dots (±5 min / ±50 K) and the slider (±2), Delete, Ctrl+Z/Y, Escape chain, Shift+F10 / Menu key on power |

Tooltips: ported (2026-12-14). One Win32 tooltip over the panel whose text follows the
mouse (`Panel::tip_at`): power ("Turn Night Light off/on · Right-click for timed
options"), settings (the display warning, else "Settings"), Pause ("Turn off for a set
time"), the brightness slider ("NN%"), the "Red" label ("Darkroom") and "Off until …" (the
full date and time). Curve dots keep their in-panel time/temperature tip. Not ported yet:
screen-reader support (UI Automation).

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

## Moving installed users to Inno Setup + ECDSA P-256 (Step 1 done in 1.4.0)

Installed copies today are Tauri builds: NSIS per-user installer in `%LOCALAPPDATA%\Night Light`,
Tauri updater reading `latest.json` and checking a **minisign** signature. A Tauri copy can only
install what that pipeline offers, so a direct jump to an Inno Setup + ECDSA release would strand
them. A clean in-place upgrade works in two releases, with no manual reinstall:

1. **Bridge release (N = 1.4.0), still through the Tauri pipeline. Done.** Ship the native exe
   inside the Tauri NSIS installer, minisign-signed, listed in `latest.json`. Old copies update to
   it as usual (same folder, same uninstall key, same settings in `%APPDATA%\com.nightlight.desktop`).
   How: `tauri.conf.json` has `build.beforeBundleCommand: "node tools/swap-native.mjs"`, which runs
   after the Tauri binary compiles and before NSIS packs it; it builds `native/` in release and
   copies `native/target/release/night-light.exe` over `src-tauri/target/release/night-light.exe`
   (same file name, so install folder, `Run` entry `Night Light` and settings path are unchanged).
   Tauri then warns that `__TAURI_BUNDLE_TYPE` is missing from the binary; that only matters to the
   Tauri updater, which the native exe doesn't use. A local 1.4.0 build gave a 322 KB installer
   whose `night-light.exe` is byte-identical to the native build. Bundle targets are `["nsis"]`
   (no MSI) and `webviewInstallMode` is `skip`. The workflow also runs the native tests.
   The native exe carries Stay Awake's ECDSA P-256 updater (`native/src/update.rs`): it finds the
   newest version through the `/releases/latest` redirect (not `latest.json`), downloads
   `NightLight-<v>-setup.exe` + `.sig`, checks it against `native/assets/update-key.pub`, runs it
   with `/VERYSILENT /SUPPRESSMSGBOXES /NORESTART /SP-` and quits. A newer release without those
   assets (a Tauri-style release) opens the release page instead. Only installed copies
   (`uninstall.exe` or `unins000.exe` next to the exe) check by themselves or run installers.
   **Before Step 2, Tim must:** back up `%USERPROFILE%\night-light-update-signing-key.txt` (the
   private half, made by `tools/make-signing-key.ps1`; losing it means installed copies can never
   update again), then run
   `Get-Content $HOME\night-light-update-signing-key.txt -Raw | gh secret set UPDATE_SIGNING_KEY -R TimWJT/night-light`.
   Step 2's workflow must sign with that secret in the same format as Stay Awake's
   `tools/sign-release.ps1` (hex r||s of the installer's SHA-256) and name the assets exactly
   `NightLight-<v>-setup.exe` / `.sig` under tag `v<v>`.
2. **First Inno release (N+1).** Installs to the same `%LOCALAPPDATA%\Night Light`, same exe
   name. Its `[Code]` finds the old NSIS uninstall entry
   (`HKCU\...\Uninstall\Night Light`), runs that uninstaller silently (`/S`) first, and leaves
   `%APPDATA%\com.nightlight.desktop` and the `Run` entry alone. From here on updates are Inno +
   ECDSA only.
3. **Keep the old path alive.** Every later release keeps publishing a `latest.json` that points at
   the bridge release N's NSIS asset (fixed tag URL), so a Tauri copy that was offline for months
   still lands on N and then follows the native updater.

Who needs a manual reinstall: only people who installed the **MSI** (Tauri's `targets: "all"`
also builds one) or who turned updates off. MSI users would get a second, NSIS copy on top; tell
them to uninstall Night Light from Settings > Apps and run the new installer. Stop building the
MSI from release N on (`"targets": ["nsis"]`).

