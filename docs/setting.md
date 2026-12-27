# 设置页面设计（Settings）

> 状态：已实现。本文档约定 settings view 的结构、组件选择和交互，实现位于 `apps/desktop/src/views/settings.rs`、`apps/desktop/src/common/settings.rs` 与 `crates/gollum-storage/src/settings.rs`。多账号下设置为账号级数据，布局见 `docs/multi-account.md`。

## 1. 目标

- 新增一个 settings view，主体内容使用 `gpui-kit` 的 `setting` 组件（`Settings` / `SettingPage` / `SettingGroup` / `SettingItem`）。
- 顶层提供两个入口/页面：**General** 和 **About**。
- 所有用户可见文本必须是英文（`Settings`、`General`、`About`、`Theme`、`Light`、`Dark`、`System` 等）。
- 尽量复用 `gpui-kit` 已有组件；只有 `gpui-kit` 没有的能力才自定义 element，并放到 `apps/desktop/src/elements/`。

## 2. 入口与导航

- 视图文件：`apps/desktop/src/views/settings.rs`（`SettingView`），在 `apps/desktop/src/views/mod.rs` 中导出。
- `SettingView` 以当前账号目录 `accounts/{id}/` 构造，读写该账号自己的 `settings.json`。
- 入口：已登录后进入 `MainView`（`NavStack`），由 `CommonView` 侧边栏的 `Settings` 项触发，将 `SettingView` push 到 `NavStack`。
- `SettingView` 顶部为自定义顶栏：`Back` 按钮放在 `Settings` 组件自带 sidebar 的正上方（固定为与 sidebar 相同宽度的左侧区域），点击触发 `NavStack.pop` 返回 `CommonView`。路由结构详见 `docs/router.md`。
- 未登录状态不提供设置入口。

## 3. 页面结构

`gpui-kit` 的层级是 `Settings -> SettingPage -> SettingGroup -> SettingItem`。因此文档中的两个顶层 group「General」「About」在组件模型中分别用两个 `SettingPage` 承载，显示为侧栏中的两项：

```text
Settings
├── SettingPage "General"
│   └── SettingGroup "Appearance"
│       └── SettingItem "Theme"
│           └── RadioGroup: Light / Dark / System
└── SettingPage "About"
    ├── SettingGroup（版本信息）
    └── SettingGroup "Licenses"
        └── 开源软件版权与许可证信息
```

预期使用方式（示意，非最终实现）：

```rust
Settings::new("settings")
    .page(
        SettingPage::new("General").group(
            SettingGroup::new()
                .title("Appearance")
                .item(SettingItem::new("Theme", /* theme field */)),
        ),
    )
    .page(
        SettingPage::new("About")
            .group(/* version info group */)
            .group(/* licenses group */),
    )
```

## 4. General / Appearance / Theme

### 4.1 主题选项

- 应用层主题偏好使用独立枚举，至少包含三个值：
  - `Light`
  - `Dark`
  - `System`（跟随系统）
- 注意 `gpui_kit::component::theme::ThemeMode` 只有 `Light` 和 `Dark`；`System` 需要应用层自己记录偏好，再映射到具体主题。
- 主题切换控件使用 `gpui_kit::component::radio::{Radio, RadioGroup}`：
  - `RadioGroup` 采用横向布局（`RadioGroup::horizontal("theme-preference")` 或等价配置）。
  - 选项固定顺序：`Light`、`Dark`、`System`，由 `selected_index` 与主题偏好映射。
  - 通过 `on_change` / `on_click` 回调更新偏好并调用 `cx.notify()`。

### 4.2 行为

