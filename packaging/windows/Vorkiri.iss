; Generated fields are filled by bundle.py, not from end-user input.
[Setup]
AppName=Vorkiri Beta
AppVersion=@VERSION@
VersionInfoVersion=@VERSION@
VersionInfoProductName=Vorkiri Beta
PrivilegesRequired=lowest
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
MinVersion=10.0.22000
#ifdef IsolatedSmoke
AppId=Vorkiri25.Desktop.Smoke
DefaultDirName={src}\Тест установки
CreateUninstallRegKey=no
OutputBaseFilename=Smoke-@EDITION@-@VERSION@
#else
AppId=Vorkiri25.Desktop
DefaultDirName={localappdata}\Programs\Vorkiri Beta
CreateUninstallRegKey=yes
OutputBaseFilename=Vorkiri-@EDITION@-@VERSION@-x64-Setup
AppMutex=Local\Vorkiri25.Desktop.Instance
#endif
UsePreviousAppDir=no
UsePreviousLanguage=no
UsePreviousTasks=no
UninstallDisplayIcon={app}\Vorkiri.ico
SetupIconFile=Vorkiri.ico
WizardStyle=modern
ShowLanguageDialog=no
DisableDirPage=yes
DisableProgramGroupPage=yes
DisableReadyPage=no
DirExistsWarning=no
CloseApplications=no
RestartApplications=no
AllowCancelDuringInstall=no
Compression=zip/7
SolidCompression=yes
OutputDir=output

[Languages]
Name: "russian"; MessagesFile: "compiler:Languages\Russian.isl"
Name: "english"; MessagesFile: "compiler:Default.isl"

[Messages]
russian.ReadyLabel1=Vorkiri Beta @EDITION@ для Windows. Установщик не меняет ничего на VPS.
english.ReadyLabel1=Vorkiri Beta @EDITION@ for Windows. Setup makes no changes to your VPS.

[Files]
@FILES@

#ifndef IsolatedSmoke
[Icons]
Name: "{userprograms}\Vorkiri Beta"; Filename: "{app}\Vorkiri.exe"; WorkingDir: "{app}"; IconFilename: "{app}\Vorkiri.ico"; AppUserModelID: "Vorkiri25.Desktop"
#endif

[Code]
const
  ProductKey = 'Software\Microsoft\Windows\CurrentVersion\Uninstall\Vorkiri25.Desktop_is1';

function Attributes(Path: String): Cardinal;
  external 'GetFileAttributesW@kernel32.dll stdcall';

function Plain(Path: String): Boolean;
var
  A: Cardinal;
begin
  A := Attributes(Path);
  Result := (A <> $FFFFFFFF) and ((A and $400) = 0);
end;

function Absent(Path: String): Boolean;
begin
  Result := False;
  if Attributes(Path) <> $FFFFFFFF then Exit;
  { Only ERROR_FILE_NOT_FOUND, never a directory, link or access failure. }
  Result := DLLGetLastError = 2;
end;

function Matches(Base, Name, Digest: String): Boolean;
begin
  Result := False;
  if not Plain(Base + Name) or not FileExists(Base + Name) then Exit;
  Result := CompareText(GetSHA256OfFile(Base + Name), Digest) = 0;
end;

function Accepted(Base: String): Boolean;
begin
  Result := False;
  if not Plain(Base + 'legal23') or not Plain(Base + 'legal23\Fonts') then Exit;
  if not Plain(Base + 'unins000.dat') or not Plain(Base + 'unins000.exe') then Exit;
  if not FileExists(Base + 'unins000.dat') or not FileExists(Base + 'unins000.exe') then Exit;
  Result := @ACCEPT@;
end;

function PrepareToInstall(var NeedsRestart: Boolean): String;
var
  Dir, Registered: String;
begin
  Result := 'Закройте Vorkiri через трей. Нужна свободная папка или неизменённая поддерживаемая установка Vorkiri Beta.';
  Dir := RemoveBackslashUnlessRoot(ExpandConstant('{app}'));
#ifdef IsolatedSmoke
  if not WizardSilent or (Dir <> ExpandConstant('{src}\Тест установки')) then Exit;
#else
  if CompareText(Dir, ExpandConstant('{localappdata}\Programs\Vorkiri Beta')) <> 0 then Exit;
  if RegKeyExists(HKCU, ProductKey) then begin
    if not RegQueryStringValue(HKCU, ProductKey, 'InstallLocation', Registered) then Exit;
    if CompareText(Dir, RemoveBackslashUnlessRoot(Registered)) <> 0 then Exit;
    if not DirExists(Dir) then Exit;
  end else if DirExists(Dir) then Exit;
#endif
  if FileExists(Dir) then Exit;
  if DirExists(Dir) then begin
    if not Plain(Dir) then Exit;
    try
      if not Accepted(AddBackslash(Dir)) then Exit;
    except
      Exit;
    end;
  end;
  Result := '';
end;
