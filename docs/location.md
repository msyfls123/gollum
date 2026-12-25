# 定位模块设计（Location）

> 状态：已实现。本文档定义应用内共享的 `LocationService`、当前基于公网 IP 的定位实现、预留的系统定位接口、`Location Cache` 与用户手动设置 location 的数据模型和交互。领域逻辑位于 `crates/gollum-location/src/`，GPUI Entity 适配位于 `apps/desktop/src/business/location.rs` 与 `apps/desktop/src/views/location.rs`；原占位页面已重命名为 `HomeView`。

## 1. 目标与范围

- 整个应用进程内共享**唯一**的 `LocationService`，多个账号窗口、多个页面以及未来可能的独立 Location 窗口都使用同一个实例与同一份 `Location Cache`。
- 当前默认通过 `https://ipinfo.io/json` 获取公网 IP 定位（IP-based geolocation）。
- 预留系统定位 provider 接口，未来可接入：
  - macOS：`CLLocationManager`（CoreLocation）
  - Windows：`Windows.Devices.Geolocation.Geolocator`（WinRT）
  - 其他平台（如 Linux GeoClue / XDG Desktop Portal）后续按同一接口扩展
  - 当前里程碑**不接入**上述系统接口，只保留接口与占位实现。
- 在任意窗口中都可以通过 `LocationService` 发起定位请求；请求成功后结果写入 `Location Cache`，供所有窗口读取。
- 用户可以手动设置 location；手动设置可覆盖自动定位结果，并且可以恢复自动定位。
- 所有用户可见文本使用英文；UI 使用 `gpui-kit` 组件与主题 token。

## 2. 模块划分

定位领域逻辑放在 `crates/gollum-location/src/`（GPUI-free），GPUI `Entity` 适配在 `apps/desktop/src/business/location.rs`，UI 放在 `apps/desktop/src/views/location.rs`：

```text
crates/gollum-location/src/
├── mod.rs          # 对外导出 LocationService / Location / LocationError 等
├── model.rs        # Location、LocationSource、手动输入与校验、错误类型
├── service.rs      # 应用共享的 LocationService：请求编排、手动覆盖、状态通知
├── cache.rs        # Location Cache：内存快照、持久化、TTL 与损坏回退
├── provider.rs     # LocationProvider trait 与 provider 选择
├── ipinfo.rs       # https://ipinfo.io/json provider
└── system.rs       # 预留系统 provider 接口与占位实现（当前返回 Unsupported）
```

- `LocationService` 由 `apps/desktop/src/app/controller.rs` 在 `controller::init(cx)` 中通过 `cx.new(...)` 创建一次（GPUI `Entity<LocationService>`），存入 `AppController`；通过 `controller::location_service(cx)` 获取共享句柄。
- 视图不自行创建 `LocationService`，也不维护独立的 location 状态缓存；`LocationView` 观察该 entity 并只负责触发操作和渲染服务快照，任意窗口的缓存变化都会触发观察者刷新。
- `LocationService` 内部包装线程安全的 `LocationCore`（`Arc<Mutex<LocationCache>>` + provider + 请求互斥锁）：请求在 `cx.background_spawn` 后台任务中执行并写入缓存，任务完成后回到 UI 线程更新 `pending` 并通过 `cx.notify()` 通知观察者。
- 网络请求必须离开 UI 线程执行（与认证模块一致，使用 `cx.background_spawn` / 后台线程），结果回到 UI 线程后刷新视图。

### 2.1 为什么由 `AppController` 持有

- 应用已有唯一的 `AppController` GPUI `Global` 管理账号窗口、登录窗口与菜单同步；共享的 `LocationService`（`Entity<LocationService>`）放在此处可以保证进程内只有一个实例。
- 关闭某个窗口不会销毁 `LocationService` 或清空 `Location Cache`；重新打开窗口仍读取同一份缓存。
- 多账号模式下，location 是设备/应用级信息而不是账号级 session 数据；所有账号窗口共享同一份位置缓存（手动设置也遵循此规则，见 §6）。

