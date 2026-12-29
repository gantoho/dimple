# 发布说明维护规范

从 `v0.1.4` 起，每个版本的 GitHub Release 正文来自独立文件 `docs/releases/<tag>.md`（例如 `docs/releases/v0.1.4.md`）。发布工作流不再读取跨版本共用的 `docs/RELEASE_NOTES.md`，避免新版本误发旧版本说明或把所有历史功能/限制反复复制到每次发布。

## 已发布版本不可变

- **已经发布并打了 tag 的版本，其 `docs/releases/v<version>.md` 是 GitHub Release 正文快照，发布后即冻结，不得再修改**。不要往旧版本文件补写后续修复/功能，也不要更新其测试数量、exe 大小、已知问题或交付物；例如 `v0.1.10` 及更早的已发布版本同样适用。
- 未发布的新功能、修复、改进和验证结论先写入 [`docs/releases/UNRELEASED.md`](UNRELEASED.md)。该文件只是工作草稿，不是发布正文，也不会被 Release 工作流上传。
- 准备发布新版本时，才从 `UNRELEASED.md` 整理内容到新的 `docs/releases/v<next>.md`，再同步 `Cargo.toml`、`crates/dimple-app/windows/dimple.rc` 版本和 README 的当前版本链接。发布新 tag 后新文件立即冻结；下一轮改动重新从 `UNRELEASED.md` 开始。

## 内容规则

1. **只写本版本的增量**：从上一个发布 tag 到当前版本的**用户可感知**变化，包括新增功能、行为调整和重要修复。完整功能清单与操作说明继续维护在 [README](../../README.md)，不要把整份 README 或历史功能列表复制进每个版本。
2. **已知问题必须对应当前版本**：只列本版本仍然存在的限制。已实现的功能不能继续留在“不支持”列表里；当前版本已修复的问题不要继续留在已知问题中。
3. **验证写实际结果**：写明实际运行的命令、通过数量或环境；没有验证的 Windows 版本、硬件或流程归入待复核项，不能写成已通过。
4. **交付物必须与真实资产一致**：只列本次工作流实际会上传的文件。尚未随该 tag 发布的功能或安装包不要提前写进该版本的交付物或更新内容。
5. **链接使用完整 GitHub 地址**：GitHub Release 正文中的相对路径可能失效；引用文档或 README 时优先链接到对应 tag，例如 `https://github.com/gantoho/dimple/blob/v0.1.4/README.md`。

## 发布步骤

1. 按既有流程更新 `Cargo.toml`（以及 release exe 使用的 `crates/dimple-app/windows/dimple.rc` 版本字段）。
2. 新建 `docs/releases/v<version>.md`，从 [TEMPLATE.md](TEMPLATE.md) 起稿并从 `UNRELEASED.md` 迁入本轮未发布条目，标题必须为 `# Dimple v<version> 发布说明`；发布后不再修改该版本文件。
3. 在 `## 本次更新` 下至少写一条以 `- ` 开头的实质更新；不要保留模板占位内容。
4. 运行 CI；CI 会检查当前 Cargo 版本对应的发布说明文件存在、标题正确且包含本次更新条目。
5. 运行 Release 工作流或推送 `v<version>` tag；发布前还会再次检查该 tag 对应的文件，并把**该文件本身**作为 GitHub Release 正文。

## 门禁

- `ci.yml` 的“Verify versioned release notes”步骤校验当前 `Cargo.toml` 版本对应的 `docs/releases/v<version>.md`。
- `release.yml` 的“Verify release notes version”步骤校验本次 tag 对应的文件，并通过 `body_path` 发布它。
- 禁止在发布工作流中使用固定命名的共享发布说明文件；每个版本必须有自己的文件。
- `docs/releases/UNRELEASED.md` 未被发布工作流引用；已发布版本的 `docs/releases/<tag>.md` 只读，新内容不得写回旧版本文件。

历史版本 `v0.1.0`–`v0.1.3` 的说明已按提交历史回填到本目录并修正到 GitHub；其中 `v0.1.1`、`v0.1.2` 与 `v0.1.0` 指向同一源码提交，没有代码变更。从 `v0.1.4` 起，新版本发布前必须新增对应文件。
