# Night Light

A circadian screen warmer and blue-light filter. It warms your display at sunset and bedtime using hardware gamma ramps (`SetDeviceGammaRamp`), calculates sunrise and sunset offline, and stays out of the way.

This app was previously called Flux. It is separate from Windows' built-in Night Light and f.lux, so turn those off (Settings > System > Display for Windows Night Light) to avoid doubling up or fighting over the display gamma ramp.

Source and releases: <https://github.com/TimWJT/night-light>

The UI is plain HTML, CSS and JS (solar calculator, Planckian locus solver, 24-hour interactive timeline). The build also produces `Night Light.html`, a single self-contained file with everything inlined that runs in any browser as a window-only preview; only the Windows desktop app changes the display. Display calculation and scheduling run 100% offline with zero telemetry; your location and schedule never leave the machine. In the desktop app, an optional startup/manual update check queries GitHub Releases (and can be disabled in Settings).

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

Installers land in `src-tauri/target/release/bundle/`. A local build needs `TAURI_SIGNING_PRIVATE_KEY` set (the updater signs its artifacts); without it, add `--config '{"bundle":{"createUpdaterArtifacts":false}}'`. Releases are built by `.github/workflows/release.yml` when a `v*` tag is pushed. `npm run app:dev` builds `dist/` and launches the Tauri desktop shell.

## What it does

| | |
|---|---|
| **Hardware Gamma LUT** | Writes a 3×256 16-bit lookup table directly to the display controller via Win32 `SetDeviceGammaRamp` (preserving any gentle pre-existing calibration baseline and clamping cleanly when drivers enforce GDI gamma range limits). True blacks stay `(0, 0, 0)` with zero GPU compositor overhead. |
| **3-Phase Solar Schedule** | Separate **Daytime** (`6500K`), **Sunset** (`3400K`), and **Bedtime** (`2300K`) temperatures that crossfade smoothly around local sunrise, sunset, and your wake time. |
| **100% Offline Sun Math** | Computes sunrise, solar noon, and sunset locally using NOAA solar position equations — no location tracking or weather API calls. |
| **Interactive 24h Curve** | Drag across the 24-hour solar graph to scrub any time of day, or press `p` to animate a full 24-hour cycle preview. |
| **Lighting Presets** | Sidebar (`o`) with one-click circadian profiles (Recommended, Reduce Eyestrain, Late Night Coding, Working Late, Warm Paper, Cave Painting, Ember Bedtime) and direct Kelvin steps. |
| **Color Effects** | **Movie Mode** (`4200K` shadow-preserving cinema warmth for 2.5h), **Darkroom Mode** (deep red monochrome LUT for night vision), and **E-Ink Grayscale** (window-only monochrome preview, since Win32 1D gamma LUTs are per-channel). |
| **Software Dimming** | Smoothly scales display brightness down to 20% alongside color temperature. |
| **Stays Applied** | Puts the warmth straight back when Windows resets the gamma table (after sleep, unlock, display changes or the screen turning back on), then checks again a few seconds later. It also checks every 5 seconds while the window is open and every minute from the tray. Monitors plugged in later are warmed too. |
| **System Tray & Autostart** | Closing the window hides Night Light to the system tray by default so your schedule keeps running. In the tray the window's web view is shut down and the schedule runs natively, so Night Light uses about 3 MB of private memory, 5 MB of RAM and one process there (down from ~234 MB / 483 MB and seven), with no timer threads of its own. Optional *Start Night Light when I sign in to Windows* launches straight into the tray without loading the window at all. |
| **Clean Exit** | Automatically restores your baseline display gamma when you quit from the tray or close without tray mode (unless you turn on *Keep warmth active after quitting* in Settings). |

## Keyboard

| Key | Action |
|-----|--------|
| `Space` | Toggle Night Light active / paused |
| `+` / `-` | Step cooler / warmer (`Ctrl` `+`/`-` works too) |
| `0` | Return to automatic solar schedule |
| `p` | Preview 24-hour solar cycle |
| `h` | Pause for 1 hour |
| `e` | Cycle color effect (Normal / Movie / Darkroom / Grayscale) |
| `o` | Toggle presets & modes sidebar |
| `t` | Cycle theme (Auto / Light / Dark) |
| `w` | Cycle layout width (Normal / Wide / Full) |
| `f` | Toggle sans / serif font |
| `,` | Open settings |
| `Esc` | Stop preview or close settings |

## Project layout

```
src/index.html       markup + toolbar, with __STARTUP__ / __CSS__ / __JS__ injection points
src/startup.js       early theme apply, runs before the stylesheet
src/app.css          design tokens (shared with Markdown Viewer), solar curve, slider cards
src/main.js          Planckian Kelvin-to-RGB solver, NOAA solar schedule, UI & IPC logic
build.mjs            bundles + inlines everything into dist/ and dist-standalone/Night Light.html
serve.mjs            dev-only static server
tests/               node --test suite
dist/                index.html + startup.js + app.css + app.js (what Tauri bundles)
dist-standalone/     Night Light.html — single-file standalone build
src-tauri/           the native shell
  src/main.rs        Win32 GDI SetDeviceGammaRamp / EnumDisplayDevicesW + exit restoration, tray lifecycle
  src/schedule.rs    the solar schedule ported from main.js; runs while the window is closed
  src/ticks.rs       30 s schedule / gamma check timers and sleep/unlock/display wake-ups, on the main thread
  src/schedule_parity.rs  test vectors made by tools/gen-parity.mjs from main.js
tools/measure.ps1    memory / CPU / thread numbers for a build (tray or window open)
tools/threads.ps1    names and origins of a running process's threads
tools/gen-parity.mjs regenerate schedule_parity.rs after changing the schedule maths
  tauri.conf.json    window and bundle configuration
```

## License

Free for personal and other noncommercial use under the [PolyForm Noncommercial License 1.0.0](LICENSE).
