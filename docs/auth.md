# 认证与登录设计（Auth）

本文档描述 gollum 桌面端如何接入 ebichu 的统一登录体系。

服务端实现来自 `@ebichu-cc/auth` 与 `apps/ebichu-login`：

- npm: `@ebichu-cc/auth`（当前 0.1.7）
- 登录 Worker: <https://github.com/msyfls123/ebichu/tree/main/apps/ebichu-login>
- 登录域名: `https://login.ebichu.cc`（gollum 只对接生产环境）

## 1. 总体流程

1. 用户在 gollum 内输入邮箱、密码，调用 `login.ebichu.cc` 的登录/注册接口。
2. 服务端验证通过后，通过 `Set-Cookie` 写入共享 session cookie。
3. gollum 的 HTTP 客户端保存该 cookie，并持久化到用户数据目录下的 `gollum` 目录。
4. 之后 gollum 发往 `ebichu.cc` 及其子域名的所有请求都自动携带该 cookie。
5. 启动时通过 `GET /api/me` 校验 session；返回 `401` 时清除本地状态并回到登录页。

服务端只在登录 Worker 写 cookie；其他 Worker 使用同一个 D1 数据库校验同一个 cookie，不需要再调登录 Worker 或换取 JWT。

## 2. 服务端接口契约

Base URL：`https://login.ebichu.cc`

所有响应均为 JSON，并带 `Cache-Control: no-store`。

### 2.1 `user` 结构

```json
{
  "id": "uuid",
  "email": "user@example.com",
  "createdAt": 1790000000
}
```

- `email` 已在服务端 `trim` 并转小写。
- `createdAt` 为 Unix 秒时间戳。

### 2.2 接口列表

| 方法 | 路径 | 请求体 | 成功响应 | 说明 |
| --- | --- | --- | --- | --- |
| `POST` | `/api/register` | `{ "email": string, "password": string }` | `201` `{ "user": AuthUser }` + `Set-Cookie` | 注册并直接登录 |
| `POST` | `/api/login` | `{ "email": string, "password": string }` | `200` `{ "user": AuthUser }` + `Set-Cookie` | 登录 |
| `POST` | `/api/logout` | 无 | `200` `{ "success": true }` + 清除 cookie | 撤销当前 session |
| `GET` | `/api/me` | 无 | `200` `{ "user": AuthUser, "session": { "expiresAt": number } }` | 校验当前 cookie；无效返回 `401` |

说明：

- `/api/login`、`/api/register` 成功时只在响应体中返回 `user`，**token 只通过 `Set-Cookie` 下发**，不会出现在 JSON 里。
- `/api/logout` 按 `Accept` 区分：请求头含 `text/html` 时返回 `303` 并重定向到 `/`；Rust 客户端应使用 `Accept: application/json` 或不发送 `Accept: text/html`。
- `/api/me` 返回的 `session.expiresAt` 是 Unix 秒时间戳；默认有效期 30 天，没有 refresh 流程。
- 当前登录 Worker **没有暴露** `/api/change-password`，桌面端不要调用该路径（该能力目前只在 `@ebichu-cc/auth` 的通用 Hono 示例中提供）。

### 2.3 请求约束

- Body 必须是合法 JSON，且 `email`、`password` 都是字符串；否则返回 `400`：
  ```json
  { "error": "Invalid input" }
  ```
- Email 规则：`^[^\s@]+@[^\s@]+\.[^\s@]+$`（先 `trim` 再转小写）。注册时不合法返回 `invalid-email`；登录时不合法按凭据错误处理。
- 密码规则：注册时长度至少 8 个字符，否则返回 `weak-password`。
- 服务端密码使用 PBKDF2-SHA-256；客户端不要自行实现或上传任何哈希，原样发送明文密码（HTTPS）。

### 2.4 错误响应

统一格式：

```json
{ "error": "E-mail is already registered", "code": "email-taken" }
```

