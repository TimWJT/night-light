# Runs tools/bench.ps1 on the Tauri build and on the native build with both Direct2D
# backends, saving each result as JSON in tools/bench-out/. Run from a real terminal.
param([int]$Opens = 6, [int]$IdleSeconds = 30)
$ErrorActionPreference = "Stop"
$root = Split-Path $PSScriptRoot
$out = Join-Path $PSScriptRoot "bench-out"; New-Item -ItemType Directory -Force $out | Out-Null
$bench = Join-Path $PSScriptRoot "bench.ps1"
$tauri = Join-Path $root "src-tauri\target\release\night-light.exe"
$native = Join-Path $root "native\target\release\night-light.exe"
& $bench -Exe $tauri -Label "Tauri (WebView2)" -Opens $Opens -IdleSeconds $IdleSeconds -Out (Join-Path $out "tauri.json")
& $bench -Exe $native -Label "Native (D2D software)" -Renderer software -Opens $Opens -IdleSeconds $IdleSeconds -Out (Join-Path $out "native-sw.json")
& $bench -Exe $native -Label "Native (D2D hardware)" -Renderer hardware -Opens $Opens -IdleSeconds $IdleSeconds -Out (Join-Path $out "native-hw.json")
"ALL DONE"
