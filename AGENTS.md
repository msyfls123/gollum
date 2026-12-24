# AGENTS.md

Repository guidance for coding agents working on `gollum`.

## Project Overview

- `gollum` is a Rust desktop application built with GPUI through the `gpui-kit` crate.
- The crate uses Rust edition 2024 and follows the `nightly` toolchain declared in `rust-toolchain.toml`.
- The application is a multi-account, authentication-gated desktop app: it stores multiple signed-in accounts under the gollum data directory, opens an account's `MainView` when there is exactly one active account, and otherwise shows a tabbed login hub (`Accounts` / `Sign in`).
- Authentication talks to the production ebichu login service at `https://login.ebichu.cc` (not a local development server).
- A platform menu (macOS menu bar) and Windows tray expose `Gollum -> Quit` and `Window -> New window`, followed by the currently open `Login window` and/or `Account: {email}` entries with `Open` / `Close` / `Sign out` submenu actions, and a final `Toggle fullscreen` item. `New window` opens the login window. The macOS menu deliberately avoids `NSApp.windowsMenu` (GPUI's macOS menu label gets a zero-width suffix) so AppKit does not inject its own system window items. Closing the last window quits the app.
- Keyboard shortcuts use GPUI's platform-aware `secondary` modifier (`Command` on macOS, `Ctrl` on Windows): `Secondary+Q` quits, `Secondary+N` opens a new login window, `Secondary+1`..`Secondary+9` focus the window at that 1-based open-window index, and `Secondary+W` closes the active window. Windows tray accelerators display `Ctrl+...`.

## Commands and Environment

### Cargo registry workaround

The local `~/.cargo/config` may point the crates.io source at a legacy `git://mirrors.ustc.edu.cn` URL that no longer works. For every cargo command in this environment, pass a sparse registry override:

```sh
cargo check --config 'source.ustc.registry="sparse+https://mirrors.ustc.edu.cn/crates.io-index/"'
cargo test --config 'source.ustc.registry="sparse+https://mirrors.ustc.edu.cn/crates.io-index/"'
cargo build --release --config 'source.ustc.registry="sparse+https://mirrors.ustc.edu.cn/crates.io-index/"'
```

Do not commit machine-specific registry configuration into the repository. The workaround is only for this environment's broken global cargo config.

### Toolchain

- `rust-toolchain.toml` selects `nightly`.
- If the compiler reports `error[E0463]: can't find crate for 'core'`, the active toolchain or target is missing its standard library. Check `rustup show`, ensure the nightly toolchain is installed (`rustup toolchain install nightly`), and ensure the target's std component is available (`rustup target list --installed`, then `rustup target add <target>` when needed).
- Dependencies include GPUI's native/platform crates. On macOS a working linker/Xcode command line tools setup is required for full builds.

### Running the app and tests

```sh
cargo run --config 'source.ustc.registry="sparse+https://mirrors.ustc.edu.cn/crates.io-index/"'
cargo test --config 'source.ustc.registry="sparse+https://mirrors.ustc.edu.cn/crates.io-index/"'
```

- The integration tests in `tests/auth_flow.rs` start a local `TcpListener` fake HTTP server on `127.0.0.1:0`. They need loopback socket binding permission. In a sandbox that blocks `bind`, run the tests outside the sandbox; a sandbox failure presents as `PermissionDenied` / `Operation not permitted`.
- Tests must never call the real `https://login.ebichu.cc` service.

## Code Layout

- `src/lib.rs` exposes the library modules grouped by responsibility, and re-exports the grouped modules at the crate root (`crate::auth`, `crate::controller`, etc.):
  - `common` (`src/common/`) — shared helpers:
    - `api` — shared HTTP client (`ApiClient`) that attaches the session cookie to matching requests and sets `Origin` for unsafe methods.
    - `avatar` — deterministic default avatar helper (`avatar_for`) mirrored from `packages/ebichu-auth/src/avatar.ts` in the ebichu monorepo.
    - `settings` — account-scoped persisted settings (`theme: light | dark | system`) in `<gollum data dir>/accounts/{id}/settings.json`, theme application via `gpui-kit`, and system appearance synchronization; also exposes legacy settings paths for migration.
  - `business` (`src/business/`) — domain logic:
    - `auth` (`src/business/auth/`) — authentication client, cookie parsing/persistence, `AuthUser` / `AuthError`, and the default gollum data directory.
    - `accounts` — `Account` / `AccountStore`: per-account persistence under `<gollum data dir>/accounts/{id}/` (`account.json`, `cookies.json`, `settings.json`), login/register binding via `/api/me`, and legacy single-account migration.
    - `location` (`src/business/location/`) — shared application `LocationService` (GPUI entity held by `AppController`), `LocationCache` persisted at `<gollum data dir>/location.json`, `LocationProvider` abstraction, `IpInfoProvider` (`https://ipinfo.io/json`, never carrying ebichu cookies), reserved `SystemLocationProvider` (currently `Unsupported`), coordinate validation, and manual location override.
  - `app` (`src/app/`) — application lifecycle and platform shell:
    - `controller` — `AppController` GPUI `Global`: active account snapshot, login/account window tracking, startup window policy, sign-out, window-close cleanup, and menu synchronization.
    - `menu` — platform-independent menu model (`MenuAction`, `MenuEntry`, `MenuBarModel`), GPUI menu conversion/actions, action registration and dispatch.
    - `tray` — Windows-only tray icon and menu integration (`tray-icon`), gated by `#[cfg(target_os = "windows")]`.
  - `views` — full-screen GPUI views (`src/views/`):
    - `app` — per-window `AppView` bootstrap gate (`Auto` / `Login` / `Account` modes) that migrates legacy data, applies the account-count startup policy, and replaces the window root with `LoginView` or `MainView` via `show_login_view` / `show_main_view`.
    - `login` — `LoginView` login hub with `Accounts` / `Sign in` tabs; lists signed-in accounts, handles sign-in/registration, and prompts with an alert dialog when the entered e-mail is already signed in.
    - `main` — `MainView` shell backed by `gpui_kit::base::NavStack`, rooted at `CommonView`, pushing `SettingView`, and delegating `Log out` to `controller::sign_out_account`.
    - `common` — `CommonView`: sidebar + content area; `CommonRoute` / `Router` live here.
    - `router` — custom `Route` trait and `Router<R>` holding the current route and `AnyView` content; `Route::build_view` receives `&mut Window` so pages can create `InputState`.
    - `home` — `HomeView` placeholder page loaded by the default `Home` route.
    - `location` — `LocationView` operating on the shared `LocationService`: lazily loads a `gpui-maps` map (65% of window viewport height, min 320px) after the view switch completes (style compilation off the UI thread), centers it on the current location at a ~10km span showing Liberty administrative boundaries, auto-requests IP geolocation once when no cached location exists, and keeps IP/manual controls inside a `gpui-kit` `Accordion` (`.h_auto().flex_shrink_0()` so it fits its content inside a scrollable column). Clicking the map only places a pending anchor; the `Confirm`/`Cancel` bar outside the map commits it to `LocationService` or discards it. Zoom in/out and `Go to current location` `Button` controls float vertically centered on the map's right edge (recenter uses the service's current location, never the pending anchor; zoom is a 1.0-step `MapView::ease_to`, clamped 1.0–18.0). The map is created with `MapView::set_present_in_scene(true)` so it draws inside GPUI's scene: overlay controls paint above it and a pushed `SettingView` covers it instead of the native map layer floating over Settings.
    - `settings` — `SettingView` built with gpui-kit's `Settings` component per account directory: `General` (theme `RadioGroup`) and `About` (version and scrollable `Licenses` group); a `Back` bar sits above the component's sidebar.
    - `mod` — exports views and event types from `src/views/mod.rs`.
  - `elements` — reusable GPUI element components (`src/elements/`, including `default_avatar`). Place small, composable UI building blocks here when they are reused across views.
