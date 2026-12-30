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

## 交互帧基准（2026-12-26，R-11/R-13 补充）

在相同参考机上用 release 测试构建测量（`cargo test --release -p dimple-app --lib -- --ignored --exact app::tests::overlay_interaction_frame_benchmark_with_20_annotations_and_long_text --nocapture`）：创建 `1920×1080` 隐藏遮罩窗口与真实 D3D11/DXGI 交换链，场景包含 19 个矩形/椭圆/直线/画笔/荧光笔标注 + 1 段长中文与英文混合文本、选区和缩放/选中手柄；10 次预热后采样 120 帧 `render_annotated`（含 Direct2D 绘制与 `Present(1)` 垂直同步）。

| 指标 | 预算 | 实测 | 说明 |
| --- | --- | --- | --- |
| 交互帧重绘 P50（1920×1080，20 标注 + 长文本） | 记录基线 | 16.69 ms | 受 60Hz vsync 16.67 ms 下限主导，未超出单帧节拍 |
| 交互帧重绘 P95（同场景） | 记录基线 | 16.88 ms | 未见超出单帧节拍的抖动 |
| 交互帧重绘 P50（3840×2160 隐藏交换链，20 标注 + 放大长文本） | 记录基线 | 16.68 ms | 4K 隐藏窗口/交换链实测，同样受 vsync 下限主导 |
| 交互帧重绘 P95（4K 隐藏交换链） | 记录基线 | 16.86 ms | 未见超出单帧节拍的抖动 |

调试测试构建同机结果（1920×1080）：P50 16.68 ms、P95 16.87 ms。4K 基准通过 `overlay_interaction_frame_benchmark_4k_20_annotations_and_long_text` 在隐藏 3840×2160 交换链上运行（标注尺寸/字号按 2× 缩放、长文本 8 段）；该基准包含垂直同步，只证明当前场景在 60Hz 节拍内完成。**真实 4K 显示器、多显示器与真实显示路径的独立显卡仍需按同一用例复测并记录**。

### 非 vsync 提交基线（2026-12-26）

为区分 vsync 节拍与实际绘制开销，新增 `overlay_interaction_frame_benchmark_without_vsync_1080p_and_4k`：同一隐藏交换链与同构场景（19 标注 + 长中英文文本 + 选区/手柄）改用 `OverlayRenderer::render_annotated_uncapped`（`Present(0)`，不等待垂直同步），10 次预热后采样 120 帧：

| 指标 | 实测 | 说明 |
| --- | --- | --- |
| 非 vsync 提交 P50 / P95（1920×1080） | 0.25 ms / 0.42 ms | CPU 侧 Direct2D 指令提交与 `Present(0)` 返回，无 vsync 等待 |
| 非 vsync 提交 P50 / P95（3840×2160 隐藏交换链） | 0.64 ms / 0.93 ms | 同上；4K 仍保持在单帧预算内 |

该基线不含 GPU 完成同步（未等待帧结束或插入 GPU 时间戳查询），只证明当前场景的 CPU 提交与无 vsync 呈现不构成瓶颈；`Present(1)` 模式仍保持 16.6–16.9 ms 的 60Hz 节拍。

## 空闲内存（2026-12-26，文本会话结束 30 秒，T-10）

在相同参考机上运行 release `dimple.exe`（v0.1.9 副本置于普通用户目录），使用隔离测试配置关闭开机自启与启动更新检查，以 `--autostart` 隐藏启动主窗口；触发 `--capture` 框选后通过文本工具输入 10 行中英文混合文本（约 450 字符），`Ctrl+Enter` 提交，`Esc` 结束会话，等待 30 秒后读取进程内存：

| 阶段 | 私有工作集 | 工作集 |
| --- | --- | --- |
| 隐藏托盘基线（会话前） | 3.50 MiB | 16.51 MiB |
| 文本会话结束 30 秒后 | 10.30 MiB | 40.82 MiB |

结论：空闲私有工作集 **10.30 MiB ≤ 25 MiB** 预算；工作集包含共享 GPU/映射页面，不直接与私有内存预算比较。测试结束后已恢复原用户配置与日志。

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

## 贴图性能优化微基准（2026-12-30）

同一参考机 release 构建下，对 `1920×1080` 源图 + `18px` 贴图阴影帧（`render_pin_frame`）交替采样 20 次：

| 实现 | P50 | P95 |
| --- | --- | --- |
| 优化前逐像素边界判断 | 2.79 ms | 2.92 ms |
| 优化后整行拷贝 + 边缘环阴影 | 1.84 ms | 2.08 ms |

分层窗口复用（`LayeredWindowSurface`）使贴图、工具栏和历史浮层的重绘不再每次创建 DIB/内存 DC；贴图透明度调整仅调用 `UpdateLayeredWindow`（不再复制整帧，4K 贴图每档约省去 33 MB 拷贝）。GDI 抓屏改为 DIB section 直接写入，去掉兼容位图与 `GetDIBits` 中间步骤。真实桌面下的热键→遮罩与拖动帧率仍按上方方法在实机复测后记录。

## 备注

- 抓屏→剪贴板基线包含：框选释放后 Enter 触发、最终图栅格化（含标注）、PNG 编码、DIBV5 发布、剪贴板序号写入，且不覆盖已变化的剪贴板。
- GPU 标识为虚拟显示驱动（OrayIddDriver），真实显卡机器的抓屏/渲染耗时应低于本基线。
- 多显示器、4K 与多贴图的峰值内存按架构 §1 单独记录；当前 v1 为单显示器框选，未测。
