# Starts the native build with the panel pinned open (NIGHT_LIGHT_KEEP_OPEN), saves a
# screenshot of it to native/tools/out/<Name>.png, then quits the app through its window.
param([string]$Name = "panel", [string]$Renderer = "software", [int]$Wait = 1500, [switch]$Leave)
$ErrorActionPreference = "Stop"
$root = Split-Path $PSScriptRoot
$out = Join-Path $PSScriptRoot "out"; New-Item -ItemType Directory -Force $out | Out-Null
$running = Get-Process night-light, flux -ErrorAction SilentlyContinue | Select-Object Name, Id, Path
if ($running) { "Already running (quit these first):"; $running | Format-Table | Out-String; exit 1 }
$env:NIGHT_LIGHT_KEEP_OPEN = "1"; $env:NIGHT_LIGHT_LOG = Join-Path $out "log.txt"; $env:NIGHT_LIGHT_RENDERER = $Renderer
$p = Start-Process (Join-Path $root "target\release\night-light.exe") -PassThru
Start-Sleep -Milliseconds $Wait
& (Join-Path $PSScriptRoot "grab.ps1") -Out (Join-Path $out "$Name.png")
if (-not $Leave) { & (Join-Path $root "target\release\night-light.exe") --quit; Start-Sleep -Milliseconds 800; if (Get-Process -Id $p.Id -ErrorAction SilentlyContinue) { "STILL RUNNING" } else { "quit cleanly" } }
