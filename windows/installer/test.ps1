# Installs, updates and removes NX Bridge for the current user, and checks what is
# left. Only for computers that are thrown away afterwards.
# Simulated is the same installer, except that it takes the result of WinFsp's
# installer from its command line.
param([Parameter(Mandatory)] [string] $Setup, [Parameter(Mandatory)] [string] $Simulated)
$ErrorActionPreference = 'Stop'
if (-not $env:GITHUB_ACTIONS) { throw 'this changes the computer' }

$app = "$env:LOCALAPPDATA\Programs\NX Bridge"
$settings = "$env:LOCALAPPDATA\NX Bridge"
$tray = "$app\nxbridge-tray.exe"
$run = 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Run'
$link = "$env:APPDATA\Microsoft\Windows\Start Menu\Programs\NX Bridge.lnk"

function Assert($condition, $what) {
    if (-not $condition) { throw "failed: $what" }
    "ok: $what"
}
function Get-Autostart { (Get-ItemProperty $run).'NX Bridge' }
function Get-Tray { @(Get-Process nxbridge-tray -ErrorAction Ignore) }
function Wait-For($condition) {
    for ($i = 0; $i -lt 100 -and -not (& $condition); $i++) { Start-Sleep -Milliseconds 100 }
}
function Invoke-Program($path, $arguments) {
    $p = Start-Process $path -ArgumentList $arguments -PassThru
    if (-not $p.WaitForExit(120000)) { throw "$path does not end" }
    $p.ExitCode
}
$silent = '/VERYSILENT', '/SUPPRESSMSGBOXES', '/NORESTART'

function Get-Content-Of-App { Get-ChildItem $app -File | Get-FileHash | ForEach-Object { "$($_.Path) $($_.Hash)" } }
function Remove-App($arguments) {
    $code = Invoke-Program "$app\unins000.exe" ($silent + $arguments)
    Wait-For { -not (Test-Path "$app\unins000.exe") }
    $code
}
Add-Type @'
using System;
using System.Runtime.InteropServices;
public static class Nt {
    [DllImport("ntdll.dll")] public static extern int NtSuspendProcess(IntPtr process);
    [DllImport("ntdll.dll")] public static extern int NtResumeProcess(IntPtr process);
}
'@

# WinFsp is refused, cancelled, fails, needs a restart, or is not wanted.
foreach ($case in @(1223, 101), @(1602, 101), @(1603, 102), @(3010, 0), @(1641, 0), @('none', 0)) {
    $given, $expected = $case
    $log = "$env:RUNNER_TEMP\winfsp-$given.log"
    $task = if ($given -eq 'none') { '/MERGETASKS=!winfsp' } else { "/WINFSPCODE=$given" }
    $code = Invoke-Program $Simulated ($silent + $task + "/LOG=$log")
    Assert ($code -eq $expected) "WinFsp's result $given is told as $expected"
    Assert ([bool](Select-String -Path $log -Pattern 'WinFsp: ') -eq ($given -ne 'none')) 'only a wanted WinFsp is installed'
    Wait-For { (Get-Tray).Count -eq 1 }
    Assert ((Get-Tray).Count -eq 1) 'NX Bridge is installed anyway'
    Assert ((Remove-App) -eq 0 -and -not (Test-Path $app)) 'and removed completely'
}

# Windows does not let the real installer of WinFsp run.
$policy = 'HKLM:\SOFTWARE\Policies\Microsoft\Windows\Installer'
New-Item $policy -Force | Out-Null
Set-ItemProperty $policy DisableMSI 2 -Type DWord
$code = Invoke-Program $Setup ($silent + "/LOG=$env:RUNNER_TEMP\install-without.log")
Assert ($code -eq 102 -and -not (Test-Path 'HKLM:\SOFTWARE\WOW6432Node\WinFsp')) 'a failure of WinFsp is told'
Remove-ItemProperty $policy DisableMSI

