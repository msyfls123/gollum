# 多账号模式设计（Multi-account）

> 状态：已实现。本文档描述 gollum 从单账号切换为多账号模式的存储结构、启动策略、登录中心、菜单/托盘与旧数据迁移。实现位于 `crates/gollum-auth/src/accounts.rs`、`apps/desktop/src/app/controller.rs`、`apps/desktop/src/app/menu.rs`、`apps/desktop/src/app/tray.rs`、`apps/desktop/src/views/app.rs`、`apps/desktop/src/views/login.rs`、`apps/desktop/src/views/main.rs`、`crates/gollum-storage/src/settings.rs` 与 `apps/desktop/src/common/settings.rs`。

## 1. 命名：多账号不是多租户

本方案统一称为 **多账号（multi-account）**，而不是多租户（multi-tenant）。

- **多账号**：同一台设备、同一个操作系统用户下，gollum 本地可以保存并切换多个 **ebichu 账号身份**。每个账号独立保存 session cookie、资料和设置，窗口之间按账号归属，但所有账号访问的是同一套服务端资源模型。账号之间不存在租户边界、租户配置或租户级数据隔离。
- **多租户**：通常描述服务端的组织隔离模型，每个租户拥有独立的用户集合、数据分区、权限、配额、计费或配置，并由服务端在请求上下文中强制隔离。gollum 目前没有“租户”实体，也不在客户端实现租户切换或租户级数据隔离。

因此文档、代码标识符和用户可见文案统一使用 `account` / “账号”，不使用 `tenant`。

## 2. 目标

- 支持在同一台设备上保存多个已登录账号，并同时打开多个账号窗口。
- 启动时根据可用账号数量决定进入账号窗口还是登录中心：
  - 恰好 1 个可用账号：直接进入该账号的 `MainView`；
  - 0 个账号：显示登录中心（默认在 Sign in）；
  - 多于 1 个账号：显示登录中心（默认在 Accounts，可选择已有账号进入，也可切换到 Sign in）。
- 菜单 `New window` 始终直接打开登录窗口，不再根据账号数量选择账号窗口。
- 关闭最后一个窗口时退出应用。
- 每个账号的 session cookie 与 `settings.json` 严格隔离在 `<gollum 数据目录>/accounts/{id}/` 下。
- 提供平台菜单：macOS 顶部菜单与 Windows 托盘菜单均展示 `Gollum` 与 `Window` 两个菜单，并在登录、进入账号、登出、窗口开关后同步菜单状态。
- 登录中心支持 tabs：选择已登录账号，或使用现有登录/注册表单；输入已登录账号的邮箱时提示直接打开已有账号。
- 迁移旧的单账号根目录 `cookies.json` / `settings.json` 到 `accounts/{id}/`。

## 3. 数据模型与目录布局

账号 id 使用 `/api/me` 返回的 `user.id` 作为唯一目录名，而不是邮箱。邮箱可能变化，且 id 由服务端提供、不包含路径字符。

```text
<gollum data dir>/
├── accounts/
│   ├── {id}/
│   │   ├── account.json      # AuthUser 元数据：id / email / createdAt
│   │   ├── cookies.json      # 该账号的 session cookie
│   │   └── settings.json     # 该账号的应用设置（如 theme）
│   └── {id}/
│       └── ...
└── (旧版单账号文件：cookies.json / settings.json，仅迁移期间短暂存在)
```

各平台 `<gollum data dir>`：

- macOS：`~/Library/Application Support/gollum`
- Windows：`%APPDATA%\gollum`
- Linux：`~/.config/gollum`

示例 `account.json`：

```json
{
  "id": "0e79032e-6a37-491e-878e-82c9ab9567ce",
  "email": "user@example.com",
  "createdAt": 1795531529
}
```

约束：

- 账号 id 必须为非空 ASCII 字母、数字、`-`、`_`，长度不超过 128，拒绝 `.`、`..`、`/` 等路径片段，防止路径穿越。
- Unix 下 `accounts/`、每个 `accounts/{id}/` 目录权限为 `0700`；`account.json`、`cookies.json`、`settings.json` 权限为 `0600`。
- `accounts/` 下没有合法 `account.json` 或没有有效 cookie 的目录不会被视为可用账号；过期的 `cookies.json` 由 `SessionCookieStore` 在加载时清理。
- 损坏的 `account.json` 不会阻止其它账号加载。
- 账号列表用于菜单与登录中心时，按邮箱（忽略大小写）排序，再按 id 排序，保证稳定。

### 3.1 AccountStore

`AccountStore` 是账号持久化的入口（`crates/gollum-auth/src/accounts.rs`）：

