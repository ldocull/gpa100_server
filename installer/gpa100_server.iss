; Windows installer for GPA100 Server (Inno Setup 6.3 or later, 7.x included).
;
; The release workflow builds it. To build it by hand on Windows:
;   cargo build --release
;   put Hamlib's w64 zip contents in build\hamlib (so build\hamlib\bin\rigctld.exe exists)
;   download https://aka.ms/vc14/vc_redist.x64.exe to build\vc_redist.x64.exe
;   iscc /DAppVersion=1.0.5 /DHamlibVersion=4.7.2 installer\gpa100_server.iss
;
; What it does, and why:
; - Asks for admin once (UAC) and installs to Program Files, where normal
;   users can't change the program. The app itself always runs as the normal
;   user (its manifest says asInvoker) and keeps its settings in %APPDATA%.
; - Installs the Visual C++ runtime only if it is missing. The app links the
;   runtime statically, so this is a safety net.
; - Puts a private copy of the latest Hamlib in {app}\hamlib. The app uses it
;   when its rigctld path is left as "rigctld". It never touches another
;   Hamlib that is already installed, or WSJT-X's copy.
; - Optionally opens Windows Firewall for rigctld on private networks only,
;   for apps on other PCs in the shack. Not needed on a single PC.
; - Closes a running GPA100 Server (and its rigctld) before it upgrades.

#ifndef AppVersion
  #define AppVersion "0.0.0"
#endif
#ifndef HamlibVersion
  #define HamlibVersion "(bundled)"
#endif
#ifndef BuildDir
  #define BuildDir "..\build"
#endif

#define AppName "GPA100 Server"
#define AppExe "gpa100_server.exe"
#define FirewallRule "GPA100 Server - rigctld"

[Setup]
; Never change AppId: upgrades and the uninstaller find the install by it.
AppId={{977FE8C7-D9D9-4F8E-8C80-3A51D171F494}
AppName={#AppName}
AppVersion={#AppVersion}
AppVerName={#AppName} {#AppVersion}
AppPublisher=WR9R
AppPublisherURL=https://github.com/ldocull/gpa100_server
AppSupportURL=https://github.com/ldocull/gpa100_server/issues
AppUpdatesURL=https://github.com/ldocull/gpa100_server/releases
VersionInfoVersion={#AppVersion}
DefaultDirName={autopf}\{#AppName}
DefaultGroupName={#AppName}
DisableProgramGroupPage=yes
DisableDirPage=auto
SetupIconFile=..\wr9r.ico
UninstallDisplayIcon={app}\{#AppExe}
UninstallDisplayName={#AppName}
PrivilegesRequired=admin
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
MinVersion=10.0
CloseApplications=force
RestartApplications=no
Compression=lzma2/max
SolidCompression=yes
WizardStyle=modern
OutputDir=..\dist
OutputBaseFilename=gpa100_server-setup-x86_64

[Tasks]
Name: hamlib; Description: "Install Hamlib {#HamlibVersion} for GPA100 Server (recommended)"; GroupDescription: "Hamlib:"
Name: hamlib\firewall; Description: "Let other computers on my home network use rigctld (Windows Firewall, private networks only)"; GroupDescription: "Hamlib:"; Flags: unchecked
Name: desktopicon; Description: "{cm:CreateDesktopIcon}"; GroupDescription: "{cm:AdditionalIcons}"

[InstallDelete]
; Replace the bundled Hamlib cleanly on every install (and drop it if unticked).
Type: filesandordirs; Name: "{app}\hamlib"

[Files]
Source: "..\target\release\{#AppExe}"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\README.md"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\LICENSE"; DestDir: "{app}"; DestName: "LICENSE.txt"; Flags: ignoreversion
Source: "{#BuildDir}\hamlib\*"; DestDir: "{app}\hamlib"; Flags: ignoreversion recursesubdirs createallsubdirs; Tasks: hamlib
Source: "{#BuildDir}\vc_redist.x64.exe"; DestDir: "{tmp}"; Flags: deleteafterinstall; Check: VCRedistNeeded

[Icons]
Name: "{autoprograms}\{#AppName}"; Filename: "{app}\{#AppExe}"
Name: "{autodesktop}\{#AppName}"; Filename: "{app}\{#AppExe}"; Tasks: desktopicon

[Run]
Filename: "{tmp}\vc_redist.x64.exe"; Parameters: "/install /quiet /norestart"; StatusMsg: "Installing the Microsoft Visual C++ runtime..."; Check: VCRedistNeeded; Flags: waituntilterminated
; Remove any older copy of the rule first, so reinstalling never stacks duplicates.
Filename: "{sys}\netsh.exe"; Parameters: "advfirewall firewall delete rule name=""{#FirewallRule}"""; Flags: runhidden waituntilterminated
Filename: "{sys}\netsh.exe"; Parameters: "advfirewall firewall add rule name=""{#FirewallRule}"" dir=in action=allow program=""{app}\hamlib\bin\rigctld.exe"" profile=private remoteip=localsubnet enable=yes"; StatusMsg: "Configuring Windows Firewall..."; Tasks: hamlib\firewall; Flags: runhidden waituntilterminated
; Start the app as the signed-in user, never elevated, so its settings are theirs.
Filename: "{app}\{#AppExe}"; Description: "{cm:LaunchProgram,{#AppName}}"; Flags: nowait postinstall skipifsilent runasoriginaluser

[UninstallRun]
Filename: "{sys}\WindowsPowerShell\v1.0\powershell.exe"; Parameters: "-NoProfile -NonInteractive -Command ""Get-Process gpa100_server,rigctld -ErrorAction SilentlyContinue | Where-Object {{ $_.Path -like '{app}\*' }} | Stop-Process -Force"""; Flags: runhidden; RunOnceId: "StopApp"
Filename: "{sys}\netsh.exe"; Parameters: "advfirewall firewall delete rule name=""{#FirewallRule}"""; Flags: runhidden; RunOnceId: "DelFirewall"

[Code]
// The Visual C++ 2015-2022 (v14) x64 runtime records itself here.
function VCRedistNeeded: Boolean;
var
  Installed: Cardinal;
begin
  Result := not (RegQueryDWordValue(HKLM64, 'SOFTWARE\Microsoft\VisualStudio\14.0\VC\Runtimes\x64',
    'Installed', Installed) and (Installed = 1));
end;

// Stop a rigctld that GPA100 Server started from {app}\hamlib, so its files can
// be replaced. (Restart Manager usually does this; this covers the rest.)
// Only that copy is stopped: a rigctld from another Hamlib install keeps running.
function PrepareToInstall(var NeedsRestart: Boolean): String;
var
  ResultCode: Integer;
begin
  Exec(ExpandConstant('{sys}\WindowsPowerShell\v1.0\powershell.exe'),
    '-NoProfile -NonInteractive -Command "Get-Process rigctld -ErrorAction SilentlyContinue | ' +
    'Where-Object { $_.Path -like ''' + ExpandConstant('{app}') + '\hamlib\*'' } | Stop-Process -Force"',
    '', SW_HIDE, ewWaitUntilTerminated, ResultCode);
  Result := '';
end;
