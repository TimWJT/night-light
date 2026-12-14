[CmdletBinding()]
param(
  [Parameter(Mandatory)][string]$Exe,
  [string]$Label = "",
  [string]$Renderer = "",
  [int]$Opens = 6,
  [int]$IdleSeconds = 30,
  [string]$Out = ""
)
# Head-to-head benchmark for the Tauri and native builds (docs/native-ui-benchmarks.md).
# Run it from a real terminal (not Claude's sandbox). Measures the WHOLE process tree
# (WebView2 children included):
#   - tray idle: private / working set / threads / CPU / context switches over $IdleSeconds
#   - panel open latency: a second launch asks the running app to open its panel; time until a
#     visible window of panel size exists (cold = first open, warm = the rest)
#   - open-panel memory, and memory after closing again
#   - drag repaint timing (native only, from its NIGHT_LIGHT_LOG paint log)
# The app must not be running. Settings are whatever schedule.json holds (state is reported).
$ErrorActionPreference = "Stop"
Add-Type @"
using System; using System.Runtime.InteropServices; using System.Collections.Generic;
public static class NB {
  public delegate bool EnumProc(IntPtr h, IntPtr l);
  [StructLayout(LayoutKind.Sequential)] public struct RECT { public int L, T, R, B; }
  [DllImport("user32.dll")] static extern bool EnumWindows(EnumProc cb, IntPtr l);
  [DllImport("user32.dll")] static extern uint GetWindowThreadProcessId(IntPtr h, out uint pid);
  [DllImport("user32.dll")] static extern bool IsWindowVisible(IntPtr h);
  [DllImport("user32.dll")] static extern bool GetWindowRect(IntPtr h, out RECT r);
  [DllImport("user32.dll")] public static extern bool PostMessage(IntPtr h, uint m, IntPtr w, IntPtr l);
  [DllImport("user32.dll")] public static extern bool SetProcessDPIAware();
  // A visible top-level window of the process at least 600x300 device pixels (the panel).
  public static IntPtr Panel(uint pid) {
    IntPtr found = IntPtr.Zero;
    EnumWindows((h, l) => {
      uint p; GetWindowThreadProcessId(h, out p);
      if (p == pid && IsWindowVisible(h)) { RECT r; GetWindowRect(h, out r); if (r.R - r.L >= 600 && r.B - r.T >= 300) { found = h; return false; } }
      return true; }, IntPtr.Zero);
    return found;
  }
}
"@
[void][NB]::SetProcessDPIAware()

function Get-Tree([int]$root) {
  $all = Get-CimInstance Win32_Process | Select-Object ProcessId, ParentProcessId
  $ids = New-Object Collections.Generic.HashSet[int]; [void]$ids.Add($root)
  do { $n = $ids.Count; foreach ($p in $all) { if ($ids.Contains([int]$p.ParentProcessId)) { [void]$ids.Add([int]$p.ProcessId) } } } while ($ids.Count -ne $n)
  @($ids | ForEach-Object { Get-Process -Id $_ -ErrorAction SilentlyContinue })
}
function Get-Snap([int]$root) {
  $t = Get-Tree $root
  [pscustomobject]@{
    Procs = $t.Count
    CpuS = ($t | ForEach-Object { $_.TotalProcessorTime.TotalSeconds } | Measure-Object -Sum).Sum
    PrivMB = [math]::Round(($t | Measure-Object PrivateMemorySize64 -Sum).Sum / 1MB, 2)
    WsMB = [math]::Round(($t | Measure-Object WorkingSet64 -Sum).Sum / 1MB, 2)
    Threads = ($t | ForEach-Object { $_.Threads.Count } | Measure-Object -Sum).Sum
  }
}
# Wake-ups: context switches per second summed over every thread of the app's processes,
# from the cumulative raw counters (two snapshots $seconds apart).
function Get-Switches([int]$root) {
  $ids = Get-Tree $root | ForEach-Object { $_.Id }
  $rows = Get-CimInstance Win32_PerfRawData_PerfProc_Thread -Filter "Name LIKE 'night-light/%' OR Name LIKE 'msedgewebview2/%'"
  ($rows | Where-Object { $ids -contains [int]$_.IDProcess } | Measure-Object ContextSwitchesPersec -Sum).Sum
}
function Get-Wakeups([int]$root, [int]$seconds) {
  $a = Get-Switches $root; Start-Sleep -Seconds $seconds; $b = Get-Switches $root
  [math]::Round(($b - $a) / $seconds, 2)
}

