# ADR-0022：提交后文字沿用原生 EDIT 的 GDI 栅格化

- **状态**：已接受
- **日期**：2026-12-20
- **决策者**：项目所有者提出，编码代理实施
- **关联文档**：[架构设计](../ARCHITECTURE.md)、[实施计划](../IMPLEMENTATION_PLAN.md)、[交互规范](../INTERACTION_SPEC.md)、[视觉规范](../VISUAL_SPEC.md)
- **影响范围**：`dimple-render` 文本标注绘制与栅格化缓存；交互规范 3.5；视觉规范编辑工具栏文本说明

## 背景与问题

文本标注在编辑态由颜色键透明的原生 EDIT 控件显示，提交后由 `dimple-render` 绘制进遮罩预览与最终图片。原生 EDIT 使用 GDI `ANTIALIASED_QUALITY` 渲染，而直接使用 DirectWrite 默认灰度抗锯齿时小字号字重明显更粗（18 px 墨量约重 13%–14%，24 px 约重 11%–12%）；即使使用 GDI 兼容布局、GDI Classic 测量模式或自定义 gamma/对比度参数，小字号仍偏重，且字形水平包围盒与 EDIT 相差 1–2 像素。用户在获得/失去文本焦点（进入/提交文本编辑）时会看到文字粗细明显跳变。

同时原生 EDIT 的行距/基线由 GDI 字体度量决定；此前已经需要用 GDI 行高/基线对齐 DirectWrite 以避免垂直位移。

## 决定

1. **提交后的文字使用与原生 EDIT 相同的 GDI 字体参数栅格化**：`Microsoft YaHei UI`、高度 `-font_px`、字重 400、`DEFAULT_CHARSET`、`OUT_DEFAULT_PRECIS`、`CLIP_DEFAULT_PRECIS`、`ANTIALIASED_QUALITY`、`DEFAULT_PITCH | FF_DONTCARE`，文字颜色与 `key_color_for` 颜色完全沿用 `dimple-win::text_input` 的规则。
2. 在内存位图上以该字体、颜色键背景和 `DrawTextW` 绘制多行文本（`DT_LEFT | DT_TOP | DT_NOPREFIX | DT_EXPANDTABS | DT_EXTERNALLEADING`，不换行）；按与原生 EDIT 一致的行高计算画布，保留左右/底部 2 像素透明余量。每个像素从实际前景/颜色键中差异最大的通道反算覆盖度，再乘标注颜色 alpha 生成预乘 BGRA。
3. `dimple-render::annotations::draw_text` 不再调用 DirectWrite 绘制文字标注，而是通过 `ID2D1DeviceContext::CreateBitmap` + `DrawBitmap` 以 1:1 最近邻将预乘文字位图合成到遮罩预览和最终离屏位图。绘制仍受调用方裁剪与绘制顺序约束。
4. GDI 栅格化结果按 `(规范化文本, 字号, ARGB 颜色)` 缓存在线程安全的进程级缓存中，单条不超过 512 KiB 预乘像素、最多 64 条；单张文字位图不超过 16384 像素边长且总像素不超过 3200 万，超限返回预期的 `InvalidDimensions` 错误。GDI 字体、DC、位图、画刷均通过 RAII 守卫释放。
5. DirectWrite 继续用于覆盖层提示条（非标注文本）及界面外壳；不改变 `dimple-win` 与 `dimple-render` 不互相依赖的边界。颜色键规则在两侧各自保留一份并加同步注释。

## 理由

- GDI `DrawTextW` 在相同字体参数下的字形包围盒、行高和墨量与原生 EDIT 像素级一致（18 px 黑字灰底实测包围盒相同，墨量误差 < 0.3%）；进入/退出编辑不再改变字重或位置。
- 用实际前景色/颜色键渲染并反算覆盖度可保留 GDI 抗锯齿随前景色变化的视觉效果，同时避免 ClearType 次像素彩色边缘在颜色键透明窗口和任意截图背景上产生光晕。
- 只在每次文本内容/颜色/字号变化后的首次绘制做 GDI 栅格化，后续每帧只创建一张小 D2D 位图并合成，资源有界；仍只使用 Windows 10 1809 基线内的 GDI/D2D API，不增加依赖、线程或异步运行时。

## 备选方案

- **继续用 DirectWrite 并调整渲染参数/字体字重。** 不采用：自定义 gamma 最多改善大字号，小字号仍偏重约 10%–13%，且 GDI 兼容布局/测量模式不改变字形宽度与字重；改字重枚举无法与 EDIT 的字形度量精确匹配。
- **原生 EDIT 改用 ClearType。** 不采用：产生 RGB 次像素色边（实测通道差可达 64），颜色键透明会在所选颜色和截图背景上留下彩色边缘。
- **即时模式自绘编辑框以替代原生 EDIT。** 不采用：会失去原生输入法组合预览、候选面板、光标/选区、复制粘贴等系统行为。
- **在 `dimple-core` 共享颜色键公式。** 不采用：颜色键是 Windows 原生控件与渲染器的实现细节，不属于平台无关核心模型；两处公式通过注释和回归测试保持同步。

## 影响

- `dimple-render`：新增 `text_raster` 模块与 `Win32_Graphics_Gdi` feature；`annotations.rs` 的文本绘制改为位图合成，`AnnotationTarget` 不再携带 DirectWrite 工厂；`overlay.rs`/`offscreen.rs` 适配。无 `dimple-core`、`dimple-app` 配置或数据格式变化。
- 兼容性：仅使用 Windows 10 1809 已有的 GDI `CreateFontW`/`DrawTextW`/`GetDIBits` 与 Direct2D 位图接口；不改变最低系统版本。
- 性能/内存：缓存上限约 32 MiB 像素数据（通常远低于上限）；单张文本位图受 16384 边长/3200 万像素约束，超限按预期错误处理。
- 交互/视觉：编辑态与提交态使用同一套字体、字重、抗锯齿、基线与行高；已同步交互规范 3.5 和视觉规范编辑工具栏条款。

## 验证方式

- 单元测试：`dimple-render` 中校验 18 px 文本墨量落在原生 GDI 范围（360–410）、字形包围盒与原生 EDIT 文本区锚点一致（`测试Abc123` 为 x 0..101、y 4..21）、任意颜色/半透明预乘正确，以及离屏最终图两行文本行距等于 GDI 行高。
- 回归：`cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets -- -D warnings`、`cargo test --workspace`、桌面 ignored 测试和 release 构建。
- 人工复核：在截图上输入中文/英文/多行文字，切换焦点与提交前后观察字重和位置一致；覆盖黑、白、红、蓝及彩色截图背景检查无彩色边缘。

## 回滚或迁移

无持久化数据。回滚可删除 `text_raster` 模块并恢复 `annotations.rs` 的 DirectWrite `DrawText` 绘制（保留 GDI 行高/基线 `SetLineSpacing` 以维持无垂直位移），同时恢复架构/视觉/交互文档中的相应表述。
