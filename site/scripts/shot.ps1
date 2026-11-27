<#
  Captures one screenshot of a Lime window for the website.

  Starts Lime.exe with APPDATA / LOCALAPPDATA / USERPROFILE pointed at a
  scratch profile (so no personal library or settings are touched or shown),
  waits, captures ONLY the Lime window via PrintWindow (no desktop pixels),
  then closes the process it started. It never touches other Lime processes.

  Example:
    .\shot.ps1 -Exe ..\..\target-site\release\Lime.exe -Root C:\tmp\limeshot\home `
       -Out C:\tmp\shots\grid.png -LimeArgs '--open-dialog','grid' -Env @{ LIME_GRID_DEMO='1' }
#>
param(
  [Parameter(Mandatory)] [string] $Exe,
  [Parameter(Mandatory)] [string] $Root,
  [Parameter(Mandatory)] [string] $Out,
  [string[]] $LimeArgs = @(),
  [hashtable] $Env = @{},
  [int] $Width = 1280,
  [int] $Height = 800,
  [double] $Wait = 4,
  [string] $TitleLike = '',   # capture a different top-level window of the process (e.g. a dialog)
  [switch] $NoResize,
  [string[]] $Keys = @(),     # 'Class|VK|count': post key presses to a child window, e.g. 'LimeAlbumFlow|39|8'
  [switch] $KeepSettings      # default: start from a fresh settings.json (the library stays)
)
$ErrorActionPreference = 'Stop'

Add-Type -ReferencedAssemblies System.Drawing -TypeDefinition @'
using System;
using System.Collections.Generic;
using System.Drawing;
using System.Drawing.Imaging;
using System.Runtime.InteropServices;
using System.Text;
public static class Shot {
  public delegate bool EnumProc(IntPtr h, IntPtr l);
  [DllImport("user32.dll")] public static extern bool EnumWindows(EnumProc f, IntPtr l);
  [DllImport("user32.dll")] public static extern uint GetWindowThreadProcessId(IntPtr h, out uint pid);
  [DllImport("user32.dll")] public static extern bool IsWindowVisible(IntPtr h);
  [DllImport("user32.dll", CharSet=CharSet.Unicode)] public static extern int GetWindowText(IntPtr h, StringBuilder s, int n);
  [DllImport("user32.dll")] public static extern bool GetWindowRect(IntPtr h, out RECT r);
  [DllImport("user32.dll")] public static extern bool SetWindowPos(IntPtr h, IntPtr a, int x, int y, int cx, int cy, uint f);
  [DllImport("user32.dll")] public static extern bool EnumChildWindows(IntPtr p, EnumProc f, IntPtr l);
  [DllImport("user32.dll", CharSet=CharSet.Unicode)] public static extern int GetClassName(IntPtr h, StringBuilder s, int n);
  [DllImport("user32.dll")] public static extern bool PostMessage(IntPtr h, uint m, IntPtr w, IntPtr l);
  [DllImport("user32.dll")] public static extern bool PrintWindow(IntPtr h, IntPtr hdc, uint f);
  [DllImport("user32.dll")] public static extern bool SetProcessDpiAwarenessContext(IntPtr v);
  [DllImport("dwmapi.dll")] public static extern int DwmGetWindowAttribute(IntPtr h, int a, out RECT r, int n);
  [StructLayout(LayoutKind.Sequential)] public struct RECT { public int L, T, R, B; }
  public static List<IntPtr> Windows(uint pid) {
    var list = new List<IntPtr>();
    EnumWindows((h, l) => { uint p; GetWindowThreadProcessId(h, out p); if (p == pid && IsWindowVisible(h)) list.Add(h); return true; }, IntPtr.Zero);
    return list;
  }
  public static IntPtr Child(IntPtr p, string cls) {
    IntPtr found = IntPtr.Zero;
    EnumChildWindows(p, (h, l) => { var s = new StringBuilder(256); GetClassName(h, s, 256); if (s.ToString() == cls && found == IntPtr.Zero) found = h; return true; }, IntPtr.Zero);
    return found;
  }
  public static string Title(IntPtr h) { var s = new StringBuilder(512); GetWindowText(h, s, 512); return s.ToString(); }
  public static void Capture(IntPtr h, string path) {
    RECT r; GetWindowRect(h, out r);
    // Visible frame (without the invisible resize borders).
    RECT f; if (DwmGetWindowAttribute(h, 9, out f, 16) != 0) f = r;
    int w = r.R - r.L, hh = r.B - r.T;
    using (var bmp = new Bitmap(w, hh, PixelFormat.Format32bppArgb)) {
      using (var g = Graphics.FromImage(bmp)) {
        IntPtr dc = g.GetHdc();
        PrintWindow(h, dc, 2); // PW_RENDERFULLCONTENT: includes DirectX content
        g.ReleaseHdc(dc);
      }
      var crop = new Rectangle(f.L - r.L, f.T - r.T, f.R - f.L, f.B - f.T);
      using (var c = bmp.Clone(crop, PixelFormat.Format32bppArgb)) c.Save(path, ImageFormat.Png);
    }
  }
}
'@
[void][Shot]::SetProcessDpiAwarenessContext([IntPtr](-4))  # per-monitor v2

if (-not $KeepSettings) { Remove-Item (Join-Path $Root 'AppData\Roaming\Lime\settings.json') -ErrorAction SilentlyContinue }

$psi = New-Object System.Diagnostics.ProcessStartInfo
$psi.FileName = (Resolve-Path $Exe).Path
$psi.UseShellExecute = $false
$psi.WorkingDirectory = $Root
$psi.Arguments = ($LimeArgs | ForEach-Object { if ($_ -match '\s') { "`"$_`"" } else { $_ } }) -join " "
$psi.EnvironmentVariables['APPDATA'] = Join-Path $Root 'AppData\Roaming'
$psi.EnvironmentVariables['LOCALAPPDATA'] = Join-Path $Root 'AppData\Local'
$psi.EnvironmentVariables['USERPROFILE'] = $Root
$psi.EnvironmentVariables['LIME_UPDATE_DISABLE'] = '1'
foreach ($k in $Env.Keys) { $psi.EnvironmentVariables[$k] = [string]$Env[$k] }
$p = [System.Diagnostics.Process]::Start($psi)
try {
  $deadline = (Get-Date).AddSeconds(20)
  $main = [IntPtr]::Zero
  while ((Get-Date) -lt $deadline -and $main -eq [IntPtr]::Zero) {
    Start-Sleep -Milliseconds 200
    $main = [Shot]::Windows([uint32]$p.Id) | Where-Object { [Shot]::Title($_) -like 'Lime*' -or [Shot]::Title($_) -like '*Lime*' } | Select-Object -First 1
    if (-not $main) { $main = [IntPtr]::Zero }
  }
  if ($main -eq [IntPtr]::Zero) { throw 'Lime window did not appear' }
  if (-not $NoResize) { [void][Shot]::SetWindowPos($main, [IntPtr]::Zero, 40, 40, $Width, $Height, 0x0014) }
  Start-Sleep -Milliseconds 1500
  foreach ($k in $Keys) {
    $cls, $vk, $n = $k.Split("|")
    $c = [Shot]::Child($main, $cls)
    if ($c -eq [IntPtr]::Zero) { Write-Warning "no child window $cls"; continue }
    for ($i = 0; $i -lt [int]$n; $i++) { [void][Shot]::PostMessage($c, 0x100, [IntPtr][int]$vk, [IntPtr]1); Start-Sleep -Milliseconds 120 }
  }
  Start-Sleep -Milliseconds ([int]($Wait * 1000))
  $target = $main
  if ($TitleLike) {
    $target = [Shot]::Windows([uint32]$p.Id) | Where-Object { [Shot]::Title($_) -like $TitleLike } | Select-Object -First 1
    if (-not $target) { throw "no window like '$TitleLike': " + (([Shot]::Windows([uint32]$p.Id) | ForEach-Object { [Shot]::Title($_) }) -join ' | ') }
  }
  [Shot]::Capture($target, $Out)
  Write-Output "$Out  [$([Shot]::Title($target))]"
} finally {
  if (-not $p.HasExited) {
    [void]$p.CloseMainWindow()
    if (-not $p.WaitForExit(3000)) { $p.Kill() }
  }
}