if (Get-Process night-light -ErrorAction SilentlyContinue) { throw "night-light is already running; quit it first" }
$cfgPath = Join-Path $env:APPDATA "com.nightlight.desktop\schedule.json"
$cfg = if (Test-Path $cfgPath) { Get-Content $cfgPath -Raw | ConvertFrom-Json } else { $null }
$state = if (-not $cfg) { "no saved settings" } elseif (-not $cfg.enabled) { "off (disabled)" } elseif ($cfg.pauseUntil -gt 0) { "paused" } else { "on" }

# The apps may re-save settings while open; put the original file back at the end.
$backup = "$cfgPath.bench-backup"
if (Test-Path $cfgPath) { Copy-Item $cfgPath $backup -Force }

$log = Join-Path $env:TEMP "night-light-bench.log"
Remove-Item $log -ErrorAction SilentlyContinue
$env:NIGHT_LIGHT_LOG = $log
if ($Renderer) { $env:NIGHT_LIGHT_RENDERER = $Renderer } else { Remove-Item Env:NIGHT_LIGHT_RENDERER -ErrorAction SilentlyContinue }
Remove-Item Env:NIGHT_LIGHT_KEEP_OPEN -ErrorAction SilentlyContinue

$p = Start-Process $Exe -ArgumentList "--minimized" -PassThru
Start-Sleep -Seconds 8
$idle0 = Get-Snap $p.Id
$wake = Get-Wakeups $p.Id $IdleSeconds
$idle1 = Get-Snap $p.Id
$idleCpuMsPerMin = [math]::Round(1000 * ($idle1.CpuS - $idle0.CpuS) * 60 / ($IdleSeconds + 2), 2)

$lat = @(); $openSnap = $null; $closedSnap = $null
for ($i = 0; $i -lt $Opens; $i++) {
  $sw = [Diagnostics.Stopwatch]::StartNew()
  Start-Process $Exe | Out-Null
  $h = [IntPtr]::Zero
  while ($sw.ElapsedMilliseconds -lt 10000 -and $h -eq [IntPtr]::Zero) { $h = [NB]::Panel([uint32]$p.Id); if ($h -eq [IntPtr]::Zero) { Start-Sleep -Milliseconds 2 } }
  $lat += $sw.ElapsedMilliseconds
  if ($h -eq [IntPtr]::Zero) { throw "panel did not open" }
  Start-Sleep -Seconds 3
  if ($i -eq 0) { $openSnap = Get-Snap $p.Id }
  [void][NB]::PostMessage($h, 0x0010, [IntPtr]::Zero, [IntPtr]::Zero)   # WM_CLOSE: to the tray
  Start-Sleep -Seconds 6
  if ($i -eq 0) { $closedSnap = Get-Snap $p.Id }
}
Start-Sleep -Seconds 4
$after = Get-Snap $p.Id
# A minute after the last close: do leftover threads and memory go away, and is it quiet again?
Start-Sleep -Seconds 30
$wakeAfter = Get-Wakeups $p.Id 30
$late = Get-Snap $p.Id

