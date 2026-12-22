; The Windows installer, made with Inno Setup 6.3 or later:
;
;     cargo build --release
;     iscc installer\grab-site.iss
;
; Options: /DVersion=1.2.3, /DShownVersion=TEXT (what to show as the version
; instead, such as the commit it was built from), /DBinDir=DIR (where the
; programs are) and /F"NAME" (the installer's file name).
;
; It installs for the current user only, so it needs no administrator.
; An installer updates the grab-site that an earlier one installed: AppId, by
; which it is found, must never change.
;
; side-*.bmp and corner-*.bmp show the logo of assets\favicon.ico.

#ifndef Version
  #define Version "0.0.0"
#endif
#ifndef ShownVersion
  #define ShownVersion Version
#endif
#ifndef BinDir
  #define BinDir "..\target\release"
#endif
; Without a suffix such as -rc.1, which Windows' version numbers cannot have.
#define NumericVersion Copy(Version, 1, Pos("-", Version + "-") - 1)

[Setup]
AppId={{6B1E3C0A-5C0E-4B7C-9C59-0E9D0B7A7F41}
AppName=grab-site
AppVersion={#ShownVersion}
AppVerName=grab-site {#ShownVersion}
AppPublisher=grab-site
AppPublisherURL=https://github.com/goodvids56/grab-site-rust
AppSupportURL=https://github.com/goodvids56/grab-site-rust/issues
VersionInfoVersion={#NumericVersion}
VersionInfoTextVersion={#ShownVersion}
VersionInfoProductTextVersion={#ShownVersion}
PrivilegesRequired=lowest
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
MinVersion=10.0
DefaultDirName={autopf}\grab-site
; An update goes where the user chose to install it.
UsePreviousAppDir=yes
DisableDirPage=auto
DisableProgramGroupPage=yes
DisableWelcomePage=no
SetupIconFile=..\assets\favicon.ico
UninstallDisplayIcon={app}\grab-site.ico
WizardStyle=modern
WizardImageFile=side-100.bmp,side-200.bmp
WizardSmallImageFile=corner-100.bmp,corner-200.bmp
ChangesEnvironment=yes
; Programs that are running are closed to update them, but a crawl is not
; started again by itself.
CloseApplications=yes
RestartApplications=no
OutputDir=Output
OutputBaseFilename=grab-site-setup
Compression=lzma2
SolidCompression=yes

[Tasks]
Name: "path"; Description: "Add grab-site to PATH, to run it in any terminal"
Name: "desktopicon"; Description: "{cm:CreateDesktopIcon}"; Flags: unchecked

[Dirs]
; Where the shortcuts crawl to. It is kept when grab-site is uninstalled.
Name: "{code:CrawlsDir}"; Flags: uninsneveruninstall

[Files]
Source: "{#BinDir}\grab-site.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#BinDir}\gs-server.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#BinDir}\gs-dump-urls.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#BinDir}\gs-ia-upload.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\assets\favicon.ico"; DestDir: "{app}"; DestName: "grab-site.ico"; Flags: ignoreversion
Source: "..\README.md"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\LICENSE"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\extra_docs\pause_resume_grab_sites.ps1"; DestDir: "{app}"; Flags: ignoreversion

[Icons]
Name: "{autoprograms}\grab-site"; Filename: "{app}\grab-site.exe"; Parameters: "--gui"; WorkingDir: "{code:CrawlsDir}"; IconFilename: "{app}\grab-site.ico"; Comment: "Start and watch crawls from a web page"
Name: "{autodesktop}\grab-site"; Filename: "{app}\grab-site.exe"; Parameters: "--gui"; WorkingDir: "{code:CrawlsDir}"; IconFilename: "{app}\grab-site.ico"; Comment: "Start and watch crawls from a web page"; Tasks: desktopicon

[Run]
Filename: "{app}\grab-site.exe"; Parameters: "--gui"; WorkingDir: "{code:CrawlsDir}"; Description: "{cm:LaunchProgram,grab-site}"; Flags: postinstall nowait skipifsilent

[Code]
{ Not in Documents, which OneDrive may upload. }
function CrawlsDir(Param: String): String;
begin
  Result := GetEnv('USERPROFILE') + '\grab-site';
end;

{ Remove Dir from the ;-separated Path. }
function WithoutDir(Path, Dir: String): String;
var
  I: Integer;
  Part: String;
begin
  Result := '';
  Path := Path + ';';
  I := Pos(';', Path);
  while I > 0 do
  begin
    Part := Copy(Path, 1, I - 1);
    Delete(Path, 1, I);
    if (Part <> '') and (CompareText(RemoveBackslashUnlessRoot(Part), Dir) <> 0) then
    begin
      if Result <> '' then
        Result := Result + ';';
      Result := Result + Part;
    end;
    I := Pos(';', Path);
  end;
end;

procedure SetOnPath(Wanted: Boolean);
var
  Path, NewPath: String;
begin
  if not RegQueryStringValue(HKCU, 'Environment', 'Path', Path) then
  begin
    { Do not replace a Path that is there but cannot be read. }
    if RegValueExists(HKCU, 'Environment', 'Path') then
      exit;
    Path := '';
  end;
  NewPath := WithoutDir(Path, ExpandConstant('{app}'));
  if Wanted then
  begin
    if NewPath <> '' then
      NewPath := NewPath + ';';
    NewPath := NewPath + ExpandConstant('{app}');
  end;
  if NewPath <> Path then
    RegWriteExpandStringValue(HKCU, 'Environment', 'Path', NewPath);
end;

{ The version that this installer will update, or '' if there is none. }
function InstalledVersion: String;
begin
  if not RegQueryStringValue(HKCU, 'Software\Microsoft\Windows\CurrentVersion\Uninstall\' +
      '{#StringChange(SetupSetting("AppId"), "{{", "{")}_is1', 'DisplayVersion', Result) then
    Result := '';
end;

procedure InitializeWizard;
begin
  if InstalledVersion = '' then
    exit;
  WizardForm.WelcomeLabel1.Caption := 'Update grab-site';
  WizardForm.WelcomeLabel2.Caption :=
    'This will update grab-site from ' + InstalledVersion + ' to {#ShownVersion}.' + #13#10#13#10 +
    'Your crawls and settings are kept. If a crawl is running, stop it first, or let Setup close it; ' +
    'grab-site --resume continues it afterwards.' + #13#10#13#10 +
    'Click Next to continue, or Cancel to exit Setup.';
end;

procedure CurStepChanged(CurStep: TSetupStep);
begin
  if CurStep = ssPostInstall then
    SetOnPath(WizardIsTaskSelected('path'));
end;

procedure CurUninstallStepChanged(CurUninstallStep: TUninstallStep);
begin
  if CurUninstallStep = usUninstall then
    SetOnPath(False);
end;
