#ifndef MyAppTag
  #define MyAppTag "v0.5.0"
#endif
#ifndef MyAppVersion
  #define MyAppVersion "0.5.0"
#endif
#ifndef StageDir
  #define StageDir "..\..\dist\tinbox-v0.5.0-x86_64-pc-windows-msvc"
#endif
#ifndef OutDir
  #define OutDir "..\..\dist"
#endif

[Setup]
AppId={{8D6B4F9A-3C2E-4E71-A8C1-9F2B5D7E4A10}
AppName=Tinbox
AppVersion={#MyAppVersion}
AppPublisher=jaon13
AppPublisherURL=https://jaon13.github.io/tinbox/
AppSupportURL=https://github.com/jaon13/tinbox/issues
AppUpdatesURL=https://github.com/jaon13/tinbox/releases
DefaultDirName={autopf}\Tinbox
DefaultGroupName=Tinbox
PrivilegesRequired=lowest
PrivilegesRequiredOverridesAllowed=dialog
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
ChangesEnvironment=yes
Compression=lzma2/ultra64
SolidCompression=yes
WizardStyle=modern
LicenseFile={#StageDir}\LICENSE-MIT
OutputDir={#OutDir}
OutputBaseFilename=tinbox-{#MyAppTag}-x86_64-pc-windows-msvc-setup
#ifdef IconFile
SetupIconFile={#IconFile}
#endif
UninstallDisplayIcon={app}\tinbox-ui.exe

[Languages]
Name: "english"; MessagesFile: "compiler:Default.isl"
#ifdef HasKorean
Name: "korean"; MessagesFile: "compiler:Languages\Korean.isl"
#endif
#ifdef HasJapanese
Name: "japanese"; MessagesFile: "compiler:Languages\Japanese.isl"
#endif
#ifdef HasSpanish
Name: "spanish"; MessagesFile: "compiler:Languages\Spanish.isl"
#endif

[Tasks]
Name: "addtopath"; Description: "Add tinbox CLI to PATH"; GroupDescription: "Additional options:"
Name: "desktopicon"; Description: "{cm:CreateDesktopIcon}"; GroupDescription: "{cm:AdditionalIcons}"; Flags: unchecked

[Files]
Source: "{#StageDir}\*"; DestDir: "{app}"; Flags: ignoreversion recursesubdirs createallsubdirs

[Icons]
Name: "{autoprograms}\Tinbox"; Filename: "{app}\tinbox-ui.exe"
Name: "{autodesktop}\Tinbox"; Filename: "{app}\tinbox-ui.exe"; Tasks: desktopicon

[Run]
Filename: "{app}\tinbox-ui.exe"; Description: "{cm:LaunchProgram,Tinbox}"; Flags: nowait postinstall skipifsilent

[Code]
function EnvRootKey: Integer;
begin
  if IsAdminInstallMode then
    Result := HKLM
  else
    Result := HKCU;
end;

function EnvSubKey: string;
begin
  if IsAdminInstallMode then
    Result := 'SYSTEM\CurrentControlSet\Control\Session Manager\Environment'
  else
    Result := 'Environment';
end;

function NormalizeDir(const S: string): string;
begin
  Result := Trim(S);
  while (Length(Result) > 3) and (Result[Length(Result)] = '\') do
    Delete(Result, Length(Result), 1);
end;

function PathContainsDir(const Paths, Dir: string): Boolean;
var
  NormDir, Entry, Rest: string;
  P: Integer;
begin
  Result := False;
  NormDir := Uppercase(NormalizeDir(Dir));
  Rest := Paths;
  while Length(Rest) > 0 do
  begin
    P := Pos(';', Rest);
    if P > 0 then
    begin
      Entry := Copy(Rest, 1, P - 1);
      Delete(Rest, 1, P);
    end
    else
    begin
      Entry := Rest;
      Rest := '';
    end;
    if Uppercase(NormalizeDir(Entry)) = NormDir then
    begin
      Result := True;
      Exit;
    end;
  end;
end;

procedure AddAppToPath(const Dir: string);
var
  Paths: string;
begin
  if not RegQueryStringValue(EnvRootKey, EnvSubKey, 'Path', Paths) then
    Paths := '';
  if PathContainsDir(Paths, Dir) then
    Exit;
  Paths := Trim(Paths);
  while (Length(Paths) > 0) and (Paths[Length(Paths)] = ';') do
    Delete(Paths, Length(Paths), 1);
  if Length(Paths) > 0 then
    Paths := Paths + ';' + Dir
  else
    Paths := Dir;
  RegWriteExpandStringValue(EnvRootKey, EnvSubKey, 'Path', Paths);
end;

procedure RemoveAppFromPath(const Dir: string);
var
  Paths, NormDir, Entry, Rest, Updated: string;
  P: Integer;
begin
  if not RegQueryStringValue(EnvRootKey, EnvSubKey, 'Path', Paths) then
    Exit;
  NormDir := Uppercase(NormalizeDir(Dir));
  Rest := Paths;
  Updated := '';
  while Length(Rest) > 0 do
  begin
    P := Pos(';', Rest);
    if P > 0 then
    begin
      Entry := Copy(Rest, 1, P - 1);
      Delete(Rest, 1, P);
    end
    else
    begin
      Entry := Rest;
      Rest := '';
    end;
    if (Length(Trim(Entry)) > 0) and (Uppercase(NormalizeDir(Entry)) <> NormDir) then
    begin
      if Length(Updated) > 0 then
        Updated := Updated + ';' + Entry
      else
        Updated := Entry;
    end;
  end;
  if Updated <> Paths then
    RegWriteExpandStringValue(EnvRootKey, EnvSubKey, 'Path', Updated);
end;

procedure CurStepChanged(CurStep: TSetupStep);
begin
  if (CurStep = ssPostInstall) and WizardIsTaskSelected('addtopath') then
    AddAppToPath(ExpandConstant('{app}'));
end;

procedure CurUninstallStepChanged(CurUninstallStep: TUninstallStep);
begin
  if CurUninstallStep = usPostUninstall then
    RemoveAppFromPath(ExpandConstant('{app}'));
end;