# Drag test (native): press the first dot, move it 150 times, then Escape to cancel the drag.
$dragFps = ""; $dragPaintAvg = ""; $dragPaintMax = ""
if ($Exe -match "native" -and (Test-Path $log)) {
  Start-Process $Exe | Out-Null
  $h = [IntPtr]::Zero; $sw = [Diagnostics.Stopwatch]::StartNew()
  while ($sw.ElapsedMilliseconds -lt 5000 -and $h -eq [IntPtr]::Zero) { $h = [NB]::Panel([uint32]$p.Id); Start-Sleep -Milliseconds 5 }
  Start-Sleep -Milliseconds 800
  $dot = (Get-Content $log | Where-Object { $_ -match " dot0 " } | Select-Object -Last 1) -split " "
  $x = [int]$dot[2]; $y = [int]$dot[3]
  $mark = (Get-Content $log).Count
  $lp = { param($a, $b) [IntPtr](($b -shl 16) -bor ($a -band 0xffff)) }
  [void][NB]::PostMessage($h, 0x0201, [IntPtr]1, (& $lp $x $y))
  $sw = [Diagnostics.Stopwatch]::StartNew()
  for ($i = 1; $i -le 150; $i++) {
    $dy = [int](40 * [math]::Sin($i / 10))
    [void][NB]::PostMessage($h, 0x0200, [IntPtr]1, (& $lp ($x + ($i % 20)) ($y + $dy)))
    Start-Sleep -Milliseconds 4
  }
  $elapsed = $sw.Elapsed.TotalSeconds
  Start-Sleep -Milliseconds 300
  [void][NB]::PostMessage($h, 0x0100, [IntPtr]0x1B, [IntPtr]1)   # Escape: cancel the drag
  [void][NB]::PostMessage($h, 0x0202, [IntPtr]0, (& $lp $x $y))
  Start-Sleep -Milliseconds 500
  $drag = Get-Content $log | Select-Object -Skip $mark | Where-Object { $_ -match "paint (\d+\.\d+)ms" } | ForEach-Object { [double]($_ -replace '.*paint (\d+\.\d+)ms.*', '$1') }
  if ($drag) {
    $dragFps = [math]::Round($drag.Count / ($elapsed + 0.3), 1)
    $dragPaintAvg = [math]::Round(($drag | Measure-Object -Average).Average, 2)
    $dragPaintMax = [math]::Round(($drag | Measure-Object -Maximum).Maximum, 2)
  }
  [void][NB]::PostMessage($h, 0x0010, [IntPtr]::Zero, [IntPtr]::Zero)
  Start-Sleep -Seconds 1
}

# Quit: the native build takes --quit; Tauri's tray menu is driven by its own script.
if ($Exe -match "native") { Start-Process $Exe -ArgumentList "--quit" | Out-Null } else { Stop-Process -Id $p.Id }
Start-Sleep -Seconds 2
if (Test-Path $backup) { Move-Item $backup $cfgPath -Force }

$paints = @(); $internal = ""
if (Test-Path $log) {
  $lines = Get-Content $log
  $opens = @(); $t0 = $null
  foreach ($l in $lines) {
    if ($l -match "^(\d+) panel: open") { $t0 = [double]$Matches[1] }
    elseif ($l -match "^(\d+) panel: shown" -and $t0) { $opens += ([double]$Matches[1] - $t0); $t0 = $null }
  }
  $internal = $opens -join ","
  $paints = Get-Content $log | Where-Object { $_ -match "paint (\d+\.\d+)ms" } | ForEach-Object { [double]($_ -replace '.*paint (\d+\.\d+)ms.*', '$1') }
}
$r = [ordered]@{
  Build = $Label
  Exe = $Exe
  ExeKB = [math]::Round((Get-Item $Exe).Length / 1KB)
  SettingsState = $state
  IdleProcs = $idle1.Procs
  IdlePrivateMB = $idle1.PrivMB
  IdleWorkingSetMB = $idle1.WsMB
  IdleThreads = $idle1.Threads
  IdleCpuMsPerMin = $idleCpuMsPerMin
  IdleContextSwitchesPerSec = $wake
  OpenColdMs = $lat[0]
  OpenWarmMsAvg = [math]::Round((($lat | Select-Object -Skip 1) | Measure-Object -Average).Average, 1)
  OpenAllMs = ($lat -join ",")
  OpenProcs = $openSnap.Procs
  OpenPrivateMB = $openSnap.PrivMB
  OpenWorkingSetMB = $openSnap.WsMB
  OpenThreads = $openSnap.Threads
  AfterClosePrivateMB = $closedSnap.PrivMB
  AfterCloseWorkingSetMB = $closedSnap.WsMB
  AfterCloseThreads = $closedSnap.Threads
  AfterAllOpensPrivateMB = $after.PrivMB
  AfterAllOpensThreads = $after.Threads
  MinuteLaterPrivateMB = $late.PrivMB
  MinuteLaterThreads = $late.Threads
  MinuteLaterContextSwitchesPerSec = $wakeAfter
  InternalOpenToFirstFrameMs = $internal
  DragPaintsPerSec = $dragFps
  DragPaintAvgMs = $dragPaintAvg
  DragPaintMaxMs = $dragPaintMax
  PaintsLogged = $paints.Count
  PaintAvgMs = if ($paints) { [math]::Round(($paints | Measure-Object -Average).Average, 2) } else { "" }
  PaintMaxMs = if ($paints) { [math]::Round(($paints | Measure-Object -Maximum).Maximum, 2) } else { "" }
}
$obj = [pscustomobject]$r
$obj | Format-List
if ($Out) { $obj | ConvertTo-Json | Set-Content -Encoding utf8 $Out }
