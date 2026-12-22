# Windows 安装程序（Inno Setup）

本文说明 Dimple 的 Inno Setup 6 安装器如何与现有单实例、自更新、自启和用户数据约束配合，以及如何构建、验证和发布安装包。仓库不维护独立的 PowerShell 安装/构建脚本：版本读取和一致性校验由 ISCC 预处理阶段完成，构建命令直接使用 ISCC，CI 复用 GitHub Actions 复合动作。

## 1. 集成契约

| 约束 | 安装器做法 |
| --- | --- |
| 仅 Windows 10 1809 x64 及以上 | `MinVersion=10.0.17763`、`ArchitecturesAllowed=x64compatible`；与应用的[兼容性规范](WINDOWS_COMPATIBILITY.md)一致 |
| 不要求管理员权限 | `PrivilegesRequired=lowest`，默认安装到 `%LOCALAPPDATA%\Programs\Dimple`，仅写当前用户注册表/快捷方式 |
| 单实例、托盘常驻 | 安装/卸载前调用已安装程序的内部命令 `dimple.exe --shutdown`，等待单实例互斥量释放；超时或失败就停止并提示，绝不按进程名强杀 |
| 设置页独占开机自启管理 | 安装器不写 `HKCU\...\Run`，避免与 `settings.json` 的 `autostart` 不一致；卸载时清理 `Dimple` 值。需要开机自启请在应用的“设置”页开启 |
| 自更新在安装目录内替换 exe（ADR-0024） | 安装器按普通文件更新 exe，不写 MSI 等包数据库，自更新覆盖 exe 后仍保留“应用和功能”的卸载项 |
| 用户数据与程序分离 | 用户数据位于 `%LOCALAPPDATA%\Dimple`；卸载默认保留。交互式卸载可确认删除，静默卸载仅在显式传入 `/DELETEUSERDATA` 时删除 |
| 小型分发物 | 只打包已剥离符号的 release exe、中文向导语言和卸载器；CI 校验安装包不超过架构预算 8 MiB |
| 发布可复现 | Cargo 版本是唯一版本来源；ISCC 直接从 `Cargo.toml` 读取并校验 exe 的 `ProductVersion`，CI 生成 SHA256 校验文件 |

### 有序关闭与 `--shutdown`

`--shutdown` 是固定的内部命令，不开放任意脚本或路径参数：

- 已有实例运行时，新进程通过单实例命令消息（带当前实例令牌）转发 `COMMAND_SHUTDOWN`，由 UI 线程走正常的 `request_exit` 清理路径：结束截图会话、取消后台任务、等待有界的保存清理、关闭贴图、注销热键并移除托盘图标。
- 没有实例运行时，`dimple.exe --shutdown` 在初始化 UI、日志和配置之前直接返回，不创建托盘图标或窗口。
- 安装器的 `PrepareToInstall`、卸载器的 `InitializeUninstall` 用 `Exec` 等待转发进程返回，再用 `CheckForMutexes('Local\Dimple.SingleInstance')` 最多等待 15 秒。退出请求失败、超时或找不到已安装 exe 时，安装/卸载中止并提示用户先从托盘退出 Dimple。
- 升级到首个包含 `--shutdown` 的版本时，如果正在运行的旧版本还不识别该命令，安装器会中止并提示先从托盘退出；之后的升级可以自动有序关闭。

## 2. 目录结构

```text
installer/
├── dimple.iss                 # Inno Setup 脚本；直接读取 Cargo.toml 版本，无需外部构建脚本
└── ChineseSimplified.isl      # Inno Setup 6.5+ 简体中文语言文件（随仓库固定）
.github/
├── actions/smoke-test-installer/action.yml   # CI 使用的内联 PowerShell 冒烟测试动作
└── workflows/{ci,release}.yml                # 调用 ISCC 构建并运行冒烟测试
docs/
└── installer.md               # 本文
```

安装包不包含本文或运行库。仓库中没有 `installer/*.ps1`。

## 3. 构建

### 环境