## 3. 数据模型

建议的核心类型（实现时文件名与字段名可微调，语义保持稳定）：

```rust
#[derive(Clone, Debug, PartialEq)]
pub enum LocationSource {
    IpInfo,   // 当前默认：公网 IP 定位
    System,   // 预留：CLLocationManager / Geolocator
    Manual,   // 用户手动设置
}

#[derive(Clone, Debug, PartialEq)]
pub struct Location {
    pub latitude: f64,
    pub longitude: f64,
    pub city: Option<String>,
    pub region: Option<String>,
    pub country: Option<String>,
    pub postal_code: Option<String>,
    pub timezone: Option<String>,
    pub org: Option<String>,
    pub ip: Option<String>,
    pub accuracy_m: Option<f64>,
    pub source: LocationSource,
    pub updated_at: i64, // Unix 秒
}

#[derive(Clone, Debug, Default)]
pub struct LocationCache {
    /// 最近一次自动 provider 返回的结果（IpInfo / System）。
    pub auto: Option<Location>,
    /// 用户手动设置的结果；存在时优先级高于 auto。
    pub manual: Option<Location>,
    pub last_request_at: Option<i64>,
    pub last_error: Option<String>,
}
```

约定：

- 坐标有效范围：纬度 `[-90, 90]`，经度 `[-180, 180]`；任何 provider 或手动输入在写入缓存前都必须校验。
- `LocationSource` 记录当前位置来源，UI 必须展示来源（例如 `IP` / `Manual` / `System`）以及手动设置状态。
- IP 定位精确到城市级，`accuracy_m` 可以为空；UI 不应把 IP 定位展示为精确地址。
- `LocationCache` 的有效位置计算规则：`manual` 存在时返回 `manual`，否则返回 `auto`。即手动设置是显式覆盖，自动刷新不会悄悄覆盖手动结果。

## 4. Location Provider 抽象

### 4.1 Provider trait

```rust
pub trait LocationProvider: Send + Sync {
    fn source(&self) -> LocationSource;

    /// 在后台线程调用；禁止在 GPUI 渲染或同步点击回调中直接调用。
    fn fetch(&self, options: &LocationRequest) -> Result<Location, LocationError>;
}

pub struct LocationRequest {
    /// 是否忽略仍然新鲜的缓存并强制请求 provider。
    pub force_refresh: bool,
}
```

- `fetch` 对当前 IP provider 是阻塞 HTTP 调用，由 `LocationService` 包装为后台任务；未来系统 provider 如果需要回调/主线程桥接，可在 provider 内部通过线程与 channel 封装，对外保持同样的结果类型。
- 所有 provider 失败都转换为统一的 `LocationError`，不把底层敏感信息或完整网络响应直接暴露到 UI 或日志。

### 4.2 当前实现：ipinfo.io（IP 定位）

当前 `LocationService::request_location` 固定使用 `IpInfoProvider`：

- 请求：`GET https://ipinfo.io/json`
- 无需认证 token；严格使用用户要求的该 URL，不添加本地开发地址。
- HTTP 客户端：
  - 不携带 ebichu session cookie；不得复用会自动附加 `__Secure-ebichu_session` 的 `ApiClient` 来访问 `ipinfo.io`。
  - 不向 `ipinfo.io` 发送 `Origin` 或 ebichu 认证头。
  - 建议使用独立的 `reqwest::Client`，设置合理的连接/请求超时（例如 10 秒），并带可识别的 User-Agent（如 `gollum/<version>`）。
- 响应字段映射（字段缺失时按可选处理）：

