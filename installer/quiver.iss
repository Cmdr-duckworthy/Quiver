; Inno Setup script for Quiver. The release workflow builds it with:
;   iscc /DAppVersion=x.y.z installer\quiver.iss

#ifndef AppVersion
  #define AppVersion "0.0.0"
#endif

[Setup]
AppId={{8783527C-2DC8-40A2-9FDE-81996AD381A6}
AppName=Quiver
AppVersion={#AppVersion}
AppVerName=Quiver {#AppVersion}
AppPublisher=Cmdr-duckworthy
AppPublisherURL=https://github.com/Cmdr-duckworthy/Quiver
AppSupportURL=https://github.com/Cmdr-duckworthy/Quiver/issues
AppUpdatesURL=https://github.com/Cmdr-duckworthy/Quiver/releases
; Installs for the current user by default, so updates never need an admin prompt.
DefaultDirName={autopf}\Quiver
PrivilegesRequired=lowest
PrivilegesRequiredOverridesAllowed=dialog
DisableProgramGroupPage=yes
UsePreviousAppDir=yes
OutputDir=..\dist
OutputBaseFilename=QuiverSetup
SetupIconFile=..\assets\quiver.ico
UninstallDisplayIcon={app}\Quiver.exe
UninstallDisplayName=Quiver
Compression=lzma2/max
SolidCompression=yes
WizardStyle=modern
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
CloseApplications=force
RestartApplications=no

[Tasks]
Name: "desktopicon"; Description: "Create a desktop shortcut"; Flags: unchecked
Name: "contextmenu"; Description: "Add ""Open in Quiver"" to the folder right-click menu"

[Files]
Source: "..\target\release\quiver.exe"; DestDir: "{app}"; DestName: "Quiver.exe"; Flags: ignoreversion

[Icons]
Name: "{autoprograms}\Quiver"; Filename: "{app}\Quiver.exe"
Name: "{autodesktop}\Quiver"; Filename: "{app}\Quiver.exe"; Tasks: desktopicon

[Registry]
Root: HKA; Subkey: "Software\Classes\Directory\shell\Quiver"; ValueType: string; ValueName: ""; ValueData: "Open in Quiver"; Flags: uninsdeletekey; Tasks: contextmenu
Root: HKA; Subkey: "Software\Classes\Directory\shell\Quiver"; ValueType: string; ValueName: "Icon"; ValueData: "{app}\Quiver.exe"; Tasks: contextmenu
Root: HKA; Subkey: "Software\Classes\Directory\shell\Quiver\command"; ValueType: string; ValueName: ""; ValueData: """{app}\Quiver.exe"" ""%1"""; Tasks: contextmenu
Root: HKA; Subkey: "Software\Classes\Directory\Background\shell\Quiver"; ValueType: string; ValueName: ""; ValueData: "Open in Quiver"; Flags: uninsdeletekey; Tasks: contextmenu
Root: HKA; Subkey: "Software\Classes\Directory\Background\shell\Quiver"; ValueType: string; ValueName: "Icon"; ValueData: "{app}\Quiver.exe"; Tasks: contextmenu
Root: HKA; Subkey: "Software\Classes\Directory\Background\shell\Quiver\command"; ValueType: string; ValueName: ""; ValueData: """{app}\Quiver.exe"" ""%V"""; Tasks: contextmenu
Root: HKA; Subkey: "Software\Classes\Drive\shell\Quiver"; ValueType: string; ValueName: ""; ValueData: "Open in Quiver"; Flags: uninsdeletekey; Tasks: contextmenu
Root: HKA; Subkey: "Software\Classes\Drive\shell\Quiver"; ValueType: string; ValueName: "Icon"; ValueData: "{app}\Quiver.exe"; Tasks: contextmenu
Root: HKA; Subkey: "Software\Classes\Drive\shell\Quiver\command"; ValueType: string; ValueName: ""; ValueData: """{app}\Quiver.exe"" ""%1"""; Tasks: contextmenu

[Run]
Filename: "{app}\Quiver.exe"; Description: "Open Quiver"; Flags: nowait postinstall skipifsilent
; After a silent auto-update, start Quiver again.
Filename: "{app}\Quiver.exe"; Flags: nowait; Check: WizardSilent
