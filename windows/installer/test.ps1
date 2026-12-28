# Installs, updates and removes NX Bridge for the current user, and checks what is
# left. Only for computers that are thrown away afterwards.
param([Parameter(Mandatory)] [string] $Setup)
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

$code = Invoke-Program $Setup ($silent + "/LOG=$env:RUNNER_TEMP\install.log")
Assert ($code -eq 0) 'it is installed'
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
