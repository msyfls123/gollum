# 验证清单

## Zed

- [ ] 合并 Rust Analyzer 设置，而不是覆盖整个 Zed settings。
- [ ] 保存配置后重启 Rust Analyzer。
- [ ] 保存 Rust 文件时不再自动触发 workspace-wide Cargo check。
- [ ] 手动运行 `editor: run flycheck` 时可以获取 Cargo 诊断。
- [ ] 检查 Agent 编辑时 Zed 不再频繁启动 Cargo 检查。

## Agent Cargo wrapper

- [ ] `python scripts/cargo_agent.py --version` 可运行。
- [ ] `python scripts/cargo_agent.py check -p gollum` 可运行。
- [ ] 并行启动两个 wrapper 命令时，第二个会等待锁。
- [ ] 结束或中断进程后，锁会由操作系统释放。
- [ ] 不把 wrapper 的互斥能力误认为能锁住所有 Cargo 进程。

## Workspace

- [ ] `cargo metadata --no-deps --format-version 1` 成功。
- [ ] `cargo check -p gollum` 成功。
- [ ] `cargo test -p gollum` 成功。
- [ ] `cargo run -p gollum` 成功。
- [ ] `Cargo.lock` 保留在 Workspace 根。
- [ ] `rust-toolchain.toml` 保留在根目录。
- [ ] 根 `[patch.crates-io] gpui-pre` 保留。
- [ ] CI、文档、AGENTS.md 的路径引用已更新。
- [ ] GPUI / gpui-kit 版本对齐未改变。
- [ ] Tokio Runtime 生命周期约束未改变。

## 性能测量

在修改前后分别记录：
- Zed 保存文件到诊断稳定的时间；
- Agent 执行 package check 的耗时；
- Agent 执行 workspace check 的耗时；
- Cargo 进程数量和 CPU 峰值；
- `target` 目录大小。

不要只凭主观感觉判断优化是否有效。
