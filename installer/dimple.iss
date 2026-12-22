; Dimple 的 Inno Setup 6 安装脚本。
; 直接运行 ISCC installer\dimple.iss 即可；版本从 Cargo.toml 自动读取。

#ifndef MyAppVersion
  #define MyAppVersion ReadIni(AddBackslash(SourcePath) + "..\Cargo.toml", "workspace.package", "version", "")
#endif
#if MyAppVersion == ""
  #error 无法从 Cargo.toml 的 [workspace.package] 读取版本
#endif

#define MyExePath AddBackslash(SourcePath) + "..\target\release\dimple.exe"
#if !FileExists(MyExePath)
  #error 找不到 target\release\dimple.exe，请先运行 cargo build --release -p dimple-app
#endif
#if GetFileProductVersion(MyExePath) != MyAppVersion
  #error dimple.exe 的 ProductVersion 与 Cargo.toml 不一致，请同步 dimple.rc 并重新构建 release exe
#endif

#ifdef MyTestVariant
  ; 仅用于 CI 冒烟测试：独立 AppId、显示名和 Run 值，可在已有正式安装的机器上测试。
  #define MyAppName "Dimple Setup Smoke"
  #define MyAppId "{{5A8E4C2D-7B61-4F93-A0E5-2C9D6F1B8A47}"
  #define MyRunValueName "DimpleSetupSmoke"
  #define MyOutputDir "..\target\installer-smoke"
#else
  #define MyAppName "Dimple"
  #define MyAppId "{{8F3B9C1A-4D2E-4A7B-9E1C-3F6A8B2D5E01}"
  #define MyRunValueName "Dimple"
  #define MyOutputDir "..\target\installer"
#endif
#define MyAppPublisher "gantoho"
#define MyAppURL "https://github.com/gantoho/dimple"
#define MyAppExeName "dimple.exe"
#define MyInstanceMutex "Local\Dimple.SingleInstance"
#ifdef MyTestVariant
  #define MyOutputBaseName "Dimple-Setup-Smoke-" + MyAppVersion + "-x64"
#else
  #define MyOutputBaseName "Dimple-Setup-" + MyAppVersion + "-x64"
#endif

