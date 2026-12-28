# 媒体与视频通话设计（Media / CallRoom）

> 状态：M0–M6 已实现。M0 包含 `gollum-room-protocol` 与 `gollum-call` 的 CallRoom HTTP/WS + `RoomSession` 信令（含假 HTTP/WS 集成测试）；M1 包含 `gollum-media` 的帧类型、preview 管线、Nokhwa 摄像头采集与桌面端 `CallView` 本地预览；M2 实现 VP8 单向视频（Rust → Browser）；M3 实现远端 VP8 接收/解码与渲染；M4 实现 Opus 音频双向传输、麦克风采集/静音、远端混音播放与音频优先带宽策略；M5 实现多人视频网格/spotlight、房间聊天与响应式聊天布局（宽窗口在视频右侧、窄窗口在视频下方）、Lobby 房间列表/创建、管理员转移/关闭房间、quality-policy 强制与自适应分辨率/码率、重连与关闭状态 UI，以及 TURN 凭据 `expiresAt - 5 分钟` 临期刷新；M6 实现平台权限文案/打包配置（macOS `Info.plist` 用途说明）、多账号单活动通话阻断与窗口安全释放、房间信息条上的调试统计 `Popover`、掉帧统计与英文错误文案统一。发布构建按当前决策保持未签名（不配置 macOS/Windows 签名证书）；真实权限弹窗、长时 soak 与真实网络/设备联调仍需按 10.2 手动验收。房间密码重置因服务端暂无 REST API 暂不实现，TURN 刷新当前只作用于后续新建 Peer（已有 Peer 的 ICE restart 仍复用创建时的 ICE 配置），AEC/NS/AGC 仍为后续优化。后续实现时按本方案逐步落地，并同步更新 `docs/crate-architecture.md` 与 `AGENTS.md`。

## 1. 目标与范围

### 1.1 目标

- 在 gollum 桌面端中，通过现有 ebichu 账号 session 加入 Web 端已有的 CallRoom，与浏览器端互通音视频、聊天和成员状态。
- 复用 Web 端现有 Cloudflare Worker + Durable Object + WebRTC mesh 协议，**不修改服务端协议，不另造 SDP / Offer / Answer / ICE JSON Schema**。
- 建立可替换、可测试的本地媒体链路：

  ```text
  Nokhwa / Screen Capture -> VideoFrame -> Processing -> Encoder
    -> WebRTC Track -> ICE/DTLS-SRTP -> Browser

  VideoFrame -> latest-frame preview channel -> GPUI
  Browser -> WebRTC remote track -> Decoder -> VideoFrame -> GPUI
  ```

- 摄像头/麦克风采集与 PeerConnection 解耦：本地预览、多 Peer 发送和未来录制可以共享同一采集源。
- 媒体采集、编解码、WebRTC 和房间会话逻辑保持 GPUI-free，便于单独测试和避免无关重编译。
- 所有用户可见文本使用英文；UI 使用 `gpui-kit` 组件和主题 token。
- 第一版面向 macOS 和 Windows；Linux 作为后续平台按同一接口扩展。

### 1.2 非目标（规划期内不做）

- 不自研 RTP、SRTP、ICE、DTLS、拥塞控制或 jitter buffer 协议栈。
- 不把 iroh P2P 和 WebRTC 统一成一个泛化 `Transport::send(bytes)`；WebRTC 承载实时音视频，iroh 承载文件/应用数据（沿用 starter ADR-003）。
- 不把 GPUI 类型、`MapView`、纹理句柄、iroh 对象放入 `gollum-media` 领域类型。
- 不把摄像头物理设备的生命周期绑定到单个 `PeerConnection`。
- 不实现服务器媒体转发/录制；CallRoom 仍是 2–4 人 full mesh，TURN 只做加密包中继。
- 第一版不做 SFU、Simulcast/SVC、硬件编码、屏幕共享、虚拟背景、自定义昵称/头像上传。
- 第一版不引入 Google libwebrtc C++ FFI 或 GStreamer 运行时作为主媒体栈；保留在媒体适配器后作为后续备选。
- 不实现 CallRoom 密码重置的桌面端接口：Web 端 `room.resetPassword` 目前是 Astro Action，Rust 侧暂不假设存在对应 REST API；后续如需要由服务端补充 HTTP API 后再接入。

## 2. 关键架构决策（沿用 starter ADR）

| ADR | 决策 | 对 gollum 的约束 |
| --- | --- | --- |
| ADR-001 | 采集独立于 PeerConnection | `MediaService` 持有采集源；Peer 只挂载/移除轨道，不拥有摄像头 |
| ADR-002 | 预览与编码队列分离 | 预览用 latest-frame `watch`，编码用有界 `mpsc`；UI 卡顿不会阻塞编码，网络拥塞不会积压预览旧帧 |
| ADR-003 | WebRTC 与 iroh 分离 | 视频通话走 WebRTC/RTP；未来 iroh 仅用于 P2P 文件/应用数据 |
| ADR-004 | 复用现有 JSON Schema | 使用 CallRoom protocol v1 DTO，不再引入第二套信令 schema |
| ADR-005 | 先跑通单向视频 | 首个垂直切片是 `Nokhwa -> VideoFrame -> VP8 -> TrackLocalStaticSample -> WebRTC -> Browser` |
| ADR-006 | 房间会话由 actor 串行化 | `RoomSession` 独占 WebSocket 和 PeerConnection 集合；GPUI 通过命令/事件通道交互，不直接持有底层对象 |
| ADR-007 | 第一版单个活动通话 | 进程级 `CallService`/`MediaService` 管理设备租约；多窗口/多账号同时通话留到后续，避免摄像头抢占和复杂资源竞争 |
| ADR-008 | 首版媒体引擎与 codec 确定 | 使用 `webrtc` crate（webrtc-rs）0.21.5 + VP8（M2/M3 实际采用纯 Rust `vp8-encoder` / `vp8-decoder`，无 libvpx 原生依赖）+ Opus（M4 实际采用纯 Rust `opus-rs 0.1.42`，无 libopus/CMake/pkg-config 依赖）；H.264/VP9/AV1 与 Google libwebrtc FFI 暂不进入第一版 |

## 3. 与 Web CallRoom 对齐的契约基线

### 3.1 参考来源

Web 端契约以 dashboard 仓库中的以下文档和 schema 为准：

- `docs/room/README.md`：CallRoom 产品需求、架构、房间规则、媒体策略
- `docs/room/signaling-protocol.md`：WebSocket 消息与关闭码
- `docs/room/rust-client-integration.md`：Rust 客户端接入方案
- `docs/room/protocol/v1/room-protocol.schema.json` 与 `fixtures/*.json`：规范 JSON schema 与样例
- `docs/room/implementation-audit.md`：文档与实现差异、已知限制

gollum 侧应把这套 schema 和 fixtures 作为契约测试输入（复制/快照到仓库内，不依赖本地 sibling 仓库路径）。starter 的 `examples/browser-peer/README.md` 提供浏览器侧最小协商示例；其中 `sendSignal(...)` 与示例 `type` 只是映射示意，实际字段以 CallRoom schema 为准，不要用示例替代既有协议。

### 3.2 服务端端点与环境

| 能力 | HTTP API | 说明 |
| --- | --- | --- |
| 房间列表 | `GET /api/rooms` | 返回 `{ rooms: RoomSummary[] }` |
| 创建房间 | `POST /api/rooms` | 请求体 `CreateRoomRequest`，返回 `{ room }` |
| 加入房间 | `POST /api/rooms/:id/join` | 请求体 `{}` 或 `{ "password": "..." }`，返回 `JoinResponse` |
| WebSocket 信令 | `GET /api/rooms/:id/ws`（Upgrade） | 建立实时信令连接 |
| TURN 凭据 | `GET /api/turn-credentials` | 返回 4 小时有效期的 `TurnCredentials` |

- 生产环境统一使用 `https://dashboard.ebichu.cc` 与 `wss://dashboard.ebichu.cc`。
- gollum 默认只配置生产域名；不要新增 `localhost` 开发端点 fallback。测试或调试通过可注入的 base URL 指向本地假服务器或 staging，自动化测试不得访问真实 `dashboard.ebichu.cc`。
- 房间 id 来自房间列表或用户输入；密码只保存在内存中，不写入 `settings.json`、日志或崩溃报告。
- 房间上限 4 人（`maxParticipants` 2–4），full mesh，每个客户端最多与 3 个其他成员建立 `PeerConnection`。

房间创建输入限制（与 dashboard `ROOM_LIMITS` 对齐）：

- 房间名：去除首尾空白后 1–50 字符
- `maxParticipants`：2–4（创建者算 1 人）
- 密码：可选，非空时 4–64 字符
- 房间名、人数和密码错误映射到英文 UI 校验提示

### 3.3 鉴权与会话

- 复用 `gollum-auth` 已持久化的 ebichu session cookie：`__Secure-ebichu_session`。
- HTTP 请求与 WebSocket 握手都在对应 dashboard host 上携带完整 `Cookie` header；WebSocket 不能依赖浏览器同源行为，必须在客户端请求构造时显式注入。
- 401 表示会话失效：通过 gollum 现有登录/账号机制提示重新登录，不把 token 放入 URL query。
- 禁止把 ebichu cookie 发送给 TURN 服务器、STUN 服务器、`ipinfo.io` 或其他第三方域名；媒体 crate 只接收 ICE server 配置，不接触 cookie。
- 日志和错误提示中不得包含 cookie、session token、房间密码、完整 SDP 或任何 TURN shared secret。

### 3.4 协议数据约定

- 字段统一 camelCase；时间使用 ISO-8601 UTC 字符串；顶层消息通过 `type` 区分。
- 顶层消息推荐先反序列化为“`type` + 原始 payload”再分发；遇到未知 `type` 只记录日志并忽略，不中断 WebSocket。
- `room-state.self` 映射到 Rust 时需 `#[serde(rename = "self")] pub self_: ParticipantPresence` 或等价处理，避免 Rust 关键字。
- `signal.data.kind` 区分 `offer` / `answer` / `ice-candidate`。
- `IceCandidateInit` 的 `sdpMid`、`sdpMLineIndex`、`usernameFragment` 可为 `null` 或缺失。
- `participant-left.newAdminUserId` 可缺失。
- 聊天文本最大 2000 字符；服务端频率限制约每秒 5 条；单条 WebSocket 消息上限 32KB。
- 服务端不发送 `end-of-candidates`，客户端按 trickle ICE + 连接状态判断，不依赖该事件。
- 服务端当前只回显 `ping` 为 `pong`，不启用心跳超时 `4008`；Rust 可用 `ping` 记录 RTT，但断线处理仍以 WebSocket close + 15 秒服务端宽限为准。
- 协议 DTO 与 fixtures 契约测试已提取为独立 `gollum-room-protocol` crate（随 M0 落地），schema 与 fixtures 固定在 `crates/gollum-room-protocol/protocol/room/`。

### 3.5 消息清单与客户端职责

客户端 -> 服务端：

| 消息 | 发送时机 | 处理要求 |
| --- | --- | --- |
| `signal` | 发起/应答协商、ICE candidate 产生 | `offer`/`answer` 带 `sdp`；`ice-candidate` 带 `candidate`；只发送给指定 `to` |
| `chat` | 用户发送文本 | 本地先校验 trim、非空、≤2000 字符 |
| `media-state` | 本地媒体就绪、摄像头/麦克风开关变化 | 初始媒体就绪后也发送一次；members 加入/`room-state` 时同步 |
| `relay-state` | 当前选中 candidate pair 是否走 TURN 发生变化 | 仅在状态变化时发送；基于所有已连接 Peer 汇总 |
| `leave` | 用户主动离开 | 发送后等待短暂确认再关闭 WebSocket/本地媒体 |
| `set-admin` | 管理员转移管理员 | 只有管理员可操作；失败展示 `error` |
| `close-room` | 管理员关闭房间 | 只有管理员可操作；收到 `room-closed` 后停止重连和媒体 |
| `ping` | 可选 | 用于 RTT 统计；不依赖服务端心跳超时 |

服务端 -> 客户端：

| 消息 | 处理要求 |
| --- | --- |
| `room-state` | 重置房间、成员在线列表、自己身份和最近聊天（最近 100 条）；**不主动向在线成员发 offer**；清理不在线的旧 Peer |
| `participant-joined` | **已有成员立即向新成员发起 offer**；关闭旧 Peer（若有）后新建 Peer 并加入本地轨道或 recvonly transceiver |
| `participant-left` | 关闭对应 Peer，清理解码器/渲染状态；若带 `newAdminUserId` 更新管理员 |
| `admin-changed` | 更新管理员和完整成员列表 |
| `signal` | 按 `from` 路由到对应 Peer；忽略自己或房间外消息 |
| `chat` | 用 `message.id` 去重；本地保留最近 200 条 |
| `media-state` | 更新对应成员摄像头/麦克风占用 UI 状态 |
| `room-closed` | 停止重连、关闭全部 Peer、停止本地媒体，展示关闭原因 |
| `quality-policy` | 应用强制/自适应分辨率策略（见 §5.6） |
| `error` | 展示 `code`/`message`，不主动断开连接（除非随后 WebSocket 关闭） |
| `pong` | 可选记录心跳 RTT |

### 3.6 HTTP 与 WebSocket 错误/关闭码

加入房间错误映射：

