# End-to-end check of novakey.exe: type into our own test windows through the
# real hook and compare what arrives. Takes about a minute; don't touch the
# keyboard or mouse meanwhile. It types nothing unless a test window is in front.
#
# Quit NovaKey first. The exe under test runs with a settings folder of its own,
# so your settings, learned words and startup entry are not touched.
param([string]$Exe = (Join-Path $PSScriptRoot "..\..\target\release\novakey.exe"))
$ErrorActionPreference = "Stop"
if (Get-Process novakey, jpkeyboard -ErrorAction SilentlyContinue) {
    "Quit NovaKey and JPKeyboard first (tray icon > Quit)."; exit 1
}
Add-Type -AssemblyName System.Windows.Forms
Add-Type @"
using System; using System.Runtime.InteropServices;
public static class W {
    [DllImport("user32.dll")] public static extern IntPtr GetForegroundWindow();
    [DllImport("user32.dll")] public static extern bool SetForegroundWindow(IntPtr h);
    [DllImport("user32.dll", CharSet = CharSet.Unicode)] public static extern IntPtr FindWindow(string c, string n);
    [DllImport("user32.dll")] public static extern bool PostMessage(IntPtr h, uint m, IntPtr w, IntPtr l);
}
"@
$EnVi, $EnJa, $ViJa, $EnKo, $ViKo = 0, 1, 2, 3, 4
$script:failed = 0
function Pump($ms) {
    $end = (Get-Date).AddMilliseconds($ms)
    while ((Get-Date) -lt $end) { [Windows.Forms.Application]::DoEvents(); Start-Sleep -Milliseconds 10 }
}
function Check($name, $got, $ok) {
    if (-not $ok) { $script:failed++ }
    "{0} {1,-14} [{2}]" -f $(if ($ok) { "ok  " } else { "FAIL" }), $name, ($got -replace "`r`n", "<NL>")
}
function New-Window($title, $boxes) {
    $f = New-Object Windows.Forms.Form
    $f.Text = $title; $f.TopMost = $true; $f.Width = 700; $f.Height = 200; $f.StartPosition = "CenterScreen"
    foreach ($b in $boxes) { $f.Controls.Add($b) }
    $f.Show(); Set-Front $f $boxes[0]
    $f
}
function Set-Front($form, $box) {
    [void][W]::SetForegroundWindow($form.Handle); $form.Activate(); [void]$box.Focus(); Pump 400
}
function Send($form, $keys) {
    foreach ($k in $keys) {
        if ([W]::GetForegroundWindow() -ne $form.Handle) { throw "the test window is not in front" }
        [Windows.Forms.SendKeys]::SendWait($k); Pump 60
    }
    Pump 300
}
function Run($name, $keys, $want) {
    $text.Clear(); Pump 100
    Send $form $keys
    Check $name $text.Text $(if ($want -is [scriptblock]) { & $want $text.Text } else { $text.Text -ceq $want })
}
function Set-Pair($pair) {
    [void][W]::PostMessage($main, 0x0111, [IntPtr](20 + $pair), [IntPtr]::Zero)
    $end = (Get-Date).AddSeconds(15)
    while ((Get-Content $settings -Raw -ErrorAction SilentlyContinue) -notmatch "`"pair`": $pair\b") {
        if ((Get-Date) -gt $end) { throw "pair $pair did not load" }
        Pump 20
    }
    Pump 100
}
function Get-Memory { $app.Refresh(); [math]::Round($app.PrivateMemorySize64 / 1MB, 1) }

$temp = Join-Path $env:TEMP "novakey-e2e-$PID"
$settings = Join-Path $temp "NovaKey\settings.json"
$app = $null; $form = $null; $web = $null
try {
    # The exe under test installs its language data itself, from this PC.
    $zips = Join-Path $PSScriptRoot "..\..\target\packs"
    if (-not (Test-Path (Join-Path $zips "*.zip"))) { throw "run python packs/build_packs.py first" }
    $port = Get-Random -Minimum 20000 -Maximum 60000
    $web = Start-Process python -ArgumentList "-m", "http.server", $port, "--bind", "127.0.0.1" -WorkingDirectory $zips -WindowStyle Hidden -PassThru
    [void](New-Item -ItemType Directory -Force (Split-Path $settings))
    # A recent update check, or the exe under test would update itself.
    $now = [DateTimeOffset]::UtcNow.ToUnixTimeSeconds()
    Set-Content $settings "{ `"enabled`": true, `"lastUpdateCheck`": $now, `"pair`": 0 }"
    $real = $env:APPDATA
    try {
        $env:APPDATA = $temp; $env:NOVAKEY_PACKS_URL = "http://127.0.0.1:$port"
        $app = Start-Process $Exe -PassThru
    } finally { $env:APPDATA = $real; $env:NOVAKEY_PACKS_URL = $null }
    Pump 1500
    $main = [W]::FindWindow("NovaKeyMessageWindow", "NovaKey")
    if ($main -eq [IntPtr]::Zero) { throw "novakey.exe did not start" }

    $text = New-Object Windows.Forms.TextBox
    $text.Multiline = $true; $text.AcceptsReturn = $true; $text.Dock = "Fill"
    $text.Font = New-Object Drawing.Font("Yu Gothic UI", 14)
    $form = New-Window "NovaKey e2e" @($text)

    "--- English + Vietnamese"
    $before = Get-Memory
    Run "telex" @("Vieejt Nam thuowng") "Việt Nam thương"
    Run "off and on" @("^ ", "aa", "^ ", "aa") "aaâ"

    "--- English + Japanese"
    $packs = Join-Path $temp "NovaKey\packs"
    Check "not installed" "packs folder: $(Test-Path $packs)" (-not (Test-Path $packs))
    Set-Pair $EnJa
    Check "installs" "ja\1" (Test-Path (Join-Path $packs "ja\1\NOTICES.txt"))
    Run "mixed" @("ashitanomeetingha10jikaradesu.", "{ENTER}") "明日のmeetingは10時からです。`r`n"
    Run "english" @("Can you review my PR? Thanks!", "{ENTER}") "Can you review my PR? Thanks!`r`n"
    Run "mixed2" @("konoissuehaashitamadenifixshimasu. Thanks!", "{ENTER}") "このissueは明日までにfixします。Thanks!`r`n"
    Run "backspace" @("kyouhaa", "{BACKSPACE}", "{ENTER}") "今日は`r`n"
    Run "no enter" @("ashitanomeetingha10jikaradesu.") "明日のmeetingは10時からです。"
    Run "escape" @("ashita", "{ESC}", "ok", "{ENTER}") "明日ok`r`n"
    Run "idle keys" @("{ENTER}", "x", "{ENTER}") "`r`nx`r`n"
    Run "turn off" @("ashita", "^ ", "abc", "^ ") "明日abc"
    Run "shortcut" @("ashita", "^a", "{DELETE}", "ok", "{ENTER}") "ok`r`n"
    Run "alt key" @("ashita", "%{F15}", "ok", "{ENTER}") "明日ok`r`n"
    Run "keep" @("kinou", "{TAB}", "{ENTER}", "{ENTER}") "機能`r`n"
    Run "pick" @("kinou", "{TAB}", "{TAB}", "{ENTER}", "{ENTER}") { param($t) $t -cmatch "^\S+`r`n$" -and $t -cne "機能`r`n" }
    Run "other language" @("meetingtolunch", "+ ", "{ENTER}") { param($t) $t -cmatch "^\S.*`r`n$" -and $t -cne "meetingとlunch`r`n" }
    $text.Clear(); Send $form @("ashita"); Set-Pair $EnVi
    Check "switch pair" $text.Text ($text.Text -ceq "明日")
    Set-Pair $EnJa

    # Focus moves away mid-sentence: the text stays, and typing starts afresh.
    $text.Clear(); Send $form @("ashita")
    $other = New-Window "NovaKey e2e 2" @((New-Object Windows.Forms.TextBox))
    $other.Close(); Set-Front $form $text
    Check "focus moves" $text.Text ($text.Text -ceq "明日")
    Run "after focus" @("ok", "{ENTER}") "ok`r`n"

    # A password box gets the keys as typed. Then the focus moves into one
    # mid-sentence, with no click: the text before stays in its own field.
    $user = New-Object Windows.Forms.TextBox; $user.Dock = "Top"
    $pass = New-Object Windows.Forms.TextBox; $pass.UseSystemPasswordChar = $true; $pass.Dock = "Bottom"
    $login = New-Window "NovaKey e2e login" @($pass, $user)
    Send $login @("kinouPassw0rd!")
    Check "password" $pass.Text ($pass.Text -ceq "kinouPassw0rd!")
    $pass.Clear(); [void]$user.Focus(); Pump 400
    Send $login @("linh"); [void]$pass.Focus(); Pump 400
    Send $login @("s3cret!", "{ENTER}")
    Check "login" "$($user.Text)|$($pass.Text)" ($user.Text -ceq "linh" -and $pass.Text -ceq "s3cret!")
    # The same without a pause, as a password manager types it.
    $user.Clear(); $pass.Clear(); $user.TabIndex = 0; $pass.TabIndex = 1; [void]$user.Focus(); Pump 400
    Send $login @("linh{TAB}kinouPassw0rd!")
    Check "fast login" "$($user.Text)|$($pass.Text)" ($user.Text -ceq "linh" -and $pass.Text -ceq "kinouPassw0rd!")
    # The app moves the focus to an ordinary field: corrections stay out of it.
    $pass.UseSystemPasswordChar = $false; $user.Clear(); $pass.Text = "keep "; [void]$user.Focus(); Pump 400
    Send $login @("ashit"); [void]$pass.Focus(); $pass.SelectionStart = 5; Pump 400
    Send $login @("ashita")
    Check "next field" "$($user.Text)|$($pass.Text)" ($pass.Text -ceq "keep 明日")
    $login.Close(); Set-Front $form $text

    "--- Vietnamese + Japanese"
    Set-Pair $ViJa
    Run "both" @("tieengs Vieejt", "{ENTER}") "tiếng Việt`r`n"
    Run "english phrase" @("we still use some of the same names", "{ENTER}") "we still use some of the same names`r`n"
    Run "undo a mark" @("iff", "{ENTER}") "if`r`n"
    Run "backspace" @("tieengs", "{BACKSPACE 3}", "eengs", "{ENTER}") "tiếng`r`n"
    Run "kanji" @("ashita", "{BACKSPACE}", "{ENTER}") "明`r`n"

    "--- English + Korean"
    Set-Pair $EnKo
    Check "installs" "ko\1" (Test-Path (Join-Path $packs "ko\1\NOTICES.txt"))
    Run "mixed" @("dhsmf meetingdptj qhkdy.", "{ENTER}") "오늘 meeting에서 봐요.`r`n"
    Run "english" @("Can you review my PR? Thanks!", "{ENTER}") "Can you review my PR? Thanks!`r`n"
    Run "backspace" @("dkssud", "{BACKSPACE}", "{ENTER}") "안녀`r`n"
    Run "syllable" @("dkssud ", "{BACKSPACE 2}", "{ENTER}") "안`r`n"
    Run "other language" @("dkssud", "+ ", "{ENTER}") "dkssud`r`n"

    "--- Vietnamese + Korean"
    Set-Pair $ViKo
    Run "both" @("tieengs Vieejt, dkssudgktpdy", "{ENTER}") "tiếng Việt, 안녕하세요`r`n"
    Run "ending" @("Haf Nooijdptj hopj meeting nhes", "{ENTER}") "Hà Nội에서 họp meeting nhé`r`n"
    Run "backspace" @("tieengs", "{BACKSPACE 3}", "eengs", "{ENTER}") "tiếng`r`n"
    Run "other reading" @("its", "+ ", "{ENTER}") "ít`r`n"

    "--- 20 switches"
    Set-Pair $EnVi; Pump 500
    $first = Get-Memory
    foreach ($i in 1..10) { Set-Pair $(if ($i % 2) { $EnJa } else { $ViJa }); Set-Pair $EnVi }
    Pump 500
    $last = Get-Memory
    Check "memory" "EN+VN: $before MB at start, $first MB before the switches, $last MB after" ($last -lt $first + 5)
    Run "still works" @("Vieejt ") "Việt "
} catch {
    $script:failed++
    "STOPPED: $_"
} finally {
    if ($form) { $form.Close() }
    if ($app -and -not $app.HasExited) {
        [void][W]::PostMessage([W]::FindWindow("NovaKeyMessageWindow", "NovaKey"), 0x0111, [IntPtr]5, [IntPtr]::Zero)
        if (-not $app.WaitForExit(5000)) { $app.Kill(); $script:failed++; "FAIL: novakey.exe did not quit" }
    }
    if ($web -and -not $web.HasExited) { $web.Kill(); $web.WaitForExit() }
    if (Test-Path $temp) { Remove-Item -Recurse -Force $temp }
}
if ($script:failed) { "$($script:failed) FAILED"; exit 1 }
"ALL PASSED"
