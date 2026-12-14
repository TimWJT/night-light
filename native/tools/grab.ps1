param([string]$Out, [string]$Class = "NightLightPanel")
Add-Type -AssemblyName System.Drawing
Add-Type @"
using System; using System.Runtime.InteropServices;
public static class G {
  [StructLayout(LayoutKind.Sequential)] public struct RECT { public int L,T,R,B; }
  [DllImport("user32.dll", CharSet=CharSet.Unicode)] public static extern IntPtr FindWindow(string c, string n);
  [DllImport("user32.dll")] public static extern bool GetWindowRect(IntPtr h, out RECT r);
  [DllImport("user32.dll")] public static extern bool SetProcessDPIAware();
}
"@
[void][G]::SetProcessDPIAware()
$h = [G]::FindWindow($Class, [NullString]::Value)
if ($h -eq [IntPtr]::Zero) { "no window"; exit 1 }
$r = New-Object G+RECT; [void][G]::GetWindowRect($h, [ref]$r)
$w = $r.R - $r.L + 40; $hh = $r.B - $r.T + 40
$bmp = New-Object Drawing.Bitmap $w, $hh
$g = [Drawing.Graphics]::FromImage($bmp); $g.CopyFromScreen($r.L - 20, $r.T - 20, 0, 0, $bmp.Size)
$bmp.Save($Out); "$($r.L),$($r.T) $($r.R-$r.L)x$($r.B-$r.T)"