| ipinfo 字段 | `Location` 字段 | 说明 |
| --- | --- | --- |
| `loc` | `latitude` / `longitude` | 格式 `"lat,lon"`；缺失、解析失败或越界视为 `InvalidResponse` |
| `city` | `city` | 可选 |
| `region` | `region` | 可选 |
| `country` | `country` | ISO 国家/地区代码或名称，原样保存 |
| `postal` | `postal_code` | 可选 |
| `timezone` | `timezone` | 可选 |
| `org` | `org` | 可选 |
| `ip` | `ip` | 公网 IP；仅在内存/缓存中使用，不打印到日志 |
| — | `accuracy_m` | IP 定位不提供，填 `None` |
| 常量 `IpInfo` | `source` | 来源为 `LocationSource::IpInfo` |

- 错误场景：
  - 网络不可达 / DNS 失败 / 超时 → `Network` / `Timeout`
  - 非 2xx 响应 → `HttpStatus(u16)`（例如被限流时给出可重试提示）
  - JSON 非法、`loc` 缺失或无法解析 → `InvalidResponse`
  - 请求被取消或服务关闭 → `Cancelled`（如需）
- 失败时保留原有 `Location Cache` 中的位置，只记录最近错误，不清空已有有效位置。

### 4.3 预留：系统定位接口

预留在 `crates/gollum-location/src/system.rs` 中定义，不改变上层 `LocationService` API：

- 目标平台实现：
  - **macOS**：使用 `CLLocationManager`（CoreLocation）。需要应用 Info.plist 中的位置权限描述（如 `NSLocationWhenInUseUsageDescription`），首次请求触发系统授权；CoreLocation delegate 回调需要桥接到 Rust provider 的结果通道。
  - **Windows**：使用 `Windows.Devices.Geolocation.Geolocator`（WinRT）。需要处理系统位置权限/用户同意流程（如 `RequestAccessAsync`）及异步 `GetGeopositionAsync` 回调；通过 `windows` crate 绑定。
  - **Linux**：后续评估 GeoClue 或 XDG Desktop Portal，不在当前范围。
- 当前阶段：
  - 保留 `LocationProvider` 抽象与 `LocationSource::System`、`LocationError::Unsupported / PermissionDenied` 等错误类型。
  - 不引入 CoreLocation / WinRT 依赖，不触发任何系统权限弹窗。
  - 占位 provider 当前返回 `Unsupported`；provider 选择策略默认为 IP provider。
- 未来启用时：
  - `LocationService` 可按配置/可用性选择 `System` provider，并允许在系统定位不可用或用户拒绝权限时回退到 IP provider。
  - 系统定位结果可以带 `accuracy_m`，仍写入同一个 `Location Cache`（来源为 `System`），并遵守手动设置优先级。

## 5. LocationService 行为

### 5.1 对外操作

建议暴露以下语义（具体方法名在实现时调整）：

- `snapshot() -> LocationSnapshot`：供 UI 一次读取当前位置（手动优先，其次自动缓存）、来源、最近更新时间、是否正在请求、最近错误。
- `request_location(request: LocationRequest, cx)`：向当前自动 provider 发起请求（当前为 ipinfo）；请求在后台线程执行，成功后写入 `Location Cache` 的 `auto` 并持久化，`pending` 状态和完成后的缓存变化通过 entity 通知所有观察窗口。
- `set_manual_location(input: ManualLocationInput, cx) -> Result<Location, LocationError>`：校验并写入手动位置，来源 `Manual`，持久化到缓存；持久化失败时回滚内存修改并返回 `Storage` 错误。
- `clear_manual_location(cx) -> Result<(), LocationError>`：清除手动覆盖，使当前位置回退到自动缓存（如果存在），并持久化。
- 所有 `LocationCache` 变更通过 GPUI entity 的 `cx.notify()` 通知观察者，已打开的各窗口自动刷新 UI。

### 5.2 请求编排与并发