| HTTP 状态 | `code` | 场景 |
| --- | --- | --- |
| `400` | `invalid-email` | 注册邮箱格式不合法 |
| `400` | `weak-password` | 注册密码少于 8 位 |
| `401` | `invalid-credentials` | 邮箱或密码错误（登录） |
| `409` | `email-taken` | 邮箱已注册 |
| `401` | （无 `code`） | `/api/me` 未登录或 session 失效，`{ "error": "Unauthorized" }` |
| `403` | （无 `code`） | 不安全请求的 `Origin` 缺失或不在白名单，`{ "error": "Forbidden origin" }` |
| `400` | （无 `code`） | 请求体不是合法 JSON 或字段类型不对 |
| `500` | （无 `code`） | 服务端内部错误 |

### 2.5 Origin / CSRF 要求（重要）

`apps/ebichu-login/src/middleware.ts` 对所有 `POST` / `PUT` / `PATCH` / `DELETE` 请求统一校验 `Origin`：

- `Origin` 必须存在；
- 必须等于请求自身的 origin，或匹配 `ALLOWED_ORIGINS`；
- 白名单：`https://ebichu.cc,https://*.ebichu.cc`。

否则返回：

```json
{ "error": "Forbidden origin" }
```

Rust 客户端不是浏览器，不会自动带 `Origin`，因此：

- `POST /api/login`、`POST /api/register`、`POST /api/logout` 必须显式设置：
  ```
  Origin: https://login.ebichu.cc
  ```
- 其他 Worker 上的非 GET 请求同样按其 Origin 白名单设置，例如 `Origin: https://ebichu.cc`。
- `GET` 请求不受该校验影响（`GET /api/me` 不需要 `Origin`）。

## 3. Cookie 规范

### 3.1 生产环境

`apps/ebichu-login/wrangler.jsonc` 配置 `COOKIE_DOMAIN=ebichu.cc`，登录成功返回的 `Set-Cookie` 等价于：

```text
__Secure-ebichu_session=<opaque-token>; Max-Age=2592000; Domain=ebichu.cc; Path=/; HttpOnly; Secure; SameSite=Lax
```

- 名称：`__Secure-ebichu_session`
- 值：不透明随机 token（256-bit），不是 JWT
- 域：`Domain=ebichu.cc`，因此对 `ebichu.cc`、`login.ebichu.cc`、`editor.ebichu.cc` 等全部子域名共享
- 路径：`/`
- 属性：`HttpOnly`、`Secure`、`SameSite=Lax`
- 有效期：30 天（`Max-Age` 按 `expiresAt - now` 计算）
- 服务端只存 `sha256(token)`，D1 泄露不能重放

退出登录时响应会下发删除 cookie 的 `Set-Cookie`（`Max-Age=0`），同时服务端删除该 session。

### 3.2 客户端行为要求

- 登录/注册成功后必须保存 `Set-Cookie`；后续所有项目请求必须携带 `Cookie` 头，值为 `名称=值`（不要把 `Path`、`Domain` 等属性写进请求头）。
- 携带范围：所有 `*.ebichu.cc` 及 `ebichu.cc` 的 HTTPS 请求。
- `Cookie` 是凭证：只允许写入受保护的本地 cookie 文件，禁止写入日志、错误上报、URL 或其它配置。
- `HttpOnly` 是浏览器约束；桌面客户端可以通过 cookie jar 读取 token，但仍必须按密钥级别保护（见 4.4）。
- Session 失效（`/api/me` 或业务接口返回 `401`）时：清除本地 cookie/token，跳转登录页，不要无限重试。
- Session 默认 30 天过期，无 refresh 接口；`session.expiresAt` 可提前判断过期，但最终以服务端 `401` 为准。

## 4. Rust 客户端设计

### 4.1 依赖建议

```toml
reqwest = { version = "0.13", features = ["json", "cookies"] }
serde = { version = "1", features = ["derive"] }
serde_json = "1"
dirs = "6"      # 获取用户数据目录
```

- `reqwest` 的 `cookies` feature 会引入 `cookie_store` 并提供 `reqwest::cookie::Jar`，自动处理 `Set-Cookie`、`Domain`、`Secure`、过期时间。
- 跨重启持久化：多账号模式下把每个账号的 session cookie 保存到 `<数据目录>/accounts/{id}/cookies.json`，启动时按账号读回内存 jar。详见 `docs/multi-account.md`。

### 4.2 模块划分

建议新增：

