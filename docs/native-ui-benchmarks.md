# Native UI benchmarks (Phase 4, first pass)

Run 2026-12-14 with `tools/bench-all.ps1` from a real terminal, 200% display scale,
settings "off (disabled)". Whole process tree (WebView2 children included).

| Metric | Target | Tauri | Native D2D software | Native D2D hardware |
|---|---|---:|---:|---:|
| Exe size | < 5 MB | 4.77 MB | **0.39 MB** | 0.39 MB |
| Idle private (tray, never opened) | < 5 MB | 2.78 MB | **2.46 MB** | 2.46 MB |
| Open-panel private | < 25 MB | 193.6 MB (7 procs) | **18.7 MB** (1 proc) | 50.0 MB |
| Open-panel working set | | 395 MB | 29.7 MB | 74.1 MB |
| Panel open, cold / warm (incl. 2nd-launch) | < 100 ms | 405 / 435 ms | **28 / 30 ms** | 27 / 33 ms |
| Private 6 s after closing | back to idle | 6.4 MB | 4.8 MB | 16.4 MB |
| Threads after closing | | 35 | 16 | 7 |
| Repaint during drag (avg / max) | 60 FPS | n/a | **3.1 / 6.7 ms** (~300 FPS capacity) | 15.3 / 18.6 ms (vsync-bound) |
| Idle CPU | 0 | 0 | 0 | 0 |

**Pick: Direct2D software.** It meets every target; hardware costs 2.7× the memory,
keeps ~14 MB after closing, and blocks on vsync.

Notes and open items:
- Context-switch (wake-up) numbers are not valid yet: the first counter version summed the
  whole system, the second went negative when threads exited. Needs a per-thread delta.
  The second full run also stopped with a script error in the native pass (to fix).
- After the first open the software build sits at ~4.8 MB private with 16 idle threads
  (Direct2D's rasterizer workers): under the 5 MB target, over the 3 MB stretch.
  Check whether they exit after a minute (the new "MinuteLater" columns).
- Tauri latency is "window visible"; WebView2 content may paint later, so it is a best case.
- Not ported yet: screen-reader support (UI Automation). Tooltips ported 2026-12-14.
- Not yet hand-checked: on-state colours, Settings and Pause menu views, two monitors,
  DPI change while open. Phase 5 (updater, installers, upgrade test) waits for sign-off.
