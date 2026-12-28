# AGENTS.md

Repository guidance for coding agents working on `gollum`.

## Project Overview

- `gollum` is a Rust desktop application built with GPUI through the `gpui-kit` crate.
- The repository is a Cargo workspace: the virtual workspace manifest lives at the root (`members = ["apps/desktop", "crates/gollum-core", "crates/gollum-storage", "crates/gollum-auth", "crates/gollum-location", "crates/gollum-room-protocol", "crates/gollum-call", "crates/gollum-media"]`) and the desktop application package (`name = "gollum"`) lives in `apps/desktop/`. Shared workspace settings (`[patch.crates-io]`, `[profile.dev]`) stay in the root `Cargo.toml`; `Cargo.lock` and `rust-toolchain.toml` stay at the repository root.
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

Run from the workspace root. Prefer package-scoped commands for the desktop app:

```sh
cargo check -p gollum --config 'source.ustc.registry="sparse+https://mirrors.ustc.edu.cn/crates.io-index/"'
cargo run -p gollum --config 'source.ustc.registry="sparse+https://mirrors.ustc.edu.cn/crates.io-index/"'
cargo test -p gollum --config 'source.ustc.registry="sparse+https://mirrors.ustc.edu.cn/crates.io-index/"'
cargo check --workspace --all-targets --config 'source.ustc.registry="sparse+https://mirrors.ustc.edu.cn/crates.io-index/"'
```

- The integration tests in `apps/desktop/tests/auth_flow.rs` start a local `TcpListener` fake HTTP server on `127.0.0.1:0`. They need loopback socket binding permission. In a sandbox that blocks `bind`, run the tests outside the sandbox; a sandbox failure presents as `PermissionDenied` / `Operation not permitted`.
- Tests must never call the real `https://login.ebichu.cc` or `https://dashboard.ebichu.cc` services. CallRoom tests (`crates/gollum-call/tests/m0_flow.rs`, `crates/gollum-call/tests/m2_flow.rs`) use local fake HTTP/WebSocket servers on `127.0.0.1:0`; M2 WebRTC tests use loopback UDP sockets (`127.0.0.1:0`) and empty ICE servers, never real STUN/TURN.

### Agent Cargo coordination

- Prefer `python scripts/cargo_agent.py <cargo-subcommand> ...` for Agent-initiated Cargo commands; it serializes commands launched through the wrapper across processes. In this environment append the `--config 'source.ustc.registry=...'` override as needed.
- `scripts/check-package.sh <package>` is a thin wrapper around the agent Cargo lock for package-scoped checks.
- `python scripts/prune_target.py` is a dry-run-safe cleanup for unreferenced `target/<profile>/build/<package>/<hash>` directories. It collects active units from `cargo check/build --workspace --all-targets` and `cargo test --workspace --no-run`, protects hardlinked outputs such as `target/debug/gollum`, and deletes only when `--delete` is passed. Use it instead of manual `rm` or `cargo clean`.
- Workspace docs: `docs/workspace-migration.md`, `docs/crate-architecture.md`, `docs/zed-cargo.md`, `docs/validation-checklist.md`.

## Code Layout