| HTTP 状态 / code | 处理 |
| --- | --- |
| `401 UNAUTHORIZED` | 会话失效，引导重新登录后重试 |
| `404 ROOM_NOT_FOUND` | 房间不存在 |
| `409 ROOM_CLOSED` | 房间已关闭 |
| `409 ROOM_FULL` | 房间人数已满 |
| `403 PASSWORD_REQUIRED` | 显示密码输入框 |
| `403 INVALID_PASSWORD` | 提示密码错误，保留输入框 |
| `400 BAD_REQUEST` / `500 INTERNAL_ERROR` | 展示可重试错误，不泄露服务端细节 |

WebSocket 关闭码：

| 关闭码 | 含义 | 客户端行为 |
| --- | --- | --- |
| `1000` | 正常关闭 | 不重连 |
| `4001` | 房间被管理员关闭 | 不重连，停止媒体 |
| `4002` | 房间因无人自动关闭 | 不重连，停止媒体 |
| `4003` | 已离开/被移除 | 不重连，回到房间列表 |
| `4004` | 身份失效/未授权 | 不重连，要求重新登录 |
| `4005` | 同一用户新连接替换旧连接 | 不重连，提示已在其他窗口/客户端打开 |
| 其他/网络异常 | 连接中断 | 指数退避重连：1s、2s、4s、8s、10s 封顶；服务端保留 15 秒 participant 宽限 |

重连成功后：

1. 收到新的 `room-state` 并重置成员/聊天快照；
2. 其他成员会收到 `participant-joined` 并重新向本端发起 offer；
3. 本端按新成员接收方逻辑重建/接受 PeerConnection；
4. 如果本地媒体仍可用，复用已有采集源和轨道，避免重复申请摄像头权限。

## 4. Crate 与模块划分

### 4.1 Starter 到 gollum 的映射

starter 的四个媒体 crate 在当前阶段不直接照搬为四个独立 crate；gollum 已有 `docs/crate-architecture.md` 规划的 `gollum-media` / `gollum-call` 边界，先按模块边界落地，重依赖需要隔离时再拆：

| starter 模块 | 规划落位 | 说明 |
| --- | --- | --- |
| `media-core` | `crates/gollum-media/src/core/` | 帧、时间戳、格式、编码配置、错误；无 GPUI/Tokio/WebRTC/Nokhwa 依赖 |
| `media-pipeline` | `crates/gollum-media/src/pipeline/` | preview latest-frame + encoder bounded queue；可使用 Tokio sync channel |
| `media-capture-nokhwa` | `crates/gollum-media/src/capture/` | Nokhwa 适配、采集线程、格式转换；按 feature 启用 |
| `media-webrtc` | `crates/gollum-media/src/webrtc/` | `webrtc` crate 适配；重依赖隔离点 |
| `call-core` / signaling integration | `crates/gollum-call/` | HTTP/WS、CallRoom 协议 DTO、RoomSession actor、PeerMap、质量策略 |
| browser-peer 握手说明 | `gollum-call` 测试与联调文档 | 浏览器仍是独立 Web 客户端；Rust 按同一 schema 互通 |
| GPUI 预览/渲染/通话 UI | `apps/desktop/` | `business` 适配、`views` 页面、`elements` 复用组件 |

规划目录示意（实现时再创建）：

```text
crates/
├── gollum-media/
│   └── src/
│       ├── lib.rs
│       ├── core/        # VideoFrame / AudioFrame / Encoded* / PixelFormat / MediaTimestamp
│       ├── pipeline/    # VideoFanout / latest-frame preview / bounded encoder queue
│       ├── capture/     # NokhwaCamera、设备枚举、权限、采集线程
│       ├── codec/       # VP8 / Opus 编解码适配（后续 H.264/VP9/AV1）
│       ├── audio/       # 采集/播放、jitter buffer、AEC/NS 规划
│       ├── webrtc/      # webrtc-rs PeerConnection/Track 适配
│       └── stats.rs     # getStats 分析、RTP 指标
└── gollum-call/
    └── src/
        ├── lib.rs
        ├── protocol.rs  # CallRoom v1 DTO / serde / fixtures 测试
        ├── http.rs      # /api/rooms、join、turn-credentials
        ├── ws.rs        # tokio-tungstenite 握手、重连、关闭码
        ├── session.rs   # RoomSession actor、命令/事件、房间状态机
        ├── peer.rs      # PeerMap、offer/answer、glare、ICE 队列、ICE restart
        ├── quality.rs   # relay-state、quality-policy、自适应分辨率
        └── model.rs     # UI 可消费的房间/成员/聊天快照
```

`apps/desktop/src/` 规划/现状：

- `business/media.rs`：GPUI `Entity` 包装 `gollum-media` 采集/预览/设备租约（M1 已实现；M2 增加相机帧 `broadcast` 输出）
- `business/call.rs`：GPUI `Entity` 包装 `gollum-call::CallMediaSession`（M2 已实现：单活动通话、状态/事件桥接、帧转发、加入/离开）
- `views/call.rs`（或 `views/call/`）：房间列表、创建/加入、通话中页面（M1 已落地本地摄像头预览；M2 已落地房间加入与状态/调试面板）
- `elements/`：`video_tile`、`volume_meter`、`participant_list` 等可复用元素

M1 实际布局：`crates/gollum-media/src/core/mod.rs`（帧/格式/时间戳/校验）、`crates/gollum-media/src/pipeline.rs`（preview latest-frame + 有界 encoder queue）、`crates/gollum-media/src/capture/mod.rs`（采集会话/线程/事件/统计）与 `capture/nokhwa.rs`（`native-camera` feature 下的 Nokhwa 适配与 BGRA32 转换）。

M2 实际布局：`crates/gollum-media/src/codec/vp8.rs`（纯 Rust `vp8-encoder` 适配，`vp8` feature）、`crates/gollum-media/src/webrtc/{mod.rs,peer.rs}`（`WebRtcPeer`，`webrtc` feature 且隐含 `vp8`）、`crates/gollum-call/src/media.rs`（`CallMediaSession` / PeerMap / TURN 回退 / VP8 编码线程 / stats+relay-state）、`apps/desktop/src/business/call.rs`（`CallService`）与 `apps/desktop/src/views/call.rs`（加入表单、relay-only 开关、状态与调试统计）。

M3 实际布局：`crates/gollum-media/src/codec/vp8_decode.rs`（纯 Rust `vp8-decoder` 适配，`vp8` feature）、`crates/gollum-media/src/webrtc/vp8_rtp.rs`（RTP → VP8 access unit 组帧）、`WebRtcPeer::subscribe_remote_video()` latest-frame `watch`、`CallMediaSession::subscribe_remote_videos()`（按 user id 映射）、`CallService::remote_previews()`（BGRA `RenderImage` 缓存）与 `CallView` 远端视频 tile 网格（无帧时显示头像及 `Camera off` / `Waiting for video...`）。

M4 实际布局：`crates/gollum-media/src/codec/opus.rs`（纯 Rust `opus-rs 0.1.42` 编解码，`opus` feature，`OpusAudioEncoder` / `OpusAudioDecoder`）、`crates/gollum-media/src/audio/`（`converter.rs` 设备格式与 20ms 48kHz stereo 帧互转、`mixer.rs` 每 Peer 解码/重排/PLC/混音的 `RemoteAudioMixer`、`input.rs` cpal 麦克风采集 `audio` feature、`output.rs` cpal 播放队列 `audio` feature）、`crates/gollum-media/src/core/mod.rs` 音频类型与常量（`AudioFrame`、`EncodedAudioFrame`）、`WebRtcPeer` 的本地 Opus track 与远端音频包接收、`CallMediaSession` 的 `gollum-opus-encoder` 专用线程、音频优先策略、`AudioFrameSink`、`take_remote_audio()`、`apps/desktop/src/business/audio.rs`（`AudioService`）、`CallService` 的麦克风帧转发/远端播放任务与 `CallView` 麦克风控制、音量显示与音频降级提示。

### 4.2 依赖方向

```text
apps/desktop (GPUI)
  ├── gollum-media (Entity 适配 + 预览渲染 + 帧广播)
  ├── gollum-call (RoomSession + CallMediaSession / PeerMap)
  │     ├── gollum-media (feature `webrtc`，隐含 `vp8`)
  │     ├── gollum-room-protocol
  │     └── session/cookie 注入（复用 gollum-auth 的 SessionCookie 类型）
  └── gollum-auth / gollum-storage / gollum-location

gollum-media -> (无 GPUI、无 WebRTC 上层业务、无 iroh；可选 `native-camera` / `vp8` / `opus` / `audio` / `webrtc` feature)
gollum-call  -> gollum-auth, gollum-room-protocol, gollum-media(webrtc)；不依赖 GPUI、不直接操作设备
```

约束：

- `gollum-media` 不依赖 `gpui`、`gpui-kit`、`gollum-auth`、`gollum-call`。
- `gollum-call` 不依赖 GPUI；不自己创建窗口、不直接调用 `NokhwaCamera`/`cpal` 设备 API，只通过 `gollum-media` 的抽象控制采集/编解码。
- `webrtc`、`nokhwa` 等重型/平台依赖按 feature 引入，不让整个 workspace 默认启用所有媒体后端。当前 `gollum-media` 默认 feature 为空；`native-camera` 用于桌面相机，`vp8` 启用纯 Rust VP8，`webrtc` 启用 webrtc-rs 并隐含 `vp8`。`gollum-call` 固定启用 `gollum-media/webrtc`；桌面端启用 `native-camera` + `webrtc`，因此 workspace 构建会编译媒体栈（M2 已接受）。
- 复用当前 workspace 根 `Cargo.toml`，不要把 starter 根 `Cargo.toml` 或 `patches/Cargo.toml.workspace.patch` 复制覆盖现有项目；当前项目已迁到 virtual workspace + `apps/desktop`。
- `Cargo.lock` 继续保留在 workspace 根，不为单个 media crate 生成独立 lockfile；引入新依赖后检查 lockfile diff，避免无意升级 GPUI 或其他大依赖。
- 如果 `webrtc` 编译时间影响普通 UI 迭代，优先保持 `gollum-call` 和 `gollum-media` 独立 crate，必要时再把 `gollum-media` 拆出 `gollum-media-webrtc` 或 `gollum-media-core`。
- WebRTC / Tokio 运行时需要保持存活：任何 `PeerConnection`、Track、异步任务存在期间，其所属 Tokio runtime 不得先被 drop。

## 5. 媒体管线设计

### 5.1 端到端链路

发送：

```text
Camera (Nokhwa blocking capture thread)
  -> CaptureFrame (backend-owned bytes)
  -> normalize / pixel conversion
  -> VideoFrame (owned/reusable frame + timestamp + layout)
  -> fan-out
       ├── preview latest-frame slot -> GPUI upload/render
       └── bounded encoder input -> encoder
                                   -> EncodedVideoFrame
                                   -> WebRTC Track
                                   -> RTP packetization
                                   -> SRTP / ICE selected pair
                                   -> Browser
```

接收：

```text
Browser
  -> ICE / DTLS-SRTP
  -> WebRTC remote track (RTP depacketized)
  -> VP8 decoder (first version)
  -> VideoFrame
  -> latest-frame render queue -> GPUI texture/render
```

### 5.2 类型边界（规划示意）

`gollum-media::core` 只描述媒体数据，不知道来源和目的地；以下为规划中的字段语义，不是已实现代码：

```rust
pub enum PixelFormat {
    Rgb24,
    Bgra32,
    Nv12,
    I420,
    Mjpeg,
}

pub struct VideoFrame {
    pub data: Arc<[u8]>,
    pub width: u32,
    pub height: u32,
    pub format: PixelFormat,
    pub timestamp: MediaTimestamp,
}

pub struct MediaTimestamp {
    /// 单调时钟 ticks，不是 wall-clock 时间。
    pub pts: u64,
    pub time_base_num: u32,
    pub time_base_den: u32,
}

pub struct EncodedVideoFrame {
    /// 一个编码 access unit / codec frame，不是 RTP packet。
    pub data: Arc<[u8]>,
    pub codec: VideoCodec,
    pub timestamp: MediaTimestamp,
    pub keyframe: bool,
}
```

约定：

- `VideoFrame` 不直接持有 `nokhwa::Buffer`、GPUI image handle 或 WebRTC `Sample`。
- starter 的 owned-buffer 模型是首个垂直切片的简化形态；进入零拷贝/硬件路径后，演进为带 plane offset/stride 和 buffer pool 的 frame storage，避免每帧分配与复制。
- 校验宽高非零、时间基非零、数据非空。
- 音频独立建模（`AudioFrame`、`EncodedAudioFrame`、采样率、声道、20ms 帧时长等），不要把 PCM 塞进视频帧队列。
- UI 层看到的媒体数据也应通过不透明帧句柄/快照传递，避免 GPUI 类型进入 `gollum-media`。

### 5.3 队列拓扑与背压

Preview 与 Encoder 不共用同一个队列：

- **Preview**：`watch::Sender<Option<VideoFrame>>`，消费者只取最新帧；UI 慢了就覆盖旧帧，不累积历史帧。
- **Encoder**：有界 `mpsc`，初始容量建议 2–3 帧（30fps 时 3 帧约 100ms 延迟预算）；满载时按实时策略丢弃（starter 默认 `DropIncoming`，也可评估丢旧帧），不能无限积压。
- **Audio**：单独有界 ring buffer/channel，按音频时钟连续消费；不使用“最新帧覆盖”语义。
- 采集线程不等待 UI 或网络；下游拥塞必须有明确丢帧策略和统计（capture FPS、encode FPS、dropped frames）。
- 队列容量是延迟预算，不是越大越好；实现后通过编码耗时和目标延迟测量调整。

