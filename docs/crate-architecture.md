# Gollum crate 拆分建议

> 当前进度：已完成 Workspace 化（阶段 1）和 `gollum-core` / `gollum-storage` / `gollum-auth` / `gollum-location` 提取（阶段 2、3）；已完成 `gollum-room-protocol` 与 `gollum-call` 的 CallRoom M0（协议 DTO、HTTP/WS 客户端与 `RoomSession` 信令），`gollum-media` 的媒体 M1（帧类型、preview 管线、Nokhwa 摄像头采集与本地预览），CallRoom M2–M6（纯 Rust VP8/Opus 编解码、`gollum-media::webrtc` 适配、`gollum-call` `CallMediaSession` 信令/媒体会话、多人视频布局与聊天、Lobby/房间创建、管理员操作、质量策略与 TURN 刷新、多账号单活动通话阻断与调试面板开关，以及桌面 `CallService`/`CallView`）。`gollum-p2p`、`gollum-transfer` 尚未实现，不在代码库中预创建空 crate。

## 目标

Gollum 未来计划支持 Iroh P2P、文件传输和视频通话。拆 crate 的目标是建立稳定的依赖边界、减少无关代码改动导致的重编译，并使网络和媒体逻辑不依赖 GPUI。

不要为了 crate 数量而拆分。先做 Workspace 化，再根据模块边界逐步提取。

## 建议目标结构

```text
gollum/
├── Cargo.toml                  # virtual workspace root
├── Cargo.lock
├── rust-toolchain.toml
├── apps/
│   └── desktop/
│       ├── Cargo.toml          # package name remains `gollum`
│       └── src/
├── crates/
│   ├── gollum-core/
│   ├── gollum-platform/
│   ├── gollum-auth/
│   ├── gollum-location/
│   ├── gollum-storage/
│   ├── gollum-p2p/
│   ├── gollum-transfer/
│   ├── gollum-media/
│   ├── gollum-room-protocol/
│   └── gollum-call/
└── vendor/
    └── gpui-pre/
```

`gollum-ui` 不一定要立即独立成 crate。第一阶段可以让 `apps/desktop` 继续包含现有 GPUI views、elements、controller 和 app shell。等 UI 边界稳定后，再决定是否抽成 `gollum-ui`。

## Crate 职责

| Crate | 职责 | GPUI 依赖 |
|---|---|---|
| `gollum-core` | ID、基础类型、错误、跨模块事件类型 | 否 |
| `gollum-platform` | OS 能力、系统托盘、平台设备权限适配 | 否 |
| `gollum-auth` | 登录、账号、Session、认证 API | 否 |
| `gollum-location` | LocationService 领域逻辑、Provider、缓存 | 尽量否 |
| `gollum-storage` | 本地持久化、文件布局、序列化 | 否 |
| `gollum-p2p` | Iroh Endpoint、Peer、连接、Relay、协议适配 | 否 |
| `gollum-transfer` | 文件元数据、分块、校验、断点续传 | 否 |
| `gollum-media` | 摄像头/麦克风采集、帧类型、编解码、媒体管线 | 否 |
| `gollum-room-protocol` | CallRoom v1 协议 DTO、消息解析与 fixtures 契约测试 | 否 |
| `gollum-call` | 通话状态、参与者、信令协调、媒体会话生命周期 | 否 |
| `apps/desktop` | GPUI UI、应用生命周期、组合各服务 | 是 |

## 依赖方向

```text
apps/desktop
  ├── gollum-auth
  ├── gollum-location
  ├── gollum-call
  │    ├── gollum-p2p
  │    └── gollum-media
  ├── gollum-transfer
  │    └── gollum-p2p
  ├── gollum-platform
  ├── gollum-storage
  └── gollum-core

gollum-auth      -> gollum-core, gollum-storage
gollum-location  -> gollum-core, gollum-storage
gollum-p2p       -> gollum-core
gollum-media     -> （无内部依赖；`native-camera` feature 启用 nokhwa 与 image；`vp8` feature 启用纯 Rust vp8-encoder；`webrtc` feature 启用 webrtc/rtc 并包含 `vp8`）
gollum-transfer  -> gollum-core, gollum-p2p
gollum-room-protocol -> （无内部依赖）
gollum-call      -> gollum-auth, gollum-room-protocol, gollum-media(webrtc)（M0 信令 + M2 `CallMediaSession`）
```

避免反向依赖：`gollum-p2p` 不应依赖 `gollum-call`；`gollum-media` 不应知道 Iroh；业务 crate 不应依赖 GPUI。

## P2P、文件传输、媒体与通话边界

### `gollum-p2p`

封装 Iroh 的节点、连接和传输能力。不要在 UI 中直接持有 Iroh Endpoint，也不要让 `gollum-media` 依赖 Iroh。

建议内部模块：