```text
crates/gollum-auth/src/auth/
  mod.rs        # 对外导出 AuthClient / AuthUser / AuthError
  client.rs     # HTTP 调用：login / register / logout / me
  cookie.rs     # session cookie 解析与匹配
  error.rs      # 错误类型与映射
  store.rs      # cookie 文件读写（用户数据目录）
crates/gollum-auth/src/api.rs # 统一的项目请求客户端（所有请求复用同一 cookie jar）
```

核心约束：**整个项目共享同一个 `reqwest::Client`（或其 cookie jar）**，禁止在业务代码里反复 `reqwest::Client::new()`，否则 cookie 不会带上。

### 4.3 API 封装

```rust
#[derive(Debug, Clone, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AuthUser {
    pub id: String,
    pub email: String,
    pub created_at: i64, // Unix 秒
}

#[derive(Debug, Clone, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionInfo {
    pub expires_at: i64,
}

#[derive(Debug, Clone, serde::Deserialize)]
pub struct MeResponse {
    pub user: AuthUser,
    pub session: SessionInfo,
}

#[derive(Debug, Clone, serde::Deserialize)]
pub struct LoginResponse {
    pub user: AuthUser,
}

#[derive(Debug, Clone, serde::Deserialize)]
pub struct LogoutResponse {
    pub success: bool,
}

#[derive(Debug, Clone, serde::Deserialize)]
pub struct ApiErrorBody {
    pub error: String,
    pub code: Option<String>,
}
```

方法语义：

| 方法 | HTTP | 成功结果 | 关键行为 |
| --- | --- | --- | --- |
| `login(email, password)` | `POST /api/login` | 200 `AuthUser` | 自动保存 `Set-Cookie` 并写入 cookie 文件 |
| `register(email, password)` | `POST /api/register` | 201 `AuthUser` | 同上 |
| `logout()` | `POST /api/logout` | 200 | 带 cookie + `Origin`；无论成功与否都清本地 cookie 文件与 jar |
| `me()` | `GET /api/me` | 200 `MeResponse` | 401 视为未登录 |

错误映射建议：

```rust
#[derive(Debug, thiserror::Error)]
pub enum AuthError {
    #[error("invalid email")]
    InvalidEmail,
    #[error("password must be at least 8 characters")]
    WeakPassword,
    #[error("email already registered")]
    EmailTaken,
    #[error("invalid email or password")]
    InvalidCredentials,
    #[error("session expired or missing")]
    InvalidSession,
    #[error("forbidden origin")]
    ForbiddenOrigin,
    #[error("network: {0}")]
    Network(#[from] reqwest::Error),
    #[error("unexpected status {status}: {message}")]
    Unexpected { status: u16, message: String },
}
```

状态码映射参考 `apps/ebichu-login/src/lib/http.ts`：

- `400` + `code=invalid-email` → `InvalidEmail`
- `400` + `code=weak-password` → `WeakPassword`
- `409` + `code=email-taken` → `EmailTaken`
- `401` + `code=invalid-credentials` → `InvalidCredentials`
- `401` 且无 `code`（`/api/me`）→ `InvalidSession`
- `403` → `ForbiddenOrigin`
- 其他非 2xx：解析 `{error, code}` 后返回 `Unexpected`；解析失败则用状态码兜底

### 4.4 Cookie 保存与恢复

Cookie 持久化位置采用 Electron `app.getPath("userData")` 风格的 `gollum` 数据目录：

- macOS：`~/Library/Application Support/gollum`
- Windows：`%APPDATA%\gollum`（如 `C:\Users\<user>\AppData\Roaming\gollum`）
- Linux：`~/.config/gollum`

多账号布局（详见 `docs/multi-account.md`）：

```text
<数据目录>/
└── accounts/
    └── {user.id}/
        ├── account.json      # AuthUser 元数据（id / email / createdAt）
        ├── cookies.json      # 该账号的 session cookie
        └── settings.json     # 该账号的应用设置
```

账号目录名使用 `/api/me` 返回的 `user.id`，不是邮箱。旧版单账号的根目录 `cookies.json` / `settings.json` 会在启动时迁移到 `accounts/{id}/`，迁移成功后删除旧文件。下文的 `cookies.json` 均指当前账号目录下的文件。

路径解析示例（`dirs`）：