### 5.4 摄像头与屏幕采集

- 使用 `nokhwa`（starter 参考版本 `0.10.11`，集成时按官方文档和锁文件重新验证）作为摄像头适配器之一；平台后端：macOS AVFoundation、Windows Media Foundation、Linux V4L2/GStreamer。
- 采集适配器放在独立模块/crate，feature 规划：

  ```toml
  [features]
  default = []
  native-camera = ["dep:nokhwa", "dep:image"]
  vp8 = ["dep:vp8-encoder", "dep:vp8-decoder"]
  webrtc = ["dep:webrtc_rs", "dep:rtc", "dep:async-trait", "dep:bytes", "vp8"]
  ```

- Nokhwa 的 `Camera::frame()` 是阻塞调用：必须放在专用 OS thread 或受管理的 `spawn_blocking` 生命周期中，绝不直接在 Tokio async worker 或 GPUI render/update 中调用。
- 采集实现检查清单：
  1. 枚举设备并选择稳定 device identifier；
  2. 协商显式目标格式与帧率；
  3. 读取实际返回的格式、宽高、stride；
  4. 仅在需要时把 MJPEG/YUYV 等转换为内部约定像素格式；
  5. 使用单调时钟打时间戳；
  6. 发布 owned/reusable frame storage，不保留 borrowed backend buffer；
  7. stop 信号能唤醒阻塞采集并 join 线程；
  8. 分平台验证相机权限、Windows Media Foundation、Linux backend。
- 桌面端首版采集宽高比与 Web 端对齐：
  - 默认 `4:3`，720p 目标 `960×720`，480p 目标 `640×480`；
  - 帧率 `ideal 24fps / max 30fps`；
  - 远端任意宽高比在 UI 中统一放入 `4:3` 视频框，内容 contain 居中留黑边。
- 设备权限/无设备：
  - 用户拒绝权限或没有设备时仍可加入房间：可以仅接收远端媒体、聊天；
  - UI 展示英文提示并允许重试；
  - 后续开启摄像头/麦克风需要重新协商（新轨道触发 renegotiation）。
- 屏幕采集作为 future extension：复用 `VideoCapture`/`VideoFrame` 边界，需单独评估平台权限、分辨率/帧率和带宽策略；不进入第一版。

### 5.5 编解码

- **已确认**：第一版视频编码使用 **VP8**，音频编码使用 **Opus**。两者浏览器普遍支持、免专利费、互通与许可风险低，适合作为 CallRoom 的首版 codec。
- **M3 实际实现**：VP8 解码采用纯 Rust `vp8-decoder 0.1.3`（`gollum-media` 的 `vp8` feature，`Vp8Decoder`），输出 BGRA32 `VideoFrame`；同样不引入 `libvpx`/pkg-config。
- **M2 实际实现**：VP8 编码采用纯 Rust `vp8-encoder 0.1.3`（`gollum-media` 的 `vp8` feature，`Vp8Encoder`）。输入 BGRA32 转为 limited-range BT.601 I420 后实时编码；首帧强制关键帧、关键帧间隔 `fps * 2`（约 2 秒，便于首帧丢失或重协商后快速恢复）、支持 `request_keyframe()` 与 `set_bitrate()`；码率控制上限设为目标的 3 倍，避免大关键帧/瞬时码率波动触发整帧丢弃导致画面冻结。`gollum-call` 编码线程从连续帧的微秒时间戳估算实际采集帧率（`frame_fps` 兼容基于帧的时间基），并在帧率明显变化时通过 `set_fps()` 更新编码器，避免把相机微秒时间戳误判为 60fps。不引入 `libvpx`/`env-libvpx-sys` 或 pkg-config，显著降低 macOS/Windows 构建与 CI 依赖复杂度。
- 媒体引擎与 codec 的组合固定为：`webrtc` crate（webrtc-rs `0.21.5`）+ VP8 + Opus；MediaEngine 注册 VP8 与 Opus（payload 111，48kHz/2ch）。M2 仅协商 receive-only Opus，M4 起支持本地 Opus 轨道与远端 Opus 接收。
- **M4 实际实现**：`gollum-media` 的 `opus` feature 使用纯 Rust `opus-rs 0.1.42`（不引入 `libopus`/CMake/pkg-config，与 VP8 纯 Rust 选择保持一致）：`OpusAudioEncoder`（48kHz stereo、20ms 帧即 960 samples/channel、`Application::Voip`、默认 32kbps CBR、开启 in-band FEC 与 10% packet loss、complexity 5、Voice signal、关闭 DTX）与 `OpusAudioDecoder`（含丢包隐藏 `decode_plc()`）。固定帧常量 `AUDIO_SAMPLE_RATE = 48_000`、`AUDIO_CHANNELS = 2`、`AUDIO_FRAME_DURATION = 20ms`、`AUDIO_FRAME_SAMPLES_PER_CHANNEL = 960`。
- 编解码适配层规划为独立模块，不把 codec 对象放进 UI 或 `VideoFrame`：
  - 视频编码输入 `VideoFrame`，输出 `EncodedVideoFrame`（包含 keyframe 标记）；
  - 视频解码输入远端编码帧/RTP sample，输出 `VideoFrame`；
  - 音频编码/解码 Opus 48kHz、20ms 帧；
  - 支持关键帧请求（RK/PLI/FIR）和码率/分辨率动态调整。
- M2 的 VP8 绑定已确认（`vp8-encoder 0.1.3`，MIT OR Apache-2.0 加 RFC 6386 BSD-3-Clause NOTICE）；M4 的 Opus 绑定已确认（`opus-rs 0.1.42`，BSD-3-Clause），均无原生库依赖，macOS/Windows 构建一致。
- 后续优化候选：H.264 硬件编码（macOS VideoToolbox / Windows Media Foundation）、VP9/AV1，以及在有明确需求时评估 `libvpx` 绑定替换纯 Rust 实现；第一版不做。
- **已评估但不采用（首版）**：Google libwebrtc + Rust FFI。其媒体能力最完整（codec、AEC、拥塞控制、simulcast 等），但 libwebrtc 需要 Chromium/GN 规模构建或依赖第三方预编译库，C++ ABI/回调生命周期/打包分发/许可审计成本高；因此保留在媒体适配器边界后作为未来备选，不进入 M0–M6 主路径。GStreamer `webrtcbin` 和 `str0m` 同样不作为第一版。

### 5.6 WebRTC 适配器（`webrtc` / webrtc-rs）

- 媒体引擎已确定为 `webrtc` crate（webrtc-rs），目标版本参考 `webrtc 0.21.5`（starter 生成时的 docs.rs 版本）；该系列 API 与旧版 Pion 风格/webrtc-rs 0.11 示例不同，禁止直接复制旧 `APIBuilder`/`MediaEngine` 示例。集成前在锁文件和目标平台上重新验证。
- **M2 实现状态（已完成）**：`crates/gollum-media/src/webrtc/` 提供 `WebRtcPeer`（`connect` / `add_video_track` / `add_recvonly_transceiver` / `create_offer` / `create_answer` / `set_remote_offer` / `set_remote_answer` / `rollback_local_offer` / `add_ice_candidate` / `restart_ice` / `write_video_frame` / `stats` / `close`）、`WebRtcConfig { ice_servers, relay_only, local_udp_addrs }`、`WebRtcEvent`、`PeerStats` / `CandidatePairStats` / `OutboundVideoStats` 与 `candidate_pair_is_relay`。`webrtc` feature 同时启用 `vp8`；`TrackLocalStaticSample` 只负责 RTP packetization，写入 sample 的 duration 使用 `1/fps`。`webrtc 0.21.5` 的 stats 累加器不会从 track writer 更新 `frames_encoded`/`frames_sent`，`WebRtcPeer::stats` 以本地成功写入帧数补齐。`WebRtcConfig::loopback` 使用 `127.0.0.1:0` 供自动化测试。
- **M3 实现状态（已完成）**：`WebRtcPeer` 的 `on_track` 对远端视频轨道调用 `spawn_video_track`：RTP 包经 `Vp8RtpAssembler`（`vp8_rtp.rs`，每包新建 `Vp8Packet` 避免跨包状态污染）组装为 VP8 access unit，经 `std::sync::mpsc` 交给专用线程 `gollum-vp8-decode` 用 `Vp8Decoder` 解码，最新帧通过 `watch::Sender::send_replace` 发布（`subscribe_remote_video()`）；首包、序列号缺口和解码失败时以 500ms 节流发送 RTCP PLI 请求关键帧。`CallMediaSession` 订阅各 Peer 的 `remote_video` watch 并汇总为 `watch::Receiver<BTreeMap<user_id, Arc<VideoFrame>>>`（`subscribe_remote_videos()`），在 `participant-left`、`room-state` 离线清理、`media-state(camera=false)`、Peer `ConnectionState(Failed|Closed)`、房间 `Reconnecting`/离开/关闭、Peer 移除时清理对应或全部远端帧，并丢弃已移除 Peer 的残留解码事件。`CallView` 对远端成员以 4:3 tile 展示画面；加入成功后保留 Room ID 输入框内容（仅清空密码）便于 leave/rejoin 测试。
- **M4 实现状态（已完成）**：`WebRtcPeer` 新增 `add_audio_track()`（本地 Opus `TrackLocalStaticSample`）、`has_audio_track()`、`write_audio_frame(&EncodedAudioFrame)`，`on_track` 的远端音频分支不再只 drain，而是把每个 RTP 包转为 `RemoteAudioPacket { sequence_number, timestamp, payload }` 发往 `CallMediaSession`；`PeerStats` 新增 `outbound_audio`（`OutboundAudioStats`）以及来自 `RemoteInboundRtp` 的 `remote_fraction_lost`、`remote_round_trip_time`。同一 `WebRtcPeer` 的视频与音频局部轨道共用同一个 SDP `a=msid` stream id（track id 仍各自唯一），使浏览器把两条轨道归入同一个远端 `MediaStream`，避免 Web 端 `ontrack` 用后到的视频流覆盖音频流而导致收不到声音与音量电平。
- 发送端必须把**已编码** VP8/H.264/VP9/AV1 access unit 交给 WebRTC track：
  - 使用 `TrackLocalStaticSample` 路径：创建 `MediaStreamTrack`（协商 codec/SSRC/encoding 参数）→ 构造 `TrackLocalStaticSample` → 添加到 PeerConnection → 协商后获取 payload type → 写入已编码 sample 与 duration；
  - `TrackLocalStaticSample` 负责 RTP packetization，**不负责原始像素编码**；
  - 不要将 RGB/BGRA/NV12 原始像素直接写入 Track。
- `gollum-media::webrtc` 职责：
  - PeerConnection 创建与关闭；
  - ICE server 配置（来自 `/api/turn-credentials` + 默认 STUN）；
  - 本地/远端 SDP description 设置；
  - `on_ice_candidate` 事件与应用信令 DTO 映射；
  - 本地 Track 注册、远端 Track 接收；
  - RTCP / stats / connection state；
  - 将编码帧写入 Track。
- 不负责：摄像头开关、像素格式转换、GPUI 预览、房间成员/聊天业务、自行发明 JSON schema。
- API 集成检查清单：
  1. 用认证后的 TURN endpoint 结果构造 `RTCIceServer`；
  2. 构建 `RTCConfigurationBuilder` / `PeerConnectionBuilder`，安装事件 handler；
  3. `on_ice_candidate` -> 现有 `signal` 的 `ice-candidate` DTO；
  4. 创建本地 track/transceiver 并在创建 offer 前加入；
  5. `create_offer` -> `set_local_description` -> 通过信令发送 SDP；
  6. 收到远端 answer -> `set_remote_description`；
  7. 远端 description 设置前缓存 incoming candidates，设置后按序 `add_ice_candidate`；
  8. 远端 track 启动独立接收/解码路径；
  9. 通话结束时关闭 PeerConnection 并释放 sender/track；
  10. 0.21 API 实际构造依赖 codec 注册和 RTP encoding 参数，先做独立编译/运行 spike 再接入 app。

### 5.7 多 Peer 与编码复用

```text
CameraSource -> VideoFrame
                 ├── Preview
                 └── Encoder (one or more encoding profiles)
                       ├── Peer A sender / RTP state A
                       ├── Peer B sender / RTP state B
                       └── Peer C sender / RTP state C
```

- 同一个已编码帧可以复用到多个 Peer 的 payload，但每条 PeerConnection 仍有独立 RTP sender/SSRC、序列号、传输状态和 RTCP 反馈。
- 第一版单编码配置 + 单 Peer 优先跑通，随后扩展到最多 3 个 Peer。
- 若不同 Peer 需要不同码率/分辨率，再引入多编码层（Simulcast/SVC）或 SFU；第一版不提前实现。

### 5.8 远端接收、解码与 GPUI 渲染

