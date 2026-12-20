# Dimple v0.1.0 发布说明

Dimple 是轻量级 Windows 截图工具：热键截图、框选标注、复制/保存/贴图、托盘常驻。
技术基线与边界见[架构设计](ARCHITECTURE.md)；交互细节见[交互规范](INTERACTION_SPEC.md)。

## 交付物

| 文件 | 说明 |
| --- | --- |
| `dimple-<版本>-windows-x64.zip` | 单文件 exe + README，附 SHA256（命令见下方“打包”） |
| 可选安装 | per-user 安装/卸载命令见下方“安装与卸载”（无需管理员） |

运行要求：Windows 10 1809 x64 及以上、无需管理员权限、无运行时依赖。
项目内不存放脚本文件；发布/安装/基准均以本文与[性能基准](BENCHMARKS.md)中的命令执行。

## GitHub 发布（CI）

仓库自带两个 GitHub Actions 工作流（`.github/workflows/`）：

- **CI**（`ci.yml`）：`main` 推送与 PR 自动执行 fmt/clippy/测试/release 构建，并上传 exe 构件；
- **Release**（`release.yml`）：在 GitHub 仓库的 **Actions → Release → Run workflow** 手动执行 —— **tag 输入框留空即自动取 `Cargo.toml` 的版本**（GitHub 表单不支持动态默认值）；手填 tag 时强制与代码版本一致，否则直接失败，避免发布物与内嵌版本错配。可勾选预发布。自动构建打包并创建 GitHub Release —— 附 `dimple-<版本>-windows-x64.zip` 与 `.sha256`，Release 正文即本文；推 `v*` 标签同样触发（同样校验版本一致）。

## 功能概览

- **截图**：热键（默认 `Alt+Q`）/ 托盘 / 命令行 `--capture`；单显示器冻结帧、顶层窗口悬停识别与点击选中、`WASD`/方向键像素级移鼠标、放大镜与十字线（框选与缩放时）；
- **标注**：矩形、椭圆、直线、箭头、画笔、荧光笔、马赛克、文本（原生输入法输入，中文候选面板、原位编辑），颜色/线宽面板、图元选中/移动/缩放/改样式/删除、撤销/重做；
- **输出**：`Enter`/`Ctrl+C` 复制（DIBV5+PNG、不覆盖已变化的剪贴板）、`Ctrl+S` 保存 PNG、`Ctrl+T`/热键/托盘/`--pin-clipboard` 贴图（缩放、右键菜单、多贴图并存）；
- **会话语义**：右键取消手势、焦点转移/显示器拓扑变化自动取消、截图中字母键不当输入（IME 策略见 ADR-0021）；
- **外壳**：单实例转发、托盘菜单、开机自启、双热键录制、系统浅/深色主题、错误托盘通知。

## 性能（参考机实测，详见[性能基准](BENCHMARKS.md)）

- 二进制 0.67 MiB；空闲私有内存 6.8 MiB（预算 ≤ 25 MiB）；
- 热键到遮罩可交互 P50 139 ms / P95 151 ms（预算 ≤ 150 / 250 ms）；
- 1080p 选区复制到剪贴板 P50 52 ms。

## 打包

在仓库根目录的 PowerShell 中执行（先 `cargo build --release -p dimple-app`）：

```powershell
$dist = 'target\dist'; New-Item -ItemType Directory -Force -Path $dist | Out-Null
$stage = Join-Path $dist 'stage'; Remove-Item $stage -Recurse -Force -ErrorAction SilentlyContinue
New-Item -ItemType Directory -Force -Path $stage | Out-Null
Copy-Item 'target\release\dimple.exe' (Join-Path $stage 'dimple.exe') -Force
Copy-Item 'README.md' (Join-Path $stage 'README.md') -Force
$zip = Join-Path $dist 'dimple-0.1.0-windows-x64.zip'; Remove-Item $zip -Force -ErrorAction SilentlyContinue
Compress-Archive -Path (Join-Path $stage '*') -DestinationPath $zip
Remove-Item $stage -Recurse -Force
(Get-FileHash $zip -Algorithm SHA256).Hash.ToLowerInvariant()
```

输出即 zip 路径与 SHA256；解压后应包含 `dimple.exe` 与 `README.md`。

