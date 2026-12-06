# Check of the other AI's review changes (2026-12-07)

The other AI left no report. Its work is uncommitted changes from 7 Dec 00:21 to `build.mjs`, `src-tauri/src/main.rs`, `src/app.css`, `src/index.html`, `src/main.js` and both test files. A Claude subagent read the whole diff and ran the tests. It changed nothing. (`AUDIT-REPORT.md` is the older 16 Nov audit.)

## Verdict
**Keep the changes.** Make the two small fixes under "Fix before committing" first.

**Tests:** `npm test` passed 44/44, and `cargo test` passed 15/15, including the new `reassert_does_not_retry_displays_that_failed_apply`. (`node --test tests/` with a folder path fails on Node 22 because of the argument, not the code. Use `npm test`.)

## What changed
- **Rust `failed` list** (`main.rs` ~418-421, 528-547, 589-613, 649): the 5-second re-apply no longer reruns the full gamma write sequence on a display that took nothing, so that display stops flickering. Restoring gamma on exit is still safe. **Good, but see fix 1.**
- **Standalone CSP** (`build.mjs` ~69-72): the standalone HTML file can't reach the network. **Good.**
- **Separate `#dim-overlay` and a dark-OS tint rule** (`app.css`, `index.html`): dimming now works in dark theme, and auto theme on a dark OS gets the right tint. **Good** (these were real bugs).
- **`applyEffect({refresh:false})`**: stops the screen from redrawing twice. **Good.**
- **`stepKelvin`**: the warmer/cooler shortcuts step from the current slot's value instead of 6500 or a mid-fade value, show the clamped value, and leave Movie/Darkroom. **Good.**
- **Timed pauses**: pause-until-sunrise now turns the effect off properly. If you pause while it's already off, warmth comes back on later. **Good.**
- **Manual mode**: the Daytime slider now edits the manual temperature (minimum 1200K). **Good.**
- **24h preview** turns off all effects while it plays. **Good.**
- **New tests** are meaningful.

## Fix before committing
1. **A display that fails once is never retried.** If a display rejects gamma once for a passing reason (asleep, mode change, a UAC prompt), it's skipped until the next apply. The JS only applies again when the color changes (`main.js` ~818-821), so that display could stay un-tinted for hours at night. Fix: retry failed displays every 60 s or so, or clear the list on display-change or wake.
2. **Manual mode can store fractional kelvin** (`main.js` ~1394, `manualK = out.kelvin` during a fade), so the card can show "3412.7K". Fix: round it.
