; Inno Setup script for NasDedup (Windows, for one user, no administrator), as rusty-backup's is.
;
; Build:
;   iscc /DMyAppVersion=2026-12-24-12-00 /DSourceDir=path\to\build installer\nasdedup.iss
; /DArm64 makes it refuse any other Windows.

#ifndef MyAppVersion
  #define MyAppVersion "0.0.0-dev"
#endif
#ifndef SourceDir
  #define SourceDir "..\target\release"
#endif

#define MyAppName "NasDedup"
#define MyAppURL "https://github.com/danifunker/NasDedup-rs"
#define MyAppExeName "nasdedup-app.exe"
#define MyCliExeName "nasdedup.exe"

[Setup]
; Never change this: an update is known by it.
AppId={{5D0B7A62-3C1E-4B0F-9E6A-71C2D4F8A913}
AppName={#MyAppName}
AppVersion={#MyAppVersion}
AppPublisherURL={#MyAppURL}
AppUpdatesURL={#MyAppURL}/releases
PrivilegesRequired=lowest
DefaultDirName={localappdata}\Programs\NasDedup
DisableProgramGroupPage=yes
DefaultGroupName={#MyAppName}
UninstallDisplayIcon={app}\{#MyAppExeName}
SetupIconFile=..\crates\nasdedup-win32\assets\app.ico
Compression=lzma2
SolidCompression=yes
WizardStyle=modern
ChangesEnvironment=yes
; The app and the program in the background have their files open.
CloseApplications=force
RestartApplications=no
#ifdef Arm64
ArchitecturesAllowed=arm64
#endif

[Languages]
Name: "english"; MessagesFile: "compiler:Default.isl"

[Tasks]
Name: "desktopicon"; Description: "Create a &desktop shortcut"; Flags: unchecked
Name: "addtopath"; Description: "Add the &command-line tool (nasdedup) to PATH"; Flags: unchecked

[Files]
; Beside each other: each starts the other where it is the right one.
Source: "{#SourceDir}\{#MyAppExeName}"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#SourceDir}\{#MyCliExeName}"; DestDir: "{app}"; Flags: ignoreversion

[Icons]
Name: "{autoprograms}\{#MyAppName}"; Filename: "{app}\{#MyAppExeName}"
Name: "{autodesktop}\{#MyAppName}"; Filename: "{app}\{#MyAppExeName}"; Tasks: desktopicon

[Registry]
Root: HKCU; Subkey: "Environment"; ValueType: expandsz; ValueName: "Path"; ValueData: "{olddata};{app}"; Tasks: addtopath; Check: NotOnPath(ExpandConstant('{app}'))

[Run]
; Goes on after an update; ends at once when the user has not turned it on.
Filename: "{app}\{#MyAppExeName}"; Parameters: "--background"; Flags: nowait
Filename: "{app}\{#MyAppExeName}"; Description: "Start {#MyAppName}"; Flags: nowait postinstall skipifsilent

[UninstallRun]
Filename: "{app}\{#MyCliExeName}"; Parameters: "background off"; Flags: runhidden; RunOnceId: "BackgroundOff"

[Code]
function NotOnPath(Folder: string): Boolean;
var
  Path: string;
begin
  if not RegQueryStringValue(HKCU, 'Environment', 'Path', Path) then
    Path := '';
  Result := Pos(';' + Uppercase(Folder) + ';', ';' + Uppercase(Path) + ';') = 0;
end;

procedure CurUninstallStepChanged(Step: TUninstallStep);
var
  Path, Mine: string;
  At: Integer;
begin
  if Step <> usPostUninstall then
    exit;
  if RegQueryStringValue(HKCU, 'Environment', 'Path', Path) then
  begin
    Mine := ';' + ExpandConstant('{app}');
    At := Pos(Uppercase(Mine) + ';', Uppercase(Path) + ';');
    if At > 0 then
    begin
      Delete(Path, At, Length(Mine));
      RegWriteExpandStringValue(HKCU, 'Environment', 'Path', Path);
    end;
  end;
end;
