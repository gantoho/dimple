# Dimple vX.Y.Z 发布说明

用一两句话概括本版本的主要变化和用户影响。完整功能与操作说明见 [README](https://github.com/gantoho/dimple/blob/vX.Y.Z/README.md)。如有配置迁移、最低系统变化或需要注意的升级事项，在这里说明。

## 交付物

- `dimple-X.Y.Z-windows-x64.zip`：单文件 `dimple.exe` + README，另附同名 `.zip.sha256`。
- 仅当本版本确实发布安装包/其他资产时，再列出对应文件名；不要列尚未上传的资产。

## 本次更新

### 新功能

- 只写本版本相对上一发布版本新增的用户可感知能力。

### 改进

- 只写本版本对已有功能的可见调整。

### 修复

- 写本版本修复且上一版本确实存在的问题。

## 验证

- `cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets -- -D warnings`、`cargo test --workspace`、release 构建的实际结果。
- 只列真实执行过的桌面/安装验证；未覆盖环境写在“已知问题”或待复核说明中。

## 已知问题

- 只列本版本仍存在、用户可能遇到的限制；已实现或已修复的内容不要留在列表中。