- `src/main.rs` contains the application entry point: it configures `QuitMode::LastWindowClosed` so closing the last window exits the app, initializes settings/theme and the controller before opening the startup window. The root bootstrap view lives in `src/views/app.rs`.
- `THIRD_PARTY_LICENSES.md` is the generated disclosure summary embedded by the `Licenses` settings group; regenerate it from Cargo metadata when dependencies change.
- `docs/auth.md` is the authoritative authentication specification and design document (written in Chinese). Keep implementation consistent with it.
- `docs/router.md` describes the root view switching, `MainView` `NavStack`, and `CommonView` `Router` architecture (written in Chinese). Keep implementation consistent with it.
- `docs/setting.md` describes the settings view and theme preference design (written in Chinese); it is implemented.
- `docs/location.md` describes the shared `LocationService`, IP/system location providers, `Location Cache`, and manual location design (written in Chinese); implemented in `src/business/location/` and `src/views/location.rs`.
- `docs/multi-account.md` describes the multi-account design, storage layout, startup policy, login hub, menu/tray model, and legacy migration (written in Chinese); keep implementation consistent with it.
- `tests/auth_flow.rs` contains end-to-end tests against a scripted fake HTTP server, including account store login and legacy migration flows.
- `tests/location_flow.rs` contains fake HTTP server tests for the ipinfo provider (request path, headers, no cookies, parsing, HTTP error mapping).