- **Single-flight**：`LocationService` 的 `pending` 状态保证同一时间最多进行一个自动定位请求；请求进行中再次触发 `request_location` 会被忽略（UI 同时禁用刷新按钮），避免多窗口重复请求 `ipinfo.io`。
- **缓存 TTL**：自动定位结果在缓存中保留一段时间（例如 30 分钟，具体常量实现时确定）；未过期且 `force_refresh = false` 时直接返回缓存，不发起网络请求；刷新按钮/显式刷新使用 `force_refresh = true`。
- **手动优先**：自动请求成功只更新 `cache.auto`；当 `cache.manual` 存在时，`current()` 仍返回手动位置。用户清除手动位置后才显示最新自动结果。
- **失败保留旧值**：自动请求失败不清空已有 `auto` 或 `manual`，仅更新 `last_error` 并返回错误，UI 可以保留当前显示并提示重试。
- **跨窗口同步**：请求完成后更新共享缓存并通知所有窗口；视图通过共享 `LocationService` 读取同一快照。实现时注意所有 UI 更新必须切回 GPUI 前台上下文（`cx.update` / `update_in` / `cx.notify`）。

### 5.3 请求时序

```mermaid
sequenceDiagram
    participant U as User
    participant LV as LocationView (任意窗口)
    participant S as 共享 LocationService
    participant C as Location Cache
    participant P as IpInfoProvider
    U->>LV: 点击 Refresh / Get location
    LV->>S: request_location(force_refresh)
    S->>C: 读取 auto / manual / TTL
    alt 缓存新鲜且不强制刷新
        C-->>S: 返回缓存 Location
    else 需要请求
        S->>S: 标记 pending（single-flight）
        S->>P: fetch(GET https://ipinfo.io/json)（后台线程）
        P-->>S: Location 或 LocationError
        alt 成功
            S->>C: 写入 auto 并持久化
            S-->>LV: 返回最新 Location（若存在 manual，current 仍为 manual）
        else 失败
            S->>C: 记录 last_error，保留旧缓存
            S-->>LV: 返回 LocationError
        end
    end
    S-->>LV: 通知缓存版本变化
    LV->>LV: cx.notify() 重新渲染
```

## 6. 手动设置 location

- 入口位于 `LocationView`（任意窗口中的 Location 页面）。
- 用户输入至少包含：
  - `latitude`（必填，`-90..=90`）
  - `longitude`（必填，`-180..=180`）
  - 可选显示名称/城市等标签（如 `label`，用于 UI 展示，不参与定位计算）
- 提交前在表单层做基础校验（非空、数字格式、范围），错误文案使用英文；通过后调用 `LocationService::set_manual_location`。
- 成功后：
  - 构造 `Location { source: Manual, ... }` 写入 `cache.manual`，持久化到缓存文件；
  - 所有窗口读取 `current()` 都得到该手动位置；
  - UI 显示 `Manual` 来源标记和 `Clear manual location` / `Use automatic location` 操作。
- 清除手动设置：
  - 调用 `clear_manual_location()` 移除 `cache.manual`；
  - 若 `auto` 存在则立即回退显示自动位置，否则显示未定位空状态并允许发起请求。
- 手动设置优先级高于自动定位；用户仍可以点击 Refresh 更新 `auto`，但在清除手动设置前不会覆盖当前展示的手动位置。

## 7. 持久化与缓存

### 7.1 存储位置

- `Location Cache` 为应用级共享缓存，不按账号目录拆分；建议持久化到：
  - macOS：`~/Library/Application Support/gollum/location.json`
  - Windows：`%APPDATA%\gollum\location.json`
  - Linux：`~/.config/gollum/location.json`
- 即 `<gollum data dir>/location.json`。当前账号级设置 `<gollum data dir>/accounts/{id}/settings.json` 保持不变；location 不写入账号 settings。
- Unix 权限：数据目录保持 `0700`，`location.json` 写入后设为 `0600`。
- 写入使用临时文件 + rename 的原子替换，避免多窗口/异常退出导致文件损坏。

### 7.2 文件内容与恢复

建议结构（实现时可调整字段名，但需包含来源与时间戳）：