- Workspace root: virtual `Cargo.toml` (`members = ["apps/desktop", "crates/gollum-core", "crates/gollum-storage", "crates/gollum-auth", "crates/gollum-location", "crates/gollum-room-protocol", "crates/gollum-call", "crates/gollum-media"]`, root `[patch.crates-io]` and `[profile.dev]`), `Cargo.lock`, `rust-toolchain.toml`, `vendor/gpui-pre/`, `scripts/`, `.cargo/config.toml.example` (and local `.cargo/config.toml` for build jobs).
- Desktop package `gollum` lives in `apps/desktop/` (`apps/desktop/src/`, `apps/desktop/tests/`).
- Shared crates:
  - `crates/gollum-core/` — GPUI-free identity helpers (`is_valid_account_id`, `normalize_email`) and deterministic avatar helpers (`avatar_for`).
  - `crates/gollum-storage/` — data directory resolution (`default_app_data_dir`), settings persistence (`ThemePreference`, `account_settings_path`, legacy settings paths, load/save), and private file/directory helpers (`ensure_private_dir`, `write_private_file`).
  - `crates/gollum-auth/` — GPUI-free `api` (`ApiClient`), `auth` (`AuthClient`, `SessionCookie`, `SessionCookieStore`, `AuthError`, `default_app_data_dir` re-export), and `accounts` (`Account`, `AccountStore`, legacy migration, account ID/email helpers).
  - `crates/gollum-location/` — GPUI-free `LocationService` core, `LocationCache`, `LocationProvider` / `IpInfoProvider` / `SystemLocationProvider`, location models, and coordinate validation.
  - `crates/gollum-room-protocol/` — GPUI-free CallRoom v1 protocol DTOs (`model`, `message`, `SignalData`, `ClientMessage`, `ServerMessage`), vendored protocol schema and fixtures under `protocol/room/`, and fixture contract tests.
  - `crates/gollum-call/` — GPUI-free CallRoom client: M0 `RoomHttpClient`, `connect_room_websocket`, `RoomSession` actor (`RoomCommand` / `RoomEvent` / `RoomSnapshot`), reconnect policy and error mapping; M2 `media.rs` adds `CallMediaSession` (per-peer `WebRtcPeer` map, offer/answer, candidate queue capped at 50, polite/glare rules, ICE restart, TURN credential fetch with default-STUN fallback, VP8 encode worker thread, stats polling and aggregated `relay-state` reporting, `CallSnapshot`/`CallEvent`); M3 adds remote video aggregation via `subscribe_remote_videos()` (`watch::Receiver<BTreeMap<user_id, Arc<VideoFrame>>>`) and clears per-peer remote frames on `participant-left`, offline `room-state` cleanup, `media-state` camera off, peer `Failed`/`Closed`, room `Reconnecting`, leave/close and peer removal; M4 adds audio (`local_audio` config and `set_local_audio`/`set_microphone_muted`, `push_audio_frame`, unbounded `AudioFrameSink`, dedicated `gollum-opus-encoder` thread, `audio_forward_task` per peer feeding `RemoteAudioMixer` on the `remote_audio_mixer_loop` task, `take_remote_audio()`, `media-state(microphone=...)`, `PeerCallSnapshot.local_audio`, `CallSnapshot.video_degraded`, and the audio-priority policy after each stats poll: degrade video to 150kbps, then pause video on consecutive congestion and restore after consecutive healthy polls); M5 adds `CallMediaSession::send_chat` (`CallCommand::SendChat`, shared `validate_chat_text` validation, forwarded to `RoomSession::send_chat`; `CallSnapshot.room.chat` remains the UI source of truth); M5 also adds `CallMediaSession::set_admin` / `close_room` (`CallCommand::SetAdmin` / `CloseRoom`), `VideoQualityController` for forced/adaptive 480p/720p policy (available-outgoing-bitrate and outbound `quality_limitation_bandwidth` thresholds, `maxResolution` cap, downgrade/upgrade poll counts, `CallSnapshot.video_resolution_limit`), encoder frame downscaling to the short-side limit, per-peer sender `maxBitrate` updates, and TURN credential refresh scheduled at `expiresAt - 5 minutes` (30s actor check, 60s retry, updates `ice_servers` for future peers). Cookie injection reuses `gollum-auth` session cookies; `gollum-call` depends on `gollum-media` with its `webrtc` feature (which enables `vp8` + `opus`).
  - `crates/gollum-media/` — GPUI-free media frame types (`core`, including 20ms 48kHz stereo `AudioFrame` / `EncodedAudioFrame`), preview latest-frame + bounded encoder queue fan-out (`pipeline`, including `dimensions_for_short_side` / `scale_frame_to_short_side` for even-dimension BGRA downscaling), dedicated-thread camera capture (`capture`, Nokhwa behind `native-camera`), pure-Rust VP8 encoding/decoding (`codec`, `vp8` feature, `vp8-encoder` + `vp8-decoder` crates, `Vp8Encoder` / `Vp8Decoder`), pure-Rust Opus encoding/decoding (`codec::opus`, `opus` feature, `opus-rs 0.1.42`, `OpusAudioEncoder` with 32kbps CBR + FEC + loss concealment support / `OpusAudioDecoder` with `decode_plc`), independent audio pipeline (`audio`: `AudioFormatConverter` / `StereoResampler`, per-peer `RemoteAudioMixer` with 40ms jitter buffer, reordering, PLC limiting and 20ms mixing behind `opus`, `cpal 0.18` microphone capture `AudioCaptureSession` on the `gollum-audio-capture` thread and output queue `AudioPlayback` on the `gollum-audio-playback` thread behind `audio`), and `webrtc` (`WebRtcPeer` on `webrtc`/`rtc` 0.21.5, `webrtc` feature which enables `vp8` + `opus`; registers VP8 + Opus, local/remote descriptions, ICE candidates, recvonly transceivers, stats/relay detection plus outbound video quality-limitation reporting, `set_video_max_bitrate` sender updates, writes encoded VP8/Opus samples to `TrackLocalStaticSample`, receives remote video tracks via `Vp8RtpAssembler` RTP depacketizing + a dedicated `gollum-vp8-decode` thread + RTCP PLI requests + a latest-frame `subscribe_remote_video()` watch, and forwards remote audio RTP packets as `RemoteAudioPacket`). No native libvpx/libopus/CMake/pkg-config requirement. `gollum-media` does not depend on GPUI or Tokio runtime setup.
