; GitHedgehog Windows Installer (Inno Setup)
; Installs per-user by default (no UAC required, registers in Windows Installed Apps),
; creates Start Menu / optional Desktop shortcuts, and registers the githedgehog:// URL scheme.

#ifndef MyAppVersion
  #define MyAppVersion "0.2.0"
#endif
#ifndef MyAppTag
  #define MyAppTag "v0.2.0"
#endif
#ifndef MyAppNumericVersion
  #define MyAppNumericVersion "0.2.0.0"
#endif

[Setup]
AppId={{7B6F5C41-3C2A-4D7E-A893-1F4D8C6B2E90}
AppName=GitHedgehog
AppVersion={#MyAppVersion}
AppVerName=GitHedgehog {#MyAppTag}
VersionInfoVersion={#MyAppNumericVersion}
VersionInfoTextVersion={#MyAppVersion}
VersionInfoProductName=GitHedgehog
VersionInfoProductVersion={#MyAppNumericVersion}
VersionInfoProductTextVersion={#MyAppVersion}
AppPublisher=GitHedgehog Contributors
AppPublisherURL=https://github.com/jsk41755/GitHedgehog
AppSupportURL=https://github.com/jsk41755/GitHedgehog/issues
AppUpdatesURL=https://github.com/jsk41755/GitHedgehog/releases
DefaultDirName={autopf}\GitHedgehog
DefaultGroupName=GitHedgehog
DisableProgramGroupPage=yes
LicenseFile=..\..\..\LICENSE
PrivilegesRequired=lowest
PrivilegesRequiredOverridesAllowed=dialog
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
OutputDir=..\..\..\dist
OutputBaseFilename=GitHedgehog-{#MyAppTag}-windows-x86_64-setup
SetupIconFile=..\..\..\assets\icons\app-icon.ico
UninstallDisplayIcon={app}\git-hedgehog.exe
UninstallDisplayName=GitHedgehog
Compression=lzma2/max
SolidCompression=yes
WizardStyle=modern
CloseApplications=yes
RestartApplications=no
#ifdef UseSignTool
SignTool=signtool
SignedUninstaller=yes
#endif

[Languages]
Name: "english"; MessagesFile: "compiler:Default.isl"
Name: "korean"; MessagesFile: "compiler:Languages\Korean.isl"

[Tasks]
Name: "desktopicon"; Description: "{cm:CreateDesktopIcon}"; GroupDescription: "{cm:AdditionalIcons}"; Flags: unchecked

[Files]
Source: "..\..\..\target\release\git-hedgehog.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\..\..\LICENSE"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\..\..\NOTICE"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\..\..\PRIVACY.md"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\..\..\dist\THIRD-PARTY-LICENSES.txt"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\..\..\dist\README.md"; DestDir: "{app}"; Flags: ignoreversion

[Icons]
Name: "{autoprograms}\GitHedgehog"; Filename: "{app}\git-hedgehog.exe"
Name: "{autodesktop}\GitHedgehog"; Filename: "{app}\git-hedgehog.exe"; Tasks: desktopicon

[Registry]
Root: HKA; Subkey: "Software\Classes\githedgehog"; ValueType: string; ValueName: ""; ValueData: "URL:GitHedgehog Protocol"; Flags: uninsdeletekey
Root: HKA; Subkey: "Software\Classes\githedgehog"; ValueType: string; ValueName: "URL Protocol"; ValueData: ""
Root: HKA; Subkey: "Software\Classes\githedgehog\DefaultIcon"; ValueType: string; ValueName: ""; ValueData: """{app}\git-hedgehog.exe"",0"
Root: HKA; Subkey: "Software\Classes\githedgehog\shell\open\command"; ValueType: string; ValueName: ""; ValueData: """{app}\git-hedgehog.exe"" ""%1"""

[Run]
Filename: "{app}\git-hedgehog.exe"; Description: "{cm:LaunchProgram,GitHedgehog}"; Flags: nowait postinstall skipifsilent