```json
{
  "version": 1,
  "manual": {
    "latitude": 31.2304,
    "longitude": 121.4737,
    "label": "Shanghai",
    "updatedAt": 1735000000
  },
  "auto": {
    "latitude": 37.7749,
    "longitude": -122.4194,
    "city": "San Francisco",
    "region": "California",
    "country": "US",
    "source": "ipinfo",
    "updatedAt": 1735000000
  }
}
```

- 文件不存在：缓存为空，不报错。
- 文件损坏、JSON 非法、坐标越界或版本不支持：忽略非法内容并回退为空缓存（可记录非敏感警告），不得导致应用启动失败。
- 不持久化任何认证 cookie/token；`ip` 是否持久化可按隐私需求选择（建议仅保留必要展示字段，或持久化但不在日志中输出）。
- 手动位置和自动缓存均可持久化，以便重启后仍显示上次位置。

## 8. UI 设计（LocationView）

- 位置：`apps/desktop/src/views/location.rs`，由 `CommonView` 的 `Location` 路由加载；视图本身不依赖窗口类型，未来如果以独立窗口承载也复用同一个 `LocationService`。
- 页面结构（外层为固定高度滚动容器，内部 `v_flex` 保持自然高度，展开 Accordion 时向下撑开并可垂直滚动）：
  1. 顶部标题 `Location` 与提示文案（点击地图放置位置锚点并确认保存）。
  2. 首屏 **地图**（`gpui-maps` `MapView`，高度为窗口 viewport 高度的 `65%`，最小 `320px`）；加载完成前展示 `Spinner` 与 `Loading map...` 占位。地图右侧悬浮 `Go to current location`、`Zoom in`、`Zoom out` 按钮（`gpui-kit` `Button` + `IconName::LocateFixed` / `ZoomIn` / `ZoomOut`）。
  3. 当存在待确认锚点时，地图下方（地图外）展示确认栏：坐标、`Confirm` 与 `Cancel` 按钮；未确认前不写入 `LocationService`。
  4. 当前位置卡片：
     - 有位置：展示城市、region、country、经纬度、来源（`IP` / `Manual` / `System`）和更新时间；
     - 无位置：展示空状态提示与请求中状态；
     - 手动覆盖时展示明显的 `Manual` 标记；
     - 请求/校验失败时展示英文错误文案，不覆盖已有位置显示。
  5. 操作区使用 `gpui-kit` 的 `Accordion`（`multiple(false)`）收纳两组设置，默认折叠：
     - `Automatic location (IP)`：说明当前使用 `https://ipinfo.io/json` 推断位置，展示请求中/手动覆盖提示，提供 `Get location` / `Refresh` 按钮（调用 `request_location(force_refresh: true)`，请求中禁用并显示 loading 状态）。
     - `Manual location`：`Latitude`、`Longitude` 输入（`gpui-kit` `Input`），可选 `Label`，`Set location` 按钮；存在手动位置时额外展示 `Clear manual location`。
  - Accordion 折叠时仅占一行标题高度（面板在弹簧动画结束后卸载），展开时向下撑开并推动页面内容滚动；根元素通过 `.h_auto().flex_shrink_0()` 覆盖组件内部默认的 `size_full()` 高度。
  - Accordion 不自行保存展开状态：`LocationView::open_accordion` 保存当前打开的 item 索引，通过 `Accordion::on_toggle_click` 回写并 `cx.notify()`。
