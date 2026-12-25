# 路由与页面结构设计（Router）

> 状态：已实现。本文档描述 gollum 的根视图切换、`NavStack` 页面栈以及 `CommonView` 内部的自定义 `Route` / `Router` 结构。多账号启动策略、窗口归属与菜单/托盘见 `docs/multi-account.md`。

## 1. 目标

- 应用在登录态判断之后只呈现两个主视图：`LoginView`（多账号登录中心）和 `MainView`（单账号主界面）。
- 启动时先迁移旧版数据并统计可用账号：恰好 1 个账号时校验后直接进入该账号的 `MainView`；0 个或多个账号进入 `LoginView`。登录成功后通过替换窗口根视图切换到 `MainView`。
- `MainView` 使用 `gpui-kit` 的 `NavStack`：
  - 栈底固定为 `CommonView`；
  - 从 `CommonView` 侧边栏点击 `Settings` 时，将 `SettingView` push 进栈；
  - `SettingView` 的 `Back` 按钮将 `SettingView` pop 出栈，回到 `CommonView`。
- `CommonView` 内部实现 `Sidebar` + `ContentView` 布局：
  - 左侧侧边栏展示导航项（`Home`、`Location` 与 `Settings`），支持折叠；
  - 折叠后头部 logo 变为黑色圆角方块（内含字母 `g`），导航项仅显示图标；
  - 右侧内容区由一个自定义 `Router<R>` 管理，当前页面以 `gpui::AnyView` 持有；
  - 内容区标题前提供 `SidebarToggleButton`，图标随折叠状态切换；
  - 默认进入 `Home`（`HomeView`），点击 `Location` 在内容区加载 `LocationView`。
- 所有用户可见文本使用英文；UI 优先使用 `gpui-kit` 已有组件与主题 token。

## 2. 页面结构总览

```mermaid
graph TD
    Boot["App 启动 / 迁移 + 账号数量判断"] -->|"0 个或多个账号 / 会话失效"| Login["LoginView (Accounts / Sign in tabs)"]
    Boot -->|"恰好 1 个有效账号"| Main["MainView (NavStack)"]
    Login -->|"选择已有账号或登录成功: 替换窗口根视图"| Main
    Main --> Common["CommonView (NavStack 根页面)"]
    Main --> Setting["SettingView (NavStack push 页面)"]
    Common --> Sidebar["Sidebar"]
    Common --> Content["ContentView: Router<CommonRoute> + AnyView"]
    Sidebar -->|"Home (默认)"| Home["HomeView"]
    Sidebar -->|"Location"| Location["LocationView (操作共享 LocationService)"]
    Sidebar -->|"Settings"| Setting
    Setting -->|"Back: NavStack.pop"| Common
    Common -->|"Log out"| Login
```

## 3. 根视图切换流程

### 3.1 启动阶段

1. `main.rs` 创建窗口，初始根视图为 `AppView`（`apps/desktop/src/views/app.rs`）。
2. `AppView` 是一个轻量启动门控视图，负责会话判断、迁移与根视图替换：
   - 数据目录/store 初始化失败：渲染启动错误页面。
   - `StartupMode::Auto`（仅启动时）：后台迁移旧版单账号数据并统计可用账号：
     - 恰好 1 个账号：后台 `/api/me` 校验，成功替换根视图为 `MainView`；失败回到 `LoginView` 并展示映射后的错误。
     - 0 个或多个账号：替换根视图为 `LoginView`；无账号时默认 `Sign in`，多账号时默认 `Accounts`。
   - `StartupMode::Login`：直接替换根视图为 `LoginView`。
   - `StartupMode::Account(account)`：后台 `/api/me` 校验该账号，成功替换根视图为 `MainView`，失败回到 `LoginView` 并展示映射后的错误。
3. `LoginView` 是多账号登录中心，支持选择已有账号与登录/注册：
   - 成功进入账号时调用共享的根视图替换函数，将根视图替换为该账号的 `MainView`；
   - 同一账号已在其它窗口打开时，新窗口会关闭并聚焦已有窗口。

### 3.2 根视图替换的实现约束

