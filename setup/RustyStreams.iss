#ifndef AppVersion
  #define AppVersion "1.0.11"
#endif

#ifndef BuildRoot
  #define BuildRoot "..\target\release"
#endif

#ifndef ArtifactsDir
  #define ArtifactsDir "..\artifacts"
#endif

#define AppName "RustyStreams"
#define AppExeName "rustystreams.exe"

[Setup]
AppId={{9B7477C6-8E3D-4EA7-A128-EB249D052C6C}
AppName={#AppName}
AppVersion={#AppVersion}
AppPublisher=RustyStreams
AppPublisherURL=https://github.com/HANDOFLORDD/rustystreams
AppSupportURL=https://github.com/HANDOFLORDD/rustystreams/issues
DefaultDirName={localappdata}\Programs\RustyStreams
DefaultGroupName=RustyStreams
DisableProgramGroupPage=yes
PrivilegesRequired=lowest
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
; Older clients launch Setup before their shutdown has completed. Restart Manager
; still requests a graceful close first; force is the fallback for a stuck client.
CloseApplications=force
Compression=lzma2/max
SolidCompression=yes
WizardStyle=modern
OutputDir={#ArtifactsDir}
OutputBaseFilename=RustyStreamsSetup-v{#AppVersion}-x64
SetupIconFile=..\app\assets\app.ico
UninstallDisplayIcon={app}\{#AppExeName}
UninstallDisplayName={#AppName}
VersionInfoVersion={#AppVersion}
VersionInfoProductName={#AppName}
VersionInfoProductVersion={#AppVersion}

[Tasks]
Name: "desktopicon"; Description: "Create a &desktop shortcut"; GroupDescription: "Additional shortcuts:"; Flags: unchecked
Name: "startup"; Description: "Start RustyStreams when I sign in"; GroupDescription: "Startup:"; Flags: unchecked
Name: "magnet"; Description: "Open magnet links with RustyStreams"; GroupDescription: "Link handling:"; Flags: unchecked

[Files]
Source: "{#BuildRoot}\{#AppExeName}"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#BuildRoot}\libmpv-2.dll"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#BuildRoot}\msvc-runtime\*.dll"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#BuildRoot}\licenses\mpv\LICENSE.GPL"; DestDir: "{app}\licenses\mpv"; Flags: ignoreversion
Source: "{#BuildRoot}\licenses\mpv\LICENSE.LGPL"; DestDir: "{app}\licenses\mpv"; Flags: ignoreversion

; AppUserModelID must match SetCurrentProcessExplicitAppUserModelID in the app so
; Windows resolves the friendly name and icon shown in the media overlay / taskbar.
[Icons]
Name: "{group}\RustyStreams"; Filename: "{app}\{#AppExeName}"; WorkingDir: "{app}"; AppUserModelID: "com.rustystreams.desktop"
Name: "{autodesktop}\RustyStreams"; Filename: "{app}\{#AppExeName}"; WorkingDir: "{app}"; Tasks: desktopicon; AppUserModelID: "com.rustystreams.desktop"
Name: "{userstartup}\RustyStreams"; Filename: "{app}\{#AppExeName}"; Parameters: "--start-hidden"; WorkingDir: "{app}"; Tasks: startup; AppUserModelID: "com.rustystreams.desktop"

[Registry]
Root: HKCU; Subkey: "Software\Classes\stremio"; ValueType: string; ValueData: "URL:RustyStreams Protocol"
Root: HKCU; Subkey: "Software\Classes\stremio"; ValueType: string; ValueName: "URL Protocol"; ValueData: ""
Root: HKCU; Subkey: "Software\Classes\stremio\DefaultIcon"; ValueType: string; ValueData: "{app}\{#AppExeName},0"
Root: HKCU; Subkey: "Software\Classes\stremio\shell\open\command"; ValueType: string; ValueData: """{app}\{#AppExeName}"" ""%1"""
Root: HKCU; Subkey: "Software\Classes\magnet"; ValueType: string; ValueData: "URL:Magnet Protocol"; Tasks: magnet
Root: HKCU; Subkey: "Software\Classes\magnet"; ValueType: string; ValueName: "URL Protocol"; ValueData: ""; Tasks: magnet
Root: HKCU; Subkey: "Software\Classes\magnet\DefaultIcon"; ValueType: string; ValueData: "{app}\{#AppExeName},0"; Tasks: magnet
Root: HKCU; Subkey: "Software\Classes\magnet\shell\open\command"; ValueType: string; ValueData: """{app}\{#AppExeName}"" ""%1"""; Tasks: magnet

[UninstallDelete]
; Clean up any staged self-updater files left behind in the install folder.
Type: files; Name: "{app}\{#AppExeName}.old"
Type: files; Name: "{app}\libmpv-2.dll.old"
Type: filesandordirs; Name: "{app}\.rustystreams-update"

[Run]
Filename: "{app}\{#AppExeName}"; Description: "Launch RustyStreams"; WorkingDir: "{app}"; Flags: nowait postinstall skipifsilent
Filename: "{app}\{#AppExeName}"; WorkingDir: "{app}"; Flags: nowait; Check: ShouldRelaunchAfterSilentUpdate

[Code]
function ShouldRelaunchAfterSilentUpdate(): Boolean;
begin
  Result := WizardSilent and (ExpandConstant('{param:RELAUNCH|0}') = '1');
end;

function FileInUse(Path: String): Boolean;
var
  F: TFileStream;
begin
  Result := False;
  if not FileExists(Path) then
    Exit;
  try
    F := TFileStream.Create(Path, fmOpenReadWrite);
    F.Free;
  except
    Result := True;
  end;
end;

function InitializeUninstall(): Boolean;
begin
  Result := True;
  while Result and FileInUse(ExpandConstant('{app}\{#AppExeName}')) do
    Result := SuppressibleMsgBox(
      'RustyStreams is currently running. Close it (including any tray icon), then retry.',
      mbError, MB_RETRYCANCEL, IDCANCEL) = IDRETRY;
end;

procedure RemoveProtocolIfOwned(Subkey: String);
var
  Cmd: String;
begin
  if RegQueryStringValue(HKCU, Subkey + '\shell\open\command', '', Cmd)
    and (Pos(Lowercase(ExpandConstant('{app}\{#AppExeName}')), Lowercase(Cmd)) > 0) then
    RegDeleteKeyIncludingSubkeys(HKCU, Subkey);
end;

procedure CurUninstallStepChanged(CurUninstallStep: TUninstallStep);
begin
  if CurUninstallStep = usPostUninstall then
  begin
    RemoveProtocolIfOwned('Software\Classes\stremio');
    RemoveProtocolIfOwned('Software\Classes\magnet');
  end;
end;
