; Vekktor's Windows installer, built by scripts/bundle-windows.ps1.
;
; It installs vekktor.exe, vktr.exe and vekktord.exe side by side, as Vekktor.app holds all three
; on macOS: the app runs the vktr and vekktord beside it, so a local runner needs nothing else
; installed. Per user, under %LOCALAPPDATA%\Programs, so no administrator is asked for.
;
; The installer is not signed: SmartScreen warns on a downloaded copy until it is.

#ifndef Version
  #error Pass /DVersion=<version>
#endif
#ifndef Release
  #error Pass /DRelease=<dir holding the three .exe files>
#endif
#ifndef Output
  #define Output "dist"
#endif

[Setup]
AppId={{6C1C4E0B-3F2A-4E57-9B7D-5B1F0A6D2E91}
AppName=Vekktor
AppVersion={#Version}
AppVerName=Vekktor {#Version}
AppPublisher=ekkolyth
DefaultDirName={localappdata}\Programs\Vekktor
DefaultGroupName=Vekktor
DisableProgramGroupPage=yes
DisableDirPage=yes
PrivilegesRequired=lowest
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
MinVersion=10.0.17763
OutputDir={#Output}
OutputBaseFilename=Vekktor-{#Version}-x86_64-setup
Compression=lzma2
SolidCompression=yes
WizardStyle=modern
UninstallDisplayIcon={app}\vekktor.exe
; the running app holds vekktor.exe open; the daemon is stopped in PrepareToInstall
CloseApplications=yes
RestartApplications=no

[Files]
Source: "{#Output}\windows-sandbox\*"; DestDir: "{app}\windows-sandbox"; Flags: ignoreversion recursesubdirs
Source: "{#Release}\vekktor.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#Release}\vktr.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#Release}\vekktord.exe"; DestDir: "{app}"; Flags: ignoreversion

[Icons]
Name: "{autoprograms}\Vekktor"; Filename: "{app}\vekktor.exe"
Name: "{autodesktop}\Vekktor"; Filename: "{app}\vekktor.exe"; Tasks: desktopicon

[Tasks]
Name: "desktopicon"; Description: "{cm:CreateDesktopIcon}"; GroupDescription: "{cm:AdditionalIcons}"; Flags: unchecked

[Run]
Filename: "{app}\vekktor.exe"; Description: "{cm:LaunchProgram,Vekktor}"; Flags: nowait postinstall skipifsilent

[UninstallRun]
; the daemon outlives the app; left running, it would hold vekktord.exe and block removal
Filename: "{app}\vktr.exe"; Parameters: "stop"; Flags: runhidden waituntilterminated; RunOnceId: "StopDaemon"

[Code]
// An upgrade replaces vekktord.exe, which the daemon the app started still runs from.
function PrepareToInstall(var NeedsRestart: Boolean): String;
var
  Vktr: String;
  ResultCode: Integer;
begin
  Result := '';
  Vktr := ExpandConstant('{app}\vktr.exe');
  if FileExists(Vktr) then
    Exec(Vktr, 'stop', '', SW_HIDE, ewWaitUntilTerminated, ResultCode);
end;