[Setup]
; AppId 必须跨版本保持不变，Windows 才会把新版本视为同一应用的升级。
AppId={#MyAppId}
AppName={#MyAppName}
AppVersion={#MyAppVersion}
AppVerName={#MyAppName} {#MyAppVersion}
AppPublisher={#MyAppPublisher}
AppPublisherURL={#MyAppURL}
AppSupportURL={#MyAppURL}/issues
AppUpdatesURL={#MyAppURL}/releases
; 当前用户级安装：无需管理员权限，也避免构建产物落在受限目录时无法写入用户数据。
DefaultDirName={localappdata}\Programs\{#MyAppName}
DefaultGroupName={#MyAppName}
DisableProgramGroupPage=yes
AllowNoIcons=no
PrivilegesRequired=lowest
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
MinVersion=10.0.17763
OutputDir={#MyOutputDir}
OutputBaseFilename={#MyOutputBaseName}
SetupIconFile=..\crates\dimple-app\windows\dimple.ico
UninstallDisplayName={#MyAppName}
UninstallDisplayIcon={app}\{#MyAppExeName}
Compression=lzma2/ultra64
SolidCompression=yes
WizardStyle=modern
SetupLogging=yes
; 安装前由 [Code] 通过应用的 --shutdown 命令有序退出，不按进程名强杀。
CloseApplications=no
RestartApplications=no
VersionInfoVersion={#MyAppVersion}
VersionInfoProductVersion={#MyAppVersion}
VersionInfoCompany={#MyAppPublisher}
VersionInfoDescription={#MyAppName} Setup
VersionInfoProductName={#MyAppName}
VersionInfoOriginalFileName={#MyOutputBaseName}.exe

[Languages]
Name: "chinesesimplified"; MessagesFile: "ChineseSimplified.isl"

[Tasks]
Name: "desktopicon"; Description: "{cm:CreateDesktopIcon}"; GroupDescription: "{cm:AdditionalIcons}"; Flags: unchecked

[Files]
Source: "..\target\release\{#MyAppExeName}"; DestDir: "{app}"; Flags: ignoreversion

[Icons]
Name: "{group}\{#MyAppName}"; Filename: "{app}\{#MyAppExeName}"
Name: "{group}\卸载 {#MyAppName}"; Filename: "{uninstallexe}"
Name: "{autodesktop}\{#MyAppName}"; Filename: "{app}\{#MyAppExeName}"; Tasks: desktopicon

[Registry]
; 开机自启由应用设置页独占管理（写入带 --autostart 的命令）；卸载时清理该值，
; 安装时不再写入，避免与 settings.json 的 autostart 状态不一致。
Root: HKCU; Subkey: "Software\Microsoft\Windows\CurrentVersion\Run"; ValueType: none; ValueName: "{#MyRunValueName}"; Flags: uninsdeletevalue

[Run]
Filename: "{app}\{#MyAppExeName}"; Description: "{cm:LaunchProgram,{#StringChange(MyAppName, '&', '&&')}}"; Flags: nowait postinstall skipifsilent

[Code]
const
  ShutdownTimeoutMs = 15000;

function CommandLineHasSwitch(const Switch: String): Boolean;
var
  Index: Integer;
begin
  Result := False;
  for Index := 1 to ParamCount do
  begin
    if LowerCase(ParamStr(Index)) = LowerCase(Switch) then
    begin
      Result := True;
      Exit;
    end;
  end;
end;

{ 只通过已安装应用的 --shutdown 固定命令请求正常退出；失败时返回可操作的错误，
  不按进程名 taskkill，因此不会误杀其他安装目录或会话里的 Dimple。 }
function StopInstalledApp(const ExePath: String; var ErrorMessage: String): Boolean;
var
  ResultCode: Integer;
  WaitedMs: Integer;
begin
  Result := True;
  ErrorMessage := '';
  if not CheckForMutexes('{#MyInstanceMutex}') then
    Exit;

  if not FileExists(ExePath) then
  begin
    ErrorMessage := '检测到 Dimple 正在运行，但当前安装目录中没有可用于关闭它的程序。请先从托盘菜单退出 Dimple，然后重试。';
    Log('Cannot stop Dimple: executable not found at ' + ExePath);
    Result := False;
    Exit;
  end;

  if not Exec(ExePath, '--shutdown', ExtractFileDir(ExePath), SW_HIDE,
      ewWaitUntilTerminated, ResultCode) then
  begin
    ErrorMessage := '无法请求正在运行的 Dimple 退出。请先从托盘菜单退出 Dimple，然后重试。';
    Log('Cannot launch Dimple --shutdown: ' + ExePath);
    Result := False;
    Exit;
  end;
  if ResultCode <> 0 then
  begin
    ErrorMessage := '正在运行的 Dimple 未能响应退出请求。请先从托盘菜单退出 Dimple，然后重试。';
    Log('Dimple --shutdown returned exit code ' + IntToStr(ResultCode));
    Result := False;
    Exit;
  end;

  WaitedMs := 0;
  while CheckForMutexes('{#MyInstanceMutex}') and (WaitedMs < ShutdownTimeoutMs) do
  begin
    Sleep(100);
    WaitedMs := WaitedMs + 100;
  end;
  if CheckForMutexes('{#MyInstanceMutex}') then
  begin
    ErrorMessage := 'Dimple 在等待时间内没有退出（可能正在处理对话框或保存任务）。请先关闭相关窗口或从托盘菜单退出 Dimple，然后重试。';
    Log('Timed out waiting for Dimple to exit');
    Result := False;
    Exit;
  end;

  Log('Dimple stopped cleanly');
end;

function PrepareToInstall(var NeedsRestart: Boolean): String;
var
  ErrorMessage: String;
begin
  NeedsRestart := False;
  if StopInstalledApp(ExpandConstant('{app}\{#MyAppExeName}'), ErrorMessage) then
    Result := ''
  else
    Result := ErrorMessage;
end;

function InitializeUninstall: Boolean;
var
  ErrorMessage: String;
begin
  Result := StopInstalledApp(ExpandConstant('{app}\{#MyAppExeName}'), ErrorMessage);
  if (not Result) and (ErrorMessage <> '') then
  begin
    Log('Uninstall aborted: ' + ErrorMessage);
    SuppressibleMsgBox(ErrorMessage, mbError, MB_OK, IDOK);
  end;
end;

procedure CurUninstallStepChanged(CurUninstallStep: TUninstallStep);
var
  DataDir: String;
  Prompt: String;
  DeleteData: Boolean;
  DeleteError: String;
begin
  if CurUninstallStep <> usPostUninstall then
    Exit;

  DataDir := ExpandConstant('{localappdata}\Dimple');
  if not DirExists(DataDir) then
    Exit;

  DeleteData := False;
  if CommandLineHasSwitch('/DELETEUSERDATA') then
    DeleteData := True
  else if not UninstallSilent then
  begin
    Prompt := '是否同时删除 Dimple 的用户数据？' + #13#10 + #13#10 +
      '这会删除设置、快捷键、日志和更新缓存：' + #13#10 + DataDir + #13#10 + #13#10 +
      '选择“否”只卸载程序并保留这些数据。';
    DeleteData := SuppressibleMsgBox(Prompt, mbConfirmation, MB_YESNO, IDNO) = IDYES;
  end;

  if DeleteData then
  begin
    if not DelTree(DataDir, True, True, True) then
    begin
      DeleteError := '无法完全删除 Dimple 的用户数据，请手动删除：' + #13#10 + DataDir;
      Log(DeleteError);
      SuppressibleMsgBox(DeleteError, mbError, MB_OK, IDOK);
    end;
  end
  else
    Log('Keeping Dimple user data at ' + DataDir);
end;
