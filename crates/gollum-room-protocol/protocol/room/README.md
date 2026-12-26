# CallRoom 共享协议 schema

- 版本：`v1`
- 规范文件：[`v1/room-protocol.schema.json`](./v1/room-protocol.schema.json)（JSON Schema 2020-12）
- 示例消息：[`v1/fixtures/`](./v1/fixtures/)
- 配套文档：[`../signaling-protocol.md`](../signaling-protocol.md)、[`../rust-client-integration.md`](../rust-client-integration.md)

## 目的

将 CallRoom 的 HTTP 请求/响应和 WebSocket 消息定义成中立的 JSON Schema，让 TypeScript（dashboard）与 Rust（gollum）使用同一份字段名、枚举值和消息结构，避免两端各自手写类型后漂移。

## 约定

- JSON 字段统一使用 `camelCase`。
- 时间使用 ISO-8601 UTC 字符串（例如 `2026-12-23T01:00:00.000Z`）。
- WebSocket 顶层消息通过 `type` 区分；`signal` 的负载通过 `data.kind` 区分。
- 新增字段必须向后兼容；删除或重命名字段需要升版本（`v2`）。
- 客户端应忽略未知字段和未知消息类型；服务端对未知客户端 `type` 返回 `error`。

## 当前校验层级

Dashboard 在 CI 中通过两层校验约束实现与 schema 一致：

1. **fixtures 契约测试**（`tests/room-protocol.test.mjs`，`npm run test:contract`）
   - 校验 `v1/fixtures/*.json` 全部符合 schema；
   - 校验客户端/服务端消息类型都有 fixture 覆盖，且非法消息被拒绝。
2. **真实 Worker 集成契约测试**（`tests/room-integration.test.mjs`，`npm run test:integration`）
   - 构建产物经 `wrangler dev --local` 启动真实 Worker + Durable Object + D1；
   - 真实调用 `GET/POST /api/rooms`、`/api/rooms/:id/join`、`/api/turn-credentials` 与 `/api/rooms/:id/ws`；
   - 每条 HTTP 响应和 WebSocket 入站消息都用同一份 `room-protocol.schema.json` 校验；
   - 同时断言业务语义（密码/容量错误、管理员离开转移、`quality-policy` 重算、关闭码等），避免“schema 合法但行为错误”。

`npm run verify` 依次执行 `test:contract` → `build` → `test:integration`，GitHub Actions 的 `verify` 任务使用同一顺序，全部通过后才进入 deploy。

### 已知局限

- `src/lib/room/types.ts` 等服务端/客户端 TypeScript 类型仍是手写的，没有从 schema 自动生成，编译期仍可能漂移；运行时由上述集成测试在 CI 中拦截真实响应的结构偏差。
- fixtures 只覆盖协议消息结构，不覆盖浏览器端 WebRTC 行为（实际连通性、码率自适应等）。

## 代码生成与校验建议

1. **Rust**
   - 在 gollum 的 `crates/gollum-room-protocol` 中使用 [`typify`](https://crates.io/crates/typify) 在 `build.rs` 从 `room-protocol.schema.json` 生成 `serde` 类型；
   - 用 `v1/fixtures/*.json` 做反序列化快照测试；
   - 若不希望引入 `typify`，也可以手写与 schema 一一对应的 `serde` 类型，但必须用同一批 fixtures 做契约测试。
2. **TypeScript**
   - 当前 `src/lib/room/types.ts` 与页面内消息处理是手写类型，可逐步改为由 schema 生成（例如 `json-schema-to-typescript`）或保留手写并通过上述集成测试校验；
   - 至少应保证真实 Worker 发出的消息通过共享 schema 校验。
3. **CI**
   - dashboard：`test:contract` + `build` + `test:integration`；
   - gollum：`cargo test` 解析 `fixtures`；
   - 任一端修改协议时同步更新 `v1` schema 和 fixtures。

## 版本附带项

- `v1` 对应 `docs/room/signaling-protocol.md` 当前实现。
- 协议目前没有显式版本字段；可在后续兼容扩展时向 `room-state` 增加可选 `protocolVersion` 字段（默认 `1`）。

## 发布到独立 protocol 仓库

Dashboard 中的 `docs/room/protocol` 是唯一维护源，目录结构保持不变。CI 在 main 分支 `verify` 通过后会执行 `sync-protocol` 任务：

- 将 `docs/room/protocol/**` 同步到独立仓库的 `room/` 目录（使用 `rsync --delete`，删除的文件也会同步删除）；
- 若 `room/` 无差异则跳过；有差异则自动提交并推送，提交信息包含 dashboard 的 commit SHA；
- 目标仓库默认是 `<repository_owner>/protocol`，可通过仓库 Variable `PROTOCOL_REPO` 覆盖；
- 需要在本仓库配置 Secret `PROTOCOL_SYNC_TOKEN`，该 token 需对目标仓库拥有 `Contents: Read and write` 权限（fine-grained PAT 或 GitHub App installation token）。

同步后的协议仓库结构：

```text
protocol/
└── room/
    ├── README.md
    └── v1/
        ├── room-protocol.schema.json
        └── fixtures/*.json
```
