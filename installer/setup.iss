; Installer and uninstaller. release.ps1 builds it with Inno Setup 6.
; A test build can use its own id and registry keys: ISCC /DId=... /DClasses=... /DData=... /DFolder=...
#define Name "Rust File Explorer"
#ifndef Id
  #define Id "RustFileExplorer"
#endif
#ifndef Classes
  #define Classes "Software\Classes"
#endif
#ifndef Data
  #define Data "rust-explorer"
#endif
#ifndef Folder
  #define Folder "rust-explorer"
#endif
#ifndef Version
  #error Pass /DVersion=
#endif

[Setup]
AppId={#Id}
AppName={#Name}
AppVersion={#Version}
AppPublisher=kairyu1207
AppPublisherURL=https://github.com/kairyu1207/file-explorer-rust-based
VersionInfoVersion={#Version}
DefaultDirName={localappdata}\Programs\{#Folder}
DisableWelcomePage=no
DisableProgramGroupPage=yes
PrivilegesRequired=lowest
ArchitecturesAllowed=x64compatible
; Without this, HKCU\Software\Classes\CLSID would be the 32-bit view.
ArchitecturesInstallIn64BitMode=x64compatible
MinVersion=10.0
; Open windows keep running the old version, see MakeRoom.
CloseApplications=no
ChangesAssociations=yes
ShowLanguageDialog=yes
WizardStyle=modern dynamic
SetupIconFile=..\assets\explorer.ico
UninstallDisplayIcon={app}\rust-explorer.exe
OutputDir=..\dist
OutputBaseFilename=rust-explorer-setup

[Languages]
; The names are the codes in lang.rs.
Name: "en"; MessagesFile: "compiler:Default.isl"
Name: "ko"; MessagesFile: "compiler:Languages\Korean.isl"
Name: "ja"; MessagesFile: "compiler:Languages\Japanese.isl"
Name: "zh"; MessagesFile: "compiler:Default.isl,zh.isl"
Name: "es"; MessagesFile: "compiler:Languages\Spanish.isl"

[CustomMessages]
en.DefaultTask=&Open folders, drives and Win+E with this program
ko.DefaultTask=폴더, 드라이브, Win+E를 이 프로그램으로 열기(&O)
ja.DefaultTask=フォルダー、ドライブ、Win+E をこのプログラムで開く(&O)
zh.DefaultTask=使用此程序打开文件夹、驱动器和 Win+E(&O)
es.DefaultTask=&Abrir carpetas, unidades y Win+E con este programa
en.DefaultGroup=Default file explorer:
ko.DefaultGroup=기본 파일 탐색기:
ja.DefaultGroup=既定のファイル エクスプローラー:
zh.DefaultGroup=默认文件资源管理器：
es.DefaultGroup=Explorador de archivos predeterminado:
en.OpenWith=Open with File Explorer (Rust)
ko.OpenWith=파일 탐색기(Rust)로 열기
ja.OpenWith=ファイル エクスプローラー (Rust) で開く
zh.OpenWith=用文件资源管理器 (Rust) 打开
es.OpenWith=Abrir con el explorador de archivos (Rust)
en.Taken=Win+E is already assigned to another program, so the default file explorer was not changed.
ko.Taken=Win+E가 이미 다른 프로그램에 연결되어 있어 기본 파일 탐색기를 바꾸지 않았습니다.
ja.Taken=Win+E は既に別のプログラムに割り当てられているため、既定のファイル エクスプローラーは変更されませんでした。
zh.Taken=Win+E 已分配给其他程序，因此未更改默认文件资源管理器。
es.Taken=Win+E ya está asignado a otro programa, así que no se cambió el explorador de archivos predeterminado.

[Tasks]
Name: "default"; Description: "{cm:DefaultTask}"; GroupDescription: "{cm:DefaultGroup}"; Flags: unchecked
Name: "desktop"; Description: "{cm:CreateDesktopIcon}"; GroupDescription: "{cm:AdditionalIcons}"; Flags: unchecked

[InstallDelete]
; Exes that were in use during earlier updates, and the Korean exe name from before 0.2.0.
Type: files; Name: "{app}\rust-explorer.exe.*.old"
Type: files; Name: "{app}\파일 탐색기.exe*"

[Files]
Source: "..\target\dist\release\explorer.exe"; DestDir: "{app}"; DestName: "rust-explorer.exe"; Flags: ignoreversion; BeforeInstall: MakeRoom
Source: "..\target\dist\THIRD-PARTY-LICENSES.txt"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\LICENSE"; DestDir: "{app}"; Flags: ignoreversion

[Icons]
Name: "{autoprograms}\{#Name}"; Filename: "{app}\rust-explorer.exe"
Name: "{autodesktop}\{#Name}"; Filename: "{app}\rust-explorer.exe"; Tasks: desktop

[Run]
Filename: "{app}\rust-explorer.exe"; Description: "{cm:LaunchProgram,{#Name}}"; Flags: nowait postinstall skipifsilent
; The update button closes the program and passes the open tabs on.
Filename: "{app}\rust-explorer.exe"; Flags: nowait; Check: StartedByUpdate

[UninstallDelete]
Type: files; Name: "{app}\rust-explorer.exe.*.old"
Type: files; Name: "{app}\language"
Type: filesandordirs; Name: "{userappdata}\{#Data}"
; Setup removes the folder by itself only if it created it.
Type: dirifempty; Name: "{app}"

[Code]
const
  Verb = 'rust-explorer';
  Saved = 'rust-explorer.previous';
  WinE = '{#Classes}\CLSID\{52205fd8-5dfb-447d-801a-d0b52f2e83e1}';

var
  Exe, Old: String;
  TasksShown: Boolean;

function StartedByUpdate: Boolean;
begin
  Result := WizardSilent and (GetEnv('RUST_EXPLORER_TABS') <> '');
end;

function WinECommand: String;
begin
  if not RegQueryStringValue(HKCU, WinE + '\shell\opennewwindow\command', '', Result) then
    Result := '';
end;

function IsDefault: Boolean;
begin
  Result := Pos('rust-explorer', WinECommand) > 0;
end;

procedure RemoveDefault;
var
  Shell, Value: String;
  I: Integer;
begin
  for I := 0 to 1 do begin
    if I = 0 then Shell := '{#Classes}\Directory\shell' else Shell := '{#Classes}\Drive\shell';
    if RegQueryStringValue(HKCU, Shell, '', Value) and (Value = Verb) then begin
      if RegQueryStringValue(HKCU, Shell, Saved, Value) then
        RegWriteStringValue(HKCU, Shell, '', Value)
      else
        RegDeleteValue(HKCU, Shell, '');
    end;
    RegDeleteValue(HKCU, Shell, Saved);
    RegDeleteKeyIncludingSubkeys(HKCU, Shell + '\' + Verb);
  end;
  if IsDefault then
    RegDeleteKeyIncludingSubkeys(HKCU, WinE);
end;

procedure SetDefault;
var
  Shell, Value: String;
  I: Integer;
begin
  if (WinECommand <> '') and not IsDefault then begin
    SuppressibleMsgBox(CustomMessage('Taken'), mbInformation, MB_OK, IDOK);
    Exit;
  end;
  for I := 0 to 1 do begin
    if I = 0 then Shell := '{#Classes}\Directory\shell' else Shell := '{#Classes}\Drive\shell';
    // Keep the original "open" verb and make the new one the default.
    RegWriteStringValue(HKCU, Shell + '\' + Verb, '', CustomMessage('OpenWith'));
    RegWriteStringValue(HKCU, Shell + '\' + Verb + '\command', '', '"' + Exe + '" "%1"');
    if RegQueryStringValue(HKCU, Shell, '', Value) and (Value <> Verb) then
      RegWriteStringValue(HKCU, Shell, Saved, Value);
    RegWriteStringValue(HKCU, Shell, '', Verb);
  end;
  RegWriteStringValue(HKCU, WinE + '\shell\opennewwindow\command', '', '"' + Exe + '"');
  // An empty DelegateExecute makes Windows use this command instead of its built-in handler.
  RegWriteStringValue(HKCU, WinE + '\shell\opennewwindow\command', 'DelegateExecute', '');
end;

procedure CurPageChanged(CurPageID: Integer);
begin
  // Versions before 0.6.0 were set as the default by a script that Setup knows nothing about.
  if (CurPageID = wpSelectTasks) and not TasksShown then begin
    TasksShown := True;
    if IsDefault then
      WizardSelectTasks('default');
  end;
end;

// A running exe cannot be overwritten, but it can be renamed.
procedure MakeRoom;
begin
  Exe := ExpandConstant('{app}\rust-explorer.exe');
  if FileExists(Exe) then begin
    Old := Exe + '.' + GetDateTimeString('yyyymmddhhnnss', #0, #0) + '.old';
    if not RenameFile(Exe, Old) then
      Old := '';
  end;
end;

procedure CurStepChanged(CurStep: TSetupStep);
begin
  if CurStep = ssPostInstall then begin
    // The program starts in this language until another one is chosen there.
    SaveStringToFile(ExpandConstant('{app}\language'), ActiveLanguage, False);
    // Without the tasks page nobody has cleared the box, so an update keeps the current default.
    if WizardIsTaskSelected('default') or (WizardSilent and IsDefault) then SetDefault else RemoveDefault;
    if Old <> '' then DeleteFile(Old);
  end;
end;

procedure DeinitializeSetup;
begin
  // The installation failed after MakeRoom.
  if (Old <> '') and not FileExists(Exe) then
    RenameFile(Old, Exe);
end;

function IsRunning: Boolean;
var
  Stream: TFileStream;
begin
  Result := False;
  Exe := ExpandConstant('{app}\rust-explorer.exe');
  if FileExists(Exe) then
    try
      Stream := TFileStream.Create(Exe, fmOpenReadWrite);
      Stream.Free;
    except
      Result := True;
    end;
end;

function InitializeUninstall: Boolean;
begin
  Result := True;
  while Result and IsRunning do
    Result := SuppressibleMsgBox(FmtMessage(SetupMessage(msgUninstallAppRunningError), ['{#Name}']),
      mbError, MB_OKCANCEL, IDCANCEL) = IDOK;
end;

procedure CurUninstallStepChanged(CurUninstallStep: TUninstallStep);
begin
  if CurUninstallStep = usUninstall then
    RemoveDefault;
end;
