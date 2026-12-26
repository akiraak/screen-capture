# 常駐の動きを確かめる（Windows の PowerShell で動かす）。
# Windows PowerShell 5 が日本語を読めるよう、BOM 付きの UTF-8 で保存する。
#   powershell -NoProfile -ExecutionPolicy Bypass -File scripts\check-resident.ps1 -exe <screen-capture.exe のパス>
# 1. 2 回起動しても、プロセスが 1 つだけであること
# 2. 撮るときのキー（既定の Alt+C）で範囲選択の重ね合わせが出て、前に来ること
# 3. Esc で重ね合わせが閉じ、常駐は続くこと
# 4. 動画を撮るキー（既定の Alt+V）で範囲選択が出て、Esc で閉じること
# 5. 画面全体を録画するキー（既定の Alt+Shift+V）で録画が始まり、録画中は 2 回目の起動や撮るときのキーでおかしくならず、
#    動画のキーで止まって、MP4 ができ、動画の編集画面が出ること
# 動いている screen-capture は、最初と最後に止める。
# 5 では、カーソルのいるモニターの画面と PC の音を 2 秒ほど録る。できた MP4 は、確かめたあとに消す（何も残さない）。
# キーを変えている PC では、-keys、-videoKeys、-fullKeys に SendKeys の書き方で渡す（Alt は %、Shift は +、Ctrl は ^）。
param([Parameter(Mandatory)][string]$exe, [string]$keys = "%c", [string]$videoKeys = "%v", [string]$fullKeys = "%+v")
Add-Type -AssemblyName System.Windows.Forms
Add-Type @"
using System; using System.Runtime.InteropServices;
public static class W {
  [DllImport("user32.dll", CharSet=CharSet.Unicode)] public static extern IntPtr FindWindow(string c, string t);
  [DllImport("user32.dll")] public static extern IntPtr GetForegroundWindow();
  [DllImport("user32.dll")] public static extern bool PostMessage(IntPtr h, uint msg, IntPtr w, IntPtr l);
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

# ---- 動画 ----
function Send($k) { [System.Windows.Forms.SendKeys]::SendWait($k) }
# cond が成り立つまで、最長 $seconds 秒待つ
function WaitFor($seconds, $cond) {
  $end = (Get-Date).AddSeconds($seconds)
  while ((Get-Date) -lt $end) { if (& $cond) { return $true }; Start-Sleep -Milliseconds 100 }
  return (& $cond)
}
# 保存先（設定ファイルに無ければ、「ピクチャ」の下の screen-capture）
$dir = Join-Path ([Environment]::GetFolderPath("MyPictures")) "screen-capture"
$ini = Join-Path $env:APPDATA "screen-capture\settings.ini"
if (Test-Path -LiteralPath $ini) {
  $line = Get-Content -LiteralPath $ini -Encoding UTF8 | Where-Object { $_ -match "^\s*save_dir\s*=\s*(.+?)\s*$" } | Select-Object -Last 1
  if ($line -match "^\s*save_dir\s*=\s*(.+?)\s*$") { $dir = $Matches[1] }
}
function Videos { if (Test-Path -LiteralPath $dir) { @(Get-ChildItem -LiteralPath $dir -Filter *.mp4 -File | ForEach-Object { $_.FullName }) } else { @() } }

Send $videoKeys; Start-Sleep -Milliseconds 700
Check "動画のキーで範囲選択が出る" ((Find "ScreenCaptureOverlay") -ne [IntPtr]::Zero)
Send "{ESC}"; Start-Sleep -Milliseconds 500
Check "Esc で範囲選択が閉じ、録画は始まらない" (((Find "ScreenCaptureOverlay") -eq [IntPtr]::Zero) -and ((Find "ScreenCaptureRecFrame") -eq [IntPtr]::Zero))

$before = Videos
Send $fullKeys
Check "画面全体のキーで録画が始まる（赤い枠が出る）" (WaitFor 5 { (Find "ScreenCaptureRecFrame") -ne [IntPtr]::Zero })
Start-Sleep -Milliseconds 1500
Start-Process $exe; Start-Sleep -Milliseconds 800
$settings = Find "ScreenCaptureSettings"
Check "録画中に 2 回起動しても、プロセスは 1 つで、録画は続く" ((@(Get-Process screen-capture -ErrorAction SilentlyContinue).Count -eq 1) -and ((Find "ScreenCaptureRecFrame") -ne [IntPtr]::Zero))
# 2 回目の起動で出た設定画面は、閉じる
if ($settings -ne [IntPtr]::Zero) { [void][W]::PostMessage($settings, 0x10, [IntPtr]::Zero, [IntPtr]::Zero); Start-Sleep -Milliseconds 300 }
Send $keys; Start-Sleep -Milliseconds 700
Check "録画中は、撮るときのキーで範囲選択が出ない" ((Find "ScreenCaptureOverlay") -eq [IntPtr]::Zero)
Send $videoKeys
Check "動画のキーで録画が止まる（赤い枠が消える）" (WaitFor 5 { (Find "ScreenCaptureRecFrame") -eq [IntPtr]::Zero })
Check "動画の編集画面が出る" (WaitFor 10 { (Find "ScreenCaptureVideoEditor") -ne [IntPtr]::Zero })
$made = @(Videos | Where-Object { $before -notcontains $_ })
Check "MP4 が 1 つできる（空でない）" (($made.Count -eq 1) -and ((Get-Item -LiteralPath $made[0]).Length -gt 1000))
# 編集画面を閉じて、録った動画を消す
$ed = Find "ScreenCaptureVideoEditor"
if ($ed -ne [IntPtr]::Zero) { [void][W]::PostMessage($ed, 0x10, [IntPtr]::Zero, [IntPtr]::Zero) }
Check "動画の編集画面が閉じる" (WaitFor 5 { (Find "ScreenCaptureVideoEditor") -eq [IntPtr]::Zero })
Check "常駐は続く（動画のあと）" (@(Get-Process screen-capture -ErrorAction SilentlyContinue).Count -eq 1)
Get-Process screen-capture -ErrorAction SilentlyContinue | Stop-Process
Start-Sleep -Milliseconds 300
foreach ($f in $made) { Remove-Item -LiteralPath $f -ErrorAction SilentlyContinue }
Check "録った動画を消した" (@(Videos | Where-Object { $before -notcontains $_ }).Count -eq 0)
if ($ok) { "結果: OK"; exit 0 } else { "結果: NG"; exit 1 }