## Dependency and GPUI Conventions

- `gpui` is aligned with `gpui-kit = "1.1.0"` (`gpui = "0.3.0"`). Prefer using APIs re-exported through `gpui_kit` rather than adding duplicate GPUI-family dependencies.
- `gpui-maps = "0.9.2"` is used for the Location globe with `default-features = false, features = ["sprite_http_fetch"]` (no MBTiles/GeoParquet). It pins `gpui-pre = "=0.3.16"`; the local `vendor/gpui-pre` crate (`name = "gpui-pre"`, `lib name = "gpui"`, `pub use gpui::*;`) and `[patch.crates-io] gpui-pre = { path = "vendor/gpui-pre" }` keep it on the project's single `gpui 0.3.0`. Keep this patch when adding map code, and keep its tokio `Runtime` alive for as long as any `MapView` exists.
- Component imports come from `gpui_kit::component` (for example `component::input::{Input, InputState}`, `component::button::{Button, ButtonVariants}`).
- **Prefer existing `gpui-kit` components over hand-rolled UI**: before building a control from raw `div()`s, check `gpui_kit::component` for an existing component (for example `Button`, `Input`, `Radio`/`RadioGroup`, `Settings`/`SettingPage`/`SettingGroup`/`SettingItem`, `PopupMenu`/`PopupMenuItem`, `Label`, `Spinner`, `Avatar`, `GroupBox`, `Switch`, `Checkbox`). Use `gpui-kit` components and their built-in variants/states unless the library genuinely lacks the capability. If a custom element is unavoidable and reusable, put it in `src/elements/`.
- **Directory conventions for UI code**:
  - View components (screen-level or stateful GPUI views implementing `Render`) live in `src/views/` and are exported from `src/views/mod.rs`. For example `src/views/app.rs` and `src/views/login.rs`.
  - Element components (smaller reusable UI pieces built with GPUI elements/`IntoElement`, not full-screen views) live in `src/elements/` and are exported from `src/elements/mod.rs`.
  - Keep view files free of large reusable element implementations; extract reusable elements into `src/elements/` instead.
- Application initialization follows this pattern:
  - `gpui_kit::application().with_assets(gpui_kit::assets::Assets)`
  - call `gpui_kit::init(cx)` before opening windows
  - open windows with `gpui_kit::open_window(...)`
- The UI uses the gpui-kit theme tokens via `ActiveTheme` (`cx.theme()`), not hard-coded colors, for the login and app shell. Intentional exceptions are the deterministic avatar palette colors from `avatar_for`.
- `gpui_kit::open_window` wraps the provided view in a Base `Root`; do not wrap it in another `Root` manually. When replacing the window root with `window.replace_root`, wrap the new view in `gpui_kit::base::Root::new(view, window, cx)` and use the shared helpers in `src/views/app.rs` (`show_login_view` / `show_main_view`).
- The window uses `gpui_kit::assets::AllAssets` so the full Lucide icon catalog (for example `IconName::MapPin`) is available.
- Use `Input` + `InputState` for text fields. Password fields set `.masked(true)` on `InputState` and an appropriate `InputContentType`.
- Use `Button` from gpui-kit for actions. Some button style/state methods come from traits (`ButtonVariants`, `Disableable`), so import those traits when needed.
- For async work, keep blocking network calls off the UI thread:
  - run blocking `AuthClient` operations with `cx.background_spawn(async move { ... })`
  - await the task and update view state with `cx.spawn_in(window, ...)` and `this.update_in(cx, |view, window, cx| ...)`
  - never call `AuthClient::login/register/me/logout` directly in `render` or a synchronous click handler.

