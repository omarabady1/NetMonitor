; NetMonitor Windows Installer Script (Inno Setup 6)
; Builds an unsigned per-machine x64 installer that installs the elevated
; NetMonitor Windows Service, WinDivert driver files, nmctl CLI, and native
; Slint desktop UI.

#ifndef AppVersion
  #define AppVersion "0.2.0"
#endif

#define AppName "NetMonitor"
#define AppPublisher "Omar Abady"
#define AppExeName "netmonitor.exe"
#define ServiceExeName "netmonitor-service.exe"

[Setup]
AppId={{8E2D7A4F-6F3E-4C4B-9D8A-4B8F7A61C9E2}
AppName={#AppName}
AppVersion={#AppVersion}
AppVerName={#AppName} {#AppVersion}
AppPublisher={#AppPublisher}
DefaultDirName={autopf}\{#AppName}
DefaultGroupName={#AppName}
AllowNoIcons=yes
LicenseFile=..\LICENSE
OutputDir=..\dist
OutputBaseFilename=NetMonitor-Setup-{#AppVersion}-x64
SetupIconFile=..\crates\ui\assets\icon.ico
UninstallDisplayIcon={app}\{#AppExeName}
Compression=lzma2/ultra64
SolidCompression=yes
WizardStyle=modern
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
PrivilegesRequired=admin
UsedUserAreasWarning=no
CloseApplications=force
RestartApplications=no
MinVersion=10.0.17763

[Languages]
Name: "english"; MessagesFile: "compiler:Default.isl"

[Tasks]
Name: "desktopicon"; Description: "{cm:CreateDesktopIcon}"; GroupDescription: "{cm:AdditionalIcons}"; Flags: unchecked
Name: "autostart"; Description: "Launch NetMonitor minimized in the system tray at Windows sign-in"; GroupDescription: "Startup options:"

[Files]
Source: "..\target\release\netmonitor.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\target\release\netmonitor-service.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\target\release\nmctl.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\third_party\windivert\WinDivert.dll"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\third_party\windivert\WinDivert64.sys"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\LICENSE"; DestDir: "{app}"; DestName: "LICENSE.txt"; Flags: ignoreversion
Source: "..\third_party\windivert\LICENSE"; DestDir: "{app}"; DestName: "WinDivert-LICENSE.txt"; Flags: ignoreversion

[Icons]
Name: "{group}\{#AppName}"; Filename: "{app}\{#AppExeName}"
Name: "{group}\Uninstall {#AppName}"; Filename: "{uninstallexe}"
Name: "{autodesktop}\{#AppName}"; Filename: "{app}\{#AppExeName}"; Tasks: desktopicon

[Registry]
Root: HKCU; Subkey: "Software\Microsoft\Windows\CurrentVersion\Run"; ValueType: string; ValueName: "{#AppName}"; ValueData: """{app}\{#AppExeName}"" --minimized"; Flags: uninsdeletevalue; Tasks: autostart

[Run]
Filename: "{app}\{#ServiceExeName}"; Parameters: "install"; StatusMsg: "Installing and starting NetMonitor background service..."; Flags: runhidden waituntilterminated
Filename: "{app}\{#AppExeName}"; Description: "{cm:LaunchProgram,{#StringChange(AppName, '&', '&&')}}"; Flags: nowait postinstall skipifsilent runasoriginaluser

[UninstallRun]
Filename: "taskkill.exe"; Parameters: "/F /IM {#AppExeName}"; Flags: runhidden waituntilterminated; RunOnceId: "KillNetMonitorUi"
Filename: "{app}\{#ServiceExeName}"; Parameters: "uninstall"; StatusMsg: "Stopping and removing NetMonitor background service..."; Flags: runhidden waituntilterminated; RunOnceId: "UninstallNetMonitorService"

[Code]
function PrepareToInstall(var NeedsRestart: Boolean): String;
var
  ResultCode: Integer;
begin
  Result := '';
  // Stop any running UI or previous NetMonitor service (including dev installs)
  // so binaries and WinDivert64.sys can be replaced cleanly without a reboot.
  Exec('taskkill.exe', '/F /IM netmonitor.exe', '', SW_HIDE, ewWaitUntilTerminated, ResultCode);
  Exec('sc.exe', 'stop NetMonitor', '', SW_HIDE, ewWaitUntilTerminated, ResultCode);
  Sleep(500);
  Exec('sc.exe', 'delete NetMonitor', '', SW_HIDE, ewWaitUntilTerminated, ResultCode);
  Sleep(300);
end;
