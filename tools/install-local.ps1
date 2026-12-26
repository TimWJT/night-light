# Installs the freshly built Night Light over Tim's installed copy and starts it.
# Run from a real terminal (not Claude's sandboxed shell tools).
$ErrorActionPreference = 'Stop'
$version = (Get-Content (Join-Path $PSScriptRoot '..\src-tauri\tauri.conf.json') -Raw | ConvertFrom-Json).version
$setup = Join-Path $PSScriptRoot "..\src-tauri\target\release\bundle\nsis\Night Light_${version}_x64-setup.exe"
if (-not (Test-Path $setup)) { throw "Installer not found: $setup" }

# Ask the running copy to quit, so it puts the normal screen colours back; force it only if it won't.
$running = Get-Process -Name 'night-light', 'Night Light' -ErrorAction SilentlyContinue
if ($running) {
  $old = "$env:LOCALAPPDATA\Night Light\night-light.exe"
  if (Test-Path $old) { Start-Process -FilePath $old -ArgumentList '--quit' }
  $running | Wait-Process -Timeout 5 -ErrorAction SilentlyContinue
  $running | Where-Object { -not $_.HasExited } | Stop-Process -Force
  Start-Sleep -Milliseconds 800
}

$p = Start-Process -FilePath $setup -ArgumentList '/S' -PassThru -Wait
Write-Host "Installer exit code: $($p.ExitCode)"

$exe = Get-ChildItem -Path "$env:LOCALAPPDATA\Night Light", "$env:ProgramFiles\Night Light" -Filter '*.exe' -ErrorAction SilentlyContinue |
  Where-Object { $_.Name -notmatch 'uninstall' } | Select-Object -First 1
if (-not $exe) { throw 'Installed Night Light exe not found' }
Write-Host "Installed: $($exe.FullName)  $($exe.LastWriteTime)"
Start-Process -FilePath $exe.FullName
Start-Sleep -Seconds 2
Get-Process | Where-Object { $_.Path -eq $exe.FullName } | Select-Object Id, ProcessName, StartTime | Format-Table
