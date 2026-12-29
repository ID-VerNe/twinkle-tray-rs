; Inno Setup script for Twinkle Tray RS.
; Built in CI with: ISCC.exe installer\twinkle-tray-rs.iss /DAppVersion=2026.1229.181200 /DWinVersion=2026.1229.1812.0
#ifndef AppVersion
  #define AppVersion "0.0.0"
#endif
; PE version resource needs 4 numeric fields <= 65535 (timestamp version shortened to yyyy.MMdd.HHmm.0).
#ifndef WinVersion
  #define WinVersion "0.0.0.0"
#endif

#define AppName "Twinkle Tray RS"
#define AppDirName "TwinkleTrayRs"
#define AppPublisher "Twinkle Tray RS Contributors"
#define AppExeName "twinkle-tray-rs.exe"
#define MonitorExeName "tt-monitor.exe"

[Setup]
AppId={{D4E91A72-5C83-4F2B-9A14-8B7C6E3D2F51}
AppName={#AppName}
AppVersion={#AppVersion}
AppVerName={#AppName} {#AppVersion}
AppPublisher={#AppPublisher}
DefaultDirName={localappdata}\Programs\{#AppDirName}
DefaultGroupName={#AppName}
DisableProgramGroupPage=yes
DisableDirPage=auto
PrivilegesRequired=lowest
OutputDir=..\dist
OutputBaseFilename=twinkle-tray-rs-{#AppVersion}-setup
Compression=lzma2
SolidCompression=yes
WizardStyle=modern
ArchitecturesAllowed=x64compatible
CloseApplications=yes
RestartApplications=yes
UninstallDisplayName={#AppName}
UninstallDisplayIcon={app}\{#AppExeName}
SetupIconFile=..\assets\app.ico
VersionInfoVersion={#WinVersion}
VersionInfoProductName={#AppName}
VersionInfoDescription={#AppName} installer

[Languages]
Name: "english"; MessagesFile: "compiler:Default.isl"

[Tasks]
Name: "startup"; Description: "Launch {#AppName} at Windows startup"; GroupDescription: "Startup:"; Flags: unchecked
Name: "desktopicon"; Description: "{cm:CreateDesktopIcon}"; GroupDescription: "{cm:AdditionalIcons}"; Flags: unchecked

[Files]
Source: "..\target\release\{#AppExeName}"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\target\release\{#MonitorExeName}"; DestDir: "{app}"; Flags: ignoreversion

[Icons]
Name: "{group}\{#AppName}"; Filename: "{app}\{#AppExeName}"
Name: "{autodesktop}\{#AppName}"; Filename: "{app}\{#AppExeName}"; Tasks: desktopicon

[Registry]
Root: HKCU; Subkey: "Software\Microsoft\Windows\CurrentVersion\Run"; ValueType: string; ValueName: "{#AppName}"; ValueData: """{app}\{#AppExeName}"""; Flags: uninsdeletevalue; Tasks: startup

[Run]
Filename: "{app}\{#AppExeName}"; Parameters: "--first-run"; Description: "{cm:LaunchProgram,{#StringChange(AppName, '&', '&&')}}"; Flags: nowait postinstall skipifsilent