- `on_track` 获取远端轨道后按独立接收/解码路径处理；解码不得占用 GPUI 主线程。
- VP8 解码输出 I420/VideoFrame，再转换为 BGRA/RGBA 提交 GPUI 图片/纹理元素；具体纹理 API 按当前 GPUI 版本封装在 `apps/desktop` 的渲染适配层。
- 渲染使用 latest-frame 语义：解码/渲染慢时丢旧帧，避免延迟累积。
- 每个远端 Peer 的渲染/解码资源在 `participant-left`、重连、Peer 失败或房间关闭时显式释放。
- 无远端画面/摄像头关闭时展示 `avatar_for` 生成的圆形头像和 email（复用现有 `gollum-core` 头像算法与 `apps/desktop/src/elements` 的 `default_avatar`）。
- **M3 实现**：`Vp8Decoder` 直接输出 BGRA32 `VideoFrame`；解码线程和每帧 RTP 组装任务位于 `gollum-media`，GPUI 侧由 `CallService` 在后台把新帧转换为 `RenderImage`（沿用现有 `preview_image_from_frame`）并用 `img()` 绘制。`PaintSurface` 仅在 macOS/iOS 可用且需要 NV12 `CVPixelBuffer` 采集源，M3 未接入（见 5.8.1），Windows 继续使用 `img` 路径。GPUI 0.3 没有元素级水平翻转，`preview_image_from_frame` 在生成展示用 `RenderImage` 时对 BGRA 像素做逐行水平镜像，因此本地预览和远端视频 tile 都以镜像方式显示；送往 VP8 编码器的原始帧不做镜像。

### 5.8.1 本地预览渲染路径与性能分析（补充结论）

当前本地预览实现（`apps/desktop/src/views/call.rs` + `apps/desktop/src/business/media.rs`）：

- `CallView::render_preview` 使用 `img(Arc<RenderImage>).size_full().object_fit(ObjectFit::Contain)` 绘制。
- 采集线程产出 BGRA `VideoFrame` 后，`MediaService` 的预览任务在后台执行 `preview_image_from_frame`：`frame.data.to_vec()`（640×480 约 1.2MB，960×720 约 2.76MB）+ `image::RgbaImage::from_raw` + `RenderImage::new`，每帧生成新的 `ImageId`。
- GPUI `Img::paint` 调用 `window.paint_image`，因 `ImageId` 每帧变化会持续 cache miss；超过 512px 的大帧走 Metal dedicated texture：每帧创建/上传整帧纹理（`replaceRegion`），旧 `RenderImage` 释放后回收纹理。

结论：

- `canvas` 只是 GPUI 的低层绘制入口；若其中仍调用 `window.paint_image`，纹理上传/每帧新建 `RenderImage` 的路径不变，收益主要集中在少量元素/布局开销，对视频预览性能提升有限，不作为主要优化方向。
- `PaintSurface` 是真正有价值的视频帧渲染路径，但 GPUI 0.3.0 仅在 macOS/iOS 提供 `Window::paint_surface`（`PaintSurface` 持有 `CVPixelBuffer`），且 Metal renderer 只接受 `kCVPixelFormatType_420YpCbCr8BiPlanarFullRange`（NV12），通过 `CVMetalTextureCache` 零拷贝采样 Y/CbCr 平面：可避免 BGRA `RenderImage` 拷贝、sprite atlas 纹理上传和每帧纹理重建。
- 使用 `PaintSurface` 需要采集层能提供/写入 NV12 `CVPixelBuffer`（最好使用池化 buffer；当前链路为 MJPEG/相机帧 → BGRA，直接 BGRA→NV12 仍有 CPU 转换），并需要 macOS 平台依赖；Windows 在 GPUI 0.3.0 没有对应 API，需要保留 `img` 回退或后续另接原生表面。
- 因此当前阶段不切换预览渲染方案；后续优先做低风险优化（如 Calls 视图不可见时暂停预览转换、预览按展示尺寸缩放），并把 `PaintSurface`/跨平台视频表面抽象放到 M3 远端视频渲染阶段统一设计。

### 5.9 音频（M4 已实现）

- 独立于视频管线：采集、时钟、编码、抖动缓冲、解码和播放独立建模，不与视频 `VideoFrame` 队列混用。`gollum-media::audio` 使用自己的 20ms 帧、连续时钟混音（而非 latest-frame），并拥有独立的 `AudioFrameSink`（std 无界通道）供 `CallMediaSession` 编码线程消费，绝不因视频反压丢失音频帧。
- 采集/播放使用 `cpal 0.18`（`audio` feature）：麦克风采集在专用 OS 线程 `gollum-audio-capture` 上创建输入流，经 `AudioFormatConverter`（任意通道数/采样率 → 20ms 48kHz stereo）写入 Tokio `mpsc`；播放 `AudioPlayback` 在专用 OS 线程 `gollum-audio-playback` 上运行有界队列（最多 2 秒），欠载时输出静音，无输出设备时返回英文错误。
- 编码 Opus 48kHz stereo 20ms 帧、默认 32kbps CBR + in-band FEC（见 5.5）；`CallMediaConfig::local_audio` 与 `audio_bitrate_bps` 可配置。
- 远端音频：每 Peer 一个 `RemoteAudioMixer` 独立解码，带包重排与 40ms jitter buffer；缺包时调用 Opus PLC，最多连续 4 个隐藏帧后重置到下一个可用包；Peer 停止发送后最多输出 5 个 trailing concealment frame；每 20ms `tick(now)` 混音输出 48kHz stereo `AudioFrame`，经 `CallMediaSession::take_remote_audio()`（只能消费一次）送到桌面端 `AudioService` 播放并更新远端电平。
- 静音与停止采集区分：`set_microphone_muted(true)` 保持采集与已协商 track，只把编码输入替换为静音帧；`set_local_audio(false)` 才真正移除/停用本地轨道并发送 `media-state(microphone=false)`。桌面端 `CallService::join` 若加入前麦克风已运行则带音频加入，`set_local_audio` 用于加入后动态开关并重协商。
- 音频优先策略（见 §6.4 及 Phase M4）：
  - `CallMediaSession` 的 actor `select!` 为 `biased`，编码后的音频帧优先于命令、房间事件与视频帧处理；
  - `apply_audio_priority_policy` 在每次 `poll_stats`（默认 5s）后判断拥塞：`remote_fraction_lost > 10%`、`remote_round_trip_time > 500ms`，或 selected candidate pair `available_outgoing_bitrate > 0 && < 500kbps`；
  - 仅在本地音频活跃时降级视频：第 1 次连续拥塞把视频码率限制到 `150kbps` 并置 `CallSnapshot.video_degraded = true`，连续第 2 次拥塞暂停视频编码（`video_paused`），连续 3 次健康后恢复原码率并请求关键帧；没有本地音频时不做视频降级；
  - 码率变化时 `gollum-vp8-encoder` 调用 `set_bitrate` 并请求关键帧，暂停期间跳过编码，恢复时请求关键帧。
- 当前限制（明确未做）：
  - **没有 AEC/NS/AGC**（回声消除、降噪、自动增益控制）；`cpal` 采集的是原始设备数据，扬声器外放时可能产生回声。Web 端 `echoCancellation`/`noiseSuppression`/`autoGainControl` 的等价能力留待后续优化或引入平台音频处理；
  - 没有音频设备枚举、设备切换或采样率协商 UI，固定使用系统默认输入/输出设备；
  - 尚无本地静音预览（in-call 只显示音量电平），无麦克风/无摄像头仍可加入并只接收媒体；
  - macOS/Windows 麦克风系统权限文案已通过 `NSMicrophoneUsageDescription` 配置，实际权限拒绝提示依赖 `cpal` 错误映射为英文提示并可重试。

## 6. CallRoom 会话与信令

### 6.1 加入与连接时序

```mermaid
sequenceDiagram
    participant App as Gollum App
    participant API as Dashboard Worker
    participant DO as CallRoom DO
    participant Peer as Existing Browser/Peer

    App->>API: POST /api/rooms/:id/join (Cookie)
    API->>DO: /internal/join
    DO-->>API: room, participant, participants
    API-->>App: JoinResponse
    App->>API: GET /api/turn-credentials (Cookie)
    API-->>App: TurnCredentials (4h)
    App->>API: WS /api/rooms/:id/ws (Cookie Upgrade)
    API->>DO: upgrade with verified identity
    DO-->>App: room-state
    DO-->>Peer: participant-joined
    Peer->>DO: signal(offer, to=App)
    DO-->>App: signal(offer, from=Peer)
    App->>DO: signal(answer, to=Peer)
    DO-->>Peer: signal(answer, from=App)
    App->>DO: signal(ice-candidate, to=Peer)
    Peer->>DO: signal(ice-candidate, to=App)
    Note over App,Peer: DTLS-SRTP 媒体直连或经 TURN relay
```

步骤：

SDP、Offer、Answer 和 ICE candidate 都是控制面数据，只通过信令 WebSocket 传输，不进入媒体帧 channel。

1. **Join**：`POST /api/rooms/:id/join`；错误按 §3.6 映射，密码存在时仅保留在内存。
2. **TURN**：`GET /api/turn-credentials`；解析 `iceServers`、`expiresAt`（约 4 小时有效）。M2 `CallMediaSession` 在每次 join 前请求，并把默认 STUN（`DEFAULT_STUN_URLS = ["stun:stun.l.google.com:19302"]`）与返回的 `iceServers` 组合；请求失败时回退默认 STUN 并发出英文 notice（不泄露错误详情）。`CallMediaConfig::ice_servers_override` 供测试跳过请求；M5 在通话中于 `expiresAt - 5 分钟` 临期刷新 TURN 凭据（更新后续新建 Peer 使用的 `ice_servers`，失败 60 秒后重试）。
3. **WebSocket**：连接 `/api/rooms/:id/ws`，在握手请求中注入 Cookie。
4. **`room-state`**：保存房间、self、成员列表、最近消息；清理不在线成员的旧 Peer；**不主动向已有在线成员发 offer**。
5. **Offer 发起规则（必须与 Web 端一致）**：
   - 已有成员收到 `participant-joined(new_user)`：关闭旧 Peer（如存在）→ 新建 PeerConnection → 加入本地音视频轨道；若无本地轨道则添加 `recvonly` 的 audio/video transceiver → 创建 offer 并发送 `signal`；
   - 新成员收到已有成员的 offer：创建 PeerConnection → `set_remote_description(offer)` → 加入本地轨道或 `recvonly` transceiver → 创建 answer 并发送；
   - `participant-left`：关闭对应 PeerConnection，释放解码器/渲染资源；
   - 本地媒体后开启/替换/关闭触发 renegotiation：发送新 offer，走同一套礼貌（polite）规则。
   - M2 实际实现：`CallMediaSession` 在发起 offer 时始终添加 audio `recvonly` transceiver；有本地摄像头帧源时添加 VP8 视频 track，否则添加 video `recvonly` transceiver；answerer 按 `set_remote_offer` →（有本地视频时）`add_video_track` 绑定远端视频 transceiver → `create_answer` 顺序执行。`room-state` 只清理不在线旧 Peer，不主动向已有在线成员发 offer。
   - M2 实际实现（媒体后开启）：`CallMediaSession::set_local_video(true)` 会发送 `media-state`（`camera=true`），对已存在的 Peer 追加/复用本地视频 track（answerer 复用远端 offer 的 video transceiver 并转为 sendrecv）；若 Peer 处于 `Stable` 且未在 `making_offer`，立即创建新 offer 发送，否则标记 `renegotiate_pending` 并在收到 answer 或 `SignalingState::Stable` 事件后补发。每次生成 answer / 收到 answer / 开启摄像头及原生 keyframe 间隔（约 2 秒）都会向编码器请求关键帧；编码帧仅发送给 `local_video && remote_description_set && !making_offer` 的 Peer，避免在重协商中途用旧 SDP 发送。桌面端 `CallView` 观察共享 `MediaService` 的采集状态并同步到 `CallService::set_local_video`，因此先加入房间再启动/停止摄像头也会正确上报并重协商。
6. **ICE candidate**：
   - 收到 candidate 时若尚未设置远端 description，按 `from` 排队缓存（上限 `MAX_PENDING_CANDIDATES = 50`，保留最近 50 条）；Peer 尚未创建时先缓存在 `orphan_candidates`，创建 Peer 时继承；
   - `set_remote_description` 后按序 `add_ice_candidate`（flush）；
   - 本端产生 candidate 立即发送 `signal`，忽略空/结束 candidate；`sdp_mid` 缺失归一化为 `"0"`，`sdp_m_line_index` 映射为协议 `u32`；
   - 不依赖服务端 `end-of-candidates`。
7. **Glare 处理**：
   - 与 Web 端保持一致：`polite = self_user_id > peer_id`（字符串比较）；
   - 非 polite 一方在 `making_offer || signaling_state != Stable` 时忽略对方 offer；
   - polite 一方在冲突时先 `rollback_local_offer()` 再接受对端 offer；`remote_offer_action` 已由单元测试覆盖。
8. **ICE restart**：监听 connection/ICE state；首次进入 `failed` 时调用 `restart_ice()`；webrtc-rs 的 `restart_ice()` 为下一次 `create_offer()` 标记 ICE restart，若 signaling 状态允许则随后创建并发送新 offer（若已有本地 offer 或状态非 Stable 则仅保留标记等待下一次 offer）。是否自动重建整个 PeerConnection 作为后续增强，不在第一版隐式替换。

### 6.2 `RoomSession` Actor 与状态机

- `RoomSession` 独占 WebSocket、TURN 配置、PeerMap、本地媒体控制句柄和统计轮询任务；通过 channel 接收 UI/业务命令，向 UI 推送事件和只读状态快照。
- 命令建议：`Join`、`Leave`、`SendChat`、`ToggleMic`、`ToggleCamera`、`SetAdmin`、`CloseRoom`、`JoinRoom`（房间列表/密码）。
- 事件建议：`RoomState`、`ParticipantChanged`、`Chat`、`PeerState`、`LocalMediaChanged`、`RemoteVideoFrame`、`Closed`、`Error`、`MediaState`、`QualityPolicy`。
- 状态机：

