# AGENTS.md

Repository guidance for coding agents working on `gollum`.

## Project Overview

- `gollum` is a Rust desktop application built with GPUI through the `gpui-kit` crate.
- The crate uses Rust edition 2024 and follows the `nightly` toolchain declared in `rust-toolchain.toml`.
- The application is an authentication-gated desktop app: on startup it restores the login session from the persisted session cookie, and shows the login view when the user is not authenticated.
- Authentication talks to the production ebichu login service at `https://login.ebichu.cc` (not a local development server).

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

- `src/lib.rs` exposes the library modules:
  - `api` — shared HTTP client (`ApiClient`) that attaches the session cookie to matching requests and sets `Origin` for unsafe methods.
  - `auth` — authentication client, cookie parsing/persistence, and `AuthError`.
  - `login_view` — GPUI login/register view built with `gpui-kit` components.
  - `avatar` — deterministic default avatar helper (`avatar_for`) mirrored from `packages/ebichu-auth/src/avatar.ts` in the ebichu monorepo.
- `src/main.rs` contains the application entry point, the root `AppView` (session restore / logged-out / logged-in state switching), and the simple counter demo content rendered after login.
- `docs/auth.md` is the authoritative authentication specification and design document (written in Chinese). Keep implementation consistent with it.
- `tests/auth_flow.rs` contains end-to-end tests against a scripted fake HTTP server.

## Dependency and GPUI Conventions

- `gpui` is aligned with `gpui-kit = "1.1.0"` (`gpui = "0.3.0"`). Prefer using APIs re-exported through `gpui_kit` rather than adding duplicate GPUI-family dependencies.
- Component imports come from `gpui_kit::component` (for example `component::input::{Input, InputState}`, `component::button::{Button, ButtonVariants}`).
- Application initialization follows this pattern:
  - `gpui_kit::application().with_assets(gpui_kit::assets::Assets)`
  - call `gpui_kit::init(cx)` before opening windows
  - open windows with `gpui_kit::open_window(...)`
- The UI uses the gpui-kit theme tokens via `ActiveTheme` (`cx.theme()`), not hard-coded colors, for the login and app shell.
- `gpui_kit::open_window` wraps the provided view in a Base `Root`; do not wrap it in another `Root` manually.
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
- Cookie storage: `<user data dir>/gollum/cookies.json`
  - macOS: `~/Library/Application Support/gollum/cookies.json`
  - Windows: `%APPDATA%\gollum\cookies.json`
  - Linux: `~/.config/gollum/cookies.json`
  - Unix permissions are tightened to `0700` on the directory and `0600` on the cookie file.
- All project requests to matching hosts must include the session cookie when valid. `ApiClient` handles this centrally.
- Every unsafe HTTP method (non-GET/HEAD/OPTIONS/TRACE) must send a valid `Origin` header. For `https://login.ebichu.cc`, the origin is `https://login.ebichu.cc`.
- Error mapping: `400 invalid-email` → `InvalidEmail`, `400 weak-password` → `WeakPassword`, `409 email-taken` → `EmailTaken`, `401 invalid-credentials` → `InvalidCredentials`, `401` with missing session/`invalid-session` → `InvalidSession`, `403` → `ForbiddenOrigin`.
- `AuthClient::me()` clears the local cookie when the server rejects the session.
- `AuthClient::logout()` always clears the local cookie, even if the server request fails.
- Client-side validation in the login view: basic email format check and password length of at least 8 characters.
- Do not log, print, or include passwords, session tokens, or complete `Cookie` / `Set-Cookie` headers in errors or diagnostics.
- Do not add local `ebichu-login` development endpoints or `localhost:4321` fallbacks; use the production service contract.

### UI Flow

- Root state in `src/main.rs`: `Restoring`, `LoggedOut`, `LoggedIn { user }`, `Error`.
- On app start:
  - no stored session cookie → show `LoginView`
  - stored cookie → show restoring state, call `/api/me` in the background, then show the app or fall back to login
- `LoginView` supports both sign-in and registration modes, emits `LoginViewEvent::Authenticated(AuthUser)` on success, disables inputs/buttons while submitting, and displays mapped errors.
- After login, the app header shows the signed-in user's circular initial avatar on the right, plus the existing counter demo content.
- Clicking the avatar opens a `PopupMenu` showing the user's e-mail and a `Log out` item.
- Signing out calls `AuthClient::logout` off the UI thread and returns to the login view.

## Release / CI Notes

- `.github/workflows/release.yml` builds release binaries for:
  - `aarch64-apple-darwin`
  - `x86_64-apple-darwin`
  - `x86_64-pc-windows-msvc`
- It runs on `v*` tags and `workflow_dispatch`, zips each binary, uploads workflow artifacts, and attaches artifacts to GitHub Releases for tags.
- Current builds are unsigned. If distributing to end users, add platform signing/notarization steps (macOS codesigning + notarization, Windows Authenticode) through repository/CI secrets; never hard-code certificates or secrets in the workflow.

## Engineering Conventions

- Keep changes minimal and focused; preserve existing behavior unless the task requires changing it.
- Follow existing module patterns and naming in `src/auth` and `src/api`.
- All user-visible text must be English: UI labels, buttons, placeholders, menu items, validation messages, error messages, and window titles. `docs/auth.md` is Chinese; `AGENTS.md` is English.
- Add or update tests when changing authentication behavior, cookie handling, or validations.
- Keep `Cargo.lock` updated when dependencies change; CI builds with `--locked`.
- Do not commit secrets, tokens, signing certificates, or personal cargo configuration.