- `apps/desktop/src/lib.rs` exposes desktop modules and re-exports shared crates at the crate root (`crate::accounts`, `crate::api`, `crate::audio`, `crate::auth`, `crate::avatar`, `crate::call`, `crate::location`, `crate::media`, `crate::settings`):
  - `common` (`apps/desktop/src/common/`) — desktop UI helpers:
    - `settings` — GPUI theme global state/application and system appearance synchronization; re-exports storage settings types and functions.
  - `business` (`apps/desktop/src/business/`) — desktop service adapters:
    - `location` — GPUI `Entity` wrapper around `gollum_location::LocationService` (background requests + pending state) and re-exports of location domain types.
    - `media` — GPUI `Entity` wrapper `MediaService` around `gollum_media` camera capture/preview: device enumeration, start/stop, single capture session, BGRA frame → `RenderImage` conversion (display images are horizontally mirrored; encoder frames are not), a `tokio::sync::broadcast` raw-frame stream for call encoding, and release on view teardown.
    - `audio` — GPUI `Entity` wrapper `AudioService` around `gollum_media::audio`: single microphone `AudioCaptureSession` (`MicrophoneState` Idle/Starting/Running/Stopped/Failed), `muted` flag, 20ms `AudioFrame` broadcast for the call encoder, `AudioPlayback` for remote audio with bounded queue and English playback errors, microphone/remote volume levels for the UI, throttled notifications, and release (capture/playback must not outlive `CallView`).
    - `call` — GPUI `Entity` wrapper `CallService` around `gollum_call::CallMediaSession`: owns the single active call on a long-lived `gollum-call` Tokio runtime, bridges `CallSnapshot`/events to the UI thread, forwards camera broadcast frames to the session's VP8 frame sink, forwards microphone broadcast frames to the session's unbounded audio sink and pumps `take_remote_audio()` into `AudioService::push_remote_audio`, exposes relay-only toggle/join/leave/error state, opens/stops remote audio playback during join/leave, mirrors camera and microphone capture/mute state into the active session via `set_local_video` / `set_local_audio` / `set_microphone_muted` (triggering `media-state` and renegotiation when media starts after joining), converts each peer's latest decoded remote `VideoFrame` to `RenderImage` on a background task (`remote_previews()`, guarded by a generation counter and cleared on leave/closed), exposes `send_chat` (non-fatal; returns validation/session errors to `CallView` without setting the call error), exposes lobby state/methods (`rooms()`, `rooms_loading()`, `rooms_error()`, `creating_room()`, `create_room_error()`, `load_rooms`, `create_room` with name/capacity/password validation emitting `CallServiceEvent::RoomCreated` scoped to the creating account), forwards `set_admin` / `close_room`, refreshes rooms when a room closes, tracks the active call owner (`CallAccount` id/email via `active_account_email()` / `is_blocked_for()`) so only one account can use calls at a time, and leaves the call on drop/release.
  - `app` (`apps/desktop/src/app/`) — application lifecycle and platform shell:
    - `controller` — `AppController` GPUI `Global`: active account snapshot, login/account window tracking, startup window policy, sign-out, window-close cleanup, and menu synchronization.
    - `menu` — platform-independent menu model (`MenuAction`, `MenuEntry`, `MenuBarModel`), GPUI menu conversion/actions, action registration and dispatch.
    - `tray` — Windows-only tray icon and menu integration (`tray-icon`), gated by `#[cfg(target_os = "windows")]`.
  - `views` — full-screen GPUI views (`apps/desktop/src/views/`):
    - `app` — per-window `AppView` bootstrap gate (`Auto` / `Login` / `Account` modes) that migrates legacy data, applies the account-count startup policy, and replaces the window root with `LoginView` or `MainView` via `show_login_view` / `show_main_view`.
    - `login` — `LoginView` login hub with `Accounts` / `Sign in` tabs; lists signed-in accounts, handles sign-in/registration, and prompts with an alert dialog when the entered e-mail is already signed in.
    - `main` — `MainView` shell backed by `gpui_kit::base::NavStack`, rooted at `CommonView`, pushing `SettingView`, and delegating `Log out` to `controller::sign_out_account`.
    - `common` — `CommonView`: sidebar + content area; `CommonRoute` / `Router` live here.
    - `router` — custom `Route` trait and `Router<R>` holding the current route and `AnyView` content; `Route::build_view` receives `&mut Window` so pages can create `InputState`.
    - `home` — `HomeView` placeholder page loaded by the default `Home` route.
    - `call` — `CallView` for the `Calls` route: when no call is active the page shows only the lobby (no local preview until joined). The lobby header has `Create room` / `Join room` buttons that expand the matching form card (create: name, optional masked password, 2/3/4 capacity `RadioGroup`, `Create room` auto-joining via `CallServiceEvent::RoomCreated`; join: room ID, masked password, `Relay only` `Switch`, `Join room`), followed by `Active rooms` with `Refresh`, `Join` buttons and a password prompt fallback (passwordless joins clear the password input). The in-room page shows a single compact room bar at the top containing only the room name, `Room ID`, participant count/capacity, an `Info` icon `Popover`, a `Debug` icon `Popover`, `Leave` and admin-only `Close room` icon buttons; connection/relay status, creator, created time, participant list with admin badge and `Make admin`, reconnect/quality-policy/`video_degraded`/close-reason notices and action/call errors live in the `Info` popover; M5 participant gallery combining the local tile with remote tiles (4:3, black background, `ObjectFit::Contain`, label overlay with `You` / email and mic/camera-off indicators, `default_avatar` and `Camera off` / `Waiting for video...` fallbacks): 1 tile full width, 2+ tiles in a 2-column grid (2 side by side, 3/4 in a grid), clicking a tile spotlights it on the left with the remaining tiles in a vertical right column and clicking the spotlighted tile restores the grid (invalid focused tiles are cleared); M5 chat panel while a call is active (scrollable message list from `CallSnapshot.room.chat` with own messages right-aligned, sender email and UTC `HH:MM` time, empty state, `Input` + `Send` `Button`, Enter sends and success clears the input, disabled unless connection is `Connected`, chat errors shown inline via `chat_error` without ending the call; when the window viewport is at least 1180px wide the chat panel sits at a fixed 340px to the right of the video stage, otherwise below it), Camera and microphone operations live in a small `Popover` bar under the local video tile (camera: device selector, start/stop/retry, `Refresh`; microphone: start/stop/retry, `Mute microphone` `Switch`, a 5-bar trapezoid level meter that is translucent gray until reached and green when reached, `Remote audio: XX%`, English microphone/playback error lines). Raw speech RMS (typically 0.05–0.2) is multiplied by 10 before mapping to the 5 bars so normal speech reaches full scale. The room list refreshes on leave/room close. When another account owns the active call, the Calls page renders only an English blocking notice (`Calls are active in another account`, including the active account email) and hides/blocks all call, room, camera, and microphone controls; handlers also guard against blocked operations and the view's release path skips shared call/media/audio cleanup so a blocked window cannot interrupt the owner. The M6 debug info panel is a `Popover` opened from a `Bug` icon button on the room bar; it shows the capture status line (including encoder dropped frames) and per-peer statistics in a height-limited scrollable area. Joining uses the current window account's session cookie; a successful join keeps the room ID in the input (only the password is cleared) for leave/rejoin testing. Camera and microphone start/stop/mute are observed from the shared `MediaService`/`AudioService` and synced to `CallService::set_local_video` / `set_local_audio` / `set_microphone_muted`, so media negotiated before or after joining the room is sent (`media-state` + renegotiation when enabled later); releasing the view stops the camera and microphone, stops playback, and leaves the call.
    - `location` — `LocationView` operating on the shared `LocationService`: lazily loads a `gpui-maps` map (65% of window viewport height, min 320px) after the view switch completes (style compilation off the UI thread), centers it on the current location at a ~10km span showing Liberty administrative boundaries, auto-requests IP geolocation once when no cached location exists, and keeps IP/manual controls inside a `gpui-kit` `Accordion` (`.h_auto().flex_shrink_0()` so it fits its content inside a scrollable column). Clicking the map only places a pending anchor; the `Confirm`/`Cancel` bar outside the map commits it to `LocationService` or discards it. Zoom in/out and `Go to current location` `Button` controls float vertically centered on the map's right edge (recenter uses the service's current location, never the pending anchor; zoom is a 1.0-step `MapView::ease_to`, clamped 1.0–18.0). The map is created with `MapView::set_present_in_scene(true)` so it draws inside GPUI's scene: overlay controls paint above it and a pushed `SettingView` covers it instead of the native map layer floating over Settings.
    - `settings` — `SettingView` built with gpui-kit's `Settings` component per account directory: `General` (theme `RadioGroup`) and `About` (version and scrollable `Licenses` group); a `Back` bar sits above the component's sidebar.
    - `mod` — exports views and event types from `apps/desktop/src/views/mod.rs`.
  - `elements` — reusable GPUI element components (`apps/desktop/src/elements/`, including `default_avatar`). Place small, composable UI building blocks here when they are reused across views.