```mermaid
stateDiagram-v2
    [*] --> Idle
    Idle --> Joining: join(roomId, password)
    Joining --> Preparing: join ok
    Preparing --> Connecting: WS connecting
    Connecting --> InRoom: room-state
    InRoom --> Reconnecting: WS closed (retriable)
    Reconnecting --> InRoom: room-state / ws reconnected
    Reconnecting --> Closed: close code non-retriable / retry exhausted
    InRoom --> Leaving: leave()
    Joining --> Closed: join error
    InRoom --> Closed: room-closed / 4001 / 4002 / 4003
    Leaving --> Closed: leave sent / WS closed
    Closed --> [*]
```

- 房间状态与参与者规则由服务端 DO 权威决定；客户端只镜像展示，不自行计算管理员转移或容量。
- 管理员（`role == "admin"` / `adminUserId == self`）可执行 `set-admin`、`close-room`；普通成员不可见或禁用管理员操作，但最终权限以服务端校验为准。
- 主动离开：发送 `leave`，等待短暂确认后关闭 WS、PeerConnection、本地相机/麦克风；如果发送失败也要执行本地清理。
- 窗口关闭、账号登出、应用退出、切换账号时同样执行离开和资源释放。

### 6.3 TURN / ICE 配置

- `/api/turn-credentials` 返回短时 coturn REST API 凭据（4 小时 TTL），凭据格式由服务端生成；TURN shared secret 只保存在 Worker/服务端，绝不进入客户端代码或仓库。
- 客户端组合默认 STUN 与返回的 `iceServers`；M2 在每次 join 时请求并组合 `DEFAULT_STUN_URLS`（`stun:stun.l.google.com:19302`）+ `iceServers`，同一通话复用；M5 在 `expiresAt - 5 分钟` 时由 actor 定时检查并提前刷新，刷新失败后 60 秒重试；刷新更新 `ice_servers` 供后续新建 Peer 使用，不会重建已有 PeerConnection。
- 获取 TURN 凭据失败时回退到默认 STUN 并显示英文提示（M2 文案：`TURN credentials are unavailable. Using default STUN servers.`），不能因此泄露错误详情。
- 支持 **relay-only 配置开关**（已确认）：M2 `CallView` 提供 `Relay only` `Switch`（默认关闭，通话进行中禁用编辑）；开启后该通话构造 `WebRtcConfig { relay_only: true }`，映射到 webrtc-rs `RTCIceTransportPolicy::Relay`（`iceTransportPolicy=relay`），只允许 TURN relay candidate，用于验证 TURN 路径、排查受限网络以及测试 relay-state / quality-policy。
- 生产环境使用 `turns:` / `turn:...?transport=tcp` 回退，处理 UDP 受限网络。

### 6.4 质量策略、分辨率与统计

与 Web 端对齐：

- 桌面采集默认 `4:3`、24fps（max 30fps）；720p 短边 720（`960×720`），480p 短边 480（`640×480`）。
- 视频发送最大码率：720p 约 `1_500_000 bps`，480p 约 `800_000 bps`；音频使用 Opus 默认（当前不显式限制）。
- 每约 5 秒采集一次每个已连接 Peer 的 stats（M2 已实现，测试可配置 `stats_interval`）：
  - 查找选中 candidate pair，检查 local/remote `candidateType == "relay"`；
  - 将“任一已连接 Peer 走 relay”的聚合值通过 `relay-state` 上报，且仅在状态变化时发送；aggregate 由 `aggregate_relay` 实现并单测；
  - 采集 `availableOutgoingBitrate`、`qualityLimitationReason`、RTT、packet loss、bytes、FPS 等指标，供自适应策略和调试面板使用；
  - M2 的 `CallSnapshot` 暴露每个 Peer 的连接/ICE/signaling 状态、`PeerStats`、远端已接收包数，供 `CallView` 调试面板展示。
- VP8 编码基础目标码率仍按短边选择（720p 约 1.5Mbps、480p 约 800kbps、更小尺寸 500kbps，受 `CallMediaConfig::video_bitrate_bps` 上限约束）；M5 在此基础上叠加 `quality-policy` 与音频优先策略。
- 收到 `quality-policy`（M5 已实现，`VideoQualityController`）：
  - `mode == "forced"`：直接执行服务端下发的 `maxResolution`（480p 或 720p），重置自适应计数，持续到策略解除；
  - `mode == "adaptive"`：`maxResolution == "480p"` 时始终限制在 480p；否则根据所有 Peer stats 自适应：任一已连接 Peer 的 `availableOutgoingBitrate < 900kbps` 或 outbound video 的 `qualityLimitationReason == "bandwidth"`（连续 2 次检查）降为 480p/800kbps；`>= 1.2Mbps` 且无带宽受限连续 3 次检查升回 720p/1.5Mbps；
  - 服务端触发强制条件：`relayCount > maxParticipants / 2`（2 人房 2 人 relay、3 人房 2+、4 人房 3+）时广播 forced 480p；客户端只执行服务端策略，不自行计算 relay 阈值。
- 本地切换分辨率：专用 `gollum-vp8-encoder` 线程在编码前用 `dimensions_for_short_side` / `scale_frame_to_short_side` 将 BGRA 帧按短边限制等比缩放到偶数尺寸（VP8 要求偶数宽高），分辨率变化时重建 `Vp8Encoder` 并请求关键帧；同时用 `WebRtcPeer::set_video_max_bitrate` 更新所有已有本地视频 sender 的 `encodings[0].max_bitrate`，新加入或启用的 Peer 也会套用当前上限。对端通过编码帧/解码器自然适配，不需要自定义信令字段。
- `CallSnapshot.video_resolution_limit` 暴露当前生效短边限制，`CallView` 状态面板展示 `Quality policy: forced/adaptive 480p/720p (relay x/y) · effective {resolution}p`。
- 统计和调试信息可展示：选中 candidate pair 类型、RTT、收发字节、编码 FPS、采集 FPS、丢帧数、丢包率、连接状态；不在默认 UI 展示敏感地址信息。

### 6.5 聊天、成员与管理员

- 聊天：发送前 trim，空消息忽略，≤2000 字符；本地保留最近 200 条并用 `message.id` 去重；`room-state.recentMessages` 最多 100 条（服务端内存历史，重启/休眠后丢失为预期）。
- 渲染聊天为纯文本，禁止任何 HTML/Markdown 执行。
- 成员列表根据 `role`/`adminUserId` 展示管理员标识、在线状态、摄像头/麦克风状态；按 `joinOrder` 排序。
- 管理员操作：`set-admin` 转移管理员；`close-room` 关闭房间；失败展示 `error`。M5 已实现 `CallMediaSession::set_admin` / `close_room` 与 `CallService` 转发；管理员在状态面板对其他成员显示 `Make admin`，控制区显示 `Close room` 并弹出确认对话框，失败通过 `action_error` 英文提示展示。
- 房间列表/创建：使用 `GET /api/rooms`、`POST /api/rooms`；创建后调用/打开房间（DO 已由服务端初始化）；`participantCount` 与 `hasPassword` 等直接使用服务端返回。M5 已实现 `CallService::load_rooms`（带 generation 防过期回写）与 `create_room`（房间名 1–50 字符、容量 2–4、密码非空 4–64 字符校验），创建成功通过 `CallServiceEvent::RoomCreated` 通知 `CallView` 自动填入并加入新房间。
- 分享链接/密码：桌面端只需保留内存中的房间密码用于对应用户交互；若未来提供复制链接功能，需明确提示链接可能含密码，且不把密码持久化到磁盘。

## 7. 应用层架构与 GPUI 集成

### 7.1 服务归属与多账号/多窗口

- 相比 `LocationService` 由 `AppController` 持有共享实例，媒体/通话同样需要进程级协调：
  - `AppController` 持有进程级 `MediaService`（设备枚举、摄像头/麦克风采集租约、预览帧槽）和 `CallService`（已确认：第一版单活动通话）。
  - 每个账号窗口发起 CallRoom 操作时使用该账号的 `SessionCookie`；房间列表是所有账号可见的 dashboard 资源。
  - 第一版限制：同一时刻只有一个活动通话/采集租约；其他窗口尝试加入时提示先离开当前通话（英文提示），避免两个 PeerConnection 争抢同一摄像头。
  - 后续如需多窗口同时通话，可将 `RoomSession` 按窗口/账号持有，共享 `MediaService` 的采集源与编码帧 fan-out。
- M2 实际实现：`CallService` 在 `controller::init` 中创建并由 `AppController` 持有，`controller::call_service(cx)` 返回共享 `Entity<CallService>`；`CallView` 用 `controller::account_cookie_for_window(cx, window)` 解析当前窗口账号 cookie，无 cookie 时返回英文错误 `Sign in to join a call.`；已有活动通话时 `CallService::join` 拒绝并返回 `Leave the current call before joining another room.`；`CallService::leave`（由 `Leave call` 或 `CallView` release 触发）发送 leave 并释放 session/编码线程，`CallService` 实现 `Drop` 作为退出兼容清理；`MediaService` 在采集期间把有界 encoder 队列转发到 `tokio::sync::broadcast` 供当前通话消费。
- M6 实际实现（多账号单活动通话）：`CallService` 记录 `active_account: Option<CallAccount>`（账号 id + email）作为当前唯一活动通话的拥有者；其他账号窗口的 `CallView` 通过 `CallService::is_blocked_for` 判断被阻断，只渲染英文提示面板 “Calls are active in another account”（含当前通话账号邮箱），隐藏并阻断所有通话/摄像头/麦克风/房间列表操作；`CallService::join` / `create_room` 在服务层再次拒绝跨账号操作；`CallServiceEvent::RoomCreated` 携带 `account_id`，避免创建房间后其他账号窗口的 `CallView` 误自动加入。被阻断窗口的 `CallView` 在释放/切换路由时不会调用共享 `CallService::leave`、`MediaService::release_preview` 或 `AudioService::release`，避免关闭其他账号窗口时误中断拥有者的通话与采集。账号拥有者离开、房间关闭或 `RoomSession::Left` 后清除 `active_account`，其他账号窗口自动恢复可用。
- 关闭窗口、退出登录/切换账号、应用退出时：
  - 如果该窗口拥有活动通话或采集租约，执行 `leave`、关闭 WebSocket、关闭所有 PeerConnection、停止并 join 采集线程；
  - 清理 GPUI 预览纹理/远端视频句柄；
  - 退出最后一个窗口时应用退出（现有 `QuitMode::LastWindowClosed` 语义不变）。

### 7.2 线程与异步边界

- WebSocket/TURN HTTP/WebRTC 事件循环运行在专用 Tokio runtime 或 `CallService` 管理的异步任务中；不得阻塞 GPUI 主线程。
- 采集使用专用线程（Nokhwa 阻塞 API）；编码/解码使用独立 task/专用线程；`gollum-media` 负责生命周期与关停。
- GPUI UI 线程只消费：
  - 房间/成员/聊天状态快照；
  - 本地预览和远端视频的最新帧/纹理更新；
  - 音量/状态/错误事件；
  - 用户操作命令。
- 更新 UI 必须通过 GPUI 的 model/entity update 或 `spawn_in`/`update_in` 等既有机制回到 UI 线程；不要在 WebRTC 回调或采集线程直接触碰 view。
- 音频播放使用独立音频输出线程/回调，不能进入 GPUI 渲染循环。
- M2 实现：`CallService` 使用 `OnceLock` 持有的进程级多线程 Tokio runtime（线程名 `gollum-call`、`enable_all()`），在 `enter()` guard 中调用 `CallMediaSession::spawn`；GPUI 侧仅用 `cx.spawn` 订阅 `watch::Receiver<CallSnapshot>` 与 `CallEvent` 事件通道并更新 `CallService` Entity。采集帧经 `MediaService::subscribe_frames()` 的 `tokio::sync::broadcast`（容量 4，lag 时跳过旧帧）进入 `CallMediaSession` 的 `VideoFrameSink`（std `sync_channel` 容量 1，满时丢帧并计数），由专用 OS 线程 `gollum-vp8-encoder` 编码后送入有界 Tokio channel；每个 `WebRtcPeer` 的事件经带 `user_id` 的 per-peer channel 汇聚到 `CallMediaSession` actor，避免事件串扰。
- M3 实现（远端视频）：每个远端视频轨道在 `gollum-media` 中由 Tokio 任务完成 RTP depacketize/组帧，经 std channel 交给专用 OS 线程 `gollum-vp8-decode` 解码；解码结果写入 `watch`，`CallMediaSession` 的转发任务把每 Peer 最新帧合并进 `BTreeMap` watch 并发布 `PeerRemoteVideoEvent`；`CallService` 在 `cx.background_spawn` 中把变更帧转换为 `RenderImage` 并回到 UI 线程更新 `remote_previews`，通过 `generation` 防止离开/重加入后的旧任务写回旧状态。
- M4 实现（音频）：`AudioService` Entity 持有唯一的 `AudioCaptureSession`（`cpal`，专用 OS 线程 `gollum-audio-capture`）、`tokio::sync::broadcast` 麦克风帧流（容量 64）与 `AudioPlayback`（专用 OS 线程 `gollum-audio-playback`）；`CallService::join` 订阅麦克风帧并逐一送入 `CallMediaSession::audio_sink()`（无界 std channel，不受视频反压影响），同时启动 `remote_audio_task` 从 `take_remote_audio()` 拉取 20ms 混音帧交给 `AudioService::push_remote_audio`；Opus 编码运行在专用 OS 线程 `gollum-opus-encoder`，远端 Opus 解码/混音由 `CallMediaSession` 的 `remote_audio_mixer_loop` Tokio 任务驱动。麦克风/播放设备释放使用独立线程 `gollum-audio-stop` / `gollum-playback-stop`，不在 GPUI 线程 join 阻塞。音频设备启动（`AudioCaptureSession::spawn` / `AudioPlayback::start`）在 GPUI 后台执行器上运行，失败通过 `AudioService` 错误字段回到 UI，不能阻塞 GPUI 主线程；远端音频消费在 UI 落后时丢弃积压旧帧（保留最新帧），避免播放延迟永久累积。