## Authentication Requirements

Production API contract (see `docs/auth.md` for full details):

- Base URL: `https://login.ebichu.cc`
- Endpoints: `POST /api/login`, `POST /api/register`, `POST /api/logout`, `GET /api/me`
- Session cookie: `__Secure-ebichu_session`
  - `Domain=ebichu.cc`, `Path=/`, `HttpOnly`, `Secure`, `SameSite=Lax`, 30 days
- Account storage: `<user data dir>/gollum/accounts/{user.id}/`
  - macOS: `~/Library/Application Support/gollum/accounts/{id}/`
  - Windows: `%APPDATA%\gollum\accounts\{id}\`
  - Linux: `~/.config/gollum/accounts/{id}/`
  - Per-account files: `account.json` (`AuthUser` metadata), `cookies.json` (session cookie), and `settings.json` (account-scoped settings).
  - The account id comes from `/api/me` `user.id`; validate it as ASCII alphanumeric/`-`/`_` (max 128) before using it as a directory name.
  - Unix permissions are tightened to `0700` on `accounts/`, each account directory, and the gollum data directory, and `0600` on account files/cookies.
  - Legacy single-account root files (`<gollum data dir>/cookies.json` and `settings.json`) are migrated into `accounts/{id}/` on startup and removed only after a successful migration; never overwrite an existing account's `settings.json`.
- All project requests to matching hosts must include the session cookie when valid. `ApiClient` handles this centrally.
- Every unsafe HTTP method (non-GET/HEAD/OPTIONS/TRACE) must send a valid `Origin` header. For `https://login.ebichu.cc`, the origin is `https://login.ebichu.cc`.
- Error mapping: `400 invalid-email` → `InvalidEmail`, `400 weak-password` → `WeakPassword`, `409 email-taken` → `EmailTaken`, `401 invalid-credentials` → `InvalidCredentials`, `401` with missing session/`invalid-session` → `InvalidSession`, `403` → `ForbiddenOrigin`.
- `AuthClient::me()` clears the local cookie when the server rejects the session.
- `AuthClient::logout()` always clears the local cookie, even if the server request fails.
- Every window belongs to either the single login window or one account (`controller::claim_login_window` / `claim_account_window`). Opening an account window for an account already open focuses the existing window and closes the duplicate.
- `MainView` logout and account menu `sign out` both call `controller::sign_out_account`: log out off the UI thread, clear the local cookie (removing the account from the local signed-in account list), close that account's window, refresh accounts, and sync menus. Account directories and settings are kept. If no windows remain, the app quits.
- Client-side validation in the login view: basic email format check and password length of at least 8 characters.
- Do not log, print, or include passwords, session tokens, or complete `Cookie` / `Set-Cookie` headers in errors or diagnostics.
- Do not add local `ebichu-login` development endpoints or `localhost:4321` fallbacks; use the production service contract.

### UI Flow

- Startup and menu policy live in `src/app/controller.rs` and `src/app/menu.rs`: the menu model is built from the active account list plus login/account window presence and pushed to macOS menus (`cx.set_menus`) and the Windows tray (`tray::apply_menu`). Call `controller::sync_menus` after any account/window state change.
- Root bootstrap in `src/views/app.rs` (`AppView`): per-window modes `Auto` (startup), `Login` (`New window` / login window), `Account` (account window).
  - `Auto` migrates legacy root files, counts active accounts, and opens the sole account's `MainView` when exactly one exists; otherwise (0 or >1) it replaces the root with the login hub.
  - `Login` opens the login hub directly; `Account(account)` validates the account via `/api/me` and falls back to the login hub with a mapped error.
