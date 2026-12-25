# Gollum Workspace 迁移步骤

## 当前基线

公开仓库当前根 `Cargo.toml` 是 package `gollum`（edition 2024），包含 GPUI、gpui-kit、gpui-maps、reqwest、serde、tokio 等依赖，并在根 manifest 中 patch 本地 `vendor/gpui-pre`。

`AGENTS.md` 还记录了：
- Rust toolchain 为 nightly；
- `gpui = 0.3.0` 与 `gpui-kit = 1.1.0` 的版本对齐要求；
- `gpui-maps = 0.9.2` 与 `gpui-pre` 本地 patch；
- MapView 生命周期内需要保持 Tokio Runtime 存活；
- 当前模块边界和文档路径。

这些内容在迁移中必须保留。

## 第一阶段：只做 Workspace 化

目标目录：

```text
gollum/
├── Cargo.toml
├── Cargo.lock
├── rust-toolchain.toml
├── apps/
│   └── desktop/
│       ├── Cargo.toml
│       ├── src/
│       └── tests/
├── vendor/gpui-pre/
└── ...
```

操作：

```bash
git status --short
git switch -c chore/workspace-bootstrap
git apply --check diffs/0001-workspace-bootstrap.patch
git apply diffs/0001-workspace-bootstrap.patch
mkdir -p apps/desktop
git mv src apps/desktop/src
git mv tests apps/desktop/tests
```

如果当前仓库没有 `tests/`，跳过对应命令。如果目录已存在，先确认内容再移动。

## 根 Cargo.toml

变为 virtual workspace manifest：

```toml
[workspace]
resolver = "2"
members = ["apps/desktop"]

[patch.crates-io]
gpui-pre = { path = "vendor/gpui-pre" }
```

不要把 `[patch.crates-io]` 移进 member crate。Workspace root 的 patch 对成员统一生效。

## apps/desktop/Cargo.toml

保持 package 名称 `gollum`，并把原根 manifest 中的 package 元数据、dependencies、dev-dependencies 和 target-specific dependencies 原样迁入。这样 `cargo run -p gollum`、`cargo test -p gollum` 仍然可用。

## 迁移后验证

```bash
cargo metadata --no-deps --format-version 1
cargo check -p gollum
cargo test -p gollum
cargo run -p gollum
```

如果项目环境仍需要旧的 USTC sparse registry override，继续按当前 `AGENTS.md` 的命令行方式传入。不要把个人环境的 registry 源写入共享配置。

## 更新文档与 CI

搜索并更新以下旧路径引用：
- `src/`
- `tests/`
- `cargo run`
- `cargo test`
- `cargo check`

特别检查：
- `AGENTS.md`
- `docs/*.md`
- `.github/workflows/*.yml`
- 开发脚本和发布脚本

CI 进入 virtual workspace 根目录时，建议显式指定 `-p gollum` 或 `--workspace`。

## 后续提取 crate

每次只提取一个边界：
1. 建 crate manifest。
2. 移动模块代码。
3. 明确 `pub` API，减少暴露内部实现。
4. 更新依赖图。
5. 补充单元/集成测试。
6. `cargo check -p <new-crate>`。
7. `cargo check -p gollum`。
8. 完成一个稳定里程碑后再 `cargo check --workspace`。

不要在同一个改动里同时做 Workspace 迁移、重写 UI 架构、引入 Iroh 和媒体栈。