| 能力 | 说明 |
| --- | --- |
| `list_active_accounts()` | 扫描 `accounts/`，返回拥有有效 cookie 的账号列表 |
| `load_account(id)` | 加载指定账号；元数据 id 必须与目录名一致 |
| `find_by_email(email)` | 忽略大小写并去除首尾空白后查找本地已登录账号 |
| `client_for(account, base_url)` | 构造绑定到该账号目录的 `AuthClient`，cookie 读写落在 `accounts/{id}/cookies.json` |
| `save_account_session(user, cookie)` | 校验 id，创建目录，写入 `account.json` 与 `cookies.json`，保留已有 `settings.json` |
| `update_account_user(user)` | 仅更新 `account.json`，不改动 session cookie |
| `authenticate/login/register(...)` | 在临时目录完成登录/注册，再通过 `/api/me` 获取规范 id 后落盘到 `accounts/{id}/` |
| `migrate_legacy(base_url)` | 迁移旧版根目录 session 与 settings |

登录/注册落地流程：

```mermaid
flowchart TD
    A["登录中心提交 email/password"] --> B["在 <data dir>/.pending-login-* 创建临时目录"]
    B --> C["AuthClient 调用 /api/login 或 /api/register"]
    C --> D["调用 /api/me 获取规范 user.id 与 email"]
    D --> E["AccountStore::save_account_session 写入 accounts/{id}/account.json 与 cookies.json"]
    E --> F["删除 .pending-login-* 临时目录"]
    F --> G["替换窗口根视图为 MainView"]
```

临时目录只承载一次登录过程中的 cookie，成功或失败都会被删除；失败时不会产生半成品账号目录。任何日志、错误与诊断都不得输出密码、session token 或完整 `Cookie` / `Set-Cookie` 头。

### 3.2 每账号设置

- `settings.json` 从旧版的 `<data dir>/settings.json` 迁移为 `<data dir>/accounts/{id}/settings.json`。
- `SettingView` 持有当前账号的 `account_dir`，读取与保存该账号目录下的 `settings.json`。
- 账号窗口展示前（`show_main_view`）会加载并应用该账号的主题偏好；缺失、损坏或非法值回退为 `System`。
- 当前 gpui-kit 主题状态是应用级全局状态，同时存在多个账号窗口时，最近一次应用/切换的主题会作用于当前界面；每个账号的偏好仍独立持久化，下次打开对应账号窗口会重新应用其自身偏好。

## 4. 启动策略

启动入口 `apps/desktop/src/main.rs` 设置退出模式后调用 `controller::init` 与 `controller::open_startup_window`：

- 所有平台使用 `QuitMode::LastWindowClosed`：关闭最后一个窗口后应用退出（菜单栏/托盘随之结束）。
- 初始窗口根视图为 `AppView`（`StartupMode::Auto`）；菜单 `Window -> New window` 则直接以 `StartupMode::Login` 打开登录窗口。

`AppView` 的自动启动流程：

1. 后台执行旧版数据迁移（`AccountStore::migrate_legacy`）。
2. 调用 `list_active_accounts()` 统计可用账号数量。
3. 根据数量决策：

```mermaid
flowchart TD
    A["应用启动：AppView(Auto)"] --> M["后台迁移 legacy 数据"]
    M --> C{"可用账号数量"}
    C -->|"0"| L0["LoginView：Sign in tab"]
    C -->|"1"| V["后台 /api/me 校验账号"]
    V -->|"有效"| MV["MainView（该账号）"]
    V -->|"无效/过期"| L1["LoginView + 错误提示"]
    C -->|"> 1"| L2["LoginView：Accounts tab"]
    L2 -->|"选择已有账号"| V2["后台 /api/me 校验"] --> MV2["MainView"]
    L2 -->|"切换到 Sign in / 注册"| L3["LoginView：Sign in tab"]
```

补充规则：

- 若迁移刚得到的账号就是唯一账号，直接使用迁移结果打开账号窗口，不再重复调用 `/api/me`。
- 唯一账号校验失败时，`/api/me` 已清理过期 cookie，界面回到登录中心并展示映射后的错误。
- `window.replace_root` 替换根视图时始终包一层 `gpui_kit::base::Root::new(...)`，并由 `show_login_view` / `show_main_view` 统一处理窗口归属与菜单同步。

## 5. 登录中心（LoginView）

`LoginView` 现在是多账号登录中心，使用 `gpui-kit` 的 `TabBar`、`Tab`、`Button`、`Input`、`Spinner` 与 `PopupMenu` 等组件，所有用户可见文案为英文。