- `apps/desktop/src/main.rs` contains the application entry point: it configures `QuitMode::LastWindowClosed` so closing the last window exits the app, initializes settings/theme and the controller before opening the startup window. The root bootstrap view lives in `apps/desktop/src/views/app.rs`.
- `THIRD_PARTY_LICENSES.md` is the generated disclosure summary of **direct** third-party dependencies declared in the workspace crates and `apps/desktop/Cargo.toml` (`dependencies` and `dev-dependencies`, excluding workspace-local path crates and transitive dependencies); it is embedded by the `Licenses` settings group. Regenerate it with `python3 scripts/generate_third_party_licenses.py` when direct dependencies change.
- `docs/auth.md` is the authoritative authentication specification and design document (written in Chinese). Keep implementation consistent with it.
- `docs/router.md` describes the root view switching, `MainView` `NavStack`, and `CommonView` `Router` architecture (written in Chinese). Keep implementation consistent with it.
- `docs/setting.md` describes the settings view and theme preference design (written in Chinese); it is implemented.
- `docs/location.md` describes the shared `LocationService`, IP/system location providers, `Location Cache`, and manual location design (written in Chinese); implemented in `crates/gollum-location/src/` and `apps/desktop/src/views/location.rs`.
- `docs/media.md` plans the CallRoom media milestones (written in Chinese); M0 (`gollum-room-protocol` / `gollum-call`), M1 (`gollum-media` camera capture + `CallView` local preview), M2 (pure-Rust VP8 encoding, `gollum-media::webrtc`, `CallMediaSession` signalling/media, desktop `CallService`/`CallView`), M3 (pure-Rust VP8 decoding, RTP depacketizing/assembly, remote video latest-frame rendering in `CallView`), M4 (pure-Rust Opus via `opus-rs`, `cpal` microphone capture/playback, `RemoteAudioMixer` jitter buffer/PLC, microphone mute, audio-priority video degradation/pause policy), M5 (multi-member video gallery/spotlight, room chat with responsive right/below layout, lobby room list/creation, admin transfer/close room, quality-policy forced/adaptive resolution and sender bitrate, reconnect/quality/closed status UI, TURN credential expiry refresh), and M6 (platform permission copy and macOS Info.plist embedding, single-active-call account blocking across windows, debug info Popover on the room bar, dropped-frame stats, English error copy, unsigned release build) are implemented; AEC/NS/AGC and manual permission/soak verification remain future work.
- `apps/desktop/Info.plist` plus `apps/desktop/build.rs` embed macOS `NSCameraUsageDescription` / `NSMicrophoneUsageDescription` into the binary via `-sectcreate __TEXT __info_plist`; `build.rs` is a no-op on other targets. Do not add `CFBundleIdentifier` to this plist: `gpui-component` registers a system notification response handler during init, and `gpui_platform_macos` only skips `UNUserNotificationCenter` when `NSBundle.mainBundle().bundleIdentifier()` is nil. A bundle identifier on a binary run outside a `.app` bundle (for example `cargo run`) makes macOS abort with `bundleProxyForCurrentProcess is nil`.
- `docs/multi-account.md` describes the multi-account design, storage layout, startup policy, login hub, menu/tray model, and legacy migration (written in Chinese); keep implementation consistent with it.
- `apps/desktop/tests/auth_flow.rs` contains end-to-end tests against a scripted fake HTTP server, including account store login and legacy migration flows.
- `apps/desktop/tests/location_flow.rs` contains fake HTTP server tests for the ipinfo provider (request path, headers, no cookies, parsing, HTTP error mapping).