```text
gollum-p2p/src/
├── node.rs
├── peer.rs
├── connection.rs
├── relay.rs
├── discovery.rs
└── protocol/
```

先使用 Iroh 实现，不要过早设计一个覆盖所有网络协议的抽象框架。只抽象业务实际使用的能力，例如建立连接、打开可靠双向流、发送 datagram、读取连接状态。

### `gollum-transfer`

负责可靠文件传输：
- 文件元数据和权限确认；
- 分块与流式读写；
- 哈希校验；
- 断点续传；
- 进度和取消；
- 文件落盘策略。

文件传输与实时媒体可以复用 Peer/Endpoint，但应使用独立的应用协议和流，避免大文件流量阻塞控制消息或媒体数据。

### `gollum-media`

负责媒体设备和媒体数据处理：
- 摄像头、麦克风设备枚举；
- 采集与时间戳；
- 统一帧格式；
- 编码、解码；
- 音频处理；
- 屏幕采集（未来扩展）。

`nokhwa` 可作为摄像头采集适配器之一。当前 `gollum-media` 已含 `core` / `pipeline`（含 `dimensions_for_short_side` / `scale_frame_to_short_side` 帧缩放）/ `capture`、纯 Rust VP8 编解码 `codec`（`vp8` feature，使用 `vp8-encoder` / `vp8-decoder`，无需 libvpx/pkg-config）、纯 Rust Opus 编解码（`opus` feature，`opus-rs`）、独立音频管线 `audio`（`cpal` 采集/播放、`RemoteAudioMixer`）以及 `webrtc` 适配（`webrtc` feature，`WebRtcPeer`，含 `set_video_max_bitrate` 与 outbound quality-limitation 统计）。不要把 GPUI 纹理或 Iroh 连接对象放入媒体领域类型。

### `gollum-call`

负责通话领域：
- Calling / Ringing / Connecting / Connected / Reconnecting / Ended / Failed 状态；
- 呼叫、接听、拒绝、挂断；
- 信令和媒体协商；
- 参与者状态；
- 媒体轨道启停；
- 网络重连与会话恢复。

`gollum-call` 协调信令会话与媒体会话生命周期，但不实现底层采集或 WebRTC 协议细节（委托给 `gollum-media::webrtc`）。当前已实现 CallRoom HTTP/WS、`RoomSession` actor 与重连状态机（M0），以及 `media::CallMediaSession`（M2：PeerMap、offer/answer、glare、candidate 队列、ICE restart、TURN 回退、VP8 编码线程、stats/relay-state；M3 远端视频聚合；M4 音频传输与音频优先策略；M5 聊天、管理员命令、`VideoQualityController` 质量策略、帧缩放与 sender `maxBitrate`、TURN 临期刷新）；协议 DTO 独立在 `gollum-room-protocol`。

## 传输协议提示

文件传输和实时媒体的数据特性不同：

- 文件传输优先保证完整性、顺序、校验和恢复能力。
- 实时音视频优先考虑延迟、抖动、丢包和拥塞控制。

Iroh 的可靠 Stream 可用于控制信令和文件传输。实时媒体是否使用 QUIC Datagram、WebRTC/RTP 或其他方案，应通过端到端延迟、丢包、拥塞和平台支持的原型测试决定。Datagram 不提供可靠交付，需要应用层自行处理必要的媒体时序和丢包策略。

不要把“通过 QUIC 发送摄像头帧”直接等同于完整的视频通话栈；音频设备、编解码、回声消除、抖动缓冲、码率适配和媒体同步同样重要。

## Feature 与编译隔离

重型依赖按需启用，例如：

```toml
[features]
default = []
camera = ["dep:nokhwa"]
```

不要让整个 Workspace 默认启用所有媒体后端。按平台启用必要依赖，并确保 feature 组合在 CI 中有覆盖。

## 何时拆 crate

适合拆分：
- 模块有清晰、稳定的公共 API；
- 模块可独立测试；
- 重型依赖或平台依赖需要隔离；
- 变更频率与其他模块差异明显；
- 未来可能复用或替换实现。

暂时不适合拆分：
- 只是把一个目录换成 crate；
- 模块之间共享大量私有类型；
- 每次改一个公共类型都会牵动全部 crate；
- 拆分只增加跨 crate 的样板代码。

## 建议迁移顺序

1. Workspace 化，保持现有单 package 行为不变。
2. 提取 `gollum-core`、`gollum-storage`。
3. 提取 `gollum-auth`、`gollum-location`。
4. 建立 `gollum-p2p`，先实现连接与控制通道。
5. 建立 `gollum-transfer`，实现可靠文件传输。
6. 建立 `gollum-media`，实现设备采集和媒体管线。
7. 建立 `gollum-call`，组合 P2P 与 Media。
8. 最后评估是否将 GPUI UI 独立成 `gollum-ui` crate。