- 两个 tab：
  - **Accounts**：列出本地可用账号，每项显示默认头像与邮箱；已在窗口中打开的账号显示 `Active` 标记，点击该项会直接唤起并聚焦已存在的窗口（等同于菜单中的 `Open`），未打开窗口的账号则后台校验后进入该账号的 `MainView`。
  - **Sign in**：现有登录/注册表单；支持在登录与注册模式间切换，客户端校验邮箱格式与密码至少 8 位。
- 默认 tab：
  - 存在可用账号时进入 **Accounts**；
  - 没有任何账号时进入 **Sign in**。
- 提交登录/注册前，先在本地账号列表中按邮箱（忽略大小写、去首尾空白）查找：
  - 若命中已登录账号，不发起网络请求，弹出 `AlertDialog` 提示该邮箱已登录，并提供 `Open account` / `Cancel`；
  - 选择 `Open account` 时，若该账号窗口已存在则聚焦已有窗口；否则校验账号并在当前窗口进入 `MainView`。
- 表单提交中禁用输入、tab 切换与按钮，并显示 loading；错误以英文映射文案展示。
- 登录或注册成功后，账号落盘到 `accounts/{id}/`，窗口切换为该账号的 `MainView`；若同一账号已在其它窗口打开，新窗口会关闭并聚焦已有窗口。

## 6. 菜单与托盘

菜单模型与平台无关，定义在 `apps/desktop/src/app/menu.rs`（`MenuAction` / `MenuEntry` / `MenuBarModel`），由 `build_menu_model(accounts, login_open, open_account_ids)` 生成：

```text
Gollum
└── Quit                                  Secondary+Q（macOS: ⌘Q / Windows: Ctrl+Q）

Window
├── New window                            Secondary+N（macOS: ⌘N / Windows: Ctrl+N）
├── ────────────────
├── Login window
│   ├── Open                              Secondary+1（macOS: ⌘1 / Windows: Ctrl+1）
│   └── Close
├── Account: example@email.com
│   ├── Open                              Secondary+2（macOS: ⌘2 / Windows: Ctrl+2）
│   ├── Close                             (Secondary+W 关闭当前聚焦窗口)
│   └── Sign out
└── Toggle fullscreen
```

规则：

- 菜单名称统一首字母大写。
- `New window` 始终直接打开登录窗口（若已有登录窗口则聚焦它）。
- `New window` 下方只列出当前**已打开**的窗口：登录窗口打开时显示 `Login window`，某账号窗口打开时显示 `Account: {email}`；关闭后的窗口不再出现在菜单中。菜单顺序即窗口索引顺序（1-based）：登录窗口（若已打开）在前，其后按邮箱排序的已打开账号窗口。
- 每个窗口条目的三级子菜单都是对**该已存在窗口**的操作：
  - `Open`：显示并聚焦该窗口，同时对应 `Secondary+1`..`Secondary+9` 快捷键；
  - `Close`：关闭该窗口；
  - `Sign out`（仅账号窗口）：注销账号，即关闭该账号窗口并从本地已登录账号中移除（清除 cookie；账号目录与设置保留）。
- 键盘快捷方式统一使用 GPUI 的平台感知修饰键 `secondary`：macOS 映射为 `Command`（菜单显示 `⌘`），Windows 保持 `Ctrl`（托盘显示 `Ctrl+...`）：
  - `Secondary+Q`：退出应用；
  - `Secondary+N`：打开新的登录窗口；
  - `Secondary+1`..`Secondary+9`：唤起并聚焦对应索引位置的已打开窗口；
  - `Secondary+W`：关闭当前聚焦的窗口（先 `Secondary+1` / `Secondary+2` 选择窗口，再 `Secondary+W` 即关闭对应索引的窗口）。
- 菜单末尾提供 `Toggle fullscreen`，调用活动窗口的 `Window::toggle_fullscreen()`（用于进入/退出原生全屏）。
- `Quit` 退出整个应用。macOS 通过 `cx.set_menus(...)` 应用到顶部菜单，菜单快捷键由 GPUI keymap 根据 `secondary-*` 绑定自动展示；Windows 托盘使用同一菜单模型与 accelerator 显示快捷键（`Ctrl+...`）。`New window`、窗口 `Open` / `Close`、`Sign out` 与 `Toggle fullscreen` 通过 GPUI action 分发。
- Windows 通过 `apps/desktop/src/app/tray.rs` 创建托盘图标（运行时生成黑色圆角方块加字母 `g` 的 32x32 图标），使用 `tray-icon` 构建同一菜单模型；托盘菜单事件在前台任务中轮询并转换为 `MenuAction` 分发。
- macOS 的 `Window` 菜单用于展示窗口与账号操作。GPUI 的 macOS 实现会把名称严格等于 `Window` 的菜单注册为 `NSApp.windowsMenu`，AppKit 随后会自动注入 Minimize / Zoom / Move & Resize 等系统菜单项；为避免这些系统项，`menu::to_gpui_menus` 在 macOS 下给该菜单名称追加零宽空格（可见标题仍为 `Window`），并自行提供 `Toggle fullscreen`。