- GPUI 0.3 中 `Window` 提供的是 `Window::replace_root`；`VisualContext::replace_root_view` 是带窗口上下文的包装，内部同样调用 `Window::replace_root`。
- `gpui_kit::open_window` 会把应用视图包在 `gpui_kit::base::Root` 中。直接 `replace_root` 会丢失这一层 Base `Root`，导致 PopupMenu、弹层、焦点与窗口级组件状态异常。
- 因此所有根视图替换都统一通过 `show_login_view` / `show_main_view` 辅助函数执行：

```rust
window.replace_root(cx, |window, cx| {
    let view = cx.new(|cx| /* 构造 LoginView / MainView */);
    gpui_kit::base::Root::new(view, window, cx)
});
```

- 根视图替换通过 `controller::store(cx)` 获取 `AccountStore`，不依赖旧的根视图或 `Arc<AuthClient>` 继续存活；`show_login_view` / `show_main_view` 会同步窗口归属与菜单。

### 3.3 启动与登录时序

```mermaid
sequenceDiagram
    participant U as User
    participant AV as AppView (启动门控)
    participant LV as LoginView
    participant MV as MainView
    participant NS as NavStackState
    participant CV as CommonView

    U->>AV: 启动应用
    AV->>AV: 后台迁移旧版数据并统计可用账号
    alt 恰好 1 个可用账号
        AV->>AV: 后台 /api/me 校验
        alt 会话有效
            AV->>MV: 替换根视图
        else 会话失效
            AV->>LV: 替换根视图并显示错误
        end
    else 0 个或多个账号
        AV->>LV: 替换根视图（登录中心）
    end
    U->>LV: 选择已有账号或提交登录/注册
    LV->>LV: 后台 /api/me 校验或 AccountStore 认证
    LV->>MV: 成功后替换根视图
    MV->>NS: push(CommonView, Immediate)
    NS-->>U: 展示 Sidebar + HomeView（默认路由）
```

## 4. MainView 与 NavStack

- 文件：`apps/desktop/src/views/main.rs`。
- `MainView` 持有：
  - `account: Account`：当前窗口所属账号；
  - `stack: Entity<NavStackState>`：`gpui-kit::base::NavStackState`；
  - `_common: Entity<CommonView>`：栈底页面；
  - `setting_view` 与订阅：跟踪当前推入的 `SettingView`，防止重复 push。
- 初始化时创建 `CommonView`，并以 `NavMotion::Immediate` push 为栈底页面。
- 渲染时在 `MainView::render` 中输出 `NavStack::new(&self.stack).size_full()`。
- `NavStack` 的根页面不会被 `pop` 弹出；`SettingView` 返回时调用 `stack.pop(NavMotion::Animated, cx)`。
- `MainView` 订阅 `CommonViewEvent`：
  - `OpenSettings`：以当前账号目录创建 `SettingView`，订阅其 `SettingViewEvent::Back`，然后 `push` 进 `NavStack`；
  - `Logout`：委托 `controller::sign_out_account(&account.id, cx)`；控制器在后台登出、清理该账号 cookie、将该账号从本地账号列表移除、关闭账号窗口并同步菜单（若为最后一个窗口则退出应用）。

## 5. CommonView：Sidebar + Router

### 5.1 布局

- 文件：`apps/desktop/src/views/common.rs`。
- 左侧为 `gpui_kit::component::sidebar::Sidebar`，宽度约 220px，启用图标折叠（collapsed 宽度 48px），包含：
  - 头部：展开时显示 `gollum`，折叠时显示黑色圆角方块与字母 `g`；
  - 路由菜单项，由 `CommonRoute::ALL` 生成（当前为 `Home` 和 `Location`，默认进入 `Home`）；
  - `Settings` 菜单项（点击发射 `CommonViewEvent::OpenSettings`）；
  - 折叠状态下菜单项只保留图标，由 `SidebarMenu` / `SidebarMenuItem` 自动处理。
- 右侧为内容列：
  - 顶部栏：左侧依次为 `SidebarToggleButton`（图标根据 `collapsed` 在 `PanelLeftClose` / `PanelLeftOpen` 间切换）和当前路由标题，右侧为已登录用户头像按钮；
  - 头像按钮点击打开 `PopupMenu`，展示用户邮箱与 `Log out` 项；
  - 下方内容区渲染 `Router` 当前持有的 `AnyView`。

### 5.2 自定义 Route 与 Router

- 文件：`apps/desktop/src/views/router.rs`。
- `Route` trait 定义页面元信息与构造逻辑：

