; Hermes-RS Windows Installer (Inno Setup 6)
; Builds: hermes-rs-<AppVersion>-x64-setup.exe
; Default: Per-user installation (no Admin/UAC required), with optional all-users override.

#ifndef AppVersion
  #define AppVersion "1.0.6"
#endif

[Setup]
AppId={{8F6E3D2A-9B4C-4F1E-A7C2-5E9D4B1F3A08}
AppName=Hermes-RS
AppVersion={#AppVersion}
AppPublisher=NousResearch / Hermes-RS Contributors
AppPublisherURL=https://github.com/vanohendrawan43-stack/hermes-rs
AppSupportURL=https://github.com/vanohendrawan43-stack/hermes-rs/issues
DefaultDirName={autopf}\Hermes-RS
DefaultGroupName=Hermes-RS
AllowNoIcons=yes
PrivilegesRequired=lowest
PrivilegesRequiredOverridesAllowed=dialog
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
Compression=lzma2/ultra64
SolidCompression=yes
WizardStyle=modern
ChangesEnvironment=yes
OutputDir=..\..\target\installers
OutputBaseFilename=hermes-rs-{#AppVersion}-x64-setup

[Languages]
Name: "english"; MessagesFile: "compiler:Default.isl"

[Tasks]
Name: "addpath"; Description: "Add Hermes-RS to PATH (recommended)"; GroupDescription: "Environment:"
Name: "installservice"; Description: "Install Background Service (On Logon, no UAC)"; GroupDescription: "Background Daemon:"; Flags: unchecked
Name: "desktopicon"; Description: "Create a desktop shortcut for Hermes TUI"; GroupDescription: "Additional icons:"; Flags: unchecked

[Files]
Source: "..\..\target\release\hermes.exe"; DestDir: "{app}\bin"; Flags: ignoreversion
Source: "..\..\target\release\hermes-acp.exe"; DestDir: "{app}\bin"; Flags: ignoreversion
Source: "..\..\target\release\hermes-batch.exe"; DestDir: "{app}\bin"; Flags: ignoreversion
Source: "..\..\target\release\hermes-compress.exe"; DestDir: "{app}\bin"; Flags: ignoreversion
Source: "..\deb\config.yaml.example"; DestDir: "{app}\examples"; Flags: ignoreversion

[Icons]
Name: "{group}\Hermes TUI"; Filename: "{app}\bin\hermes.exe"; Parameters: "--tui"; WorkingDir: "{userdocs}"
Name: "{group}\Hermes Web Dashboard"; Filename: "http://127.0.0.1:8642/dashboard"
Name: "{group}\Uninstall Hermes-RS"; Filename: "{uninstallexe}"
Name: "{autodesktop}\Hermes TUI"; Filename: "{app}\bin\hermes.exe"; Parameters: "--tui"; WorkingDir: "{userdocs}"; Tasks: desktopicon

[Run]
Filename: "{app}\bin\hermes.exe"; Parameters: "service install"; Flags: runhidden waituntilterminated; Tasks: installservice

[UninstallRun]
Filename: "{app}\bin\hermes.exe"; Parameters: "service stop"; Flags: runhidden waituntilterminated; RunOnceId: "HermesStopService"
Filename: "{app}\bin\hermes.exe"; Parameters: "service uninstall"; Flags: runhidden waituntilterminated; RunOnceId: "HermesUninstallService"

[Code]
const
  UserEnvKey = 'Environment';
  SystemEnvKey = 'SYSTEM\CurrentControlSet\Control\Session Manager\Environment';

function EnvRootKey: Integer;
begin
  if IsAdminInstallMode then
    Result := HKEY_LOCAL_MACHINE
  else
    Result := HKEY_CURRENT_USER;
end;

function EnvSubKey: String;
begin
  if IsAdminInstallMode then
    Result := SystemEnvKey
  else
    Result := UserEnvKey;
end;

procedure AddToPath(const BinDir: String);
var
  Paths: String;
begin
  if not RegQueryStringValue(EnvRootKey, EnvSubKey, 'Path', Paths) then
    Paths := '';
  if Pos(';' + Uppercase(BinDir) + ';', ';' + Uppercase(Paths) + ';') = 0 then
  begin
    if (Length(Paths) > 0) and (Paths[Length(Paths)] <> ';') then
      Paths := Paths + ';';
    Paths := Paths + BinDir;
    RegWriteExpandStringValue(EnvRootKey, EnvSubKey, 'Path', Paths);
  end;
end;

procedure RemoveFromPath(const BinDir: String);
var
  Paths, UpperPaths, UpperTarget, NewPaths: String;
  P: Integer;
begin
  if not RegQueryStringValue(EnvRootKey, EnvSubKey, 'Path', Paths) then
    Exit;
  UpperPaths := ';' + Uppercase(Paths) + ';';
  UpperTarget := ';' + Uppercase(BinDir) + ';';
  P := Pos(UpperTarget, UpperPaths);
  if P > 0 then
  begin
    NewPaths := Copy(Paths, 1, P - 1) + Copy(Paths, P + Length(BinDir) + 1, MaxInt);
    if (Length(NewPaths) > 0) and (NewPaths[1] = ';') then
      Delete(NewPaths, 1, 1);
    if (Length(NewPaths) > 0) and (NewPaths[Length(NewPaths)] = ';') then
      Delete(NewPaths, Length(NewPaths), 1);
    RegWriteExpandStringValue(EnvRootKey, EnvSubKey, 'Path', NewPaths);
  end;
end;

procedure CurStepChanged(CurStep: TSetupStep);
begin
  if (CurStep = ssPostInstall) and WizardIsTaskSelected('addpath') then
    AddToPath(ExpandConstant('{app}\bin'));
end;

procedure CurUninstallStepChanged(CurUninstallStep: TUninstallStep);
begin
  if CurUninstallStep = usPostUninstall then
    RemoveFromPath(ExpandConstant('{app}\bin'));
end;