### 6.1 菜单同步时机

`controller::sync_menus` 重建并刷新平台菜单/托盘，在以下时机调用：

- `controller::init` 初始化后；
- `AppView` 启动或登录完成后设置账号列表（`set_accounts` / `refresh_accounts`）；
- `show_login_view` / `show_main_view` 完成窗口归属切换；
- 任意窗口关闭回调（`on_window_closed`）清理登录窗口/账号窗口记录后；
- 打开窗口失败清理 pending 状态后；
- 账号登出完成、账号列表刷新后；
- 登录中心校验账号并刷新账号列表后。

## 7. 窗口与控制器

`AppController`（`apps/desktop/src/app/controller.rs`，GPUI `Global`）保存：

- `store: Option<AccountStore>` 与致命初始化错误；
- `accounts: Vec<Account>` 当前活跃账号快照；
- `login_window: Option<AnyWindowHandle>`；
- `account_windows: HashMap<String, AnyWindowHandle>`，账号 id 到窗口句柄；
- `pending_login` / `pending_accounts`：异步打开窗口期间的防重标记。

窗口归属规则：

- **一个登录窗口**：再次打开登录窗口只聚焦已有登录窗口；同一窗口被转换为账号窗口或登录窗口时更新归属记录。
- **每个账号最多一个账号窗口**：再次聚焦只显示已有窗口；若登录中心打开一个已在其它窗口登录的账号，当前窗口会关闭。
- **`New window` / `Secondary+N`**：始终调用 `open_login_window`，直接打开登录窗口（若已有登录窗口则聚焦，不按账号数量切换）。
- **`Open` / `Secondary+1`..`Secondary+9`**：`controller::focus_window_by_index` 按打开窗口列表（登录窗口优先，其后按邮箱排序的已打开账号窗口）唤起并聚焦对应窗口。
- **关闭窗口**：菜单 `Close` 与 `Secondary+W` 通过 `controller::request_close_window` 延迟到当前 update 完成后调用 `window.remove_window()`（避免在活动窗口的动作分发期间重入更新该窗口）；窗口关闭回调会清理 `login_window` / `account_windows` 与 pending 状态并同步菜单。若关闭的是最后一个窗口，应用退出。
- **`Toggle fullscreen`**：`controller::toggle_active_window_fullscreen` 找到当前活动窗口（若没有则取第一个窗口），延迟后调用 `window.toggle_fullscreen()` 进入或退出全屏。
- **`Sign out`**：
  1. 在后台线程调用该账号 `AuthClient::logout()`（始终清理本地 cookie，即使服务端请求失败）；
  2. 重新读取可用账号，将该账号从本地已登录账号列表（菜单/登录中心）中移除，并移除其窗口映射；
  3. 若该账号窗口存在，直接关闭该窗口（不复用为登录窗口）；
  4. 同步菜单。账号目录与 `settings.json` 保留，仅清除 session；若关闭的是最后一个窗口，应用退出。
- `MainView` 的头像菜单 `Log out` 与账号窗口菜单 `Sign out` 走同一登出流程。
- **通话功能（单活动通话）**：同一进程只允许一个账号发起或加入 CallRoom 通话。`CallService` 记录活动通话拥有者的账号 id/email；其他账号窗口的 `Calls` 页面显示英文阻断提示并隐藏/拒绝通话、房间、摄像头与麦克风操作；被阻断窗口关闭或切换路由时不会释放共享通话/采集资源；拥有者离开或房间关闭后自动解除阻断。详见 `docs/media.md` §7.1。

## 8. 旧版单账号数据迁移

迁移入口为 `AccountStore::migrate_legacy(base_url)`，在初始窗口 `AppView` 的自动启动阶段后台执行，可重复调用（幂等）：

1. 以 `<gollum data dir>` 创建旧版 `AuthClient`；若根目录不存在有效 `cookies.json`，返回 `None`，不做任何修改。
2. 使用旧 cookie 调用 `/api/me`：
   - 成功：取得规范 `user.id` 与 `email`；
   - `401`：视为 `InvalidSession`，旧 cookie 已被清理；
   - 其它错误：返回错误并展示映射后的提示，不删除旧 cookie。
