# Zed 与 Agent 的 Cargo 资源协调

## 推荐默认策略

1. Zed 保留 Rust Analyzer 的语法分析、补全、跳转和类型信息能力。
2. 关闭保存时自动 Cargo 检查，避免每次保存都触发 `cargo check --workspace --all-targets`。
3. Agent 完成一个逻辑修改单元后再运行一次检查。
4. Agent 发起的 Cargo 命令通过 `scripts/cargo_agent.py` 串行执行。
5. 需要集成验证时再执行 workspace 级别检查。

Zed 官方文档说明，Rust Analyzer 默认的 `checkOnSave` 会在保存 buffer 时触发 Cargo 检查；默认可能带上 `--workspace --all-targets`。关闭后仍可手动运行 Flycheck 获取 Cargo 诊断，但部分依赖编译器输出的诊断会减少。

## Zed 设置

将 `zed/settings-snippet.jsonc` 的内容合并进 Zed 用户 `settings.json`：

```jsonc
{
  "lsp": {
    "rust-analyzer": {
      "initialization_options": {
        "checkOnSave": false,
        "cargo": {
          "allTargets": false
        },
        "check": {
          "workspace": false
        },
        "diagnostics": {
          "experimental": {
            "enable": true
          }
        }
      }
    }
  }
}
```

说明：

- `checkOnSave: false` 是主要开关。关闭后，下面的 `allTargets` 和 `workspace` 不会影响自动检查，因为自动检查已关闭。
- 如果不想完全关闭自动检查，可以改为 `checkOnSave: true`，同时保留 `allTargets: false` 与 `workspace: false`，把检查范围收窄。
- `diagnostics.experimental.enable` 可能提供更多不依赖 Cargo 检查的诊断，但实验性诊断可能出现误报；遇到误报可关闭。
- 修改 `initialization_options` 后，需要重启 Rust Analyzer / 对应语言服务器。

手动刷新 Cargo 诊断：在 Rust 文件中运行 Zed 命令 `editor: run flycheck`。也可以使用 `editor: cancel flycheck` 或 `editor: clear flycheck`。

## 是否给 Rust Analyzer 单独 target 目录？

可选配置：

```jsonc
{
  "lsp": {
    "rust-analyzer": {
      "initialization_options": {
        "rust": {
          "analyzerTargetDir": "target/rust-analyzer"
        }
      }
    }
  }
}
```

优点：
- Rust Analyzer 与 Agent 的 target 产物隔离。
- 某些情况下可以减少共享 target 目录造成的锁等待或产物互相影响。

代价：
- 两套 target 缓存不能充分复用。
- 可能重复编译依赖，增加磁盘占用和总 CPU 消耗。
- 它不是减少总编译量的首选方案。

因此，Gollum 的默认建议是先关闭 `checkOnSave`，暂时共享 Cargo target。只有确认共享 target 锁等待是主要瓶颈、且磁盘空间充足时，再启用独立目录进行 A/B 测试。

## Agent 命令

推荐：

```bash
python scripts/cargo_agent.py check -p gollum
python scripts/cargo_agent.py test -p gollum
python scripts/cargo_agent.py build -p gollum
```

Workspace 化并拆 crate 后：

```bash
python scripts/cargo_agent.py check -p gollum-p2p
python scripts/cargo_agent.py check -p gollum-media
python scripts/cargo_agent.py check -p gollum-call
python scripts/cargo_agent.py check --workspace
```

包装器用 OS 文件锁保证通过该脚本启动的 Agent Cargo 命令一次只运行一个。它不会拦截 Zed、终端中直接运行的 Cargo 或 CI，因此仍需配合关闭自动检查和团队约定。

## Cargo jobs

`.cargo/config.toml.example` 提供：

```toml
[build]
jobs = 4
```

`jobs` 限制 Cargo 并行编译任务数。它会影响使用该仓库配置的所有 Cargo 构建，包括 Rust Analyzer 和 Agent，不是“只限制 Agent”的开关。

建议按实际 CPU 核数、内存、磁盘和工作负载测试 2、4 或默认值。设置过低会拖慢单次构建；设置过高会使桌面响应变差。