## 安装与卸载

安装（per-user，复制到 `%LOCALAPPDATA%\Programs\Dimple`、开始菜单快捷方式、控制面板卸载项）：

```powershell
$dir = Join-Path $env:LOCALAPPDATA 'Programs\Dimple'
Get-Process dimple -ErrorAction SilentlyContinue | Stop-Process -Force
New-Item -ItemType Directory -Force -Path $dir | Out-Null
Copy-Item 'target\release\dimple.exe' (Join-Path $dir 'dimple.exe') -Force
$wsh = New-Object -ComObject WScript.Shell
$lnk = $wsh.CreateShortcut((Join-Path $env:APPDATA 'Microsoft\Windows\Start Menu\Programs\Dimple.lnk'))
$lnk.TargetPath = (Join-Path $dir 'dimple.exe'); $lnk.WorkingDirectory = $dir; $lnk.Description = 'Dimple screenshot tool'; $lnk.Save()
$k = 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Uninstall\Dimple'
New-Item -Path $k -Force | Out-Null
Set-ItemProperty -Path $k -Name 'DisplayName' -Value 'Dimple'
Set-ItemProperty -Path $k -Name 'DisplayVersion' -Value '0.1.0'
Set-ItemProperty -Path $k -Name 'Publisher' -Value 'Dimple'
Set-ItemProperty -Path $k -Name 'InstallLocation' -Value $dir
Set-ItemProperty -Path $k -Name 'DisplayIcon' -Value (Join-Path $dir 'dimple.exe')
Set-ItemProperty -Path $k -Name 'UninstallString' -Value 'powershell.exe -NoProfile -ExecutionPolicy Bypass -Command "Get-Process dimple -ErrorAction SilentlyContinue | Stop-Process -Force; Remove-Item \"$env:LOCALAPPDATA\Programs\Dimple\" -Recurse -Force; Remove-Item \"$env:APPDATA\Microsoft\Windows\Start Menu\Programs\Dimple.lnk\" -Force -ErrorAction SilentlyContinue; Remove-Item ''HKCU:\Software\Microsoft\Windows\CurrentVersion\Uninstall\Dimple'' -Recurse -Force"'
Set-ItemProperty -Path $k -Name 'NoModify' -Value 1 -Type DWord
Set-ItemProperty -Path $k -Name 'NoRepair' -Value 1 -Type DWord
```

需要桌面图标时，额外创建快捷方式到 `[Environment]::GetFolderPath('Desktop')`。

卸载（保留用户数据；settings/日志在 `%LOCALAPPDATA%\Dimple`，确认不需要后手动删除）：

```powershell
Get-Process dimple -ErrorAction SilentlyContinue | Stop-Process -Force
Remove-Item (Join-Path $env:LOCALAPPDATA 'Programs\Dimple') -Recurse -Force -ErrorAction SilentlyContinue
Remove-Item (Join-Path $env:APPDATA 'Microsoft\Windows\Start Menu\Programs\Dimple.lnk') -Force -ErrorAction SilentlyContinue
Remove-Item 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Uninstall\Dimple' -Recurse -Force -ErrorAction SilentlyContinue
# 彻底清除（含设置与日志）：
# Remove-Item (Join-Path $env:LOCALAPPDATA 'Dimple') -Recurse -Force
```

## 已知限制（v1）

- 框选只在一台显示器内生效，不支持跨屏选择；
- 自动识别只覆盖顶层窗口，不识别窗口内控件；
- 文本编辑为原生 EDIT 颜色键透明（Windows 原生 EDIT 不支持逐像素 alpha），抗锯齿边缘可能带极轻微色晕；
- 贴图不支持透明度、旋转、边缘拖拽缩放、鼠标穿透、二次标注与跨重启持久化；
- 远程桌面 / HDR / 缩放模式切换下的抓屏色彩未逐项验证（见兼容性规范）。

## 验证

`cargo fmt`、`cargo clippy -D warnings`、114 项测试、release 构建全绿；交互路径经桌面实测（截图/标注/文本/贴图/取消语义）。
手动测试矩阵与故障注入记录待补（见[实施计划](IMPLEMENTATION_PLAN.md) M5）。