### 7.3 页面与路由规划

沿用当前 `MainView`（NavStack）+ `CommonView`（Sidebar + Router）结构：

- 已确认：`CommonView` 侧边栏新增 `Calls`（图标按钮，collapsed 状态只显示图标），路由 `CommonRoute::Calls` 加载 `CallView`。
- `CallView` 内部状态：
  - **Lobby**：活跃房间列表（名称、创建者、人数/上限、是否有密码、创建时间）、刷新、创建房间表单（名称、2–4 人、可选密码 4–64 字符）、房间 id/密码加入入口；
  - **In Room**：通话界面；离开/房间关闭后回到 Lobby；
  - 后续如需要沉浸式全屏，可再抽到 MainView NavStack 的独立 `CallRoomPage`，不阻塞第一版。
- 页面使用 `gpui-kit` 现有组件（`Button`、`Input`、`RadioGroup`/Select、`PopupMenu`、`Avatar`、`Label`、`Accordion` 等）；所有文案英文；不引入自定义样式绕过主题 token。
- M2 实际 `CallView`：保留本地相机预览与设备控制，新增房间 ID / masked 密码 `Input`、`Relay only` `Switch`、`Join room` / `Leave call` `Button`、连接状态/relay 状态/成员列表与每 Peer 调试统计面板（连接/ICE/signaling 状态、selected candidate pair、RTT、bytes、frames/fps、remote packets）。仅当相机处于采集状态时带本地视频加入，否则以 video receive-only 加入；加入/离开时使用当前窗口账号 cookie。（Lobby、创建房间、聊天、管理员与质量策略 UI 已由 M5 补齐，见下。）
- M3 实际 `CallView`：在本地预览下方增加远端成员视频 tile 列表（4:3、固定宽度）；有解码帧时用 `img` 绘制，无画面时按 `media-state`/等待状态显示 `default_avatar` 与英文提示 `Camera off` / `Waiting for video...`。加入房间成功后不再清空 Room ID 输入框（密码仍清空），便于 leave/rejoin 测试。
- M4 实际 `CallView`：新增 `Microphone` 控制区（`Start microphone` / `Stop microphone` / `Retry microphone` / `Starting...`、`Mute microphone` `Switch`、`Microphone level: XX%` 与 `Remote audio: XX%` 电平显示，麦克风/播放错误以英文提示）；`CallView` 观察共享 `AudioService` 并把采集状态与静音状态同步到 `CallService::set_local_audio` / `set_microphone_muted`；`CallSnapshot.video_degraded` 为真时显示英文提示 “Video quality is reduced to keep audio reliable under limited bandwidth.”；切换路由或释放视图时 `AudioService::release` 停止麦克风与播放。
- M5 实际 `CallView`（多人布局 + 聊天）：将本地 tile 与远端成员 tile 合并为参与者 gallery（统一 4:3、黑底、`ObjectFit::Contain`，底部半透明标签显示 `You` / email 及摄像头/麦克风关闭图标，无画面时显示头像或英文占位文案）；1 人时单列完整展示，2 人并排 2 列，3/4 人使用 2 列 grid。点击任意 tile 进入 spotlight：左侧 `flex_1` 放大该 tile，右侧固定 150px 竖排其余紧凑 tile；点击放大中的 tile 或点击右侧其他 tile 切换/恢复。聊天面板仅在通话进行中显示：消息来自 `CallSnapshot.room.chat`，自己消息右对齐（`You` + 英文 `Chat` 面板），消息列表固定高度可滚动并在新消息到来时自动滚到底部，输入框 + `Send` 按钮（Enter 发送，成功后清空输入，仅 `Connected` 时可发送），聊天校验/发送错误通过视图内 `chat_error` 英文提示展示，不设置通话错误、不退出连接。响应式布局：窗口 viewport 宽度 `>= 1180px` 时聊天面板固定 `340px` 显示在视频区域右侧，较窄时继续显示在视频区域下方。
- M5 实际 `CallView`（Lobby + 管理员 + 状态）：非通话状态显示 `Active rooms` 列表（房间名、创建者邮箱、`participantCount/maxParticipants`、创建时间、是否加密）与 `Refresh`，提供创建房间表单（名称、可选 masked 密码、容量 2/3/4 `RadioGroup`、`Create room`），创建成功后自动加入；房间带密码且密码输入为空时提示先输入密码；关闭房间按钮弹出确认对话框。状态面板显示成员管理员徽章、`Make admin`、`Reconnecting to the room (attempt N)...`、`Quality policy: ...` 与房间关闭原因（管理员关闭/全部离开/过期）。`CallView` 离开通话或收到 `room-closed` 后刷新房间列表并回到 Lobby。
- M6 实际 `CallView`（布局重构）：未加入房间时只展示 Lobby，`Create room` / `Join room` 作为按钮放在 Lobby 顶部，点击后才展开对应表单卡片（再次点击或 `Close` 收起）；创建房间卡默认隐藏名称/密码/容量/`Create room`，加入房间卡包含 Room ID、密码、`Relay only` 与 `Join room`。加入房间后顶部仅显示一条压缩的房间信息条（房间名、`Room ID`、连接人数/总容量、`Info` 图标 Popover、`Debug` 图标 Popover、`Leave` 与管理员 `Close room` 图标按钮）；连接/Relay 状态、创建者、创建时间、成员列表与 `Make admin`、重连/质量策略/关闭原因/降级提示和错误信息均收进 `Info` Popover，下方为视频区与聊天区。Camera 与 Microphone 操作不再占用大块卡片，而是收进本地视频 tile 下方的 `Popover`（camera 触发按钮与 microphone 触发按钮）；相机面板包含设备选择、启动/停止/重试与 `Refresh`，麦克风面板包含启动/停止/重试、`Mute microphone` `Switch`、5 阶音量指示与 `Remote audio: XX%`。麦克风音量改为 5 个高度递增（6/10/14/18/22px）的圆角矩形，底端对齐形成梯形，未达到半透明灰、达到绿色；静音时全部为灰色。由于原始 RMS 语音通常在 0.05–0.2，音量归一化乘以 10（`VOLUME_METER_GAIN`）后再映射到 5 格，使正常说话可以亮到第 5 格。房间信息条上的 `Debug` 图标 Popover 展示采集状态行（含 encoder dropped frames）与每 Peer 统计（高度受限可滚动）。所有用户可见文案仍为英文，多账号阻断行为保持不变。

### 7.4 UI 状态与交互

建议的 `RoomViewState`（GPUI 侧）：

```text
RoomViewState {
  room: Option<RoomSummary>,
  participants: Vec<ParticipantPresence>,
  self_user_id: Option<String>,
  connection: Disconnected | Connecting | Connected | Reconnecting | Closed,
  peers: HashMap<UserId, PeerViewState>,
  chat: Vec<ChatMessage>,
  local_camera_on: bool,
  local_mic_on: bool,
  media_error: Option<String>,
  quality: QualityPolicy,
  closed_reason: Option<String>,
  notice: Option<String>,
}
```

M2 实际在 GPUI 侧暴露 `CallSnapshot { room: RoomSnapshot, peers: BTreeMap<UserId, PeerCallSnapshot>, relay, notice }`，由 `CallService` Entity 桥接；`CallEvent` 额外包含 `Room(RoomEvent)`、`PeerConnectionState`、`PeerIceConnectionState`、`RelayState`、`Notice` 与 `MediaError`。M4 在 `CallSnapshot` 增加 `video_degraded: bool`，在 `PeerCallSnapshot` 增加 `local_audio`，Debug 统计面板增加 `Outbound audio: ... bytes · ... packets` 与 `Remote receiver: loss ...% · RTT ... ms`。M5 在 `CallSnapshot` 增加 `video_resolution_limit: u32`（当前生效的 480/720 短边限制）。

界面要点：

- 视频网格：按成员展示 4:3 视频框；远端画面 `contain` 居中留黑；无画面时显示头像 + email；本地预览可单独标记“You”。M5 实际：本地 tile 与远端 tile 统一进入 gallery，2 人并排、3/4 人 2 列 grid；点击 tile 进入 spotlight（左侧放大、右侧竖排其余 tile），再次点击恢复网格。
- 本地/远端音量条复用 5 级圆角矩形样式（参考 Web `VolumeMeter`），默认淡灰、达到级别绿色；本地预览默认静音。M6 实际：5 个高度递增的圆角矩形（6/10/14/18/22px）底端对齐呈梯形，未达到为半透明灰、达到为绿色；静音时全部为灰色；原始 RMS 语音电平乘以 10 后再映射到 5 格，正常说话可达到满格。
- 顶部/侧边展示房间状态（Connecting/Reconnecting/Connected）、房间名、人数上限；错误和提示用英文。M6 实际：加入房间后页面顶部仅保留一条压缩的房间信息条，只展示房间名、`Room ID`、连接人数/总容量、`Info` 图标 Popover、`Debug` 图标 Popover、`Leave` 与 `Close room` 图标按钮；其他房间、成员与提示信息收进 `Info` Popover。
- 控制条：摄像头开关、麦克风开关、离开房间；离开需要确认或明确按钮语义；摄像头/麦克风不可用时给出提示但不阻止留在房间。M6 实际：摄像头与麦克风操作收进本地视频 tile 下方的 `Popover`；未加入房间时只显示 Lobby，不显示本地预览与控制。
- 成员列表：在线状态、管理员徽章、摄像头/麦克风状态、管理员可转移管理员/关闭房间；操作失败显示错误。M5 实际：成员行显示 admin/member 徽章，管理员对其他非管理员成员显示 `Make admin`；房间信息卡顶部显示 `Leave call` 与 `Close room`（带确认对话框）；重连尝试次数、quality-policy 生效分辨率与房间关闭原因在房间信息卡展示。
- 聊天面板：输入框、发送按钮、消息列表（纯文本、去重、保留最近 200 条）、可滚动；聊天错误不退出连接。M5 实际：仅通话进行中显示；自己消息右对齐，显示发送者邮箱与 UTC `HH:MM` 时间，消息列表自动滚动到底部，Enter 或 `Send` 发送，错误以 `Chat error: ...` 单独展示；宽窗口（viewport 宽度 `>= 1180px`）显示在视频区右侧固定 340px，窄窗口在视频区下方。
- 密码门/加入错误：401/404/409/403 映射到英文提示；密码输入不持久化。
- 调试面板（已确认支持）：展示 Peer 连接状态、ICE candidate pair、RTT、FPS、码率、丢包、重连事件，并提供 relay-only 配置开关；默认隐藏/不参与主渲染循环，可从调试入口或设置中打开。M6 实际：房间信息条上的 `Debug` 图标 Popover 展示采集状态行（含 encoder dropped frames）与每 Peer 详细统计（高度受限并支持滚动）；房间详细状态、成员列表与 relay-only 配置仍在 `Info` Popover 与 Lobby Join 表单中展示。
- 复用 `default_avatar`/`avatar_for` 展示成员头像；头像只依赖既有身份信息，不引入网络头像请求。

## 8. 安全与隐私

- **认证**：只复用 ebichu session cookie；只向 `dashboard.ebichu.cc`（及显式配置的测试 base）发送；不向 TURN/STUN/第三方发送 cookie。
- **TURN 凭据**：由已认证 Worker 端按 4 小时有效期签发；客户端只使用返回的 `iceServers`，不保存/提交 shared secret。
- **密码**：CallRoom 密码仅保存在进程内存和必要控件状态中，不写进 settings、日志或崩溃报告；分享提示如涉及密码需明确告知风险。
- **日志**：禁止记录 cookie、token、密码、完整 SDP/ICE 地址与 TURN 凭据；错误只保留可操作的状态码/错误类别。
- **媒体安全**：WebRTC 使用 DTLS-SRTP 端到端加密；TURN 只中继加密包，不解析媒体；不做服务端录制。
- **平台权限**：
  - macOS：在打包配置中添加 `NSCameraUsageDescription`、`NSMicrophoneUsageDescription`，权限被拒时展示英文说明并可重试；
  - Windows：验证 Media Foundation 摄像头/麦克风访问与打包权限；
  - Linux：后续按 V4L2/GStreamer/PulseAudio 等验证。
- **输入与消息**：聊天和房间名按纯文本处理；服务端仍有 32KB 消息体上限、2000 字符/5 次每秒限制，客户端同时做本地校验。
- **资源清理**：离开、关闭窗口、登出、房间关闭、应用退出都必须关闭 WS、PeerConnection、轨道和采集线程；不能因 UI 卸载遗漏设备释放。