## Dependency and GPUI Conventions

- `gpui` is aligned with `gpui-kit = "1.1.0"` (`gpui = "0.3.0"`). Prefer using APIs re-exported through `gpui_kit` rather than adding duplicate GPUI-family dependencies.
- `gpui-maps = "0.9.2"` is used for the Location globe with `default-features = false, features = ["sprite_http_fetch"]` (no MBTiles/GeoParquet). It pins `gpui-pre = "=0.3.16"`; the local `vendor/gpui-pre` crate (`name = "gpui-pre"`, `lib name = "gpui"`, `pub use gpui::*;`) and `[patch.crates-io] gpui-pre = { path = "vendor/gpui-pre" }` keep it on the project's single `gpui 0.3.0`. Keep this patch when adding map code, and keep its tokio `Runtime` alive for as long as any `MapView` exists.
- Component imports come from `gpui_kit::component` (for example `component::input::{Input, InputState}`, `component::button::{Button, ButtonVariants}`).
- **Prefer existing `gpui-kit` components over hand-rolled UI**: before building a control from raw `div()`s, check `gpui_kit::component` for an existing component (for example `Button`, `Input`, `Radio`/`RadioGroup`, `Settings`/`SettingPage`/`SettingGroup`/`SettingItem`, `PopupMenu`/`PopupMenuItem`, `Label`, `Spinner`, `Avatar`, `GroupBox`, `Switch`, `Checkbox`). Use `gpui-kit` components and their built-in variants/states unless the library genuinely lacks the capability. If a custom element is unavoidable and reusable, put it in `apps/desktop/src/elements/`.
- **Directory conventions for UI code**:
  - View components (screen-level or stateful GPUI views implementing `Render`) live in `apps/desktop/src/views/` and are exported from `apps/desktop/src/views/mod.rs`. For example `apps/desktop/src/views/app.rs` and `apps/desktop/src/views/login.rs`.
  - Element components (smaller reusable UI pieces built with GPUI elements/`IntoElement`, not full-screen views) live in `apps/desktop/src/elements/` and are exported from `apps/desktop/src/elements/mod.rs`.
  - Keep view files free of large reusable element implementations; extract reusable elements into `apps/desktop/src/elements/` instead.