- Menu `New window` always opens the login window (focusing an existing login window if present) rather than choosing an account window. Menu entries below `New window` list only currently open windows; each submenu acts on that existing window (`Open` shows/focuses, `Close` closes, `Sign out` closes and signs out). Account submenus are labeled `Account: {email}`. `Toggle fullscreen` toggles native fullscreen on the active window.
- Closing the last window quits the application (`QuitMode::LastWindowClosed`).
- Root switching uses `Window::replace_root` with `gpui_kit::base::Root::new(...)` so the Base `Root` is preserved; only `LoginView` and `MainView` are application roots.
- `LoginView` is the login hub: `Accounts` tab lists signed-in accounts (accounts whose window is already open show an `Active` badge and clicking them focuses that existing window), `Sign in` tab supports sign-in and registration. If a submitted email matches an active account, it shows an alert dialog suggesting to open that account rather than signing in again. Inputs/buttons are disabled while submitting and errors are mapped to English text.
- `MainView` (`src/views/main.rs`) is a per-account `gpui_kit::base::NavStack` whose root page is `CommonView`; `SettingView` is pushed onto the stack and popped with its `Back` button and receives that account's directory for settings.
- `CommonView` (`src/views/common.rs`) shows a `Sidebar` on the left and a `Router<CommonRoute>` + `AnyView` content area on the right. Sidebar items switch routes (default `Home` → `HomeView`, `Location` → `LocationView`); `Settings` emits `CommonViewEvent::OpenSettings` for `MainView` to push `SettingView`; `Log out` emits `CommonViewEvent::Logout`.
- `LocationService` is created once in `controller::init` and stored in `AppController`; `controller::location_service(cx)` returns the shared `Entity<LocationService>`. All windows observe the same cache and manual override; ipinfo requests run in `cx.background_spawn` and never send ebichu session cookies.
- The `CommonView` header shows the signed-in user's circular initial avatar on the right.
- Clicking the avatar opens a `PopupMenu` showing the user's e-mail and a `Log out` item.
- `SettingView` uses gpui-kit's `Settings` component with `General` and `About` pages:
  - `General` has an `Appearance` group whose `Theme` item uses a horizontal `RadioGroup` for `Light` / `Dark` / `System`.
  - Theme changes apply immediately, persist to `<gollum data dir>/accounts/{id}/settings.json`, and restore when that account's window is shown; missing/invalid files fall back to `System`.
  - `System` follows window appearance changes through `Window::observe_window_appearance` installed at window creation.
  - `About` shows the app version and a `Licenses` group rendering `THIRD_PARTY_LICENSES.md` in a scrollable area.
  - The `Back` button is in the top bar directly above the settings sidebar; it emits `SettingViewEvent::Back` for `MainView` to pop the stack.

## Release / CI Notes

- `.github/workflows/verify.yml` runs `cargo check --all-targets --locked` and `cargo test --locked` on `macos-latest` and `windows-latest` for pushes to `main`, pull requests, and `workflow_dispatch`.
- `.github/workflows/release.yml` builds release binaries for:
  - `aarch64-apple-darwin`
  - `x86_64-apple-darwin`
  - `x86_64-pc-windows-msvc`
- It runs on `v*` tags and `workflow_dispatch`, zips each binary, uploads workflow artifacts, and attaches artifacts to GitHub Releases for tags.
- Current builds are unsigned. If distributing to end users, add platform signing/notarization steps (macOS codesigning + notarization, Windows Authenticode) through repository/CI secrets; never hard-code certificates or secrets in the workflow.

## Engineering Conventions

- Keep changes minimal and focused; preserve existing behavior unless the task requires changing it.
- Follow existing module patterns and naming in `src/business/auth/` and `src/common/api.rs`; group new modules under `common`, `business`, or `app` rather than adding top-level module files or one-folder-per-module wrappers.
- Put GPUI views in `src/views/` and reusable GPUI elements in `src/elements/`; prefer existing `gpui-kit` components over custom implementations.
- All user-visible text must be English: UI labels, buttons, placeholders, menu items, validation messages, error messages, and window titles. `docs/auth.md`, `docs/router.md`, `docs/setting.md`, and `docs/multi-account.md` are Chinese; `AGENTS.md` is English.
- Add or update tests when changing authentication behavior, cookie handling, or validations.
- Keep `Cargo.lock` updated when dependencies change; CI builds with `--locked`.
- Do not commit secrets, tokens, signing certificates, or personal cargo configuration.