- 选择 `Light`：调用 `Theme::change(ThemeMode::Light, Some(window), cx)`。
- 选择 `Dark`：调用 `Theme::change(ThemeMode::Dark, Some(window), cx)`。
- 选择 `System`：调用 `Theme::sync_system_appearance(Some(window), cx)`，并跟随系统外观变化（系统外观变化时重新同步）。
- 主题切换后立即生效，无需重启。
- 用户偏好需要持久化，启动时先读取偏好并应用，再渲染界面。
  - 存放位置为账号级设置文件：`<gollum data dir>/accounts/{id}/settings.json`（macOS 为 `~/Library/Application Support/gollum/accounts/{id}/settings.json`）。
  - 若文件不存在、损坏或值非法，回退到 `System`。
  - 打开账号窗口前会加载并应用该账号的偏好；旧版根目录 `<gollum data dir>/settings.json` 在启动迁移时复制到账号目录（不覆盖已有账号设置）。
  - gpui-kit 当前主题是应用级全局状态；多个账号窗口同时存在时，切换主题会影响当前界面的全局主题，但每个账号的偏好仍独立持久化。

### 4.3 文案

- 页面：`General`
- 分组：`Appearance`
- 设置项：`Theme`，说明文案如 `Choose the application color theme`
- 选项：`Light`、`Dark`、`System`

## 5. About 页面

### 5.1 版本信息

- 展示应用名称 `gollum` 与当前版本。
- 版本号优先来自 Cargo 包信息（`env!("CARGO_PKG_VERSION")`）；如后续需要，可额外展示构建 tag 或 commit hash。
- 版本信息只读，使用 `SettingGroup` + 只读 `SettingItem` 或自定义只读 element 展示。

### 5.2 Licenses group

- 在 About 页面增加 `Licenses` 分组，列出项目使用的开源软件版权与许可证信息。
- 范围限定为 workspace 下各 crate 及 `apps/desktop/Cargo.toml` 中直接声明的 `dependencies` 和 `dev-dependencies`（含 target-specific 依赖），不拆解传递依赖。内容包括：
  - 包名与版本
  - 许可证表达式
  - authors
  - 仓库地址
- 许可证数据不应手工随意编造；仓库根目录维护由 Cargo 元数据生成的 `THIRD_PARTY_LICENSES.md`，通过 `include_str!` 嵌入 `SettingView` 的 `Licenses` 分组，在固定高度的可滚动区域内展示。
  - 使用 `python3 scripts/generate_third_party_licenses.py` 从 `cargo metadata` 重新生成，新增/删除直接依赖后运行一次即可。
  - 完整许可证文本保留在对应上游包/仓库中。
- 分组标题使用英文，例如 `Licenses` 或 `Open Source Licenses`；列表内容保持英文（许可证原文本身不翻译）。

## 6. 组件与目录约定

- settings 页面主体必须优先使用 `gpui-kit` 的 `setting` 组件；主题切换使用 `radio` 组件。
- View 放在 `apps/desktop/src/views/`，例如 `apps/desktop/src/views/settings.rs`。
- 如果许可证列表、版本行等需要自定义可复用 UI，放在 `apps/desktop/src/elements/`。
- 使用主题 token（`ActiveTheme` / `cx.theme()`），不要硬编码颜色。
- 所有用户可见文本使用英文。

## 7. 实现验收点

- [x] 已登录界面可进入 settings view，并可返回主界面。
- [x] settings view 使用 `gpui-kit` 的 `Settings` 组件渲染 `General` 和 `About` 两个页面。
- [x] `General` 下有 `Appearance` 分组，使用 `RadioGroup` 提供 `Light` / `Dark` / `System` 三个主题选项。
- [x] 三个主题选项均能即时生效，`System` 能跟随系统外观变化。
- [x] 每个账号的主题偏好独立持久化到 `accounts/{id}/settings.json`，在打开该账号窗口时恢复，非法/缺失时回退到 `System`。
- [x] `About` 页面展示版本信息，并包含 `Licenses` 分组展示开源软件版权与许可证信息。
- [x] 所有用户可见文案均为英文。
- [x] 补充对应单元测试（`crates/gollum-storage/src/settings.rs`：偏好索引、读写、异常回退、权限）。
