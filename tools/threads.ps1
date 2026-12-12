[CmdletBinding()]
param([string]$Name = "night-light")
# Lists a running process's threads with their names (Rust names its threads
# via SetThreadDescription) and start module, to see who created each one.
Add-Type -ErrorAction SilentlyContinue @"
using System; using System.Runtime.InteropServices;
public static class TH {
  [DllImport("kernel32.dll")] public static extern IntPtr OpenThread(uint a, bool i, uint id);
  [DllImport("kernel32.dll")] public static extern bool CloseHandle(IntPtr h);
  [DllImport("kernel32.dll")] public static extern int GetThreadDescription(IntPtr h, out IntPtr d);
  [DllImport("kernel32.dll")] public static extern IntPtr LocalFree(IntPtr p);
  [DllImport("ntdll.dll")] public static extern int NtQueryInformationThread(IntPtr h, int c, out IntPtr info, int len, IntPtr ret);
  public static string Desc(uint id) { var h = OpenThread(0x1000 | 0x0040, false, id); if (h == IntPtr.Zero) return "?";
    IntPtr d; string s = ""; if (GetThreadDescription(h, out d) >= 0 && d != IntPtr.Zero) { s = Marshal.PtrToStringUni(d); LocalFree(d); }
    CloseHandle(h); return s; }
  public static long Start(uint id) { var h = OpenThread(0x0040, false, id); if (h == IntPtr.Zero) return 0;
    IntPtr a; NtQueryInformationThread(h, 9, out a, IntPtr.Size, IntPtr.Zero); CloseHandle(h); return a.ToInt64(); }
}
"@
$p = Get-Process $Name | Select-Object -First 1
$mods = $p.Modules | ForEach-Object { [pscustomobject]@{ Name = $_.ModuleName; Base = $_.BaseAddress.ToInt64(); End = $_.BaseAddress.ToInt64() + $_.ModuleMemorySize } }
foreach ($t in $p.Threads) {
  $s = [TH]::Start([uint32]$t.Id)
  $m = ($mods | Where-Object { $s -ge $_.Base -and $s -lt $_.End } | Select-Object -First 1).Name
  [pscustomobject]@{ Id = $t.Id; Name = [TH]::Desc([uint32]$t.Id); StartModule = $m; CpuMs = [math]::Round($t.TotalProcessorTime.TotalMilliseconds) }
}
"modules loaded: $($p.Modules.Count)"