- Globe（`gpui-maps`）集成：
  - 依赖 `gpui-maps = "0.9.2"`，关闭默认的 `mbtiles` / `geoparquet` features，仅启用 `sprite_http_fetch`；basemap 使用无 token 的 `basemaps::load(Basemap::Liberty)`（OpenFreeMap 矢量瓦片，地图自动绘制 attribution 与品牌标记）。
  - `gpui-maps` 0.9.2 依赖 `gpui-pre = "=0.3.16"`，而项目通过 `gpui-kit 1.1.0` 使用 `gpui 0.3.0"`；仓库内 `vendor/gpui-pre` 提供 `name = "gpui-pre"`、lib 名 `gpui` 的兼容 crate（`pub use gpui::*;`），并通过 `Cargo.toml` 的 `[patch.crates-io] gpui-pre = { path = "vendor/gpui-pre" }` 统一到同一个 `gpui 0.3.0`。
  - `MapView` 需要 tokio runtime handle；`LocationView` 使用进程级 `OnceLock<tokio::runtime::Runtime>`（`gollum-maps` 线程）并克隆 handle，确保地图生命周期内 runtime 不会随窗口销毁。
  - **延迟加载**：`LocationView::new` 不再同步编译 basemap 或创建 `MapView`。视图先渲染占位并完成切换；随后在后台 executor 等待 `MAP_LOAD_DELAY`（32ms）并执行 `basemaps::load(Basemap::Liberty)`（样式编译不占用 UI 线程），完成后回到 UI 线程通过 `install_map` 创建 `MapView`、设置 marker 与订阅事件。
  - **默认展示范围**：已存在 location 时，地图以当前坐标为中心，并按当前地图高度（窗口 viewport 的 65%）在对应纬度上展示约 `10km` 的南北跨度；zoom 通过 `zoom_for_area(latitude, map_height, DEFAULT_MAP_SPAN_METERS)` 计算（`DEFAULT_MAP_SPAN_METERS = 10_000.0`，Mercator 纬度缩放，约 `11.7` @ 31°N）。尚无位置时先以 `(0.0, 20.0)`、zoom `2.0` 展示全球，IP 结果到达后通过 `ease_to` 转动并缩放到 10km 范围并放置 marker。
  - 行政区划：继续使用 `Basemap::Liberty`，其内置 `boundary_2`（国界）与 `boundary_3`（`admin_level` 3–6，`minzoom: 5`）图层在 10km 缩放级别（约 z11.7）会绘制省/州、地市及县级等行政区划边界；瓦片来自 OpenFreeMap，地图自动绘制 attribution。
  - **渲染层级（防止地图浮在 Settings 之上）**：`install_map` 在首次绘制前调用 `MapView::set_present_in_scene(true)`，让地图绘制进 GPUI 自身 scene 而不是覆盖窗口内容的原生 `CAMetalLayer`。这样 GPUI 负责裁剪、圆角与 z-order：地图上的悬浮按钮可以正常绘制并点击，NavStack push `SettingView` 后 Settings 的页面背景会自然遮盖地图，不会出现地图浮在 Settings 上方的问题。代价是每帧一次 GPU → CPU 读回，属于该模式的预期取舍。
  - 地图右侧悬浮缩放控件：`render_globe` 在地图容器内叠加一列垂直居中的 `Go to current location` / `Zoom in` / `Zoom out` 按钮（`Button::outline()` + 对应 Lucide 图标 + tooltip），容器使用 `.absolute().right(12px).top_0().bottom_0().justify_center().occlude()`，只占用右侧控件宽度的区域并拦截鼠标事件，避免点击穿透到地图。`Go to current location` 读取共享服务快照中的 `current`（没有时禁用），通过 `recenter_to_current` 居中并恢复到默认 10km 展示范围，绝不使用 `pending_anchor` 临时锚点位置，也不会清除待确认锚点。点击缩放后读取 `MapView::camera_destination().zoom`，以 `MAP_ZOOM_STEP = 1.0` 计算目标并经 `MapView::ease_to` 平滑缩放（`MAP_ZOOM_DURATION = 200ms`），范围限制在 `MAP_MIN_ZOOM = 1.0` 到 `MAP_MAX_ZOOM = 18.0`。
  - 地图区域高度为窗口 viewport 高度的 `65%`（最小 `320px`，`flex_shrink_0` 防止被 flex 布局压缩），圆角通过 `MapView::set_corner_radius(8.0)` 设置。
  - 首次进入且本地没有位置（`snapshot.current.is_none()` 且不在请求中）时，调用一次 `request_location(LocationRequest::cached(), cx)`，结果到达后由 `observe` 处理。
  - 监听共享服务快照：当 `current` 的坐标或 `updated_at` 变化时，更新 GeoJSON marker（`current-location` source，外层白色圆半径 10、内层蓝色圆半径 6，坐标顺序 `[longitude, latitude]`）并调用 `MapView::ease_to` 居中到该坐标且缩放到 10km 范围；相同位置不重复转动，避免打断用户拖拽。
  - **锚点确认流程**：开启 `MapView::set_pointer_events(true)` 并订阅 `MapPointerEvent::Click { lon_lat, .. }`。点击地图时仅设置 `LocationView::pending_anchor` 并在 `pending-anchor` source 绘制橙色锚点 marker（外白圈半径 13、橙色半径 9、中心白点半径 3），不调用 `LocationService`；地图外下方展示坐标及 `Confirm` / `Cancel` 按钮。再次点击会替换当前锚点。点击 `Confirm` 才将 `(longitude, latitude)` 转为 `ManualLocationInput` 并调用 `set_manual_location`，成功后清除锚点与确认栏；点击 `Cancel` 仅移除锚点和确认栏，不修改缓存。手动表单提交成功后也会清除待确认锚点。
  - basemap 加载失败时展示 `Map unavailable` 占位，不阻塞当前位置卡片与 Accordion 操作；marker 更新失败仅记录诊断日志，不暴露坐标。