1. Windows 10/11 x64、Rust MSVC 工具链（按仓库的 `rust-toolchain.toml`）。
2. [Inno Setup 6](https://jrsoftware.org/isinfo.php)。当前脚本以 **6.7.3** 实测，语言文件要求 6.5.0+。本机安装通常位于 `%LOCALAPPDATA%\Programs\Inno Setup 6\ISCC.exe`；系统级安装通常位于 `Program Files (x86)\Inno Setup 6\ISCC.exe`。

```powershell
winget install -e --id JRSoftware.InnoSetup
```

### 构建命令

在仓库根目录直接调用 ISCC：

```powershell
# 1. 构建 release exe
cargo build --release -p dimple-app

# 2. 直接编译安装器；版本自动从 Cargo.toml 的 [workspace.package] 读取
iscc .\installer\dimple.iss

# 如果 ISCC 不在 PATH，直接使用完整路径
& "$env:LOCALAPPDATA\Programs\Inno Setup 6\ISCC.exe" .\installer\dimple.iss
```

`dimple.iss` 在预处理阶段会：

- 用 `ReadIni` 从 `Cargo.toml` 的 `[workspace.package]` 读取 `version` 作为 `MyAppVersion`；因此发布时只需按既有流程更新 Cargo 版本。
- 确认 `target\release\dimple.exe` 存在，并确认其嵌入的 `ProductVersion` 与 Cargo 版本一致；不一致时直接中止编译。发布版本时需同步更新 `crates/dimple-app/windows/dimple.rc` 的 `FILEVERSION`/`PRODUCTVERSION` 和字符串版本。
- 仍支持 `/DMyAppVersion=<版本>` 显式覆盖，但覆盖值同样必须与 exe 的 `ProductVersion` 一致，只用于排障。
- 把安装包输出到 `target\installer\Dimple-Setup-<version>-x64.exe`；版本号和安装包自身版本资源都由该值生成。

构建后可在本地校验大小与哈希（CI 会自动检查 8 MiB 预算并写入同名 `.sha256` 文件）：

```powershell
$setup = '.\target\installer\Dimple-Setup-0.1.4-x64.exe'
(Get-Item $setup).Length
(Get-FileHash $setup -Algorithm SHA256).Hash.ToLowerInvariant()
```

### 隔离的冒烟测试变体

CI 使用同一份脚本编译一个测试专用变体，不需要外部脚本：

```powershell
iscc /DMyTestVariant=1 .\installer\dimple.iss
```

它使用不同的 `AppId`、显示名（Dimple Setup Smoke）和 `Run` 值，输出到 `target\installer-smoke\Dimple-Setup-Smoke-<version>-x64.exe`，不会覆盖正式安装记录，仅供测试，不发布。

`dimple.iss` 使用稳定的正式 `AppId`、应用图标、发布者与 GitHub 仓库链接；`desktopicon` 任务默认不勾选，安装完成页的“运行 Dimple”复选框由用户决定，静默安装不会自动启动应用。

## 4. 安装、升级与卸载行为

### 安装与升级

- 安装/升级前检查单实例互斥量；若 Dimple 正在运行，调用已安装 exe 的 `--shutdown` 并等待其有序退出。
- 文件释放到 `{app}\dimple.exe`；保留已有用户配置与日志。
- 开始菜单创建 `Dimple` 和“卸载 Dimple”快捷方式；桌面快捷方式仅在选择 `desktopicon` 任务时创建。
- 写入当前用户的 Add/Remove Programs 卸载项；不写入全局机器级卸载项。
- 安装器设置 `CloseApplications=no`、`RestartApplications=no`，避免 Restart Manager 或强制结束绕开上面的有序关闭流程。
- 向导不会安装或变更开机自启。用户可在应用“设置”页开启；应用写入的 `Run` 值为带引号的 exe 路径加 `--autostart`，确保登录时只驻留托盘。

### 卸载

- `InitializeUninstall` 先有序关闭正在运行的已安装程序，再删除程序和快捷方式；卸载项会清理 `HKCU\Software\Microsoft\Windows\CurrentVersion\Run` 的 `Dimple` 值。
- 用户数据目录 `%LOCALAPPDATA%\Dimple`（设置、日志、更新缓存等）默认保留。
  - 交互式卸载：在卸载完成后询问是否同时删除该目录；默认按钮是“否”。
  - 静默卸载（`/SILENT` 或 `/VERYSILENT`）：默认保留用户数据，不弹窗。
  - 静默卸载且显式传入 `/DELETEUSERDATA`：删除用户数据，用于自动化清理。
- 删除用户数据失败时会记录日志并提示手动删除路径；程序文件和卸载项不因此回滚。

静默安装/卸载示例：

```powershell
$setup = '.\target\installer\Dimple-Setup-0.1.4-x64.exe'
$dir = "$env:LOCALAPPDATA\Programs\DimpleSetupTest"

Start-Process $setup -Wait -ArgumentList "/VERYSILENT /SUPPRESSMSGBOXES /NORESTART /DIR=`"$dir`""

& "$dir\unins000.exe" /VERYSILENT /SUPPRESSMSGBOXES /NORESTART
# 只有明确希望清空设置、日志和更新缓存时才追加 /DELETEUSERDATA
```

## 5. 发布流程与验证

### CI 与 Release

- `.github/workflows/ci.yml`：在 release 构建后定位或安装 Inno Setup，直接调用 `ISCC` 编译正式安装包并检查 8 MiB 预算、生成 SHA256；再编译隔离测试变体并运行冒烟测试，上传 exe 与安装包 artifact。
- `.github/workflows/release.yml`：对发布版本执行同样的构建和冒烟测试，并把以下文件附加到 GitHub Release：
  - `dimple-<version>-windows-x64.zip` 与 `.sha256`（应用内自更新继续使用这组资产）
  - `Dimple-Setup-<version>-x64.exe` 与 `.exe.sha256`
- 两个工作流中的冒烟测试调用 `.github/actions/smoke-test-installer/action.yml`；测试逻辑以工作流内联 `pwsh` 存在，不向仓库增加 `.ps1` 文件。

### 自动冒烟测试覆盖

复合动作在一次性 CI runner 的当前用户配置中执行：

1. 静默全新安装隔离变体到 `%LOCALAPPDATA%\Programs\DimpleSetupSmoke-<随机>`，检查 exe、卸载器、版本和当前用户卸载项。
2. 用 `--autostart` 启动后台实例，再静默覆盖安装，确认旧实例经 `--shutdown` 退出（退出码 0）且覆盖安装成功。
3. 再次启动升级后的后台实例，静默卸载，确认卸载器通过 `--shutdown` 使实例退出并清理程序、快捷方式和卸载注册表项。
4. 结束时恢复原来的 `Run\Dimple` 值；测试日志位于 `%TEMP%\dimple-setup-smoke-<id>`。

由于自动冒烟流程会实际启动应用并读写当前用户的 `%LOCALAPPDATA%\Dimple` 与 `Run\Dimple`，不要在个人开发机上直接照搬到已有配置；本地做完整回归前应备份用户数据，或只在一次性环境中运行 CI 的同一流程。

### 发布前人工检查

- 在 Windows 10 1809 x64 上确认最低版本校验允许安装，程序可启动；当前本地验证环境为 Windows 10 22H2（build 19045）x64 标准用户。
- 交互向导：无 UAC 提权、默认路径为 `%LOCALAPPDATA%\Programs\Dimple`、中文文案正常、桌面图标默认不勾选。
- 已登录后台 Dimple 时运行安装器：确认安装器通过 `--shutdown` 结束旧实例后继续，而不是按进程名强杀。
- 通过“设置 -> 应用”卸载：确认程序文件和快捷方式被删除、`Run\Dimple` 被清理，且取消数据删除提示会保留 `%LOCALAPPDATA%\Dimple`。
- 安装后从应用内触发自更新，确认 exe 被替换后卸载项仍存在且可卸载。

## 6. 已知边界

- **代码签名尚未配置**：安装包和卸载器未签名，Windows SmartScreen 可能提示未知发布者。取得证书后，可在 Inno Setup 配置 `SignTool`、`SignedUninstaller=yes` 并给安装包签名；CI 中通过 ISCC `/S` 传入签名命令，不要把证书或密码写入仓库。
- 安装器不提供开机自启复选框（由应用设置页单一管理），也不提供机器级安装或静默自启切换。
- 从没有 `--shutdown` 的旧版本升级需要用户先从托盘退出；这不影响通过本安装器安装后的后续升级。
- 升级只替换程序文件，不回滚或迁移用户配置；配置格式迁移仍由应用自身负责。
- 本安装器只支持当前用户 x64 安装，不提供 ARM64、x86-32、MSIX 或服务安装。
