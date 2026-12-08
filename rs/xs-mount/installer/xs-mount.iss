; The xs-mount installer (backlog-mount.md, APP-3), built with Inno Setup 6:
;
;   iscc /DAppVersion=0.1.0 /DBinDir=..\..\target\release /DWinFspMsi=C:\path\winfsp-2.2.26323.msi xs-mount.iss
;
; It installs WinFsp from its own MSI, unchanged, when WinFsp is not there already; then
; xs-mount.exe, xs-mount-tray.exe and xs-fs.exe; a Start menu entry for the tray app;
; optionally the tray app at login and xs-mount on PATH. Uninstalling removes xs-mount and
; leaves WinFsp, which other programs may use, and the settings, cache and log.

#ifndef AppVersion
  #define AppVersion "0.1.0"
#endif
#ifndef BinDir
  #define BinDir "..\..\target\release"
#endif
#ifndef WinFspMsi
  #error Pass /DWinFspMsi=PATH to the WinFsp MSI
#endif
#ifndef OutputDir
  #define OutputDir "."
#endif

[Setup]
AppId={{6C1F4B0E-7A55-4D7B-9C1E-58A0E2B4D1F3}
AppName=xs-mount
AppVersion={#AppVersion}
AppVerName=xs-mount {#AppVersion}
AppPublisher=xsync
DefaultDirName={autopf}\xs-mount
DefaultGroupName=xs-mount
DisableProgramGroupPage=yes
; WinFsp's MSI installs a driver, so the installer runs elevated.
PrivilegesRequired=admin
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
MinVersion=10.0
OutputDir={#OutputDir}
OutputBaseFilename=xs-mount-setup-{#AppVersion}-x64
Compression=lzma2
SolidCompression=yes
WizardStyle=modern
; The Restart Manager closes a running tray app before its files are replaced.
CloseApplications=yes
RestartApplications=no
ChangesEnvironment=yes
UninstallDisplayIcon={app}\xs-mount-tray.exe
UninstallDisplayName=xs-mount

[Tasks]
Name: "login"; Description: "Start xs-mount when I log in"
Name: "path"; Description: "Add xs-mount to PATH, for the command line"

[Files]
Source: "{#BinDir}\xs-mount.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#BinDir}\xs-mount-tray.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#BinDir}\xs-fs.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#WinFspMsi}"; DestDir: "{tmp}"; DestName: "winfsp.msi"; Flags: dontcopy

[Icons]
Name: "{group}\xs-mount"; Filename: "{app}\xs-mount-tray.exe"; Comment: "Mount drives served by xs"

[Registry]
Root: HKLM; Subkey: "SYSTEM\CurrentControlSet\Control\Session Manager\Environment"; \
  ValueType: expandsz; ValueName: "Path"; ValueData: "{olddata};{app}"; \
  Tasks: path; Check: NeedsPath(ExpandConstant('{app}'))

[Run]
; As the user who started the installer, so the login entry is theirs, not the admin's.
Filename: "{app}\xs-mount.exe"; Parameters: "--start-at-login on"; Tasks: login; \
  Flags: runasoriginaluser runhidden waituntilterminated; StatusMsg: "Setting xs-mount to start at login..."
Filename: "{app}\xs-mount-tray.exe"; Description: "Start xs-mount now"; \
  Flags: postinstall nowait runasoriginaluser skipifsilent

[UninstallRun]
Filename: "{sys}\taskkill.exe"; Parameters: "/f /im xs-mount-tray.exe"; Flags: runhidden; RunOnceId: "StopTray"
Filename: "{app}\xs-mount.exe"; Parameters: "--start-at-login off"; Flags: runhidden; RunOnceId: "LoginOff"

[Code]
function WinFspInstalled: Boolean;
var
  Dir: String;
begin
  Result := RegQueryStringValue(HKLM32, 'SOFTWARE\WinFsp', 'InstallDir', Dir)
    and FileExists(AddBackslash(Dir) + 'bin\winfsp-x64.dll');
end;

// WinFsp goes in first, from its MSI, so a failure stops the install before anything
// of xs-mount's is copied.
function PrepareToInstall(var NeedsRestart: Boolean): String;
var
  Code: Integer;
  Ui: String;
begin
  Result := '';
  if WinFspInstalled then
    Exit;
  if WizardSilent then
    Ui := '/qn'
  else
  begin
    Ui := '/passive';
    WizardForm.PreparingLabel.Caption := 'Installing WinFsp...';
  end;
  ExtractTemporaryFile('winfsp.msi');
  if not Exec(ExpandConstant('{sys}\msiexec.exe'),
      '/i "' + ExpandConstant('{tmp}\winfsp.msi') + '" ' + Ui + ' /norestart',
      '', SW_SHOW, ewWaitUntilTerminated, Code) then
    Result := 'Could not start the WinFsp installer: ' + SysErrorMessage(Code)
  else if Code = 3010 then
    NeedsRestart := True
  else if Code <> 0 then
    Result := 'WinFsp did not install (msiexec exit code ' + IntToStr(Code) + '). ' +
      'Install it from https://winfsp.dev/rel/ and run this installer again.';
end;

function NeedsPath(Dir: String): Boolean;
var
  Path: String;
begin
  if not RegQueryStringValue(HKLM, 'SYSTEM\CurrentControlSet\Control\Session Manager\Environment', 'Path', Path) then
  begin
    Result := True;
    Exit;
  end;
  Result := Pos(';' + Uppercase(Dir) + ';', ';' + Uppercase(Path) + ';') = 0;
end;

procedure RemoveFromPath(Dir: String);
var
  Path: String;
  At: Integer;
begin
  if not RegQueryStringValue(HKLM, 'SYSTEM\CurrentControlSet\Control\Session Manager\Environment', 'Path', Path) then
    Exit;
  Path := ';' + Path + ';';
  At := Pos(';' + Uppercase(Dir) + ';', Uppercase(Path));
  if At = 0 then
    Exit;
  Delete(Path, At, Length(Dir) + 1);
  Path := Copy(Path, 2, Length(Path) - 2);
  RegWriteExpandStringValue(HKLM, 'SYSTEM\CurrentControlSet\Control\Session Manager\Environment', 'Path', Path);
end;

procedure CurUninstallStepChanged(CurUninstallStep: TUninstallStep);
begin
  if CurUninstallStep = usPostUninstall then
    RemoveFromPath(ExpandConstant('{app}'));
end;