- Application initialization follows this pattern:
  - `gpui_kit::application().with_assets(gpui_kit::assets::Assets)`
  - call `gpui_kit::init(cx)` before opening windows
  - open windows with `gpui_kit::open_window(...)`
- The UI uses the gpui-kit theme tokens via `ActiveTheme` (`cx.theme()`), not hard-coded colors, for the login and app shell. Intentional exceptions are the deterministic avatar palette colors from `avatar_for`.
- `gpui_kit::open_window` wraps the provided view in a Base `Root`; do not wrap it in another `Root` manually. When replacing the window root with `window.replace_root`, wrap the new view in `gpui_kit::base::Root::new(view, window, cx)` and use the shared helpers in `apps/desktop/src/views/app.rs` (`show_login_view` / `show_main_view`).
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

- Startup and menu policy live in `apps/desktop/src/app/controller.rs` and `apps/desktop/src/app/menu.rs`: the menu model is built from the active account list plus login/account window presence and pushed to macOS menus (`cx.set_menus`) and the Windows tray (`tray::apply_menu`). Call `controller::sync_menus` after any account/window state change.
- Root bootstrap in `apps/desktop/src/views/app.rs` (`AppView`): per-window modes `Auto` (startup), `Login` (`New window` / login window), `Account` (account window).
  - `Auto` migrates legacy root files, counts active accounts, and opens the sole account's `MainView` when exactly one exists; otherwise (0 or >1) it replaces the root with the login hub.
  - `Login` opens the login hub directly; `Account(account)` validates the account via `/api/me` and falls back to the login hub with a mapped error.