```rust
pub fn app_data_dir() -> std::path::PathBuf {
    #[cfg(target_os = "macos")]
    {
        dirs::data_dir().expect("data dir").join("gollum")
    }
    #[cfg(any(target_os = "windows", target_os = "linux"))]
    {
        dirs::config_dir().expect("config dir").join("gollum")
    }
}
```

持久化格式可直接保存 cookie 字段（或使用 `cookie_store` 的 JSON 序列化）：

```json
{
  "name": "__Secure-ebichu_session",
  "value": "<token>",
  "domain": "ebichu.cc",
  "path": "/",
  "secure": true,
  "http_only": true,
  "same_site": "Lax",
  "expires_at": 1790000000
}
```

流程：

1. 启动时 `create_dir_all(app_data_dir())`；Unix 下将目录权限设为 `0700`、cookie 文件设为 `0600`（Windows 依赖用户配置目录 ACL）。
2. 创建共享 jar：
   ```rust
   let jar = std::sync::Arc::new(reqwest::cookie::Jar::default());
   let client = reqwest::Client::builder()
       .cookie_provider(jar.clone())
       .build()?;
   ```
3. 登录/注册成功后，`reqwest` 自动把 `Set-Cookie` 存入 `jar`，之后的请求自动发送 `Cookie`。
4. 从 `jar.cookies(&url)` 或 `Set-Cookie` 响应头提取 `__Secure-ebichu_session` 的值与过期时间，写入 `cookies.json`。
5. 启动恢复：
   - 扫描 `accounts/`，读取各账号目录下的 `cookies.json`；文件不存在、解析失败或已过期则该账号不可用；
   - 将 cookie 恢复进 jar（用 `jar.add_cookie_str(...)`，带 `Domain=ebichu.cc; Path=/; Secure; HttpOnly; SameSite=Lax`），或后续请求手动附加 `Cookie` 头；
   - 调用 `me()`，`200` 进入该账号；`401` 清理该账号文件并回到登录中心。
   - 仅有一个可用账号时直接进入该账号的 `MainView`；0 个或多个账号时进入带 `Accounts` / `Sign in` tabs 的登录中心。
6. 登出：调用 `POST /api/logout` 后，无论网络成功与否都删除 `cookies.json` 并清空内存 cookie jar。

如果不想使用 jar，也可以手动管理 token：每次发请求前构造 `Cookie: __Secure-ebichu_session=<token>`，但需要自行处理到期、登出清理和所有域名的 cookie 覆盖，推荐优先使用 jar。

### 4.5 所有项目请求携带 cookie

- 业务代码统一通过 `crates/gollum-auth/src/api.rs` 的客户端发请求；该客户端与 `AuthClient` 共享同一个 `reqwest::Client` 或 `Arc<Jar>`。
- 若某个第三方库必须独立发请求，提供辅助方法：
  ```rust
  fn cookie_header_for(jar: &Jar, url: &Url) -> Option<HeaderValue>
  ```
  对 `*.ebichu.cc` 的请求附加 `Cookie`；非白名单域名不要发送 session。
- 不要为不同模块创建新的 `Client::new()`；`reqwest::Client::clone()` 共享连接池和 cookie jar，可以安全 clone。

### 4.6 Origin 设置

为不安全方法统一加一个请求构造 helper：

```rust
fn apply_common_headers(req: reqwest::RequestBuilder, target: &Url, unsafe_method: bool) -> reqwest::RequestBuilder {
    let req = req.header("Accept", "application/json");
    if unsafe_method {
        req.header("Origin", target.origin().ascii_serialization())
    } else {
        req
    }
}
```

- 登录、注册、登出：`Origin: https://login.ebichu.cc`。
- 其他 Worker 的 `POST/PUT/PATCH/DELETE`：`Origin` 使用该 Worker 自身 origin（或允许列表中的 origin）。
- 缺少或错误的 `Origin` 会得到 `403 Forbidden origin`，应视为配置/代码错误，而不是登录失败。

### 4.7 与 GPUI 异步模型集成

GPUI 自带执行器不是 Tokio runtime；直接在 UI 回调里 `await reqwest` 或阻塞调用会卡界面或无法运行。建议二选一：

