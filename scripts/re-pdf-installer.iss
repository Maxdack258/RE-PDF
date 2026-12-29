; Inno Setup installer script for RE PDF (Windows x64)
; Build release first:
;   cargo build --release --workspace
;   Copy vendor\pdfium\pdfium.dll target\release\pdfium.dll
; Then compile with Inno Setup Compiler (ISCC):
;   iscc scripts\re-pdf-installer.iss

#define MyAppName "RE PDF"
#define MyAppVersion "1.0.0"
#define MyAppPublisher "RE PDF Contributors"
#define MyAppURL "https://github.com/Maxdack258/RE-PDF"
#define MyAppExeName "re-pdf.exe"

[Setup]
AppId={{8C34B692-9A51-4B61-A53E-91F5A2161E24}
AppName={#MyAppName}
AppVersion={#MyAppVersion}
AppPublisher={#MyAppPublisher}
AppPublisherURL={#MyAppURL}
DefaultDirName={autopf}\{#MyAppName}
DefaultGroupName={#MyAppName}
OutputDir=..\target\installer
OutputBaseFilename=RE-PDF-Setup-{#MyAppVersion}-x64
SetupIconFile=..\assets\re-pdf.ico
Compression=lzma2/ultra64
SolidCompression=yes
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
ChangesAssociations=yes
LicenseFile=..\LICENSE-MIT
PrivilegesRequiredOverridesAllowed=dialog

[Languages]
Name: "english"; MessagesFile: "compiler:Default.isl"

[Tasks]
Name: "desktopicon"; Description: "Create a &desktop shortcut"; GroupDescription: "Additional icons:"; Flags: unchecked
Name: "associatepdf"; Description: "Register RE PDF as a handler for .pdf files (Open With)"; GroupDescription: "File associations:"

[Files]
Source: "..\target\release\re-pdf.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\target\release\repdf-cli.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\target\release\pdfium.dll"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\LICENSE-MIT"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\LICENSE-APACHE"; DestDir: "{app}"; Flags: ignoreversion

[Icons]
Name: "{group}\{#MyAppName}"; Filename: "{app}\{#MyAppExeName}"
Name: "{autodesktop}\{#MyAppName}"; Filename: "{app}\{#MyAppExeName}"; Tasks: desktopicon

[Registry]
; Optional Open With / .pdf ProgID registration (user-selectable during install)
Root: HKA; Subkey: "Software\Classes\.pdf\OpenWithProgids"; ValueType: string; ValueName: "REPDF.Document"; ValueData: ""; Flags: uninsdeletevalue; Tasks: associatepdf
Root: HKA; Subkey: "Software\Classes\REPDF.Document"; ValueType: string; ValueName: ""; ValueData: "PDF Document"; Flags: uninsdeletekey; Tasks: associatepdf
Root: HKA; Subkey: "Software\Classes\REPDF.Document\DefaultIcon"; ValueType: string; ValueName: ""; ValueData: "{app}\{#MyAppExeName},0"; Tasks: associatepdf
Root: HKA; Subkey: "Software\Classes\REPDF.Document\shell\open\command"; ValueType: string; ValueName: ""; ValueData: """{app}\{#MyAppExeName}"" ""%1"""; Tasks: associatepdf

[Run]
Filename: "{app}\{#MyAppExeName}"; Description: "Launch {#MyAppName}"; Flags: nowait postinstall skipifsilent