```rust
pub trait Route: Copy + PartialEq + 'static {
    fn id(self) -> &'static str;
    fn title(self) -> &'static str;
    fn icon(self) -> gpui_kit::assets::IconName;
    fn build_view(self, window: &mut Window, cx: &mut App) -> AnyView;
}
```

- `Router<R: Route>` 持有当前 `route: R` 与当前页面 `content: AnyView`：

```rust
pub struct Router<R: Route> {
    route: R,
    content: AnyView,
}
```

- 关键行为：
  - `Router::new(route, window, cx)`：通过 `route.build_view(window, cx)` 构造初始 `AnyView`（需要窗口上下文的页面如 `LocationView` 可直接创建 `InputState`）；
  - `Router::route()`：返回当前路由；
  - `Router::content()`：返回当前 `AnyView` 克隆用于渲染；
  - `Router::navigate(route, window, cx)`：路由变化时重新 `build_view` 并返回 `true`，相同路由返回 `false` 避免重复重建。
- 侧边栏点击路由项调用 `CommonView::navigate`，后者更新 `Router` 并在变化时 `cx.notify()`。

### 5.3 路由表

| 路由 | `id` | 标题 | 图标 | 页面视图 |
| --- | --- | --- | --- | --- |
| `CommonRoute::Home` | `home` | `Home` | `House` | `HomeView` (`apps/desktop/src/views/home.rs`，默认路由) |
| `CommonRoute::Location` | `location` | `Location` | `MapPin` | `LocationView` (`apps/desktop/src/views/location.rs`，操作共享 `LocationService`) |

新增页面时：
1. 在 `CommonRoute` 增加枚举值；
2. 将其加入 `CommonRoute::ALL`；
3. 实现 `id` / `title` / `icon` / `build_view`；
4. 侧边栏会自动生成对应菜单项，内容区按 `AnyView` 渲染对应视图。

## 6. 各视图职责

| 文件 | 类型 | 职责 |
| --- | --- | --- |
| `apps/desktop/src/views/app.rs` | `AppView` | 启动门控：迁移、账号数量策略、会话校验、恢复中 spinner、启动错误页；通过辅助函数替换根视图 |
| `apps/desktop/src/views/login.rs` | `LoginView` | 多账号登录中心：`Accounts` / `Sign in` tabs、账号列表（已打开窗口的账号带 `Active` 标记，点击聚焦已有窗口）、重复登录提示、登录/注册表单与后台认证 |
| `apps/desktop/src/views/main.rs` | `MainView` | `NavStack` 容器；管理 `CommonView` / `SettingView` 的 push/pop 与登出 |
| `apps/desktop/src/views/common.rs` | `CommonView` | Sidebar + ContentView 布局、路由导航、账户头像与退出菜单 |
| `apps/desktop/src/views/router.rs` | `Route` / `Router<R>` | 自定义路由抽象与 `AnyView` 内容管理 |
| `apps/desktop/src/views/home.rs` | `HomeView` | `Home` 路由页面（原占位演示内容，默认进入） |
| `apps/desktop/src/views/location.rs` | `LocationView` | `Location` 路由页面：观察共享 `LocationService`，展示定位结果与错误，支持发起 IP 定位请求和手动设置/清除 location |
| `apps/desktop/src/views/settings.rs` | `SettingView` | 基于 `Settings` 组件的设置页面：`General`（主题）与 `About`（版本、许可证）；顶部 `Back` 栏位于 sidebar 上方 |
| `apps/desktop/src/views/mod.rs` | 模块导出 | 统一导出视图与事件类型 |

## 7. 事件与交互

### 7.1 事件类型

- `LoginViewEvent::Authenticated(AuthUser)`：`LoginView` 登录或注册成功。
- `CommonViewEvent`：
  - `OpenSettings`：请求 `MainView` 将 `SettingView` push 到 `NavStack`；
  - `Logout`：请求 `MainView` 执行登出。
- `SettingViewEvent::Back`：请求 `MainView` 从 `NavStack` pop 当前设置页。

### 7.2 交互流程

