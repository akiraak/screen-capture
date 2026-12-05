# 常駐の動きを確かめる（Windows の PowerShell で動かす）。
# Windows PowerShell 5 が日本語を読めるよう、BOM 付きの UTF-8 で保存する。
#   powershell -NoProfile -ExecutionPolicy Bypass -File scripts\check-resident.ps1 -exe <screen-capture.exe のパス>
# 1. 2 回起動しても、プロセスが 1 つだけであること
# 2. 撮るときのキー（既定の Alt+C）で範囲選択の重ね合わせが出て、前に来ること
# 3. Esc で重ね合わせが閉じ、常駐は続くこと
# 何も保存しない。動いている screen-capture は、最初と最後に止める。
param([Parameter(Mandatory)][string]$exe, [string]$keys = "%c")
Add-Type -AssemblyName System.Windows.Forms
Add-Type @"
using System; using System.Runtime.InteropServices;
public static class W {
  [DllImport("user32.dll", CharSet=CharSet.Unicode)] public static extern IntPtr FindWindow(string c, string t);
  [DllImport("user32.dll")] public static extern IntPtr GetForegroundWindow();
}
"@
function Find($class) { [W]::FindWindow($class, [NullString]::Value) }
$ok = $true
function Check($name, $cond) { "{0}: {1}" -f $name, $(if ($cond) { "OK" } else { "NG" }); if (-not $cond) { $script:ok = $false } }

Get-Process screen-capture -ErrorAction SilentlyContinue | Stop-Process
Start-Process $exe; Start-Sleep -Milliseconds 800
Start-Process $exe; Start-Sleep -Milliseconds 800
Check "2 回起動してもプロセスは 1 つ" (@(Get-Process screen-capture -ErrorAction SilentlyContinue).Count -eq 1)
Check "常駐の窓がある" ((Find "ScreenCaptureResident") -ne [IntPtr]::Zero)
[System.Windows.Forms.SendKeys]::SendWait($keys); Start-Sleep -Milliseconds 700
$ov = Find "ScreenCaptureOverlay"
Check "キーで重ね合わせが出る" ($ov -ne [IntPtr]::Zero)
Check "重ね合わせが前に来る" ($ov -ne [IntPtr]::Zero -and [W]::GetForegroundWindow() -eq $ov)
[System.Windows.Forms.SendKeys]::SendWait("{ESC}"); Start-Sleep -Milliseconds 500
Check "Esc で重ね合わせが閉じる" ((Find "ScreenCaptureOverlay") -eq [IntPtr]::Zero)
Check "常駐は続く" (@(Get-Process screen-capture -ErrorAction SilentlyContinue).Count -eq 1)
Get-Process screen-capture -ErrorAction SilentlyContinue | Stop-Process
if ($ok) { "結果: OK"; exit 0 } else { "結果: NG"; exit 1 }