## 9. 里程碑与验收标准

> 实现顺序优先保证“与 Web CallRoom 协议和单 Peer 视频互通”，不要在第一版同时引入多端抽象、硬件编码、SFU、录制和 iroh 集成。当前阶段只写规划，不创建空 crate。

### Phase M0 — 协议、HTTP/WS 与房间信令（对应 starter M0 + Web R1）

- 复制/纳入 CallRoom protocol v1 schema 与 fixtures，新增协议 DTO/契约测试；
- 复用 `gollum-auth` session cookie；
- 实现 `/api/rooms`、`/api/rooms/:id/join`、`/api/turn-credentials` 和 `/api/rooms/:id/ws` 的 HTTP/WS 客户端；
- 实现 `RoomSession` actor、`room-state`、成员事件、聊天、管理员操作、`leave`、`room-closed`、错误映射、关闭码与重连状态机；
- 暂不接入媒体/WebRTC；加入房间时可按 `recvonly` 规则等待后续阶段实现，未处理 offer 时浏览器可能显示该成员媒体连接失败，但聊天/成员/房间流程可验证。

验收：

- Rust 能加入无密码/有密码房间，收到 `room-state`/`recentMessages`；
- 能在浏览器显示 Rust 发送的聊天，收到成员加入/离开/管理员变更/房间关闭；
- 能处理 401/404/409/403 错误和 `4001`–`4005` 关闭码；
- 自动化测试使用假 HTTP/WS 服务器，不访问真实生产服务。

### Phase M1 — 摄像头采集与本地 GPUI 预览（对应 starter M1）

> 实现状态：已完成。`gollum-media` 提供 `core` / `pipeline` / `capture`，桌面端通过共享 `MediaService` 与 `Calls` 路由的 `CallView` 展示本地预览；`native-camera` feature 负责 Nokhwa 采集，macOS 在 `Info.plist` 中嵌入相机/麦克风用途说明。

- 建立 `gollum-media` 基础 crate：`VideoFrame`、格式/时间戳/校验、Pipeline fan-out；
- 接入 Nokhwa（feature `native-camera`）并实现采集线程、格式/权限/释放；
- 实现 latest-frame preview 到 GPUI 的纹理渲染；
- 暂不接 WebRTC。

验收：

- 连续预览 10 分钟无持续内存增长；
- 窗口卡顿时不会累积旧帧（队列有界、丢帧可统计）；
- 关闭预览/退出时停止采集并释放摄像头；
- macOS/Windows 权限拒绝或设备缺失时给出英文提示且不崩溃。

### Phase M2 — 单向视频 Rust -> Browser（对应 starter M2 + M3）

> 实现状态：已完成（代码与自动化测试）。`gollum-media` 新增纯 Rust VP8 编码（`codec::Vp8Encoder`，`vp8` feature，使用 `vp8-encoder 0.1.3`，无 libvpx/pkg-config）、`webrtc` feature 下的 `WebRtcPeer`（webrtc-rs 0.21.5，VP8 + receive-only Opus，`TrackLocalStaticSample`、ICE candidate 映射、`restart_ice`、stats/relay 判定）；`gollum-call` 新增 `CallMediaSession`（PeerMap、offer/answer、polite/glare、candidate 队列上限 50、TURN 凭据获取+默认 STUN 回退 notice、ICE restart、专用线程 VP8 编码与多 peer 帧复用、约 5s stats 与 relay-state 变化上报，以及加入后动态开启/停止本地视频的 `set_local_video` + `media-state` 上报 + 重协商 + 关键帧请求）；桌面端新增 `CallService` 与 `CallView` 加入表单/relay-only 开关/状态与调试面板，摄像头采集状态变化自动同步到当前通话。自动化测试：`gollum-media` webrtc loopback VP8 RTP 送达、`gollum-call` 单元测试与 `m2_flow.rs`（假 HTTP/WS + loopback WebRtcPeer 验证 Rust offerer/answerer 两种顺序、加入后再开摄像头触发 `media-state` 与重协商并送达视频、相机帧送达浏览器及 TURN 失败回退）。真实浏览器画面与真实 TURN relay 路径需按 10.2 手动验收。

- 实现 VP8 编码器适配（原计划 libvpx；M2 实际采用纯 Rust `vp8-encoder`，见上方实现状态）与关键帧/码率基础控制；
- 实现 `gollum-media::webrtc` 的 PeerConnection/Track 适配（`webrtc 0.21.5`、`TrackLocalStaticSample`）；
- 接入已有 Signal DTO：offer/answer、ICE candidate 队列、polite/glare、ICE restart；
- 先用 STUN 跑通，再用 relay-only 配置开关（`iceTransportPolicy=relay`）验证 TURN；
- 暂不实现音频、远端解码、多人、Simulcast、SFU、硬件编码。

验收：

- 浏览器能连续播放 Rust 摄像头视频，浏览器 stats 中 `bytesSent` 增长；
- Rust 先进入、浏览器后进入：Rust 收到 `participant-joined` 主动发起 offer；
- 浏览器先进入、Rust 后进入：Rust 作为 answerer 正确响应；
- 强制 relay 时 selected candidate pair 为 relay，且 `relay-state` 变化被上报。

### Phase M3 — Browser -> Rust 接收与渲染（对应 starter M4）

> 实现状态：已完成（代码与自动化测试）。`gollum-media` 新增纯 Rust VP8 解码 `codec::Vp8Decoder`（`vp8` feature，`vp8-decoder 0.1.3`）与 RTP 组帧 `webrtc::Vp8RtpAssembler`（`vp8_rtp.rs`），`WebRtcPeer::on_track` 对远端视频建立 depacketize + 专用解码线程 + latest-frame `watch` 路径，首包/缺包/解码失败时发送 RTCP PLI；`CallMediaSession` 汇总每 Peer 远端帧（`subscribe_remote_videos()`）并在离开、离线、peer 失败、重连、关闭时清理；`CallService` 转换 `RenderImage` 并在 `CallView` 渲染远端 tile。自动化测试：`gollum-media` 单元测试（编码后解码颜色、无关键帧 interframe 报错、RTP 组帧/缺包/无起始包）与 loopback 解码断言；`gollum-call` `m2_flow.rs` 新增 browser 视频解码及 `participant-left` 清理测试。真实浏览器画面显示需按 10.2 手动验收。

- `on_track` 接收远端视频轨道，接入 VP8 解码器；
- 解码帧通过 latest-frame 路径提交 GPUI 渲染；
- `participant-left`/Peer 失败/重连时释放解码与渲染资源。

验收：浏览器摄像头画面能显示在 gollum 窗口，切换成员/离开后无资源泄漏；本地/远端摄像头开关与 `media-state` 同步。

### Phase M4 — 音频（对应 starter M5）

> 实现状态：已完成（代码与自动化测试；AEC/NS/AGC 未接入）。`gollum-media` 新增纯 Rust Opus 编解码（`codec::OpusAudioEncoder` / `OpusAudioDecoder`，`opus` feature，`opus-rs 0.1.42`）、`audio` 模块（`cpal 0.18` 采集/播放、格式重采样、每 Peer jitter buffer + PLC 的 `RemoteAudioMixer`）、`WebRtcPeer` 本地 Opus track 与远端音频包转发；`gollum-call` 新增 Opus 编码专用线程、音频优先带宽策略（拥塞时先降视频码率再暂停视频）、静音帧发送与 `media-state`、`AudioFrameSink`、`take_remote_audio()`；桌面端新增 `AudioService` 与 `CallView` 麦克风控制/电平显示/音频降级提示。自动化测试：`gollum-media` opus 单元测试（编解码、丢包隐藏、拒绝非 stereo 帧）、mixer 测试（jitter 后混合、缺包隐藏、移除 Peer 释放解码器）、loopback Opus 交换；`gollum-call` 单元测试（音频优先降级/暂停/恢复策略、拥塞判定、无音频时不降级）与 `m2_flow.rs`（Rust 音频送达浏览器、浏览器音频解码到远端音频流）。真实麦克风/扬声器与浏览器双向语音及回声表现需按 10.2 手动验收。

- 独立音频采集/播放抽象；接入 Opus 编码/解码（M4 实际采用纯 Rust `opus-rs`，48kHz、20ms 帧，替代原计划的 libopus）；
- 本地静音预览、远端音频播放、音量监测（当前提供输入/远端电平显示，无独立本地静音预览）；
- 平台 AEC/NS/AGC 暂未接入，留待后续优化；jitter buffer 与丢包隐藏已实现；
- 区分 mute 与 stop capture，处理无麦克风设备；
- 带宽不足时优先保障音频：音频使用独立无界队列与优先发送路径，视频在持续拥塞时先降码率（150kbps）再暂停，健康后恢复。

验收：与浏览器双向语音稳定，无明显持续漂移；mute/摄像头关闭不误释放设备；设备切换/拒绝权限可恢复。

验收进展：自动化测试已覆盖 Opus 互通（loopback WebRtcPeer 与假 HTTP/WS 流程）、混音/PLC、音频优先降级/暂停/恢复策略；真实麦克风/扬声器回声、设备切换与权限拒绝需手动验收。

### Phase M5 — 多成员、TURN 质量策略与重连（对应 Web R3）

> 实现状态：已完成。多成员视频布局与房间聊天 UI：`gollum-call` 新增 `CallMediaSession::send_chat` / `CallCommand::SendChat`（复用 `validate_chat_text` 同步校验，actor 转发到 `RoomSession::send_chat`，错误通过 `CallEvent::Room(RoomEvent::Error)` 上报）；`CallService::send_chat` 转发非致命聊天错误；`CallView` 合并本地/远端 tile 为 4:3 黑底 `Contain` 的参与者网格（2 人并排，3/4 人 2 列 grid），支持点击 tile spotlight（左侧放大 + 右侧竖排其余 tile，再次点击恢复网格），并新增聊天面板（消息列表、发送者/时间、自己消息右对齐、输入框 + `Send` 按钮、Enter 发送、`chat_error` 独立展示，宽窗口在视频右侧、窄窗口在下方）。Lobby/房间列表/创建：`CallService::load_rooms`/`create_room`（带 generation 防过期回写、英文校验错误、`CallServiceEvent::RoomCreated` 自动加入）与 `CallView` Lobby（列表、刷新、创建表单、密码提示、关闭房间后自动刷新）。管理员：`CallMediaSession::set_admin`/`close_room` 与 `CallView` `Make admin`/`Close room` 确认对话框。质量策略：`VideoQualityController` 实现 forced/adaptive（含 `availableOutgoingBitrate` 阈值、`qualityLimitationReason == bandwidth`、`maxResolution` 上限与降级/恢复计数），编码线程按短边缩放帧（偶数尺寸、分辨率变化重建 VP8 编码器并请求关键帧），`WebRtcPeer::set_video_max_bitrate` 更新 sender `maxBitrate`，`CallSnapshot.video_resolution_limit` 展示生效分辨率。TURN：`fetch_ice_servers` 记录 `expiresAt - 5 分钟` 刷新时间点，actor 每 30 秒检查并刷新，失败 60 秒后重试。重连 UI 已展示尝试次数；房间关闭原因展示管理员关闭/全部离开/过期。自动化测试：`gollum-call/tests/m2_flow.rs::media_session_sends_and_receives_chat`、`gollum-media` 缩放尺寸/像素测试、`WebRtcPeer::set_video_max_bitrate` 测试、`gollum-call` `VideoQualityController`（forced/adaptive/maxResolution/码率上限）与 TURN 刷新延迟测试。

- PeerMap 支持最多 3 个并发 Peer，编码帧复用到多个 sender；
- relay-state 聚合、quality-policy 强制 480p/自适应 720p–480p、sender `maxBitrate`；
- WS 指数退避重连、15 秒宽限期的服务端语义、`restartIce()`、关闭码处理；
- 房间列表/创建、密码/容量错误、管理员转移、管理员关闭、无摄像头/仅音频加入。

验收：

- 4 人房间（Web + Rust 混合）成员互相可见、音视频互通；
- 强制 TURN、网络断线重连、管理员关闭/转移、房间满/密码错误均符合协议；
- stats/质量策略变化正确影响本地采集/编码参数；
- 关闭窗口/登出/应用退出正确 `leave` 并清理资源。

### Phase M6 — 平台打包、体验与稳定性（对应 Web R4）

> 实现状态：已完成代码与配置项；真实权限弹窗与长时 soak 仍需人工验收。
> 平台权限与打包：macOS 通过 `apps/desktop/Info.plist` + `build.rs` 嵌入 `NSCameraUsageDescription` / `NSMicrophoneUsageDescription`，使用英文用途说明；Windows 使用 Media Foundation 与系统隐私设置授权，采集错误统一映射为英文权限/设备提示（`Camera access was denied. Allow camera access in your system privacy settings and try again.` 等）；release workflow 按当前决策输出未签名 zip，不配置 macOS/Windows 签名证书。
> 稳定性与体验：保留既有有界队列（preview latest-frame、encoder 有界队列、无界独立音频 sink、candidate 队列上限 50），采集状态行展示 `encoder_dropped_frames`；通话状态面板默认隐藏 Peer 详细调试统计，通过 `Debug info` 按钮按需展开；relay-only 开关与英文错误文案统一。
> 多账号：实现单活动通话账号归属与阻断，其他账号的 `Calls` 页面显示英文阻断提示并隐藏/拒绝操作，被阻断窗口释放时不影响拥有者通话与媒体设备。
> 自动化测试：`apps/desktop` `business::call::tests::active_call_blocks_other_accounts_only` 覆盖账号阻断判定；真实双击/多账号窗口切换、权限弹窗、长时通话 soak 与 GPU/CPU 占用仍按 10.2 手动验收。