$code = Invoke-Program $Setup ($silent + "/LOG=$env:RUNNER_TEMP\install.log")
Assert ($code -eq 0) 'it is installed, and WinFsp at the second attempt'
Assert ((Get-ChildItem $app -Filter *.exe).Name -contains 'nxbridge-app.exe') 'the programs are there'
Assert (Test-Path "$app\THIRD-PARTY.txt") 'the licences are there'
Assert (Test-Path $link) 'the start menu has it'
Assert ((Get-Autostart) -eq "`"$tray`"") 'it starts with Windows'
Assert (Test-Path 'HKLM:\SOFTWARE\WOW6432Node\WinFsp') 'WinFsp is installed'
Wait-For { (Get-Tray).Count -eq 1 }
Assert ((Get-Tray).Count -eq 1) 'it runs'
Wait-For { Test-Path $settings }
$old = (Get-Tray).Id

# What the user changed stays.
Remove-ItemProperty $run 'NX Bridge'
Set-Content "$settings\language" 'ja' -NoNewline
Set-Content $tray.Replace('tray.exe', 'left-over.txt') 'x'
$code = Invoke-Program $Setup ($silent + "/LOG=$env:RUNNER_TEMP\update.log")
Assert ($code -eq 0) 'it is updated while it runs'
Wait-For { (Get-Tray).Count -eq 1 }
Assert ((Get-Tray).Count -eq 1 -and (Get-Tray).Id -ne $old) 'the new one runs'
Assert ($null -eq (Get-Autostart)) 'it still does not start with Windows'
Assert ((Get-Content "$settings\language") -eq 'ja') 'the settings stay'

# The window is not closed without asking. It cannot open here, but this is how
# the installer notices it.
$window = [Threading.Mutex]::new($false, 'Local\NX Bridge window')
$running = (Get-Tray).Id
$code = Invoke-Program $Setup $silent
Assert ($code -ne 0 -and (Get-Tray).Id -eq $running) 'an open window prevents the update'
$code = Invoke-Program "$app\unins000.exe" $silent
Assert ($code -ne 0 -and (Get-Tray).Id -eq $running) 'an open window prevents the removal'
$window.Dispose()

# A program that does not end is neither replaced nor removed, nor ended by force.
function Test-Refused($why) {
    $before = Get-Content-Of-App
    $code = Invoke-Program $Setup ($silent + "/LOG=$env:RUNNER_TEMP\refused.log")
    Assert ($code -eq 7) "$why prevents the update"
    $code = Invoke-Program "$app\unins000.exe" $silent
    Assert ($code -ne 0) "$why prevents the removal"
    Assert (-not (Compare-Object $before (Get-Content-Of-App)) -and (Test-Path $link)) 'nothing has changed'
}
$hanging = Get-Tray
[Nt]::NtSuspendProcess($hanging.Handle) | Out-Null
Test-Refused 'a program that hangs'
Assert (-not $hanging.HasExited) 'it was not ended by force'
[Nt]::NtResumeProcess($hanging.Handle) | Out-Null
Assert ($hanging.WaitForExit(20000)) 'it ends by itself once it can'
$file = [IO.File]::Open("$app\nxbridge.exe", 'Open', 'Read', 'Read')
Test-Refused 'a file in use'
$file.Close()
Assert ((Invoke-Program $Setup $silent) -eq 0) 'afterwards it can be updated'
Wait-For { (Get-Tray).Count -eq 1 }

# The start of another copy stays.
Set-ItemProperty $run 'NX Bridge' '"C:\other\nxbridge-tray.exe"'
$code = Invoke-Program "$app\unins000.exe" ($silent + "/LOG=$env:RUNNER_TEMP\uninstall.log")
Assert ($code -eq 0) 'it is removed'
Wait-For { -not (Test-Path "$app\unins000.exe") }
Assert ((Get-Tray).Count -eq 0) 'it does not run any more'
Assert ((Get-ChildItem $app -ErrorAction Ignore).Name -eq 'nxbridge-left-over.txt') 'only the file of the user is left'
Assert (-not (Test-Path $link)) 'the start menu does not have it'
Assert ((Get-Autostart) -like '*other*') 'the other copy still starts with Windows'
Assert (Test-Path "$settings\language") 'the settings are kept without a question'
Assert (Test-Path 'HKLM:\SOFTWARE\WOW6432Node\WinFsp') 'WinFsp is kept'

# Deleting the settings does not reach anything else.
Remove-ItemProperty $run 'NX Bridge'
$name = 'a5' * 32
$backups = "$env:USERPROFILE\NX Bridge Backups"
$outside = "$env:RUNNER_TEMP\outside"
$theirs = "$backups\x", "$settings\Backups\x", "$settings\letters\notes.txt", "$outside\$name"
function Set-Example {
    foreach ($file in $theirs + "$settings\letters\$name" + "$settings\consoles\$name" + "$settings\status") {
        New-Item (Split-Path $file) -ItemType Directory -Force | Out-Null
        Set-Content $file 'x'
    }
}
# With the folder, as the uninstaller only removes one that the installer made.
Remove-Item $app -Recurse
Assert ((Invoke-Program $Setup $silent) -eq 0) 'it is installed again'
Wait-For { (Get-Tray).Count -eq 1 }
Set-Example
New-Item "$settings\names" -ItemType Junction -Target $outside | Out-Null
Assert ((Remove-App '/DELETESETTINGS=yes') -eq 0) 'it is removed with its settings'
Wait-For { -not (Test-Path "$settings\language") }
foreach ($file in $theirs) { Assert (Test-Path $file) "$file is kept" }
$left = 'language', 'status', "letters\$name", 'consoles', 'identity.key' | Where-Object { Test-Path "$settings\$_" }
Assert (-not $left) 'the settings are gone'

# All of them can be behind a link as well.
(Get-Item "$settings\names").Delete()
Move-Item $settings "$outside\settings"
New-Item $settings -ItemType Junction -Target "$outside\settings" | Out-Null
Set-Example
Assert ((Invoke-Program $Setup $silent) -eq 0) 'it is installed again'
Assert ((Remove-App '/DELETESETTINGS=yes') -eq 0 -and (Test-Path "$outside\settings\status")) 'links are left alone'
(Get-Item $settings).Delete()

# Without anything else, nothing is left.
Assert ((Invoke-Program $Setup $silent) -eq 0) 'it is installed again'
Wait-For { Test-Path "$settings\status" }
Assert ((Remove-App '/DELETESETTINGS=yes') -eq 0) 'it is removed with its settings'
# Windows may need a moment to remove the folder of a program that just ended.
Wait-For { -not (Test-Path $settings) -and -not (Test-Path $app) }
$left = Get-ChildItem $settings, $app -Recurse -Force -ErrorAction Ignore | ForEach-Object FullName
Assert (-not (Test-Path $settings) -and -not (Test-Path $app)) "nothing is left ($left)"
Assert (Test-Path "$backups\x") 'the backups are kept'
