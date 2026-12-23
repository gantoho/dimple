# 性能基准（M5）

架构 §1 的初始验收预算需要在固定参考机上用 release 构建测量（架构检查清单第 6 项）。
测量数字是工程基线，不是宣传数字；指标回退需要解释或修复。项目内不存放脚本文件，
复测方法见下方命令（在仓库根目录的 PowerShell 中执行）。

## 参考机

| 项 | 值 |
| --- | --- |
| CPU | 13th Gen Intel(R) Core(TM) i5-13600K |
| 系统 | Windows 11 家庭版 build 26300 |
| 显卡 | OrayIddDriver Device（虚拟显示驱动；屏幕 1920×1080，100% 缩放） |
| 内存 | 31.7 GB |
| 构建 | `cargo build --release -p dimple-app`（LTO、单元合并、strip、panic=abort、静态 CRT） |

## 测量结果（2026-12-20）

| 指标 | 预算 | 实测 | 结论 |
| --- | --- | --- | --- |
| 二进制体积（dimple.exe） | 以体积为约束之一（D11） | 0.67 MiB | 达标 |
| 空闲内存（托盘常驻、会话结束 30s 后私有工作集） | ≤ 25 MiB | 6.8 MiB（工作集 32 MiB，含共享图形栈） | 达标 |
| 热键 → 遮罩可交互（8 次） | P50 ≤ 150 ms，P95 ≤ 250 ms | P50 139 ms，P95 151 ms（112–151 ms） | 达标 |
| 抓屏 → 剪贴板就绪（1920×1080 选区复制 DIBV5+PNG，8 次） | 记录基线 | P50 52 ms，P95 55 ms（48–55 ms） | 基线 |

## 复制内容历史复核（2026-12-23，ADR-0031）

在相同参考机上用 release 构建测量：先通过剪贴板贴图依次创建并关闭 3 张 `1280×1000` 随机噪声图片（每张压缩 PNG 约 4 MiB，历史载荷合计接近 `12 MiB` 上限），关闭全部贴图并等待 30 秒后读取进程内存；此时历史只保留 PNG 压缩字节，不保留解码位图。

| 指标 | 预算 | 实测 | 结论 |
| --- | --- | --- | --- |
| 二进制体积（dimple.exe） | ≤ 5 MiB | 0.81 MiB | 达标 |
| 空闲内存（保留接近上限复制内容历史，贴图关闭 30s 后） | ≤ 25 MiB | 16.94 MiB（工作集 36.05 MiB，含共享图形栈） | 达标 |
| 本次释放进程起始私有内存（同机参考） | 记录基线 | 4.22 MiB（工作集 21.93 MiB） | 基线 |

## 复测方法

体积与空闲内存：

```powershell
# 二进制体积
[math]::Round((Get-Item 'target\release\dimple.exe').Length / 1MB, 2)

# 空闲内存：启动 → 走一次截图会话（Alt+Q、Esc）→ 等 30 秒 → 读私有工作集
Get-Process dimple -ErrorAction SilentlyContinue | Stop-Process -Force
Start-Process 'target\release\dimple.exe'; Start-Sleep -Seconds 2
# （手动按 Alt+Q → Esc，或用下方探针）后等待 30 秒：
$p = Get-Process dimple; [math]::Round($p.PrivateMemorySize64 / 1MB, 1)
```

延迟指标用合成输入探针测量（8 次取 P50/P95）：向 `keybd_event` 发送 `Alt+Q` 并
以 `EnumWindows` 轮询 `Dimple 截图` 窗口出现的时刻；复制延迟以
`GetClipboardSequenceNumber` 变化为“剪贴板就绪”信号，从按下 `Enter` 起计时。
探针需 P/Invoke（`keybd_event`/`SetCursorPos`/`mouse_event`/`EnumWindows`/
`GetClipboardSequenceNumber`），结构与上文一致；合成键含约 10–50 ms 节拍误差，
真人热键只会更快。

## 备注

- 抓屏→剪贴板基线包含：框选释放后 Enter 触发、最终图栅格化（含标注）、PNG 编码、DIBV5 发布、剪贴板序号写入，且不覆盖已变化的剪贴板。
- GPU 标识为虚拟显示驱动（OrayIddDriver），真实显卡机器的抓屏/渲染耗时应低于本基线。
- 多显示器、4K 与多贴图的峰值内存按架构 §1 单独记录；当前 v1 为单显示器框选，未测。