- macOS/Windows 摄像头/麦克风权限文案、打包配置和人工权限测试；
- 有界队列调优、CPU/内存优化、长时间通话 soak；
- 调试统计面板、relay-only 配置开关、错误提示、英文文案统一；
- 多账号/多窗口下的采集租约与切换行为验证；
- 评估后续能力：屏幕共享、硬件编码、H.264/VP9、多窗口并行通话、SFU/Simulcast（均为后续，不阻塞当前目标）。

### 推荐首批垂直切片

只实现：

```text
Nokhwa -> VideoFrame -> VP8 encoder
  -> webrtc TrackLocalStaticSample
  -> WebRTC -> Browser
```

明确不做：音频、多人、Simulcast、SFU、远端解码、硬件编码、iroh 集成。该链路验证成功后再抽象和扩展。

## 10. 测试与验证计划

### 10.1 自动化测试

- **协议契约**：以 CallRoom v1 schema/fixtures 为输入，验证 `protocol` 模块的 serde 序列化/反序列化、`self` 关键字映射、可选字段、未知 type 容错、2000 字符/32KB 边界。
- **状态机**：`RoomSession` 的 join/leave/reconnect/close code、房间关闭、管理员变化、`room-state` 清理；使用可控时间和假 WS 流。
- **Peer 协商**：offer/answer 发起规则、polite/glare、candidate 排队与上限、ICE restart、Peer 清理；以 mock/SDP 事件驱动单元测试。M2 已覆盖：`gollum-media` `webrtc::peer::tests::loopback_peers_negotiate_and_send_vp8_rtp`（offerer 带 video+recvonly audio，answerer 在 `set_remote_offer` 后添加 track，VP8 RTP 送达）、`gollum-call` `media::tests`（polite 规则、glare 动作、candidate 上限 50、relay 聚合、ICE restart 触发、分辨率码率、sample duration）与 `tests/m2_flow.rs`（假 HTTP/WS 驱动 `CallMediaSession`：Rust 作为 offerer 响应 `participant-joined`、Rust 作为 answerer 响应浏览器 offer、VP8 帧经 loopback WebRTC 送达对端、TURN 失败回退默认 STUN 与请求顺序）。M3 新增：`gollum-media` `codec::vp8_decode` 单元测试、`webrtc::vp8_rtp` 组帧/缺包测试、loopback 解码断言；`gollum-call` `m2_flow.rs::browser_video_is_decoded_and_cleared_when_participant_leaves` 验证浏览器 VP8 帧解码为 64x64 BGRA 并在 `participant-left` 后清除。M4 新增：`gollum-media` `codec::opus` 编解码/PLC/校验测试、`audio::mixer` jitter buffer 混音与缺包隐藏测试、`webrtc::peer::tests::loopback_peers_exchange_opus_audio`（loopback 两端互发 Opus RTP 并解码）；`gollum-call` `media::tests` 的音频优先策略测试（拥塞降级→暂停→恢复、无音频不降级、loss/RTT/可用码率判定）与 `m2_flow.rs`（`rust_audio_is_sent_to_browser_answerer`、`browser_audio_is_decoded_to_remote_audio_stream`）。M5 新增：`gollum-call` `m2_flow.rs::media_session_sends_and_receives_chat` 验证 `CallMediaSession::send_chat` 的空白/超长消息校验、WS `{"type":"chat"}` 发送与服务端聊天消息写入快照；`gollum-media` `pipeline::tests` 验证短边缩放尺寸与下采样像素、`webrtc::peer::tests::video_sender_max_bitrate_updates_parameters` 验证 sender `maxBitrate` 更新；`gollum-call` `media::tests` 的 `quality_policy_forces_and_adapts_resolution`、`adaptive_quality_policy_never_exceeds_its_max_resolution`、`quality_policy_respects_configured_max_bitrate`、`turn_refresh_delay_schedules_before_expiry` 验证质量策略与 TURN 刷新时机。
- **管线**：preview latest-frame 覆盖、encoder 有界队列非阻塞/丢帧、音频独立队列（`AudioFrameSink` 无界通道与 `tokio::sync::broadcast` 麦克风帧流）、采集 stop/join。
- **质量策略**：relay 阈值（2/3/4 人）由服务端协议逻辑覆盖；客户端测试覆盖 forced 480p/720p、adaptive 降级/恢复计数、`maxResolution` 上限、配置码率上限、sender `maxBitrate` 与帧缩放。
- **多账号与体验（M6）**：`business::call::tests::active_call_blocks_other_accounts_only` 验证活动通话只阻断其他账号、拥有者不受阻断、退出后解除阻断；被阻断窗口的 UI 与释放路径通过代码路径与手动双账号窗口验收。
- **HTTP/WS 集成**：使用本地假 HTTP + WebSocket 服务器（仿照现有 auth/location 测试）验证 join 错误、Cookie/Origin/Authorization 注入、消息转发、关闭码、重连退避；测试绝不访问真实 `dashboard.ebichu.cc`。
- **Media 抽象**：Nokhwa/编码器/WebRTC 可用 mock 或 feature-gated smoke test；真实互通测试标记为手动/显式环境测试。

### 10.2 手动/真实联调矩阵

- 浏览器 Chrome/Edge 与 gollum 双向音视频；
- Rust 先进入 / 浏览器后进入，以及相反顺序；
- 2/3/4 人混合房间；
- 强制 TURN（`iceTransportPolicy = relay`）和 STUN-only 路径；
- 摄像头/麦克风权限拒绝、无设备、仅音频加入；
- 断网/关闭 WebSocket 后 15 秒内重连、超过宽限期后的成员离开；
- 管理员转移、管理员关闭房间、所有人离开自动关闭；
- 房间密码错误/缺失、房间满、房间已关闭；
- 长时间通话与窗口最小化/恢复、GPU/CPU 占用；
- 多账号窗口、关闭窗口/登出/退出时的资源释放。

### 10.3 CI 与 feature 策略

- `cargo check --workspace --all-targets` 与 `cargo test --workspace` 覆盖不启用 native camera 的默认 feature 组合；
- macOS/Windows CI 覆盖 `native-camera` 的编译检查（若依赖安装受限则拆分为明确 job，不能静默跳过目标平台）；
- WebRTC/编解码重型依赖安装到独立 crate 后，确认不会让普通 UI 检查重新编译整个媒体栈；
- 不在 CI 调用生产服务或真实 TURN；需要真实浏览器/网络的手动测试记录在验证清单中，不伪造为自动化通过。

### 10.4 平台打包检查

- macOS：`Info.plist` 包含相机/麦克风用途说明；测试首次权限弹窗与拒绝后重试；
- Windows：验证 Media Foundation 设备访问、防火墙/TURN UDP/TCP 行为、安装包运行；
- 发布构建未签名时继续遵循现有 release workflow 说明；当前暂不配置 macOS/Windows 签名证书，签名/公证不写入仓库秘密。

## 11. 风险与已确认决策

### 11.1 风险

| 风险 | 影响 | 应对 |
| --- | --- | --- |
| `webrtc 0.21.5` API 处于迁移期 | 示例代码不可编译、track/transceiver 参数不明确 | 先在独立 spike 中固定版本编译运行，再接入 app；不直接复制旧 API 示例 |
| Rust 与浏览器 VP8/Opus 互通细节 | 有 SDP 但无画面/无声音 | 第一版锁定 VP8 + Opus，SDP codec 偏好显式配置；逐项核对 negotiated payload type/SSRC/关键帧 |
| 编解码依赖（Opus 等）在 macOS/Windows 构建复杂 | 编译时间/打包体积上升 | VP8 已改为纯 Rust `vp8-encoder`（无 libvpx/pkg-config）；Opus 绑定仍在 M4 评估，编解码适配层隔离在 `gollum-media` 内，必要时验证纯 Rust/GStreamer 备选 |
| 音频回声/时钟漂移 | 通话体验差 | 启用平台 AEC/NS/AGC，独立音频线程、jitter buffer 与 20ms Opus 帧；先双人验证再扩大 |
| GPUI 主线程卡顿或纹理泄漏 | UI 不流畅、内存增长 | 解码/编码/采集/网络全部离开 UI 线程；latest-frame 有界队列；离开/切换释放纹理 |
| 摄像头权限与 Windows 后端差异 | 无法采集或崩溃 | 分平台权限/设备测试；权限拒绝/无设备仍可加入并接收媒体 |
| 多窗口/多账号争抢设备 | 采集失败或串流 | 第一版单活动通话 + 进程级设备租约；后续再设计多会话共享采集 |
| TURN UDP 受限/凭据过期 | 无法跨 NAT 或长时通话中断 | iceServers 同时配置 UDP/TCP；提前刷新凭据；强制 relay 测试 |
| 浏览器/桌面协议漂移 | 字段不兼容、信令失败 | schema + fixtures 快照契约测试；未知消息容错；同步 dashboard schema 变更 |
| Cookie 域名/开发环境差异 | 401 或鉴权泄露 | 生产固定 HTTPS/WSS；只对 dashboard 注入 Cookie；测试用假服务端显式配置 |
| 本地多轨与 SDP 重协商时序 | offer glare、candidate 丢失 | 复用 Web 端发起/礼貌规则、candidate 队列、generation 防竞态；覆盖测试 |
| 长时通话内存/资源增长 | 通话不稳定 | bounded queue、释放远端解码/纹理、soak 测试、统计 dropped frames/bytes |

### 11.2 已确认决策与后续待定项

已确认：

1. **入口**：`CommonView` 侧边栏新增 `Calls` 菜单项。
2. **里程碑顺序**：音频与视频不要求在同一里程碑；先按 M2/M3 跑通视频垂直切片，M4 再补音频。
3. **房间能力**：支持创建房间（`POST /api/rooms`）和房间列表/加入；密码重置不作要求，若后续产品需要再由 dashboard 补充 REST API 后接入。
4. **并发模型**：第一版单活动通话，进程级 `MediaService`/`CallService` 管理设备租约；多窗口并行通话留到后续。
5. **调试能力**：支持 relay-only 配置开关和调试面板（展示连接/候选对/统计指标）；M6 实际默认隐藏 Peer 详细统计，通过 `Debug info` 按钮展开。
6. **发布签名**：暂时不配置 macOS/Windows 签名证书，release workflow 继续产出未签名构建。
7. **多账号通话限制**：同一进程只允许一个账号发起/加入通话；其他账号的 Calls 界面显示阻断文案并禁止操作，拥有者离开后恢复。
8. **媒体引擎与编解码**：`webrtc` crate（webrtc-rs `0.21.5`）+ VP8（M2 实际采用纯 Rust `vp8-encoder 0.1.3`，`gollum-media` `vp8` feature，无 libvpx 原生依赖）+ Opus（规划于 M4，绑定待定）；H.264 硬件编码、VP9、AV1 与 Google libwebrtc FFI 暂不进入第一版。

后续待定/验证项（不阻塞按里程碑实施）：

1. 具体 Rust 绑定与构建方式：VP8 已确认使用纯 Rust `vp8-encoder`；Opus（`libopus`/`audiopus` 或纯 Rust 实现）的版本与 macOS arm64/x86_64、Windows MSVC 构建验证留待 M4 spike；AEC/NS/AGC 与播放设备选择路径在 M4 细化。
2. 屏幕共享是否进入后续路线（暂不进入第一版）。
3. 多窗口/多账号并行通话与共享采集租约的演进（第一版单活动通话）。

## 12. 参考文档

本地设计输入（`.tmp` 不入库，仅供实现时参考）：

- `.tmp/gollum-webrtc-starter/README.md`
- `.tmp/gollum-webrtc-starter/docs/ARCHITECTURE.md`
- `.tmp/gollum-webrtc-starter/docs/DECISIONS.md`
- `.tmp/gollum-webrtc-starter/docs/IMPLEMENTATION_PLAN.md`
- `.tmp/gollum-webrtc-starter/docs/INTEGRATION.md`
- `.tmp/gollum-webrtc-starter/examples/browser-peer/README.md`
- `.tmp/gollum-webrtc-starter/crates/media-core/src/lib.rs`
- `.tmp/gollum-webrtc-starter/crates/media-pipeline/src/lib.rs`
- `.tmp/gollum-webrtc-starter/crates/media-capture-nokhwa/README.md`
- `.tmp/gollum-webrtc-starter/crates/media-webrtc/README.md`
- dashboard 仓库：`docs/room/README.md`、`docs/room/signaling-protocol.md`、`docs/room/rust-client-integration.md`、`docs/room/protocol/v1/room-protocol.schema.json`、`docs/room/protocol/v1/fixtures/*.json`、`docs/room/implementation-audit.md`
- `docs/crate-architecture.md`（媒体与通话 crate 边界）
- `docs/auth.md`（session cookie 与鉴权约定）
- `docs/multi-account.md`（多账号/窗口生命周期）
- `docs/validation-checklist.md`（验证流程）
- `webrtc-rs 0.21.5`：<https://docs.rs/webrtc/latest/webrtc/>
- `TrackLocalStaticSample`：<https://docs.rs/webrtc/latest/webrtc/media_stream/track_local/static_sample/>
- `Nokhwa`：<https://docs.rs/nokhwa/latest/nokhwa/>
