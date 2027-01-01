; Athanor's setup program: installs for the current user in %LOCALAPPDATA%\Programs\Athanor, with
; no admin prompt. scripts\release.ps1 builds it with
;   iscc /DVersion=0.1.0 /DSource=<folder with the release's files> packaging\windows\athanor.iss
;
; The in-app updater runs it with /VERYSILENT and two parameters of its own:
;   /WAITPID=<id>  waits for that process, the Athanor being updated, to end first
;   /RELAUNCH=1    starts Athanor once the files are in place

#ifndef Version
  #error Pass /DVersion
#endif
#ifndef Source
  #error Pass /DSource
#endif

[Setup]
AppId={{61A0F5D6-7C0B-4B6B-9E58-2B0B5C3D9A74}
AppName=Athanor
AppVersion={#Version}
AppVerName=Athanor {#Version}
AppPublisher=khaodius
AppPublisherURL=https://github.com/khaodius/athanor
AppSupportURL=https://github.com/khaodius/athanor/issues
AppUpdatesURL=https://github.com/khaodius/athanor/releases
DefaultDirName={localappdata}\Programs\Athanor
DisableProgramGroupPage=yes
DisableDirPage=auto
PrivilegesRequired=lowest
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
MinVersion=10.0
OutputDir=..\..\dist
OutputBaseFilename=athanor-{#Version}-x64-setup
SetupIconFile=..\..\assets\icons\athanor.ico
UninstallDisplayIcon={app}\athanor.exe
UninstallDisplayName=Athanor
LicenseFile=..\..\LICENSE
Compression=lzma2/max
SolidCompression=yes
WizardStyle=modern
ChangesEnvironment=yes
SetupMutex=AthanorSetup
; An open Athanor may hold unsaved edits, so it is never closed: its files are moved aside instead.
CloseApplications=no

[Languages]
Name: "english"; MessagesFile: "compiler:Default.isl"

[Tasks]
Name: "desktopicon"; Description: "{cm:CreateDesktopIcon}"; GroupDescription: "{cm:AdditionalIcons}"
Name: "path"; Description: "Add the ath command line to PATH"; GroupDescription: "Command line:"

[Files]
Source: "{#Source}\*"; DestDir: "{app}"; Flags: ignoreversion

[Icons]
Name: "{userprograms}\Athanor"; Filename: "{app}\athanor.exe"
Name: "{userdesktop}\Athanor"; Filename: "{app}\athanor.exe"; Tasks: desktopicon

[Registry]
Root: HKCU; Subkey: "Environment"; ValueType: expandsz; ValueName: "Path"; ValueData: "{code:PathWithApp}"; Tasks: path; Check: not OnPath

[Run]
Filename: "{app}\athanor.exe"; Description: "{cm:LaunchProgram,Athanor}"; Flags: nowait postinstall skipifsilent
Filename: "{app}\athanor.exe"; Flags: nowait; Check: Relaunch

[UninstallDelete]
Type: files; Name: "{app}\*.old"

[Code]
const
  SYNCHRONIZE = $00100000;

function OpenProcess(Access: DWORD; Inherit: BOOL; Id: DWORD): THandle;
  external 'OpenProcess@kernel32.dll stdcall';
function WaitForSingleObject(Handle: THandle; Milliseconds: DWORD): DWORD;
  external 'WaitForSingleObject@kernel32.dll stdcall';
function CloseHandle(Handle: THandle): BOOL;
  external 'CloseHandle@kernel32.dll stdcall';

function Relaunch: Boolean;
begin
  Result := ExpandConstant('{param:RELAUNCH|0}') = '1';
end;

function UserPath: String;
begin
  if not RegQueryStringValue(HKCU, 'Environment', 'Path', Result) then
    Result := '';
end;

function OnPath: Boolean;
begin
  Result := Pos(';' + Lowercase(ExpandConstant('{app}')) + ';', ';' + Lowercase(UserPath) + ';') > 0;
end;

function PathWithApp(Param: String): String;
begin
  Result := UserPath;
  if (Result <> '') and (Result[Length(Result)] <> ';') then
    Result := Result + ';';
  Result := Result + ExpandConstant('{app}');
end;

{ The programs and libraries in the folder being installed over, or those moved aside. }
function Programs(Old: Boolean): TStringList;
var
  Found: TFindRec;
  Ext: String;
begin
  Result := TStringList.Create;
  if FindFirst(ExpandConstant('{app}\*'), Found) then
  try
    repeat
      Ext := Lowercase(ExtractFileExt(Found.Name));
      if Old then
      begin
        if Ext = '.old' then
          Result.Add(ExpandConstant('{app}\') + Found.Name);
      end
      else if ((Ext = '.exe') or (Ext = '.dll')) and (Pos('unins', Lowercase(Found.Name)) <> 1) then
        Result.Add(ExpandConstant('{app}\') + Found.Name);
    until not FindNext(Found);
  finally
    FindClose(Found);
  end;
end;

var
  Moved, Aside: TStringList;

{ A program that runs can be renamed but not overwritten. Every one is moved to <name>.<n>.old,
  which goes at the end, or at the next start of Athanor when it is still running. }
function PrepareToInstall(var NeedsRestart: Boolean): String;
var
  Id, I, N: Integer;
  Process: THandle;
  Files: TStringList;
  Old: String;
begin
  Result := '';
  Id := StrToIntDef(ExpandConstant('{param:WAITPID|0}'), 0);
  if Id <> 0 then
  begin
    Process := OpenProcess(SYNCHRONIZE, False, Id);
    if Process <> 0 then
    begin
      WaitForSingleObject(Process, 60000);
      CloseHandle(Process);
    end;
  end;
  Files := Programs(False);
  for I := 0 to Files.Count - 1 do
  begin
    N := 0;
    repeat
      Old := Files[I] + '.' + IntToStr(N) + '.old';
      DeleteFile(Old);
      N := N + 1;
    until not FileExists(Old);
    if RenameFile(Files[I], Old) then
    begin
      Moved.Add(Files[I]);
      Aside.Add(Old);
    end;
  end;
  Files.Free;
end;

function InitializeSetup: Boolean;
begin
  Moved := TStringList.Create;
  Aside := TStringList.Create;
  Result := True;
end;

{ Files that were not replaced, because the installation stopped, go back. }
procedure DeinitializeSetup;
var
  I: Integer;
begin
  if Moved = nil then
    exit;
  for I := 0 to Moved.Count - 1 do
    if FileExists(Moved[I]) then
      DeleteFile(Aside[I])
    else
      RenameFile(Aside[I], Moved[I]);
end;

{ A library the new version no longer has must not come back: see DeinitializeSetup. }
procedure CurStepChanged(Step: TSetupStep);
var
  I: Integer;
begin
  if Step = ssPostInstall then
  begin
    for I := 0 to Aside.Count - 1 do
      DeleteFile(Aside[I]);
    Moved.Clear;
    Aside.Clear;
  end;
end;

function InitializeUninstall: Boolean;
begin
  Result := True;
  while CheckForMutexes('AthanorRunning') do
    if SuppressibleMsgBox('Athanor is open. Save your work and close it, then try again.',
      mbError, MB_RETRYCANCEL, IDCANCEL) <> IDRETRY then
    begin
      Result := False;
      exit;
    end;
end;

procedure CurUninstallStepChanged(Step: TUninstallStep);
var
  Path, App: String;
  At: Integer;
begin
  if Step <> usPostUninstall then
    exit;
  App := ';' + ExpandConstant('{app}') + ';';
  Path := ';' + UserPath + ';';
  At := Pos(Lowercase(App), Lowercase(Path));
  if At = 0 then
    exit;
  Delete(Path, At, Length(App) - 1);
  Path := Copy(Path, 2, Length(Path) - 2);
  RegWriteExpandStringValue(HKCU, 'Environment', 'Path', Path);
end;
