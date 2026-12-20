; Compile through scripts/package-windows.ps1. No installed scripting runtime.
#ifndef Stage
  #error Stage must point to the validated package staging directory.
#endif
#ifndef LegacyDaemonHash
  ; Locally audited ARM64 0.1.0 (8159b8f), 2026-11-11. Unknown builds are refused.
  #define LegacyDaemonHash "33ae437d11031c0aa31916ebc0c2677c43c608a025af837b0d86093ccfe2d82b"
  #define LegacyCtlHash "ecbf41414156cae094a79c76f02dc7da4804ff90d31c5b55247132c6f94e36c1"
#endif
#ifdef Fixture
  #define ProductId "Winiri.Setup.Test." + FixtureId
  #define MenuGroup "Winiri Setup Test " + FixtureId
  ; Fixture per-user "uninstallers" finish at once; a refusing one should fail the test quickly.
  #define PerUserUninstallWaitMs "10000"
#else
  #define ProductId "Winiri.Native"
  #define MenuGroup "Winiri"
  #define PerUserUninstallWaitMs "60000"
#endif

[Setup]
AppId={#ProductId}
AppName=Winiri
AppVersion={#ProductVersion}
AppVerName=Winiri {#ProductVersion}
AppPublisher=Winiri contributors
AppPublisherURL=https://github.com/SINGH-RAJVEER/winiri
AppSupportURL=https://github.com/SINGH-RAJVEER/winiri/issues
AppUpdatesURL=https://github.com/SINGH-RAJVEER/winiri/releases
SetupIconFile=..\resources\winiri.ico
VersionInfoVersion={#ProductVersion}
; Per-machine (#2): a uiAccess winiri.exe only starts from a secure location such as
; Program Files, so Winiri is always installed for all users, with one UAC prompt here.
PrivilegesRequired=admin
; Autostart stays per user (HKCU Run, which Winiri Settings toggles) and the old
; %USERPROFILE%\.local\bin and per-user installations are migrated for the installing account.
UsedUserAreasWarning=no
#if PackageArch == "arm64"
ArchitecturesAllowed=arm64
ArchitecturesInstallIn64BitMode=arm64
#else
ArchitecturesAllowed=x64compatible and not arm64
ArchitecturesInstallIn64BitMode=x64compatible
#endif
#ifdef Fixture
DefaultDirName={#FixtureRoot}\Programs\Winiri
#else
DefaultDirName={autopf}\Winiri
#endif
#ifdef UiAccess
DisableDirPage=yes
#endif
DefaultGroupName={#MenuGroup}
DisableProgramGroupPage=yes
DisableWelcomePage=no
AllowNoIcons=no
UsePreviousAppDir=yes
UsePreviousGroup=no
UninstallFilesDir={app}\.setup
UninstallDisplayName=Winiri
UninstallDisplayIcon={app}\winiri-settings.exe
Uninstallable=yes
CreateUninstallRegKey=yes
CloseApplications=no
RestartApplications=no
ChangesEnvironment=yes
SetupLogging=yes
WizardStyle=modern dynamic
OutputDir={#Stage}
OutputBaseFilename={#OutputBase}
Compression=lzma2
SolidCompression=yes
#ifdef Signed
; package-windows.ps1 -Sign defines the "winiri" sign tool (scripts/sign-windows.ps1) on the
; compiler command line; the setup program and its uninstaller are both signed with it.
SignTool=winiri
SignedUninstaller=yes
#endif

[Types]
Name: "full"; Description: "Winiri and winiri-shell (window manager, status bar, panels and notifications)"
Name: "wm"; Description: "Winiri only (window manager)"

[Components]
Name: "winiri"; Description: "Winiri window manager, CLI and Settings"; Types: full wm; Flags: fixed
Name: "shell"; Description: "winiri-shell: a status bar with volume, network, Bluetooth, battery and media panels and notification pop-ups, replacing the Windows taskbar UI"; Types: full

[Files]
; Payload removal is hash-checked by CurUninstallStepChanged. Modified files survive.
Source: "{#Stage}\payload\winiri.exe"; DestDir: "{app}"; Flags: ignoreversion uninsneveruninstall
Source: "{#Stage}\payload\winiri-ctl.exe"; DestDir: "{app}"; Flags: ignoreversion uninsneveruninstall
Source: "{#Stage}\payload\winiri-elevated.exe"; DestDir: "{app}"; Flags: ignoreversion uninsneveruninstall
Source: "{#Stage}\payload\winiri-settings.exe"; DestDir: "{app}"; Flags: ignoreversion uninsneveruninstall
Source: "{#Stage}\payload\winiri-shell.exe"; DestDir: "{app}"; Components: shell; Flags: ignoreversion uninsneveruninstall
Source: "{#Stage}\payload\README.md"; DestDir: "{app}"; Flags: ignoreversion uninsneveruninstall
Source: "{#Stage}\payload\LICENSE"; DestDir: "{app}"; Flags: ignoreversion uninsneveruninstall
Source: "{#Stage}\payload\THIRD-PARTY-NOTICES"; DestDir: "{app}"; Flags: ignoreversion uninsneveruninstall
Source: "{#Stage}\payload\WINDOWS-SETUP.md"; DestDir: "{app}"; Flags: ignoreversion uninsneveruninstall
Source: "{#Stage}\payload\examples\default_config.kdl"; DestDir: "{app}\examples"; Flags: ignoreversion uninsneveruninstall
Source: "{#Stage}\package.ini"; DestDir: "{app}\.setup"; DestName: "installed.ini"; Flags: ignoreversion
Source: "{#Stage}\package.json"; DestDir: "{app}\.setup"; Flags: ignoreversion
Source: "{#Stage}\package.ini"; Flags: dontcopy

[Icons]
Name: "{group}\Winiri"; Filename: "{app}\winiri.exe"; WorkingDir: "{app}"; Comment: "Start the Winiri window manager"; Flags: uninsneveruninstall
Name: "{group}\Winiri Settings"; Filename: "{app}\winiri-settings.exe"; WorkingDir: "{app}"; Comment: "Configure Winiri without starting window management"; Flags: uninsneveruninstall

[Code]
type
  TRegistration = record
    Exists: Boolean;
    Kind: LongWord;
    Value: String;
  end;

var
  RecoveryDir, Receipt, PackageIni: String;
  { A per-user installation (0.1.0 and earlier) that this setup replaces. }
  Migrating: Boolean;
  PerUserDir, PerUserUninstaller: String;
  PathBefore, PathAfter, RunBefore, RunAfter: TRegistration;
  FirstPathBefore, FirstPathInstalled: TRegistration;
  PathOwned, PathChanged, RunChanged, Prepared, Completed: Boolean;
  { Set when the shell is deselected over an installed, verified-owned winiri-shell.exe. }
  ShellRemoveHash: String;
  RemovedDaemon, RemovedCtl: Boolean;

function RegOpenKeyExW(hKey: LongWord; SubKey: String; Options, Access: LongWord;
  var NewKey: LongWord): LongInt;
  external 'RegOpenKeyExW@advapi32.dll stdcall';
function RegQueryValueExW(hKey: LongWord; ValueName: String; Reserved: LongWord;
  var ValueType: LongWord; Data: LongWord; var DataSize: LongWord): LongInt;
  external 'RegQueryValueExW@advapi32.dll stdcall';
function RegCloseKey(hKey: LongWord): LongInt;
  external 'RegCloseKey@advapi32.dll stdcall';
function ExpandEnvironmentStringsW(Source, Dest: String; Size: LongWord): LongWord;
  external 'ExpandEnvironmentStringsW@kernel32.dll stdcall';

function ExpandEnvironment(const Value: String): String;
var Count: LongWord;
begin
  SetLength(Result, 32768);
  Count := ExpandEnvironmentStringsW(Value, Result, 32768);
  if (Count = 0) or (Count > 32768) then RaiseException('Cannot resolve an environment path.');
  SetLength(Result, Count - 1);
end;

{ The CLI directory goes on the system PATH (HKLM): Winiri is installed for every user. }
function EnvironmentKey: String;
begin
#ifdef Fixture
  Result := 'Software\Winiri\InstallerFixtures\{#FixtureId}\Environment';
#else
  Result := 'SYSTEM\CurrentControlSet\Control\Session Manager\Environment';
#endif
end;

function UninstallKey: String;
begin
  Result := 'Software\Microsoft\Windows\CurrentVersion\Uninstall\{#ProductId}_is1';
end;

function RunKey: String;
begin
#ifdef Fixture
  Result := 'Software\Winiri\InstallerFixtures\{#FixtureId}\Run';
#else
  Result := 'Software\Microsoft\Windows\CurrentVersion\Run';
#endif
end;

function LegacyDir: String;
begin
#ifdef Fixture
  Result := '{#FixtureLegacy}';
#else
  Result := ExpandConstant('{%USERPROFILE}\.local\bin');
#endif
end;

function RecoveryRoot: String;
begin
#ifdef Fixture
  Result := '{#FixtureRoot}\recovery';
#else
  Result := ExpandConstant('{commonappdata}\Winiri\setup-recovery');
#endif
end;

function SamePath(A, B: String): Boolean;
begin
  Result := CompareText(RemoveBackslashUnlessRoot(ExpandFileName(A)),
    RemoveBackslashUnlessRoot(ExpandFileName(B))) = 0;
end;

function HexText(const Value: String): String;
var I: Integer;
begin
  Result := '';
  for I := 1 to Length(Value) do Result := Result + Format('%.4x', [Ord(Value[I])]);
end;

function UnhexText(const Value: String): String;
var I: Integer;
begin
  if Length(Value) mod 4 <> 0 then RaiseException('Invalid recovery registration text.');
  Result := '';
  I := 1;
  while I <= Length(Value) do begin
    Result := Result + Chr(StrToInt('$' + Copy(Value, I, 4)));
    I := I + 4;
  end;
end;

procedure ReadRegistration(const Root: Integer; const KeyName, ValueName: String; var Value: TRegistration);
var Key, Size: LongWord;
begin
  Value.Exists := RegValueExists(Root, KeyName, ValueName);
  Value.Kind := 1;
  Value.Value := '';
  if not Value.Exists then Exit;
  if RegOpenKeyExW(Root, KeyName, 0, $101, Key) <> 0 then
    RaiseException('Cannot read registration: ' + KeyName);
  try
    Size := 0;
    if RegQueryValueExW(Key, ValueName, 0, Value.Kind, 0, Size) <> 0 then
      RaiseException('Cannot determine registration type: ' + ValueName);
  finally
    RegCloseKey(Key);
  end;
  if (Value.Kind <> 1) and (Value.Kind <> 2) then
    RaiseException('Refusing to modify a non-string registration: ' + ValueName);
  if not RegQueryStringValue(Root, KeyName, ValueName, Value.Value) then
    RaiseException('Cannot read registration value: ' + ValueName);
end;

procedure WriteRegistration(const Root: Integer; const KeyName, ValueName: String; const Value: TRegistration);
var OK: Boolean;
begin
  if not Value.Exists then begin
    if RegValueExists(Root, KeyName, ValueName) then
      if not RegDeleteValue(Root, KeyName, ValueName) then RaiseException('Cannot remove registration: ' + ValueName);
    Exit;
  end;
  if Value.Kind = 2 then OK := RegWriteExpandStringValue(Root, KeyName, ValueName, Value.Value)
  else OK := RegWriteStringValue(Root, KeyName, ValueName, Value.Value);
  if not OK then RaiseException('Cannot write registration: ' + ValueName);
end;

function SameRegistration(const A, B: TRegistration): Boolean;
begin
  Result := (A.Exists = B.Exists) and (A.Kind = B.Kind) and (A.Value = B.Value);
end;

procedure WriteIni(const Section, Name, Value, FileName: String);
begin
  if not SetIniString(Section, Name, Value, FileName) then
    RaiseException('Cannot persist the installation/recovery receipt: ' + FileName);
end;

procedure BackupUninstallRegistration(const FileName: String);
var Names: TArrayOfString; I, J: Integer; KeyName, Section, Bytes: String;
  Key, Kind, Size: LongWord; Data: AnsiString;
begin
  KeyName := UninstallKey;
  WriteIni('key', 'name.utf16hex', HexText(KeyName), FileName);
  WriteIni('key', 'existed', IntToStr(Ord(RegKeyExists(HKLM, KeyName))), FileName);
  if not RegKeyExists(HKLM, KeyName) then Exit;
  if not RegGetValueNames(HKLM, KeyName, Names) then RaiseException('Cannot inventory the existing Installed Apps registration.');
  if RegOpenKeyExW(HKLM, KeyName, 0, $101, Key) <> 0 then RaiseException('Cannot open the existing Installed Apps registration.');
  try
    WriteIni('key', 'count', IntToStr(GetArrayLength(Names)), FileName);
    for I := 0 to GetArrayLength(Names) - 1 do begin
      Size := 0;
      if RegQueryValueExW(Key, Names[I], 0, Kind, 0, Size) <> 0 then RaiseException('Cannot read the existing registration type.');
      if not RegQueryBinaryValue(HKLM, KeyName, Names[I], Data) then RaiseException('Cannot back up the existing registration bytes.');
      Bytes := '';
      for J := 1 to Length(Data) do Bytes := Bytes + Lowercase(Format('%.2x', [Ord(Data[J])]));
      Section := 'value' + IntToStr(I);
      WriteIni(Section, 'name.utf16hex', HexText(Names[I]), FileName);
      WriteIni(Section, 'kind', IntToStr(Kind), FileName);
      WriteIni(Section, 'bytes.hex', Bytes, FileName);
    end;
  finally
    RegCloseKey(Key);
  end;
end;

procedure SaveRegistration(const Prefix: String; const Value: TRegistration; const FileName: String);
begin
  WriteIni('registry', Prefix + '.exists', IntToStr(Ord(Value.Exists)), FileName);
  WriteIni('registry', Prefix + '.kind', IntToStr(Value.Kind), FileName);
  WriteIni('registry', Prefix + '.utf16hex', HexText(Value.Value), FileName);
end;

procedure LoadRegistration(const Prefix, FileName: String; var Value: TRegistration);
begin
  Value.Exists := GetIniInt('registry', Prefix + '.exists', 0, 0, 1, FileName) = 1;
  Value.Kind := GetIniInt('registry', Prefix + '.kind', 1, 1, 2, FileName);
  Value.Value := UnhexText(GetIniString('registry', Prefix + '.utf16hex', '', FileName));
end;

const
  PayloadCount = 10;

function PayloadName(I: Integer): String;
begin
  case I of
    0: Result := 'winiri.exe';
    1: Result := 'winiri-ctl.exe';
    2: Result := 'winiri-settings.exe';
    3: Result := 'README.md';
    4: Result := 'WINDOWS-SETUP.md';
    5: Result := 'examples\default_config.kdl';
    6: Result := 'LICENSE';
    7: Result := 'winiri-shell.exe';
    8: Result := 'THIRD-PARTY-NOTICES';
    9: Result := 'winiri-elevated.exe';
  end;
end;

function ShortcutName(I: Integer): String;
begin
  if I = 0 then Result := 'Winiri.lnk' else Result := 'Winiri Settings.lnk';
end;

function MatchesHash(const FileName, Hash: String): Boolean;
begin
  Result := (Length(Hash) = 64) and FileExists(FileName);
  if Result then Result := CompareText(GetSHA256OfFile(FileName), Hash) = 0;
end;

function ExistingReceipt: Boolean;
begin
  Result := (GetIniString('package', 'name', '', Receipt) = 'Winiri') and
    (GetIniInt('package', 'schema', 0, 0, 1, Receipt) = 1) and
    SamePath(UnhexText(GetIniString('install', 'directory.utf16hex', '', Receipt)), ExpandConstant('{app}'));
end;

function StartupTarget(const Command: String; var Arguments: String): String;
var I: Integer;
begin
  Result := ''; Arguments := '';
  if Length(Command) = 0 then Exit;
  if Command[1] = '"' then begin
    I := 2;
    while (I <= Length(Command)) and (Command[I] <> '"') do I := I + 1;
    if I > Length(Command) then Exit;
    Result := Copy(Command, 2, I - 2);
    Arguments := Copy(Command, I + 1, Length(Command));
  end else begin
    ; { Only accept the whole known executable prefix; unquoted paths can contain spaces. }
    for I := 1 to Length(Command) - 3 do
      if CompareText(Copy(Command, I, 4), '.exe') = 0 then begin
        Result := Copy(Command, 1, I + 3);
        Arguments := Copy(Command, I + 4, Length(Command));
        Exit;
      end;
  end;
end;

function HasPathEntry(const Value, Directory: String): Boolean;
var I, Start: Integer; Token: String;
begin
  Result := False; Start := 1;
  for I := 1 to Length(Value) + 1 do begin
    if (I > Length(Value)) or (Value[I] = ';') then begin
      Token := Copy(Value, Start, I - Start);
      Token := TrimRight(TrimLeft(Token));
      if (Length(Token) > 1) and (Token[1] = '"') and (Token[Length(Token)] = '"') then
        Token := Copy(Token, 2, Length(Token) - 2);
      if (Token <> '') and SamePath(ExpandEnvironment(Token), Directory) then begin
        Result := True; Exit;
      end;
      Start := I + 1;
    end;
  end;
end;

procedure BackupFile(const Source, Dest: String);
begin
  if not ForceDirectories(ExtractFileDir(Dest)) then RaiseException('Cannot create backup directory.');
  if not CopyFile(Source, Dest, True) then RaiseException('Cannot back up ' + Source + ' to ' + Dest + ': ' + SysErrorMessage(DLLGetLastError));
  if not MatchesHash(Dest, GetSHA256OfFile(Source)) then RaiseException('Backup verification failed: ' + Source);
end;

procedure RemoveOwnedFile(const FileName, Expected: String);
var Attempt: Integer; LastError: LongInt;
begin
  ; { Explorer and security scanners can briefly hold a newly created shortcut. }
  for Attempt := 1 to 20 do begin
    if not MatchesHash(FileName, Expected) then Exit;
    if DeleteFile(FileName) then Exit;
    LastError := DLLGetLastError;
    Sleep(100);
  end;
  RaiseException('Cannot remove ' + FileName + ': ' + SysErrorMessage(LastError) + '. Stop Winiri using Settings, then retry.');
end;

function InitializeSetup: Boolean;
begin
  Result := True;
#ifdef Fixture
  if not FileExists('{#FixtureRoot}\.winiri-setup-fixture') then Result := False;
#endif
end;

procedure InitializeWizard;
begin
  WizardForm.WelcomeLabel2.Caption :=
    'Install or repair Winiri for all users of this PC.' + #13#10#13#10 +
    'Setup adds Winiri and Winiri Settings to Start. It preserves existing configuration and backups, ' +
    'and replaces a Winiri installed for this account only.' + #13#10#13#10 +
    'New installations start Winiri when you next sign in. Change this anytime in Winiri Settings.';
end;

function UpdateReadyMemo(Space, NewLine, MemoUserInfoInfo, MemoDirInfo, MemoTypeInfo,
  MemoComponentsInfo, MemoGroupInfo, MemoTasksInfo: String): String;
var Existing: String;
begin
  Result := MemoDirInfo + NewLine + MemoGroupInfo + NewLine +
    'CLI: one canonical application directory on the system PATH.' + NewLine +
    'Migration: only SHA-256-verified older Winiri images are backed up and removed.' + NewLine;
  if RegQueryStringValue(HKCU, UninstallKey, 'InstallLocation', Existing) and (Existing <> '') then
    Result := Result + 'Replaces the Winiri installed for this account only at ' + Existing +
      ' (its configuration stays; Start with Windows keeps your choice).' + NewLine;
  Result := Result +
    'Existing configuration, logs and user files remain in place.' + NewLine +
    'Start with Windows: enabled on new installs. Repair and upgrades keep your choice.' + NewLine + NewLine + MemoTypeInfo + NewLine + MemoComponentsInfo;
end;

{ Run the per-user installation's own uninstaller and wait until it has unregistered itself.
  Inno's uninstaller hands off to a temporary copy, so its first process can exit before the
  removal is done: the registration disappearing is the signal. }
procedure RemovePerUserInstallation;
var Code, Waited: Integer;
begin
  Log('Removing the per-user installation at ' + PerUserDir + ' with ' + PerUserUninstaller);
  if not Exec(PerUserUninstaller, '/VERYSILENT /SUPPRESSMSGBOXES /NORESTART', '', SW_HIDE, ewWaitUntilTerminated, Code) then
    RaiseException('Cannot start the uninstaller of the Winiri installed for this account: ' + SysErrorMessage(Code));
  Waited := 0;
  while RegKeyExists(HKCU, UninstallKey) and (Waited < {#PerUserUninstallWaitMs}) do begin
    Sleep(250);
    Waited := Waited + 250;
  end;
  if RegKeyExists(HKCU, UninstallKey) then
    RaiseException('The Winiri installed for this account at ' + PerUserDir + ' could not be removed (uninstaller exit code ' +
      IntToStr(Code) + '). Stop Winiri, remove it from Installed apps, then run setup again.');
end;

function PrepareToInstall(var NeedsRestart: Boolean): String;
var I, N: Integer; Name, FileName, Hash, Args, Target, Folder, RegisteredDir: String; IsRepair, WasPathOwned: Boolean; FindRec: TFindRec;
begin
  Result := '';
  if Prepared then Exit;
  try
#ifdef UiAccess
    { Check /DIR and the previous installation too, even during silent upgrades. }
    if not SamePath(ExpandConstant('{app}'), ExpandConstant('{autopf}\Winiri')) then
      RaiseException('This UI access build requires the default Program Files\Winiri directory. Uninstall any copy at a custom location first.');
#endif
    Receipt := ExpandConstant('{app}\.setup\installed.ini');
    if RegQueryStringValue(HKLM, UninstallKey, 'InstallLocation', RegisteredDir) then
      if (RegisteredDir <> '') and not SamePath(RegisteredDir, ExpandConstant('{app}')) then
        RaiseException('Winiri is already registered at ' + RegisteredDir + '. Repair that installation or uninstall it before choosing another directory.');
    ; { A per-user installation (0.1.0 and earlier) is replaced: its own uninstaller removes it
      at the end of this preparation, once every other check has passed, keeping its
      configuration. Only here can a failure still stop setup before anything is installed. }
    Migrating := False;
    if RegQueryStringValue(HKCU, UninstallKey, 'InstallLocation', PerUserDir) and (PerUserDir <> '') then begin
      PerUserDir := RemoveBackslashUnlessRoot(PerUserDir);
      if SamePath(PerUserDir, ExpandConstant('{app}')) then
        RaiseException('Choose a directory other than the per-user installation at ' + PerUserDir + '.');
      if not RegQueryStringValue(HKCU, UninstallKey, 'UninstallString', PerUserUninstaller) then
        RaiseException('The Winiri installed for this account at ' + PerUserDir + ' has no uninstaller. Remove it, then run setup again.');
      PerUserUninstaller := StartupTarget(PerUserUninstaller, Args);
      if (PerUserUninstaller = '') or not FileExists(PerUserUninstaller) then
        RaiseException('The uninstaller of the Winiri installed for this account is missing. Remove ' + PerUserDir + ', then run setup again.');
      Migrating := True;
    end;
#ifdef Fixture
    if Pos(Lowercase('{#FixtureRoot}\'), Lowercase(ExpandConstant('{app}') + '\')) <> 1 then
      RaiseException('Fixture application directory must be inside its owned root.');
#endif
    if SamePath(ExpandConstant('{app}'), LegacyDir) or
      SamePath(ExpandConstant('{app}'), ExpandConstant('{%USERPROFILE}')) or
      SamePath(ExpandConstant('{app}'), ExpandConstant('{userappdata}\winiri')) or
      SamePath(ExpandConstant('{app}'), ExpandConstant('{localappdata}\winiri')) then
      RaiseException('Choose a dedicated Winiri application directory, separate from user data and legacy binaries.');
    ExtractTemporaryFile('package.ini');
    PackageIni := ExpandConstant('{tmp}\package.ini');
    IsRepair := ExistingReceipt;
    if not IsRepair then begin
      if FindFirst(ExpandConstant('{app}\.setup\*'), FindRec) then begin
        try
          repeat
            if (FindRec.Name <> '.') and (FindRec.Name <> '..') then
              RaiseException('The chosen directory contains unknown setup metadata. Choose an empty application directory.');
          until not FindNext(FindRec);
        finally
          FindClose(FindRec);
        end;
      end;
    end;
    ShellRemoveHash := '';
    for I := 0 to PayloadCount - 1 do begin
      Name := PayloadName(I); FileName := ExpandConstant('{app}\') + Name;
      if (Name = 'winiri-shell.exe') and not WizardIsComponentSelected('shell') then begin
        ; { Not installed this time, so never written. A copy this setup owns is removed once the
          new receipt is written; anything else there is left alone. }
        if IsRepair and MatchesHash(FileName, GetIniString('files', Name, '', Receipt)) then
          ShellRemoveHash := GetIniString('files', Name, '', Receipt);
        Continue;
      end;
      if DirExists(FileName) then RaiseException('A directory occupies a package file: ' + FileName);
      if FileExists(FileName) then begin
        Hash := GetIniString('files', Name, '', PackageIni);
        if not MatchesHash(FileName, Hash) then begin
          if not IsRepair then RaiseException('Refusing to replace an unknown existing file: ' + FileName);
          Hash := GetIniString('files', Name, '', Receipt);
          if not MatchesHash(FileName, Hash) then RaiseException('Existing package file was modified; preserve or move it before repair: ' + FileName);
        end;
      end;
    end;
    for I := 0 to 1 do begin
      Name := ShortcutName(I); FileName := ExpandConstant('{group}\') + Name;
      if FileExists(FileName) then begin
        if not IsRepair then RaiseException('An unrelated Start Menu shortcut occupies ' + FileName);
        if not MatchesHash(FileName, GetIniString('icons', Name, '', Receipt)) then
          RaiseException('The Start Menu shortcut was modified; preserve or move it before repair: ' + FileName);
      end;
    end;
    if FileExists(LegacyDir + '\winiri.exe') and not MatchesHash(LegacyDir + '\winiri.exe', '{#LegacyDaemonHash}') then
      RaiseException('Unknown legacy winiri.exe. Setup will not replace or remove it.');
    if FileExists(LegacyDir + '\winiri-ctl.exe') and not MatchesHash(LegacyDir + '\winiri-ctl.exe', '{#LegacyCtlHash}') then
      RaiseException('Unknown legacy winiri-ctl.exe. Setup will not replace or remove it.');
    ReadRegistration(HKLM, EnvironmentKey, 'Path', PathBefore);
    ReadRegistration(HKCU, RunKey, 'winiri', RunBefore);
    PathAfter := PathBefore;
    PathOwned := False;
    WasPathOwned := False;
    FirstPathBefore := PathBefore;
    if IsRepair then begin
      PathOwned := GetIniInt('install', 'path.owned', 0, 0, 1, Receipt) = 1;
      WasPathOwned := PathOwned;
      if PathOwned then begin
        LoadRegistration('path.original', Receipt, FirstPathBefore);
        LoadRegistration('path.installed', Receipt, FirstPathInstalled);
      end;
    end;
    if not HasPathEntry(PathBefore.Value, ExpandConstant('{app}')) then begin
      PathOwned := True;
      PathAfter.Exists := True;
      if PathAfter.Value <> '' then
        if PathAfter.Value[Length(PathAfter.Value)] <> ';' then PathAfter.Value := PathAfter.Value + ';';
      PathAfter.Value := PathAfter.Value + ExpandConstant('{app}');
    end;
    ; { Keep the first postimage across repair, so later unrelated PATH edits are never rolled back. }
    if not WasPathOwned then FirstPathInstalled := PathAfter;
    RunAfter := RunBefore;
    if RunBefore.Exists then begin
      Target := StartupTarget(RunBefore.Value, Args);
      if SamePath(Target, LegacyDir + '\winiri.exe') and MatchesHash(Target, '{#LegacyDaemonHash}') then
        RunAfter.Value := '"' + ExpandConstant('{app}\winiri.exe') + '"' + Args
      else if Migrating and SamePath(Target, PerUserDir + '\winiri.exe') then
        RunAfter.Value := '"' + ExpandConstant('{app}\winiri.exe') + '"' + Args
      else if not (IsRepair and SamePath(Target, ExpandConstant('{app}\winiri.exe'))) then
        RaiseException('The existing Winiri startup entry is not verified as owned. Preserve or resolve it before setup.');
    end else if not IsRepair and not Migrating then begin
      ; { A migrated per-user installation keeps its choice: no startup entry stays none. }
      RunAfter.Exists := True;
      RunAfter.Value := '"' + ExpandConstant('{app}\winiri.exe') + '"';
    end;
    Folder := RecoveryRoot + '\setup-' + GetDateTimeString('yyyymmdd-hhnnss', '-', ':');
    N := 0;
    RecoveryDir := Folder;
    while DirExists(RecoveryDir) do begin N := N + 1; RecoveryDir := Folder + '-' + IntToStr(N); end;
    if not ForceDirectories(RecoveryDir) then RaiseException('Cannot create recovery directory.');
    BackupUninstallRegistration(RecoveryDir + '\installed-apps.ini');
    SaveRegistration('path.before', PathBefore, RecoveryDir + '\recovery.ini');
    SaveRegistration('path.after', PathAfter, RecoveryDir + '\recovery.ini');
    SaveRegistration('run.before', RunBefore, RecoveryDir + '\recovery.ini');
    SaveRegistration('run.after', RunAfter, RecoveryDir + '\recovery.ini');
    WriteIni('install', 'directory.utf16hex', HexText(ExpandConstant('{app}')), RecoveryDir + '\recovery.ini');
    WriteIni('install', 'legacy.utf16hex', HexText(LegacyDir), RecoveryDir + '\recovery.ini');
    for I := 0 to PayloadCount - 1 do begin
      Name := PayloadName(I); FileName := ExpandConstant('{app}\') + Name;
      if FileExists(FileName) then BackupFile(FileName, RecoveryDir + '\previous\' + Name);
    end;
    if FileExists(Receipt) then BackupFile(Receipt, RecoveryDir + '\previous\installed.ini');
    for I := 0 to 1 do begin
      Name := ShortcutName(I); FileName := ExpandConstant('{group}\') + Name;
      if FileExists(FileName) then BackupFile(FileName, RecoveryDir + '\shortcuts\' + Name);
    end;
    if FileExists(LegacyDir + '\winiri.exe') then BackupFile(LegacyDir + '\winiri.exe', RecoveryDir + '\legacy\winiri.exe');
    if FileExists(LegacyDir + '\winiri-ctl.exe') then BackupFile(LegacyDir + '\winiri-ctl.exe', RecoveryDir + '\legacy\winiri-ctl.exe');
    if Migrating then begin
      RemovePerUserInstallation;
      ; { It removed its own startup entry; RunAfter, decided from that entry above, replaces it. }
      ReadRegistration(HKCU, RunKey, 'winiri', RunBefore);
    end;
    Prepared := True;
  except
    Result := GetExceptionMessage;
  end;
end;

procedure RemoveLegacy(const Name, Expected: String; var Removed: Boolean);
var FileName: String;
begin
  FileName := LegacyDir + '\' + Name;
  if not FileExists(FileName) then Exit;
  if not MatchesHash(FileName, Expected) then RaiseException('Legacy image changed during setup; migration stopped.');
  if not DeleteFile(FileName) then RaiseException('Cannot remove legacy Winiri image. Stop Winiri using Settings and retry.');
  Removed := True;
end;

procedure RunSystemOverrides(const Action: String);
var Code: Integer;
begin
  ; { Lets the installing account's Winiri free Win+L for its binds (an administrator-only
    per-user policy key). Never fatal: without it Win+L keeps locking the session. }
#ifdef Fixture
  Log('Fixture: skipping system-overrides ' + Action + '.');
#else
  if Exec(ExpandConstant('{app}\winiri.exe'), 'system-overrides ' + Action, '', SW_HIDE, ewWaitUntilTerminated, Code) and (Code = 0) then
    Log('system-overrides ' + Action + ' done.')
  else
    Log('system-overrides ' + Action + ' failed (' + IntToStr(Code) + '); Win+L stays with Windows.');
#endif
end;

procedure CurStepChanged(CurStep: TSetupStep);
var Current: TRegistration; RepairCommand, Name: String; I: Integer;
begin
  ; { Inno explicitly protects its source executable before ssInstall. }
  if CurStep = ssInstall then BackupFile(ExpandConstant('{srcexe}'), RecoveryDir + '\WiniriSetup.exe');
  if CurStep = ssPostInstall then begin
    ReadRegistration(HKLM, EnvironmentKey, 'Path', Current);
    if not SameRegistration(Current, PathBefore) then RaiseException('System PATH changed during setup; retry to preserve the new value.');
    ReadRegistration(HKCU, RunKey, 'winiri', Current);
    if not SameRegistration(Current, RunBefore) then RaiseException('Winiri startup changed during setup; retry to preserve the new value.');
    ; { The durable receipt must succeed before moving the old executable or registrations. }
    WriteIni('install', 'directory.utf16hex', HexText(ExpandConstant('{app}')), Receipt);
    WriteIni('install', 'recovery.utf16hex', HexText(RecoveryDir), Receipt);
    WriteIni('install', 'path.owned', IntToStr(Ord(PathOwned)), Receipt);
    SaveRegistration('path.original', FirstPathBefore, Receipt);
    SaveRegistration('path.installed', FirstPathInstalled, Receipt);
    for I := 0 to 1 do begin
      Name := ShortcutName(I);
      WriteIni('icons', Name, GetSHA256OfFile(ExpandConstant('{group}\') + Name), Receipt);
    end;
    RepairCommand := '"' + RecoveryDir + '\WiniriSetup.exe" /REPAIR /DIR="' + ExpandConstant('{app}') + '"';
    if not RegWriteStringValue(HKLM, UninstallKey, 'ModifyPath', RepairCommand) then RaiseException('Cannot register Repair.');
    if not RegWriteDWordValue(HKLM, UninstallKey, 'NoModify', 0) then RaiseException('Cannot register Repair availability.');
    if not RegWriteStringValue(HKLM, UninstallKey, 'InstallReceipt', Receipt) then RaiseException('Cannot register the installation receipt.');
    if not RegWriteStringValue(HKLM, UninstallKey, 'RecoveryDirectory', RecoveryDir) then RaiseException('Cannot register the recovery directory.');
    if ShellRemoveHash <> '' then RemoveOwnedFile(ExpandConstant('{app}\winiri-shell.exe'), ShellRemoveHash);
    RemoveLegacy('winiri.exe', '{#LegacyDaemonHash}', RemovedDaemon);
    RemoveLegacy('winiri-ctl.exe', '{#LegacyCtlHash}', RemovedCtl);
    PathChanged := not SameRegistration(PathBefore, PathAfter);
    if PathChanged then WriteRegistration(HKLM, EnvironmentKey, 'Path', PathAfter);
    RunChanged := not SameRegistration(RunBefore, RunAfter);
    if RunChanged then WriteRegistration(HKCU, RunKey, 'winiri', RunAfter);
    RunSystemOverrides('apply');
    Log('Recovery inventory: ' + RecoveryDir);
  end;
  if CurStep = ssDone then Completed := True;
end;

procedure DeinitializeSetup;
var Current: TRegistration;
begin
  if Completed or not Prepared then Exit;
  ; { Custom migration rollback never overwrites a concurrent registration or file edit. }
  try
    if PathChanged then begin
      ReadRegistration(HKLM, EnvironmentKey, 'Path', Current);
      if SameRegistration(Current, PathAfter) then WriteRegistration(HKLM, EnvironmentKey, 'Path', PathBefore);
    end;
    if RunChanged then begin
      ReadRegistration(HKCU, RunKey, 'winiri', Current);
      if SameRegistration(Current, RunAfter) then WriteRegistration(HKCU, RunKey, 'winiri', RunBefore);
    end;
    if RemovedDaemon and not FileExists(LegacyDir + '\winiri.exe') then
      CopyFile(RecoveryDir + '\legacy\winiri.exe', LegacyDir + '\winiri.exe', True);
    if RemovedCtl and not FileExists(LegacyDir + '\winiri-ctl.exe') then
      CopyFile(RecoveryDir + '\legacy\winiri-ctl.exe', LegacyDir + '\winiri-ctl.exe', True);
  except
    Log('Registration rollback needs manual recovery: ' + RecoveryDir + ': ' + GetExceptionMessage);
  end;
end;

function RemoveOwnedPathEntry(const Value, Directory: String): String;
var I, Start: Integer; Token: String;
begin
  Result := Value; Start := 1;
  for I := 1 to Length(Value) + 1 do begin
    if (I > Length(Value)) or (Value[I] = ';') then begin
      Token := Copy(Value, Start, I - Start);
      Token := TrimRight(TrimLeft(Token));
      if (Token <> '') and SamePath(Token, Directory) then begin
        if I <= Length(Value) then Delete(Result, Start, I - Start + 1)
        else if Start > 1 then Delete(Result, Start - 1, I - Start + 1)
        else Result := '';
        Exit;
      end;
      Start := I + 1;
    end;
  end;
end;

procedure CurUninstallStepChanged(CurUninstallStep: TUninstallStep);
var Current, Installed, Original: TRegistration; I: Integer; Name, FileName, Args, Target: String;
begin
  if CurUninstallStep = usUninstall then begin
    Receipt := ExpandConstant('{app}\.setup\installed.ini');
    if not ExistingReceipt then RaiseException('Installation receipt is missing or invalid. Use the retained setup to repair before removal.');
    if GetIniInt('install', 'path.owned', 0, 0, 1, Receipt) = 1 then begin
      Log('Removing setup-owned PATH entry.');
      ReadRegistration(HKLM, EnvironmentKey, 'Path', Current);
      LoadRegistration('path.installed', Receipt, Installed);
      LoadRegistration('path.original', Receipt, Original);
      if SameRegistration(Current, Installed) then WriteRegistration(HKLM, EnvironmentKey, 'Path', Original)
      else if Current.Exists then begin
        Current.Value := RemoveOwnedPathEntry(Current.Value, ExpandConstant('{app}'));
        WriteRegistration(HKLM, EnvironmentKey, 'Path', Current);
      end;
    end;
    ; { The startup entry of the account that uninstalls. Other accounts' entries are left in
      place, pointing at the removed winiri.exe. }
    ReadRegistration(HKCU, RunKey, 'winiri', Current);
    if Current.Exists then begin
      Target := StartupTarget(Current.Value, Args);
      if SamePath(Target, ExpandConstant('{app}\winiri.exe')) then begin
        Current.Exists := False;
        WriteRegistration(HKCU, RunKey, 'winiri', Current);
      end;
    end;
    RunSystemOverrides('revert');
    for I := 0 to PayloadCount - 1 do begin
      Name := PayloadName(I); FileName := ExpandConstant('{app}\') + Name;
      RemoveOwnedFile(FileName, GetIniString('files', Name, '', Receipt));
    end;
    for I := 0 to 1 do begin
      Name := ShortcutName(I); FileName := ExpandConstant('{group}\') + Name;
      RemoveOwnedFile(FileName, GetIniString('icons', Name, '', Receipt));
    end;
  end;
  if CurUninstallStep = usPostUninstall then begin
    ; { RemoveDir removes empty directories only. Never recurse through application/user data. }
    RemoveDir(ExpandConstant('{app}\examples'));
    RemoveDir(ExpandConstant('{app}\.setup'));
    RemoveDir(ExpandConstant('{app}'));
    RemoveDir(ExpandConstant('{group}'));
  end;
end;
