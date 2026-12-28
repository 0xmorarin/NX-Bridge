; Installs NX Bridge for the current user, without administrator rights.
;
; ISCC needs Version, Files (the folder with the finished package), WinFsp (its
; installer) and Texts (what installer_texts.py wrote).
;
; Exit codes in addition to those of Inno Setup, if everything else is installed:
; 101: WinFsp is missing, as administrator rights were not granted
; 102: WinFsp is missing, as its installer failed
;
; With SimulateWinFsp, which is only for tests, /WINFSPCODE= takes the place of the
; result of its installer.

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
; PrepareToInstall ends the program with the drives. Nothing else is closed.
CloseApplications=no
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
  Link = $400; { FILE_ATTRIBUTE_REPARSE_POINT }
  Folder = $10; { FILE_ATTRIBUTE_DIRECTORY }

  { Results of the installer of WinFsp. }
  Succeeded = 0;
  Refused = 1223;
  Cancelled = 1602;
  RestartStarted = 1641;
  RestartNeeded = 3010;

  { What the program keeps in its folder. Nothing else there is ever deleted. }
  SettingsFiles = 'activity|backup-folder|identity.crt|identity.key|language|status';
  SettingsFolders = 'addresses|automatic|consoles|letters|names';

var
  WinFspExitCode: Integer;
  WinFspNeedsRestart: Boolean;

function HasWinFsp: Boolean;
begin
  Result := RegKeyExists(HKLM32, 'SOFTWARE\WinFsp');
#ifdef SimulateWinFsp
  Result := False;
#endif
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

{ Whether a program can be replaced. Windows refuses to open those that run,
  also for another user, for writing. }
function IsFree(Name: String): Boolean;
var
  Stream: TFileStream;
