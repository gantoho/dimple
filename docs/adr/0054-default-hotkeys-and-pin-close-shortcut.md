# ADR-0054：调整默认全局热键并增加贴图窗口关闭快捷键

- **状态**：已接受
- **日期**：2026-12-25
- **决策者**：用户请求
- **关联文档**：[交互规范](../INTERACTION_SPEC.md)、[架构设计](../ARCHITECTURE.md)、[实施计划](../IMPLEMENTATION_PLAN.md)、[ADR-0053](0053-more-settings-scroll-and-hotkey-extensions.md)
- **影响范围**：`dimple-win::hotkey` 默认常量、`dimple-app::config` 默认热键、`dimple-app::features::pin` 贴图窗口键盘路由、`dimple-win::shortcuts`、交互/架构/测试文档

## 背景与问题

现有默认全局热键占用了 `Alt+D`（截图）等组合；用户希望统一改为更顺手的默认键位：截图 `Alt+Q`、贴图 `Alt+E`、历史 `Alt+V`、显示/隐藏窗口 `Alt+W`、关闭全部贴图 `Alt+D`、打开设置 `Alt+S`，并希望用 `Alt+Shift+D` 在贴图窗口内关闭当前贴图。

## 决定

1. 调整默认全局热键（仅影响默认配置与“恢复默认”结果，不迁移已保存的自定义配置）：
   - 开始截图：`Alt+Q`（`DEFAULT_CAPTURE_HOTKEY`）；
   - 将剪贴板内容贴图：`Alt+E`（`DEFAULT_PIN_CLIPBOARD_HOTKEY` / `DEFAULT_PIN_HOTKEY`）；
   - 打开复制历史浮层：`Alt+V`（`DEFAULT_HISTORY_HOTKEY`）；
   - 显示/隐藏主窗口：`Alt+W`（保持不变）；
   - 关闭全部贴图：`Alt+D`（`DEFAULT_CLOSE_PINS_HOTKEY`）；
   - 打开设置：`Alt+S`（保持不变）。
2. 贴图窗口内新增 `Alt+Shift+D` 关闭当前活动贴图；它不注册为全局热键、不占用快捷键页字段，仅在该贴图窗口收到键盘输入时生效，与左键双击/右键“关闭”等价；贴图窗口拦截并忽略 `Alt+F4`，不再用该组合关闭贴图（主窗口与截图会话的标准关闭语义不变）；`Ctrl+C`/`Ctrl+S`/`Ctrl+E`/`Ctrl+0` 行为不变。
3. 同步更新快捷键一览的“贴图窗口”分组与交互规范、架构、README、手测文档。

## 理由

- `Alt+D` 与 `Alt+Q` 互换后，截图仍使用单手组合但避免与窗口切换/常用编辑键重叠；`Alt+E`/`Alt+V` 与原有 `Alt+W`/`Alt+S` 保持左手区连续。
- 贴图窗口关闭是窗口级操作，沿用窗口键盘事件路径即可，不新增全局热键注册、配置字段与冲突校验；`Alt+F4` 仅被贴图窗口拦截，不影响主窗口“隐藏到托盘”和截图会话取消的标准关闭行为。

## 备选方案

- **把“关闭当前贴图”做成全局热键**：需要维护“当前贴图”焦点语义，且多个置顶不激活贴图时容易误关，不采用。
- **自动迁移旧配置中的旧默认值**：会覆盖用户明确选择旧键位的配置，不采用；旧配置可通过快捷键页“恢复默认”切到新默认。

## 影响

- 用户可见：新安装与恢复默认使用新热键；已保存的旧配置保持原值；活动贴图可用 `Alt+Shift+D` 关闭。
- 兼容性：无 Win32 API 或配置 schema 变化；旧配置字段与读取方式不变。

## 验证方式

- 更新 `hotkey`/`config` 单测断言新默认值；`cargo fmt`、`cargo clippy --workspace --all-targets -- -D warnings`、`cargo test --workspace`、release 构建通过。
- 桌面手测：新默认键位注册与触发、恢复默认得到新组合、活动贴图按 `Alt+Shift+D` 关闭、贴图窗口按 `Alt+F4` 不再关闭。
