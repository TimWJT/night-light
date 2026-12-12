[CmdletBinding()]
param(
  [string]$Exe = "$env:LOCALAPPDATA\Night Light\night-light.exe",
  [int]$Seconds = 30,
  [switch]$Shown,
  [int]$Settle = 8
)
# Measures Night Light's real cost: the exe plus every WebView2 child process.
# Starts it hidden (--minimized), lets it settle, samples CPU and memory, then quits via the tray.
$ErrorActionPreference = "Stop"
$skill = Join-Path $PSScriptRoot "..\.claude\skills\run-night-light"

function Get-Tree([int]$root) {
  $all = Get-CimInstance Win32_Process | Select-Object ProcessId, ParentProcessId, Name
  $ids = New-Object Collections.Generic.HashSet[int]; [void]$ids.Add($root)
  do { $n = $ids.Count; foreach ($p in $all) { if ($ids.Contains([int]$p.ParentProcessId)) { [void]$ids.Add([int]$p.ProcessId) } } } while ($ids.Count -ne $n)
  $ids | ForEach-Object { Get-Process -Id $_ -ErrorAction SilentlyContinue }
}
function Get-Snap([int]$root) {
  $t = @(Get-Tree $root)
  [pscustomobject]@{
    Procs = $t.Count
    CpuS = ($t | ForEach-Object { $_.TotalProcessorTime.TotalSeconds } | Measure-Object -Sum).Sum
    PrivMB = [math]::Round(($t | Measure-Object PrivateMemorySize64 -Sum).Sum / 1MB, 1)
    WsMB = [math]::Round(($t | Measure-Object WorkingSet64 -Sum).Sum / 1MB, 1)
    Threads = ($t | ForEach-Object { $_.Threads.Count } | Measure-Object -Sum).Sum
    Handles = ($t | Measure-Object HandleCount -Sum).Sum
  }
}

if (Get-Process night-light -ErrorAction SilentlyContinue) { throw "night-light is already running; quit it first" }
$sw = [Diagnostics.Stopwatch]::StartNew()
$p = if ($Shown) { Start-Process $Exe -PassThru } else { Start-Process $Exe -ArgumentList "--minimized" -PassThru }
# Startup: time until the tray window exists.
Add-Type -ErrorAction SilentlyContinue @"
using System; using System.Runtime.InteropServices; using System.Text;
public static class NLM {
  public delegate bool EnumProc(IntPtr h, IntPtr l);
  [DllImport("user32.dll")] public static extern bool EnumWindows(EnumProc cb, IntPtr l);
  [DllImport("user32.dll")] public static extern uint GetWindowThreadProcessId(IntPtr h, out uint pid);
  [DllImport("user32.dll", CharSet=CharSet.Unicode)] public static extern int GetClassName(IntPtr h, StringBuilder s, int n);
}
"@
$ready = $null
while ($sw.ElapsedMilliseconds -lt 15000 -and -not $ready) {
  $global:found = $false
  $cb = [NLM+EnumProc]{ param($h, $l) [uint32]$wp = 0; [void][NLM]::GetWindowThreadProcessId($h, [ref]$wp)
    if ($wp -eq $p.Id) { $c = New-Object Text.StringBuilder 256; [void][NLM]::GetClassName($h, $c, 256); if ($c.ToString() -eq "tray_icon_app") { $global:found = $true } }; $true }
  [void][NLM]::EnumWindows($cb, [IntPtr]::Zero)
  if ($global:found) { $ready = $sw.ElapsedMilliseconds } else { Start-Sleep -Milliseconds 10 }
}
Start-Sleep -Seconds $Settle   # settle (WebView2 finishes loading, first gamma write, startup threads exit)
$a = Get-Snap $p.Id
Start-Sleep -Seconds $Seconds
$b = Get-Snap $p.Id
$cpuPct = [math]::Round(100 * ($b.CpuS - $a.CpuS) / $Seconds / [Environment]::ProcessorCount, 3)
[pscustomobject]@{
  Mode = $(if ($Shown) { "window open" } else { "tray" })
  TrayReadyMs = $ready
  Processes = $b.Procs
  PrivateMB = $b.PrivMB
  WorkingSetMB = $b.WsMB
  Threads = $b.Threads
  Handles = $b.Handles
  CpuMsPerMin = [math]::Round(1000 * ($b.CpuS - $a.CpuS) * 60 / $Seconds, 1)
  CpuPctOfMachine = $cpuPct
  ExeKB = [math]::Round((Get-Item $Exe).Length / 1KB)
} | Format-List

& "$skill\tray.ps1" -Button right | Out-Null; Start-Sleep -Milliseconds 1500; & "$skill\tray-quit.ps1" | Out-Null
Start-Sleep -Seconds 2
if (Get-Process -Id $p.Id -ErrorAction SilentlyContinue) { "WARNING: still running (pid $($p.Id))" } else { "quit cleanly" }