3. 将用户资料与 cookie 写入 `accounts/{id}/account.json` 与 `cookies.json`。
4. 若 `accounts/{id}/settings.json` 不存在且根目录存在旧 `settings.json`，复制该文件（权限 `0600`）；已有账号设置时绝不覆盖。
5. 账号目录完整写入成功后，删除旧根目录 `cookies.json` 与 `settings.json`。

失败或中断时旧文件保留，下次启动可重试；迁移不会覆盖已有的账号设置。测试覆盖了文件级迁移、保留已有账号设置与真实 `/api/me` 流程（使用本地 fake HTTP 服务）。

## 9. 模块职责

| 文件 | 职责 |
| --- | --- |
| `crates/gollum-auth/src/accounts.rs` | `Account` / `AccountStore`、多账号目录读写、登录/注册落地、旧版迁移 |
| `apps/desktop/src/app/controller.rs` | `AppController` 全局状态、窗口归属与关闭、启动策略、登出、菜单同步 |
| `apps/desktop/src/app/menu.rs` | 平台无关菜单模型、GPUI action 定义与分发、菜单单元测试 |
| `apps/desktop/src/app/tray.rs` | Windows 托盘图标、菜单构建与事件轮询（仅在 `target_os = "windows"` 编译） |
| `apps/desktop/src/views/app.rs` | 启动门控 `AppView`、`show_login_view` / `show_main_view` 根视图替换 |
| `apps/desktop/src/views/login.rs` | 多账号登录中心：Accounts / Sign in tabs、重复登录提示、认证流程 |
| `apps/desktop/src/views/main.rs` | 账号窗口主壳：`NavStack`、`CommonView` / `SettingView`、登出委托 |
| `crates/gollum-storage/src/settings.rs` | 账号级 `settings.json` 路径、主题偏好读写、旧版设置路径辅助 |
| `apps/desktop/src/common/settings.rs` | GPUI 主题状态、应用主题偏好与系统外观同步（从 storage 重导出设置类型） |
| `apps/desktop/src/views/settings.rs` | 账号级设置页面：General 主题与 About / Licenses |
| `apps/desktop/src/main.rs` | 应用入口：`QuitMode::LastWindowClosed`、初始化 settings/controller 并打开初始窗口 |

## 10. 验收点

- [x] macOS 顶部菜单与 Windows 托盘具备 `Gollum -> Quit` 与 `Window -> New window / separator / 已打开窗口列表 / Toggle fullscreen`，每个窗口子菜单为 `Open` / `Close`（账号窗口另有 `Sign out`），账号条目名为 `Account: {email}`。
- [x] `New window` 始终直接打开登录窗口；菜单只列出当前已打开的窗口，操作作用于对应已存在窗口；菜单名称首字母大写并展示快捷键。
- [x] macOS `Window` 菜单不包含 AppKit 自动注入的系统窗口项，仅保留自有的 `Toggle fullscreen`。
- [x] 初始启动根据可用账号数量路由：1 个直达 `MainView`，0 个或大于 1 个显示登录中心。
- [x] 关闭最后一个窗口时退出应用；`Sign out` 关闭该账号窗口并清除本地 cookie，使其从本地账号列表移除。
- [x] 登录中心使用 tabs 展示已登录账号与登录/注册表单；已打开窗口的账号显示 `Active` 标记，点击后聚焦已有窗口；输入已登录邮箱会提示并使用弹窗建议打开已有账号。
- [x] 菜单名称首字母大写并展示快捷键：快捷键统一使用 `secondary`（macOS 为 `Command`，Windows 为 `Ctrl`）；`Secondary+Q` 退出、`Secondary+N` 新窗口、`Secondary+1`..`Secondary+9` 唤起对应索引窗口、`Secondary+W` 关闭当前聚焦窗口（配合索引选择即关闭对应索引窗口）。
- [x] 登录、自动进入、登出、窗口关闭与打开失败均同步菜单/托盘状态。
- [x] 账号数据按 `/api/me` 返回的 id 存放在 `accounts/{id}/`，每账号独立 `cookies.json` 与 `settings.json`，目录/文件权限收紧。
- [x] 旧版根目录账号数据可迁移至 `accounts/{id}/`，迁移后旧文件清理，且不覆盖已有账号设置。
- [x] 多账号下同一时间只允许一个账号使用通话功能，其他账号窗口显示阻断文案且不能操作或中断拥有者的通话/采集。
- [x] 不打印密码、session token 或完整 `Cookie` / `Set-Cookie` 头。
- [x] 所有用户可见文本为英文，优先使用 `gpui-kit` 组件与主题 token。