- 组件使用：
  - 优先 `gpui-kit` 的 `Button`、`Input`/`InputState`、`Accordion` 及主题 token；
  - 输入校验在视图层与服务层各做一次，服务层是最终防线；
  - 不硬编码颜色，使用 `cx.theme()`（地图 marker 与 basemap 自带配色除外）；
  - 所有用户可见文案为英文。
- 视图不直接调用 `reqwest`，只调用 `controller::location_service(cx)` 暴露的 API；阻塞网络操作必须在后台任务执行，禁止在 `render` 或同步点击回调里直接发请求。

## 9. 错误处理与隐私

- 错误类型建议覆盖：`Network`、`Timeout`、`HttpStatus(u16)`、`InvalidResponse`、`InvalidCoordinate`、`Unsupported`、`PermissionDenied`、`Cancelled`。
- 错误信息面向用户使用英文简短说明；详细底层错误仅用于调试，且不得包含完整响应体、cookie、token 或敏感 header。
- 不要在日志/诊断输出中打印：
  - ebichu session cookie / token；
  - 完整 ipinfo 原始响应；
  - 用户精确坐标或公网 IP（需要时只打印 provider/source 和错误类别）。
- 访问 `ipinfo.io` 属于第三方网络请求，文档和后续 UI/设置中应说明当前使用公网 IP 推断位置；未来系统定位 provider 需要平台权限声明与用户授权。

## 10. 测试计划

- `ipinfo` 响应解析单元测试：完整响应、缺少可选字段、`loc` 缺失/非法/越界、非 JSON 响应。
- `LocationCache` 测试：`manual` 优先于 `auto`、TTL 判断、损坏/非法文件回退为空、持久化与权限（Unix `0600`）、原子写。
- `LocationService` 测试：
  - 缓存命中时不发起网络请求；
  - `force_refresh = true` 发起请求并更新缓存；
  - 并发请求 single-flight 不重复请求；
  - 请求失败保留旧缓存并记录错误；
  - 手动设置后自动刷新不覆盖手动位置，清除后回退自动结果。