- Menu `New window` always opens the login window (focusing an existing login window if present) rather than choosing an account window. Menu entries below `New window` list only currently open windows; each submenu acts on that existing window (`Open` shows/focuses, `Close` closes, `Sign out` closes and signs out). Account submenus are labeled `Account: {email}`. `Toggle fullscreen` toggles native fullscreen on the active window.
- Closing the last window quits the application (`QuitMode::LastWindowClosed`).
- Root switching uses `Window::replace_root` with `gpui_kit::base::Root::new(...)` so the Base `Root` is preserved; only `LoginView` and `MainView` are application roots.
- `LoginView` is the login hub: `Accounts` tab lists signed-in accounts (accounts whose window is already open show an `Active` badge and clicking them focuses that existing window), `Sign in` tab supports sign-in and registration. If a submitted email matches an active account, it shows an alert dialog suggesting to open that account rather than signing in again. Inputs/buttons are disabled while submitting and errors are mapped to English text.
- `MainView` (`apps/desktop/src/views/main.rs`) is a per-account `gpui_kit::base::NavStack` whose root page is `CommonView`; `SettingView` is pushed onto the stack and popped with its `Back` button and receives that account's directory for settings.
- `CommonView` (`apps/desktop/src/views/common.rs`) shows a `Sidebar` on the left and a `Router<CommonRoute>` + `AnyView` content area on the right. Sidebar items switch routes (default `Home` → `HomeView`, `Location` → `LocationView`, `Calls` → `CallView`); `Settings` emits `CommonViewEvent::OpenSettings` for `MainView` to push `SettingView`; `Log out` emits `CommonViewEvent::Logout`.
- `LocationService` is created once in `controller::init` and stored in `AppController`; `controller::location_service(cx)` returns the shared `Entity<LocationService>`. All windows observe the same cache and manual override; ipinfo requests run in `cx.background_spawn` and never send ebichu session cookies.
- `MediaService` is created once in `controller::init` and stored in `AppController`; `controller::media_service(cx)` returns the shared `Entity<MediaService>`. Only one local capture session may be active at a time; `CallView` release stops it. Camera capture runs on a dedicated blocking thread in `gollum-media`; UI updates are driven by `watch` latest-frame semantics and must never block on camera calls. Capture frames are also broadcast through a bounded `tokio::sync::broadcast` channel for the call encoder.
- `CallService` is created once in `controller::init` and stored in `AppController`; `controller::call_service(cx)` returns the shared `Entity<CallService>`. `AudioService` is likewise created once and returned by `controller::audio_service(cx)`. Only one active call is allowed at a time; `CallMediaSession` (on the `gollum-call` Tokio runtime) owns the room WebSocket, TURN credentials, PeerConnections, the dedicated VP8 encoder thread, the dedicated Opus encoder thread, per-peer remote VP8 decode threads, and the remote audio mixer loop. `CallView` joins with the account cookie resolved for the current window (`controller::account_cookie_for_window`) and leaves on view release. The `relay-only` switch maps to `iceTransportPolicy=relay`; TURN credential failures fall back to the documented default STUN server with an English notice. Peer stats are polled every ~5s and aggregated `relay-state` is sent only when it changes. Audio uses Opus payload 111 (32kbps CBR + FEC); audio is prioritised over video: encoded audio frames are handled first in the biased actor loop, live in an unbounded quantised sink, and sustained congestion (loss > 10%, RTT > 500ms or available outgoing bitrate < 500kbps) degrades video to 150kbps then pauses it while audio is active, restoring after consecutive healthy polls (`CallSnapshot.video_degraded`). AEC/NS/AGC are not implemented. M3 receives, VP8-decodes and renders remote video via `RenderImage`/`img()`. M5 adds `CallService` lobby room list/create flows (`CallServiceEvent::RoomCreated`), `set_admin`/`close_room`, room-list refresh after leave/room close, and renders effective video resolution, quality policy, reconnect attempts and close reasons; the VP8 encoder downscales frames to the active quality short-side limit and updates every sender's `maxBitrate`. M6 enforces single-account call ownership: other account windows see the blocking notice and cannot operate call controls or tear down the owner's call/media on release; `Debug info` is a Popover on the room info bar, and capture stats show dropped frames.
- The `CommonView` header shows the signed-in user's circular initial avatar on the right.
- Clicking the avatar opens a `PopupMenu` showing the user's e-mail and a `Log out` item.
- `SettingView` uses gpui-kit's `Settings` component with `General` and `About` pages:
  - `General` has an `Appearance` group whose `Theme` item uses a horizontal `RadioGroup` for `Light` / `Dark` / `System`.
  - Theme changes apply immediately, persist to `<gollum data dir>/accounts/{id}/settings.json`, and restore when that account's window is shown; missing/invalid files fall back to `System`.
  - `System` follows window appearance changes through `Window::observe_window_appearance` installed at window creation.
  - `About` shows the app version and a `Licenses` group rendering the direct third-party dependency summary in `THIRD_PARTY_LICENSES.md` in a scrollable area.
  - The `Back` button is in the top bar directly above the settings sidebar; it emits `SettingViewEvent::Back` for `MainView` to pop the stack.

