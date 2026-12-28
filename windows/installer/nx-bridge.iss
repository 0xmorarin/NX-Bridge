; Installs NX Bridge for the current user, without administrator rights.
;
; ISCC needs Version, Files (the folder with the finished package), WinFsp (its
; installer) and Texts (what installer_texts.py wrote).

#define Tray "nxbridge-tray.exe"
#define Window "nxbridge-app.exe"

[Setup]
; Never to be changed, as updates find the installed version by it.
AppId={{9C0F0C3B-6C0E-4B55-9E0B-6E7862726467}
AppName=NX Bridge
AppVersion={#Version}
AppPublisher=NX Bridge contributors
AppPublisherURL=https://github.com/0xmorarin/NX-Bridge
AppSupportURL=https://github.com/0xmorarin/NX-Bridge
VersionInfoVersion={#Version}
PrivilegesRequired=lowest
MinVersion=10.0.22000
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
DefaultDirName={localappdata}\Programs\NX Bridge
DisableProgramGroupPage=yes
DisableDirPage=auto
LicenseFile={#Files}\LICENSE
SetupIconFile=..\icon\nx-bridge.ico
UninstallDisplayIcon={app}\{#Window}
UninstallDisplayName=NX Bridge
OutputBaseFilename=nx-bridge-setup
ShowLanguageDialog=auto
; The window has to be closed by the user, who may be doing something in it.
AppMutex=Local\NX Bridge window
CloseApplications=yes
RestartApplications=no
Compression=lzma2
SolidCompression=yes

[Languages]
Name: "en"; MessagesFile: "compiler:Default.isl"
Name: "de"; MessagesFile: "compiler:Languages\German.isl"
Name: "es"; MessagesFile: "compiler:Languages\Spanish.isl"
Name: "fr"; MessagesFile: "compiler:Languages\French.isl"
Name: "it"; MessagesFile: "compiler:Languages\Italian.isl"
Name: "nl"; MessagesFile: "compiler:Languages\Dutch.isl"
Name: "pt"; MessagesFile: "compiler:Languages\BrazilianPortuguese.isl"
Name: "ru"; MessagesFile: "compiler:Languages\Russian.isl"
Name: "ja"; MessagesFile: "compiler:Languages\Japanese.isl"
Name: "ko"; MessagesFile: "compiler:Languages\Korean.isl"
Name: "zhHans"; MessagesFile: "compiler:Languages\ChineseSimplified.isl"
Name: "zhHant"; MessagesFile: "compiler:Languages\ChineseTraditional.isl"

#include Texts

[Tasks]
Name: "winfsp"; Description: "{cm:install_winfsp}"; Check: not HasWinFsp
; Later, the program itself has this setting.
Name: "autostart"; Description: "{cm:autostart}"; Check: not IsUpdate

[Files]
Source: "{#Files}\*"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#WinFsp}"; DestName: "winfsp.msi"; Flags: dontcopy

[Icons]
Name: "{autoprograms}\NX Bridge"; Filename: "{app}\{#Window}"

[Run]
Filename: "{app}\{#Window}"; Description: "{cm:LaunchProgram,NX Bridge}"; Flags: postinstall nowait skipifsilent

[Code]
const
  RunKey = 'Software\Microsoft\Windows\CurrentVersion\Run';
  WM_CLOSE = $0010;

function HasWinFsp: Boolean;
begin
  Result := RegKeyExists(HKLM32, 'SOFTWARE\WinFsp');
end;

function IsUpdate: Boolean;
begin
  Result := RegKeyExists(HKCU,
    'Software\Microsoft\Windows\CurrentVersion\Uninstall\{9C0F0C3B-6C0E-4B55-9E0B-6E7862726467}_is1');
end;

function AutostartCommand: String;
begin
  Result := '"' + ExpandConstant('{app}\{#Tray}') + '"';
end;

{ Ends the program with the drives, wherever it was started from. Returns whether
  it is gone. }
function QuitTray: Boolean;
var
  Tray: HWND;
  I: Integer;
begin
  Tray := FindWindowByClassName('NX Bridge');
  if Tray <> 0 then
    PostMessage(Tray, WM_CLOSE, 0, 0);
  for I := 1 to 100 do begin
    if not CheckForMutexes('Local\NX Bridge') then
      Break;
    Sleep(100);
  end;
  Result := not CheckForMutexes('Local\NX Bridge');
end;

function PrepareToInstall(var NeedsRestart: Boolean): String;
begin
  { If it does not end, Windows is asked to close it, as for any program. }
  if not QuitTray then
    Log('NX Bridge is still running.');
  Result := '';
end;

procedure InstallWinFsp;
var
  Code: Integer;
begin
  ExtractTemporaryFile('winfsp.msi');
  { Without it, the program says what is missing. }
  if not ShellExec('runas', 'msiexec.exe', '/i "' + ExpandConstant('{tmp}\winfsp.msi') + '" /passive /norestart',
    '', SW_SHOWNORMAL, ewWaitUntilTerminated, Code) then
    Log('WinFsp was not installed: ' + SysErrorMessage(Code))
  else
    Log('WinFsp: ' + IntToStr(Code));
end;

procedure CurStepChanged(Step: TSetupStep);
var
  Code: Integer;
begin
  if Step <> ssPostInstall then
    Exit;
  if WizardIsTaskSelected('winfsp') then
    InstallWinFsp;
  if WizardIsTaskSelected('autostart') then
    RegWriteStringValue(HKCU, RunKey, 'NX Bridge', AutostartCommand);
  if not Exec(ExpandConstant('{app}\{#Tray}'), '', '', SW_SHOWNORMAL, ewNoWait, Code) then
    Log('NX Bridge was not started: ' + SysErrorMessage(Code));
end;

procedure CurUninstallStepChanged(Step: TUninstallStep);
var
  Command: String;
begin
  if Step = usUninstall then begin
    if not QuitTray then
      Log('NX Bridge is still running.');
    { Another copy of the program may have it. }
    if RegQueryStringValue(HKCU, RunKey, 'NX Bridge', Command) and (CompareText(Command, AutostartCommand) = 0) then
      RegDeleteValue(HKCU, RunKey, 'NX Bridge');
  end;
  { Neither backups nor WinFsp, which other programs may use, are removed. }
  if (Step = usPostUninstall) and DirExists(ExpandConstant('{localappdata}\NX Bridge')) then
    if SuppressibleMsgBox(CustomMessage('delete_settings'), mbConfirmation, MB_YESNO or MB_DEFBUTTON2, IDNO) = IDYES then
      DelTree(ExpandConstant('{localappdata}\NX Bridge'), True, True, True);
end;