1. **登录或选择账号成功**：`LoginView` 后台校验/认证成功 → 替换根视图为该账号的 `MainView` → `MainView` 创建并 push `CommonView`。
2. **切换页面**：`Sidebar` 的 `Home` / `Location` 项被点击 → `CommonView::navigate(route, window, cx)` → `Router` 更新 `AnyView` → 内容区渲染对应的 `HomeView` / `LocationView`。
3. **进入设置**：`Sidebar` 的 `Settings` 项被点击 → 发射 `CommonViewEvent::OpenSettings` → `MainView` 创建 `SettingView` 并 `NavStack.push` → 全屏展示 `SettingView`。
4. **返回**：`SettingView` 的 `Back` 按钮 → 发射 `SettingViewEvent::Back` → `MainView` 调用 `NavStack.pop` → 回到 `CommonView`。
5. **登出**：头像菜单的 `Log out` → 发射 `CommonViewEvent::Logout` → `controller::sign_out_account` 后台登出并清理该账号 cookie → 关闭账号窗口并同步菜单（若为最后一个窗口则退出应用）。

### 7.3 设置导航时序

```mermaid
sequenceDiagram
    participant U as User
    participant CV as CommonView
    participant MV as MainView
    participant NS as NavStackState
    participant SV as SettingView

    U->>CV: 点击 Settings
    CV-->>MV: CommonViewEvent::OpenSettings
    MV->>SV: 创建 SettingView
    MV->>NS: push(SettingView, Animated)
    NS-->>U: 展示 SettingView
    U->>SV: 点击 Back
    SV-->>MV: SettingViewEvent::Back
    MV->>NS: pop(Animated)
    NS-->>U: 返回 CommonView
```

## 8. 异步与线程约束

- 所有阻塞网络请求（`AuthClient::login/register/me/logout`）通过 `cx.background_spawn` 在后台线程执行，禁止在 `render` 或同步点击回调中直接调用。
- 结果通过 `cx.spawn_in(window, ...)` + `update_in` / `AsyncWindowContext::update` 回到 UI 线程，再更新状态或替换根视图。
- 登出时由控制器在后台调用该账号的 `AuthClient::logout()`（无论服务端请求是否成功都会清除本地 cookie），完成后更新账号列表、窗口归属（关闭账号窗口）与菜单；关闭最后一个窗口时应用退出。
- 不打印密码、session token 或完整 `Cookie` / `Set-Cookie` 头。

## 9. 约束与约定

- 用户可见文本全部使用英文。
- 视图放在 `apps/desktop/src/views/`，可复用元素放在 `apps/desktop/src/elements/`。
- 优先使用 `gpui-kit` 组件：`NavStack`、`Sidebar`、`SidebarMenu`、`SidebarMenuItem`、`Button`、`PopupMenu`、`Spinner` 等。
- 颜色使用主题 token（`cx.theme()`），仅默认头像调色板沿用 `avatar_for` 的确定性颜色。
- `SettingView` 使用 `gpui-kit` 的 `Settings` 组件实现 `docs/setting.md` 中的 `General` / `About` 页面，并在组件 sidebar 上方提供 `Back` 顶栏。
- 根视图替换必须保留 `gpui_kit::base::Root` 包装。

## 10. 验收点

- [x] 启动时迁移旧版数据并按账号数量决定根视图：1 个有效账号进入 `MainView`，0 个或多个账号进入登录中心 `LoginView`。
- [x] 登录或选择已有账号成功后替换窗口根视图进入对应账号的 `MainView`。
- [x] `MainView` 使用 `NavStack`，默认页面为 `CommonView`。
- [x] `CommonView` 左侧为 `Sidebar`，右侧内容区由自定义 `Router<CommonRoute>` + `AnyView` 管理，默认路由为 `Home`（`HomeView`）。
- [x] 点击 `Location` 在内容区加载 `LocationView`，并通过共享 `LocationService` 展示/操作定位。
- [x] 点击 `Settings` 将 `SettingView` push 到 `NavStack`。
- [x] `SettingView` 的 `Back` 按钮 pop 回 `CommonView`。
- [x] 头像菜单保留邮箱与 `Log out`，登出由 `controller::sign_out_account` 处理并关闭该账号窗口，清理本地 cookie。
- [x] 所有用户可见文本为英文，优先复用 `gpui-kit` 组件与主题 token。
- [x] `SettingView` 按 `docs/setting.md` 实现 `General` / `About`、主题切换与 `Licenses` 分组。