## Release / CI Notes

- `.github/workflows/verify.yml` runs `cargo check --workspace --all-targets --locked` and `cargo test --workspace --locked` on `macos-latest` and `windows-latest` for pushes to `main`, pull requests, and `workflow_dispatch`.
- `.github/workflows/release.yml` builds release binaries with `cargo build --release --locked -p gollum --target <target>` for:
  - `aarch64-apple-darwin`
  - `x86_64-apple-darwin`
  - `x86_64-pc-windows-msvc`
- It runs on `v*` tags and `workflow_dispatch`, zips each binary, uploads workflow artifacts, and attaches artifacts to GitHub Releases for tags.
- Current builds are intentionally unsigned: no macOS/Windows signing certificates are configured at this time. If distributing to end users later, add platform signing/notarization steps (macOS codesigning + notarization, Windows Authenticode) through repository/CI secrets; never hard-code certificates or secrets in the workflow.

## Engineering Conventions

- Keep changes minimal and focused; preserve existing behavior unless the task requires changing it.
- Root `Cargo.toml` `[profile.dev.package.*]` optimizes the CPU-bound media hot path (`image`/`zune-jpeg`, `nokhwa`, `vp8-encoder`/`vp8-decoder`, `opus-rs`, `gollum-media`) in debug builds so `cargo run` can encode camera frames and Opus audio in realtime; keep these overrides unless replacing the capture/codec stack. Audio dependencies: `gollum-media` uses pure-Rust `opus-rs 0.1.42` (`opus` feature) and `cpal 0.18` (`audio` feature) for microphone capture/playback; do not add native libopus/CMake/pkg-config requirements.
- Follow existing module patterns and naming in `crates/gollum-auth/src/` and `crates/gollum-storage/src/`; desktop-only UI/adapters belong under `apps/desktop/src/` (`common`, `business`, `app`, `views`, `elements`), and shared GPUI-free domain logic belongs under `crates/`.
- Put GPUI views in `apps/desktop/src/views/` and reusable GPUI elements in `apps/desktop/src/elements/`; prefer existing `gpui-kit` components over custom implementations.
- All user-visible text must be English: UI labels, buttons, placeholders, menu items, validation messages, error messages, and window titles. `docs/auth.md`, `docs/router.md`, `docs/setting.md`, and `docs/multi-account.md` are Chinese; `AGENTS.md` is English.
- Add or update tests when changing authentication behavior, cookie handling, or validations.
- Keep `Cargo.lock` updated when dependencies change; CI builds with `--locked`.
- Do not commit secrets, tokens, signing certificates, or personal cargo configuration.

## Cargo / Agent Build Coordination

- Do not run `cargo check` after every individual file edit.
- Batch related edits into a logical implementation unit before compiling.
- Prefer `python scripts/cargo_agent.py <cargo-subcommand> ...` for Agent-initiated Cargo commands. This serializes Agent Cargo commands that use this wrapper.
- Do not launch multiple Cargo build/check/test commands concurrently.
- Prefer package-scoped validation (`cargo check -p <package>`) when the changed code is isolated.
- Run `cargo check --workspace` at integration milestones and before merging.
- Use `cargo test -p <package>` for the affected package; run workspace tests at milestones.
- Do not run `cargo clean` unless explicitly requested or there is concrete evidence of corrupted artifacts.
- Do not change `Cargo.lock`, dependency versions, features, target settings, or profile settings merely to silence a build error.
- Before expensive builds, inspect whether another build is already running.
- Keep the existing `gpui` / `gpui-kit` version alignment and the root `[patch.crates-io] gpui-pre = { path = "vendor/gpui-pre" }` entry.
- Keep the Tokio runtime alive for at least as long as any `gpui-maps` `MapView` exists.