begin
  Result := True;
  Name := ExpandConstant('{app}\') + Name;
  if not FileExists(Name) then
    Exit;
  try
    Stream := TFileStream.Create(Name, fmOpenReadWrite or fmShareExclusive);
    Stream.Free;
  except
    Log(GetExceptionMessage);
    Result := False;
  end;
end;

function IsAllFree: Boolean;
begin
  Result := not CheckForMutexes('Local\NX Bridge') and IsFree('{#Tray}') and IsFree('{#Window}') and
    IsFree('nxbridge.exe');
end;

{ Asks the program with the drives to end, wherever it was started from. Returns
  whether nothing of NX Bridge runs any more. Nothing is ended by force. }
function QuitAll: Boolean;
var
  Tray: HWND;
  I: Integer;
begin
  Tray := FindWindowByClassName('NX Bridge');
  if Tray <> 0 then
    PostMessage(Tray, WM_CLOSE, 0, 0);
  { Virus scanners may also have the files open for a moment. }
  for I := 1 to 100 do begin
    Result := IsAllFree;
    if Result then
      Exit;
    Sleep(100);
  end;
end;

function PrepareToInstall(var NeedsRestart: Boolean): String;
begin
  Result := '';
  if not QuitAll then
    Result := CustomMessage('still_running');
end;

{ Returns the error or the exit code of the installer of WinFsp. }
function RunWinFsp: Integer;
begin
#ifdef SimulateWinFsp
  Result := StrToInt(ExpandConstant('{param:winfspcode|0}'));
#else
  ExtractTemporaryFile('winfsp.msi');
  { Gives the error in Result if it does not start. }
  ShellExec('runas', 'msiexec.exe', '/i "' + ExpandConstant('{tmp}\winfsp.msi') + '" /passive /norestart', '',
    SW_SHOWNORMAL, ewWaitUntilTerminated, Result);
#endif
  Log('WinFsp: ' + IntToStr(Result));
end;

procedure InstallWinFsp;
var
  Code: Integer;
  Why: String;
begin
  repeat
    Code := RunWinFsp;
    WinFspNeedsRestart := (Code = RestartNeeded) or (Code = RestartStarted);
    if WinFspNeedsRestart or HasWinFsp then begin
      WinFspExitCode := 0;
      Exit;
    end;
    if (Code = Refused) or (Code = Cancelled) then begin
      WinFspExitCode := 101;
      Why := CustomMessage('winfsp_refused');
    end else begin
      WinFspExitCode := 102;
      Why := FmtMessage(CustomMessage('winfsp_failed'), [IntToStr(Code)]);
    end;
    Log(Why);
  until SuppressibleMsgBox(Why + #13#10#13#10 + CustomMessage('winfsp_missing'), mbError, MB_RETRYCANCEL,
    IDCANCEL) <> IDRETRY;
end;

function GetCustomSetupExitCode: Integer;
begin
  Result := WinFspExitCode;
end;

function NeedRestart: Boolean;
begin
  Result := WinFspNeedsRestart;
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

procedure CurPageChanged(Page: Integer);
begin
  { Also if the user chose not to install it. }
  if (Page = wpFinished) and not HasWinFsp and not WinFspNeedsRestart then begin
    WizardForm.FinishedLabel.Caption := WizardForm.FinishedLabel.Caption + #13#10#13#10 +
      CustomMessage('winfsp_missing');
    Log('WinFsp is missing.');
  end;
end;

function AttributesOf(Path: String): Integer;
var
  Found: TFindRec;
begin
  Result := 0;
  if FindFirst(Path, Found) then begin
    Result := Found.Attributes;
    FindClose(Found);
  end;
end;

function IsRealFolder(Path: String): Boolean;
begin
  Result := (AttributesOf(Path) and (Folder or Link)) = Folder;
end;

{ Whether it is the fingerprint of a console, which all notes about one have as
  their name, or left by an interrupted change. }
function IsNote(Name: String): Boolean;
var
  I: Integer;
begin
  if (Length(Name) = 10) and (Pos('.tmp', Name) = 1) then begin
    Result := True;
    Exit;
  end;
  Result := Length(Name) = 64;
  for I := 1 to Length(Name) do
    if Pos(Name[I], '0123456789abcdef') = 0 then
      Result := False;
end;

procedure DeleteNotes(Path: String);
var
  Found: TFindRec;
begin
  if not FindFirst(Path + '\*', Found) then
    Exit;
  try
    repeat
      if IsNote(Found.Name) and ((Found.Attributes and (Folder or Link)) = 0) then
        DeleteFile(Path + '\' + Found.Name);
    until not FindNext(Found);
  finally
    FindClose(Found);
  end;
end;

{ Deletes what the program has written there, but nothing behind links and
  nothing else, for example backups that the user keeps there. }
procedure DeleteSettings;
var
  Root, Path: String;
  Names: TStringList;
  I: Integer;
begin
  Root := ExpandConstant('{localappdata}\NX Bridge');
  if not IsRealFolder(Root) then
    Exit;
  Names := TStringList.Create;
  try
    Names.Delimiter := '|';
    Names.DelimitedText := SettingsFolders;
    for I := 0 to Names.Count - 1 do begin
      Path := Root + '\' + Names[I];
      if IsRealFolder(Path) then begin
        DeleteNotes(Path);
        { Fails if something else is left. }
        RemoveDir(Path);
      end;
    end;
    Names.DelimitedText := SettingsFiles;
    for I := 0 to Names.Count - 1 do
      if (AttributesOf(Root + '\' + Names[I]) and (Folder or Link)) = 0 then
        DeleteFile(Root + '\' + Names[I]);
  finally
    Names.Free;
  end;
  DeleteNotes(Root);
  RemoveDir(Root);
end;

procedure CurUninstallStepChanged(Step: TUninstallStep);
var
  Command: String;
  Answer: Integer;
begin
  if Step = usUninstall then begin
    if not QuitAll then begin
      Log('NX Bridge is still running.');
      SuppressibleMsgBox(CustomMessage('still_running'), mbError, MB_OK, IDOK);
      { Ends before anything is removed. }
      Abort;
    end;
    { Another copy of the program may have it. }
    if RegQueryStringValue(HKCU, RunKey, 'NX Bridge', Command) and (CompareText(Command, AutostartCommand) = 0) then
      RegDeleteValue(HKCU, RunKey, 'NX Bridge');
  end;
  { Neither backups nor WinFsp, which other programs may use, are removed. }
  if (Step = usPostUninstall) and DirExists(ExpandConstant('{localappdata}\NX Bridge')) then begin
    { Without questions, they stay unless /DELETESETTINGS=yes is given. }
    Answer := IDNO;
    if ExpandConstant('{param:deletesettings|no}') = 'yes' then
      Answer := IDYES;
    if SuppressibleMsgBox(CustomMessage('delete_settings'), mbConfirmation, MB_YESNO or MB_DEFBUTTON2,
      Answer) = IDYES then
      DeleteSettings;
  end;
end;
