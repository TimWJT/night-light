# Night Light

A circadian screen warmer and blue-light filter. It warms your display along a 24-hour curve you draw yourself, using hardware gamma ramps (`SetDeviceGammaRamp`), and stays out of the way.

This app was previously called Flux. It is separate from Windows' built-in Night Light and f.lux, so turn those off (Settings > System > Display for Windows Night Light) to avoid doubling up or fighting over the display gamma ramp.

Source and releases: <https://github.com/TimWJT/night-light>

The UI is plain HTML, CSS and JS (a compact 24-hour graph with smooth transitions). The build also produces `Night Light.html`, a single self-contained file with everything inlined that runs in any browser as a window-only preview; only the Windows desktop app changes the display. Display calculation and scheduling run 100% offline with zero telemetry; your schedule never leaves the machine. In the desktop app, an optional startup/manual update check queries GitHub Releases (and can be disabled in Settings).

## Download

### [⬇️ Download Night Light for Windows](https://github.com/TimWJT/night-light/releases/latest)

**Recommended for most people.** On that page, click **Download Night Light for Windows** at the top, then open the file it downloads.

## Run from source

```bash
npm install
npm start
```

Then open <http://127.0.0.1:4175>. That serves the web build — the fastest loop for working on the UI.

To build the desktop app:

```bash
npm run app:build
```

Installers land in `src-tauri/target/release/bundle/`. A local build needs `TAURI_SIGNING_PRIVATE_KEY` set (the updater signs its artifacts); without it, add `--config '{"bundle":{"createUpdaterArtifacts":false}}'`. Releases are built by `.github/workflows/release.yml` when a `v*` tag is pushed.

Since 1.4.0 the installer ships the native Win32 + Direct2D build in `native/` instead of the Tauri exe: `tools/swap-native.mjs` (the `beforeBundleCommand`) builds it and copies it over `src-tauri/target/release/night-light.exe` before NSIS packs it, so Tauri installs upgrade in place through the existing updater. The native exe updates itself from signed `NightLight-<v>-setup.exe` releases (ECDSA P-256, key made by `tools/make-signing-key.ps1`). Only an NSIS installer is built now; people on the old `.msi` should uninstall it and run the setup exe. See `docs/native-ui-architecture.md`. `npm run app:dev` builds `dist/` and launches the Tauri desktop shell.

## What it does

| | |
|---|---|
| **Hardware Gamma LUT** | Writes a 3×256 16-bit lookup table directly to the display controller via Win32 `SetDeviceGammaRamp` (preserving any gentle pre-existing calibration baseline and clamping cleanly when drivers enforce GDI gamma range limits). True blacks stay `(0, 0, 0)` with zero GPU compositor overhead. |
| **Daily schedule** | Double-click to add a point, drag to change time or warmth, and right-click to remove. The curve smoothly connects up to 12 points across midnight. During a drag the screen previews the point. |
| **Power** | Click to toggle filtering. Right-click for 1, 2, 4 or a custom number of hours. The schedule resumes automatically. |
| **Colour** | Higher points are cooler. The bottom edge removes green and blue for a red-only display, subject to driver limits. Grayscale affects only the Night Light window. |
| **Tray panel** | Opening the app or clicking its tray icon shows a 500 × 260 panel above the taskbar on the monitor under the pointer. Settings opens in place. Confirm resets within 2.5 seconds. The same button can undo a reset. |
| **Software Dimming** | Smoothly scales display brightness down to 20% alongside color temperature. |
| **Stays Applied** | Puts the warmth straight back when Windows resets the gamma table (after sleep, unlock, display changes or the screen turning back on), then checks again a few seconds later. It also checks every 5 seconds while the window is open and every minute from the tray. Monitors plugged in later are warmed too. |
| **System Tray & Autostart** | Closing the window hides Night Light to the system tray by default so your schedule keeps running. In the tray the window's web view is shut down and the schedule runs natively, so Night Light uses about 3 MB of private memory, 5 MB of RAM and one process there (down from ~234 MB / 483 MB and seven), with no timer threads of its own. Optional *Start Night Light when I sign in to Windows* launches straight into the tray without loading the window at all. |
| **Clean Exit** | Automatically restores your baseline display gamma when you quit from the tray or close without tray mode (unless you turn on *Keep warmth active after quitting* in Settings). |

## Keyboard

| Key | Action |
|-----|--------|
| Arrow keys | Move a focused node |
| Delete or Backspace | Remove a focused node |
| Ctrl+Z / Ctrl+Y | Undo / redo graph edits |
| Esc | Cancel the current action, leave Settings or close the panel |

## Project layout

```
src/index.html       markup + toolbar, with __STARTUP__ / __CSS__ / __JS__ injection points
src/startup.js       early theme apply, runs before the stylesheet
src/app.css          panel, graph and controls
src/main.js          UI, persistence and desktop integration
src/curve.js         smooth curve, colour mapping and saved schedule migration
src/output.js        queued display commands and schedule writes
build.mjs            bundles + inlines everything into dist/ and dist-standalone/Night Light.html
serve.mjs            dev-only static server
tests/               node --test suite
dist/                index.html + startup.js + app.css + app.js (what Tauri bundles)
dist-standalone/     Night Light.html — single-file standalone build
native/              native Win32 + Direct2D app (what the installer ships since 1.4.0)
src-tauri/           the native shell
  src/main.rs        Win32 GDI SetDeviceGammaRamp / EnumDisplayDevicesW + exit restoration, tray lifecycle
  src/schedule.rs    the warmth curve ported from curve.js; runs while the window is closed
  src/ticks.rs       30 s schedule / gamma check timers and sleep/unlock/display wake-ups, on the main thread
  src/schedule_parity.rs  historical test vectors for older saved schedules
tools/measure.ps1    memory / CPU / thread numbers for a build (tray or window open)
tools/threads.ps1    names and origins of a running process's threads
tools/gen-parity.mjs generate the smooth curve parity fixtures for Rust tests
  tauri.conf.json    window and bundle configuration
```

## License

Free for personal and other noncommercial use under the [PolyForm Noncommercial License 1.0.0](LICENSE).