1. **专用 Tokio runtime**：在后台线程/全局 `OnceLock<tokio::runtime::Runtime>` 中运行 `reqwest` 异步请求，完成后通过 `cx.spawn` / channel 回到 GPUI 上下文更新状态；
2. **blocking + 后台线程**：使用 `reqwest` 的 `blocking` 或 `std::thread::spawn` 执行请求，通过 `futures::channel` / `std::sync::mpsc` 把结果送回 UI 线程。

无论哪种方式，认证请求都不得阻塞 UI 渲染线程；登录中应禁用提交按钮并显示 loading。

### 4.8 UI 状态机

建议状态：

```rust
enum AuthState {
    Restoring,                 // 启动时正在用本地 cookie 调 /api/me
    LoggedOut { error: Option<String> },
    LoggingIn,
    LoggedIn { user: AuthUser, expires_at: i64 },
}
```

流程：

- 启动 → `Restoring` → 有有效 cookie 且 `/api/me` 200 → `LoggedIn`；否则 `LoggedOut`。
- 登录/注册成功 → 写入 cookie 文件 → `LoggedIn`。
- 任意受保护请求返回 401 → 清除 cookie 文件与 jar → `LoggedOut` 并提示重新登录。
- 登录/注册页面表单校验：邮箱非空且符合基本格式，密码至少 8 位；服务端返回的 `error` 文案直接展示但不打印密码。
- 界面使用 gpui-kit 的 `Input` / `Button`，注意遵循 `gpui_kit::init(cx)`、`with_assets(...)`、`gpui_kit::open_window(...)` 的初始化方式。

## 5. 安全注意事项

- 只访问 `https://`，禁止关闭 TLS 证书校验。
- 不在日志、崩溃报告、错误详情中输出密码、token、完整 `Cookie`/`Set-Cookie` 头。
- session cookie 只保存在 `<数据目录>/accounts/{id}/cookies.json`，并限制为当前用户可读（Unix 文件 `0600`、目录 `0700`）；不要存到 localStorage、环境变量或其它配置文件。
- token 只作为 `Cookie` 头发送，不放进 URL query。
- 不要在客户端伪造其他 `Origin`；按目标服务配置正确 origin。
- `SameSite=Lax` 不能阻止同站不同子域 CSRF，因此服务端会强制校验 `Origin`；客户端应严格设置 `Origin`，不要为空。
- 登出/401 时必须同时清理本地 cookie 文件和内存 cookie jar，防止陈旧 credential 残留。

## 6. 实现验收清单

- [ ] 登录、注册、登出、`/api/me` 四个接口封装完成，状态码与错误 `code` 映射正确。
- [ ] 登录/注册响应中的 `Set-Cookie` 被 cookie jar 保存，并在 `/api/me` 确认账号 id 后持久化到 `<数据目录>/accounts/{id}/cookies.json`。
- [ ] 后续所有 `*.ebichu.cc` 请求都自动携带 session cookie（或显式附加 Cookie 头）。
- [ ] 不安全方法均携带合法 `Origin`，不会返回 `403 Forbidden origin`。
- [ ] 启动时按可用账号数量进入 `MainView` 或登录中心；用本地 cookie 调 `/api/me` 校验，401 会清理该账号文件并回到登录中心。
- [ ] 登出会调用服务端撤销接口并清理本地 cookie 文件 + 内存 jar。
- [ ] token 不写入日志；cookie 文件权限收紧；网络请求不阻塞 GPUI UI 线程。
- [ ] 只使用生产域名与接口：`https://login.ebichu.cc`、`__Secure-ebichu_session`、`Origin: https://login.ebichu.cc`。

## 参考资料

- `@ebichu-cc/auth` README / npm: <https://www.npmjs.com/package/@ebichu-cc/auth>
- `apps/ebichu-login`: <https://github.com/msyfls123/ebichu/tree/main/apps/ebichu-login>
- 登录 Worker 中间件（Origin 校验）: <https://github.com/msyfls123/ebichu/blob/main/apps/ebichu-login/src/middleware.ts>
- Cookie 定义: <https://github.com/msyfls123/ebichu/blob/main/packages/ebichu-auth/src/cookie.ts>
- 错误码与状态码映射: <https://github.com/msyfls123/ebichu/blob/main/apps/ebichu-login/src/lib/http.ts>