- Provider 测试使用本地 fake HTTP server（绑定 `127.0.0.1:0`）验证 URL、方法、解析与错误映射；测试不得调用真实 `https://ipinfo.io/json`。
- 表单校验测试：经纬度边界、非数字、空值、英文错误文案。
- Globe 辅助逻辑单元测试：`MapPointerEvent::Click` 的 `(lon, lat)` 到 `ManualLocationInput` 的坐标顺序与校验、当前 marker 与锚点 marker GeoJSON 的 `[longitude, latitude]` 顺序、10km 范围的 `zoom_for_area` 计算结果。
- 不引入平台 CoreLocation / WinRT 依赖的测试，占位 `SystemProvider` 测试返回 `Unsupported`；不编写需要真实 GPU / 网络瓦片的 UI 测试。

## 11. 实现阶段与验收点

### 阶段 1：服务与 IP 定位

- [x] `crates/gollum-location/src/` 提供 `LocationService`、`LocationCache`、`LocationProvider` 与 `IpInfoProvider`。
- [x] `AppController` 在 `controller::init` 中创建唯一共享 `LocationService`，并提供获取入口。
- [x] `LocationView` 可读取共享快照、触发 `request_location`、展示加载/错误/结果。
- [x] 请求成功写入 `Location Cache` 并持久化到 `<gollum data dir>/location.json`。
- [x] 多窗口共享服务与缓存，请求 single-flight，缓存 TTL 生效。

### 阶段 2：手动设置

- [x] `LocationView` 提供手动经纬度输入与校验，支持 `Set location`。
- [x] 手动位置来源为 `Manual`，多个窗口共享，且优先于自动缓存。
- [x] 支持清除手动设置并回退到自动位置。

### 阶段 3：预留系统定位（后续）

- [x] `system.rs` 保持占位实现返回 `Unsupported`，不触发系统权限弹窗。
- [ ] 后续接入 macOS `CLLocationManager` 与 Windows `Windows.Devices.Geolocation.Geolocator` 时，只新增 provider 实现与权限配置，不改变 `LocationService`/缓存/UI 的设备级接口。

### 阶段 4：gpui-maps 地图与 Accordion

- [x] `LocationView` 首屏展示 `gpui-maps` 地图（高度为窗口 65%，最小 320px），并按当前 location 居中。
- [x] 地图样式编译与加载延迟到视图切换完成后在后台执行，避免进入 Location 卡顿。
- [x] 默认展示约 10km 范围（按纬度与视口高度计算 zoom），Liberty basemap 展示行政区划边界。
- [x] 地图右侧提供 Go to current location / Zoom in / Zoom out 悬浮控件，回到当前保存的 location 而不是临时锚点；缩放按 1.0 级步进平滑缩放并限制在 1.0–18.0。
- [x] 地图以 `set_present_in_scene(true)` 绘制在 GPUI scene 内，NavStack push Settings 后不会浮在 Settings 之上。
- [x] 进入视图时本地无 location 则自动发起一次 IP 请求，结果到达后地图转动并缩放到对应坐标，放置 marker。
- [x] 点击地图先放置待确认锚点，地图外展示 Confirm/Cancel；Confirm 后才写入 manual location，Cancel 移除锚点。
- [x] IP 请求按钮与手动经纬度输入收纳进 `gpui-kit` `Accordion`；折叠时仅占标题行，展开时撑开并由外层容器滚动。
- [x] `vendor/gpui-pre` 兼容 patch 使 `gpui-maps 0.9.2` 与 `gpui 0.3.0` 共用同一 GPUI 类型。

### 通用验收点

- [x] 全应用只有一个 `LocationService` 实例，所有窗口共享。
- [x] 当前仅使用 `https://ipinfo.io/json` 获取 IP 定位，不包含本地开发地址。
- [x] 系统 provider 接口已定义但未接入真实平台 API。
- [x] 任何窗口发起的定位请求结果都会进入共享 `Location Cache` 并同步到其它窗口。
- [x] 用户可手动设置、清除 location。
- [x] 所有用户可见文案为英文，不泄露 cookie/token 或敏感定位信息。
