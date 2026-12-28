//! CallRoom room session + WebRTC peer map (Phase M2).
//!
//! `CallMediaSession` combines the M0 `RoomSession` signalling actor with a
//! per-peer `WebRtcPeer` map:
//!
//! - joins the room and fetches TURN credentials (with a default STUN fallback);
//! - creates an offer when an existing member receives `participant-joined`;
//! - answers browser offers and queues ICE candidates until the remote
//!   description is available;
//! - encodes local camera frames to VP8 on a dedicated thread and fans the
//!   encoded frame out to every connected peer;
//! - polls peer stats every few seconds and reports aggregated `relay-state`
//!   changes.
//!
//! Audio capture/encoding and remote decoding are out of scope for M2; Opus is
//! negotiated receive-only so browser offers that include audio still receive
//! a valid answer.

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use gollum_auth::auth::SessionCookie;
use gollum_media::audio::{AUDIO_FRAME_DURATION, AudioFrame, RemoteAudioMixer, RemoteAudioPacket};
use gollum_media::codec::{OpusAudioEncoder, Vp8Encoder};
use gollum_media::core::{
    EncodedAudioFrame, EncodedVideoFrame, MediaError, VideoCodec, VideoEncodingConfig, VideoFrame,
};
use gollum_media::pipeline::scale_frame_to_short_side;
use gollum_media::webrtc::{
    IceCandidateInit as MediaIceCandidateInit, IceConnectionState, IceServerConfig, MediaKind,
    PeerConnectionState, PeerStats, SignalingState, WebRtcConfig, WebRtcEvent, WebRtcPeer,
};
use gollum_room_protocol::{
    IceCandidateInit as ProtocolIceCandidateInit, QualityMode, QualityPolicy, QualityResolution,
    SignalData,
};
use tokio::sync::{mpsc, watch};
use tokio::task::JoinHandle;

use crate::error::RoomError;
use crate::http::RoomHttpClient;
use crate::model::{ConnectionState, RoomEvent, RoomSnapshot};
use crate::session::{RoomSession, RoomSessionConfig, validate_chat_text};

/// Default STUN server used when TURN credentials are unavailable.
pub const DEFAULT_STUN_URLS: &[&str] = &["stun:stun.l.google.com:19302"];

/// Maximum number of remote ICE candidates buffered per peer before the
/// remote description is applied (keeps the most recent candidates).
pub const MAX_PENDING_CANDIDATES: usize = 50;

/// Default interval between peer statistics polls and `relay-state` updates.
pub const DEFAULT_STATS_INTERVAL: Duration = Duration::from_secs(5);

/// Default maximum VP8 video bitrate (720p target).
pub const DEFAULT_VIDEO_BITRATE_BPS: u32 = 1_500_000;

/// Default Opus audio bitrate. Audio is prioritised over video under
/// congestion, so it keeps a small fixed budget.
pub const DEFAULT_AUDIO_BITRATE_BPS: u32 = 32_000;

/// Minimum video bitrate retained while audio is active and bandwidth is
/// constrained (before video is paused entirely).
pub const AUDIO_PRIORITY_VIDEO_FLOOR_BPS: u32 = 150_000;

/// Forced/adaptive 480p short-side limit.
pub const QUALITY_RESOLUTION_480P: u32 = 480;
/// Default 720p short-side limit.
pub const QUALITY_RESOLUTION_720P: u32 = 720;
/// Sender bitrate cap for forced/adaptive 480p.
pub const QUALITY_BITRATE_480P_BPS: u32 = 800_000;
/// Sender bitrate cap for 720p.
pub const QUALITY_BITRATE_720P_BPS: u32 = 1_500_000;
/// Adaptive quality thresholds aligned with the web client.
const ADAPTIVE_LOW_BITRATE_BPS: f64 = 900_000.0;
const ADAPTIVE_HIGH_BITRATE_BPS: f64 = 1_200_000.0;
const ADAPTIVE_DOWNGRADE_POLLS: u8 = 2;
const ADAPTIVE_UPGRADE_POLLS: u8 = 3;
/// Refresh TURN credentials this long before they expire.
const TURN_REFRESH_MARGIN: Duration = Duration::from_secs(5 * 60);
/// Retry interval after a failed TURN credential refresh.
const TURN_REFRESH_RETRY: Duration = Duration::from_secs(60);
/// How often the actor checks whether TURN credentials are due for refresh.
const TURN_REFRESH_CHECK_INTERVAL: Duration = Duration::from_secs(30);

/// Remote receiver packet-loss fraction above which video is degraded to
/// protect audio.
pub const CONGESTION_LOSS_THRESHOLD: f64 = 0.10;
/// Remote receiver round-trip time (seconds) above which video is degraded.
pub const CONGESTION_RTT_THRESHOLD_SECS: f64 = 0.5;
/// Selected-pair available outgoing bitrate below which video is degraded.
pub const CONGESTION_MIN_AVAILABLE_BITRATE_BPS: f64 = 500_000.0;
/// Number of consecutive congested polls before video is paused.
const VIDEO_DEGRADE_POLLS: u8 = 1;
const VIDEO_PAUSE_POLLS: u8 = 2;
/// Number of consecutive healthy polls before video is restored.
const VIDEO_RECOVER_POLLS: u8 = 3;

fn default_ice_servers() -> Vec<IceServerConfig> {
    DEFAULT_STUN_URLS
        .iter()
        .map(|url| IceServerConfig {
            urls: vec![(*url).to_string()],
            username: String::new(),
            credential: String::new(),
        })
        .collect()
}

/// Configuration for a [`CallMediaSession`].
#[derive(Clone, Debug)]
pub struct CallMediaConfig {
    pub room: RoomSessionConfig,
    pub relay_only: bool,
    /// Adds a local VP8 video track when true; otherwise negotiates a
    /// receive-only video transceiver.
    pub local_video: bool,
    /// Adds a local Opus audio track when true; otherwise negotiates a
    /// receive-only audio transceiver.
    pub local_audio: bool,
    pub local_udp_addrs: Vec<String>,
    /// When `Some`, these ICE servers are used verbatim and `/api/turn-credentials`
    /// is not requested. Tests use `Some(Vec::new())` with loopback sockets.
    pub ice_servers_override: Option<Vec<IceServerConfig>>,
    pub stats_interval: Duration,
    pub video_bitrate_bps: u32,
    pub audio_bitrate_bps: u32,
}

impl CallMediaConfig {
    pub fn new(room: RoomSessionConfig) -> Self {
        Self {
            room,
            relay_only: false,
            local_video: false,
            local_audio: false,
            local_udp_addrs: vec!["0.0.0.0:0".to_string()],
            ice_servers_override: None,
            stats_interval: DEFAULT_STATS_INTERVAL,
            video_bitrate_bps: DEFAULT_VIDEO_BITRATE_BPS,
            audio_bitrate_bps: DEFAULT_AUDIO_BITRATE_BPS,
        }
    }

    pub fn production(cookie: Option<SessionCookie>) -> Self {
        Self::new(RoomSessionConfig::production(cookie))
    }

    /// Loopback-only media configuration for tests: binds local UDP sockets
    /// and skips network ICE servers.
    pub fn loopback(room: RoomSessionConfig) -> Self {
        let mut config = Self::new(room);
        config.local_udp_addrs = vec!["127.0.0.1:0".to_string()];
        config.ice_servers_override = Some(Vec::new());
        config
    }
}

/// Media-specific state of one remote peer exposed to the UI.
#[derive(Debug, Clone, PartialEq)]
pub struct PeerCallSnapshot {
    pub connection_state: PeerConnectionState,
    pub ice_connection_state: IceConnectionState,
    pub signaling_state: SignalingState,
    pub polite: bool,
    pub remote_description_set: bool,
    pub local_video: bool,
    pub local_audio: bool,
    pub stats: Option<PeerStats>,
    pub remote_packets_received: u64,
}

impl Default for PeerCallSnapshot {
    fn default() -> Self {
        Self {
            connection_state: PeerConnectionState::New,
            ice_connection_state: IceConnectionState::New,
            signaling_state: SignalingState::Stable,
            polite: false,
            remote_description_set: false,
            local_video: false,
            local_audio: false,
            stats: None,
            remote_packets_received: 0,
        }
    }
}

/// Observable snapshot of the current call, room and peer state.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct CallSnapshot {
    pub room: RoomSnapshot,
    pub peers: BTreeMap<String, PeerCallSnapshot>,
    pub relay: bool,
    /// True while video is reduced or paused to keep audio reliable under
    /// limited bandwidth.
    pub video_degraded: bool,
    /// Effective local video short-side limit after applying the quality
    /// policy (480 or 720).
    pub video_resolution_limit: u32,
    pub notice: Option<String>,
}

/// Events emitted by [`CallMediaSession`].
#[derive(Debug, Clone, PartialEq)]
pub enum CallEvent {
    /// Mirrors the underlying `RoomSession` events (join, chat, members, ...).
    Room(RoomEvent),
    PeerConnectionState {
        user_id: String,
        state: PeerConnectionState,
    },
    PeerIceConnectionState {
        user_id: String,
        state: IceConnectionState,
    },
    /// Emitted when the aggregated relay state changes.
    RelayState(bool),
    Notice(String),
    MediaError(MediaError),
}

#[derive(Debug, Clone)]
enum CallCommand {
    Join {
        room_id: String,
        password: Option<String>,
    },
    Leave,
    SendChat {
        text: String,
    },
    SetAdmin {
        user_id: String,
    },
    CloseRoom,
    SetLocalVideo(bool),
    SetLocalAudio(bool),
    SetMicrophoneMuted(bool),
    Shutdown,
}

/// Cloneable handle for pushing raw camera frames into a session's encoder.
#[derive(Clone)]
pub struct VideoFrameSink {
    tx: std::sync::mpsc::SyncSender<VideoFrame>,
    dropped: Arc<AtomicU64>,
}

impl VideoFrameSink {
    /// Pushes a frame without blocking. Returns false when the encoder side is
    /// busy or gone, in which case the frame is dropped.
    pub fn try_push(&self, frame: VideoFrame) -> bool {
        match self.tx.try_send(frame) {
            Ok(()) => true,
            Err(_) => {
                self.dropped.fetch_add(1, Ordering::Relaxed);
                false
            }
        }
    }

    pub fn dropped_frames(&self) -> u64 {
        self.dropped.load(Ordering::Relaxed)
    }
}

/// Cloneable handle for pushing 20 ms microphone frames into the Opus
/// encoder. Audio uses an unbounded channel so video backpressure never drops
/// or blocks audio.
#[derive(Clone)]
pub struct AudioFrameSink {
    tx: std::sync::mpsc::Sender<AudioFrame>,
}

impl AudioFrameSink {
    pub fn try_push(&self, frame: AudioFrame) -> bool {
        self.tx.send(frame).is_ok()
    }
}

/// CallRoom session with WebRTC media transport.
pub struct CallMediaSession {
    commands: mpsc::UnboundedSender<CallCommand>,
    events: mpsc::UnboundedReceiver<CallEvent>,
    state: watch::Receiver<CallSnapshot>,
    frame_sink: Option<VideoFrameSink>,
    audio_sink: Option<AudioFrameSink>,
    remote_videos: watch::Receiver<BTreeMap<String, Arc<VideoFrame>>>,
    remote_audio: Option<mpsc::UnboundedReceiver<AudioFrame>>,
    task: JoinHandle<()>,
}

impl CallMediaSession {
    /// Spawns the media session. Must be called from within a Tokio runtime.
    pub fn spawn(config: CallMediaConfig) -> Result<Self, RoomError> {
        let runtime = tokio::runtime::Handle::try_current().map_err(|_| {
            RoomError::Protocol("CallMediaSession::spawn requires a Tokio runtime".to_string())
        })?;
        let mut room = RoomSession::spawn(config.room.clone())?;
        let room_events = room.take_events();
        let http = RoomHttpClient::new(config.room.client.clone())?;

        let (command_tx, command_rx) = mpsc::unbounded_channel();
        let (event_tx, event_rx) = mpsc::unbounded_channel();
        let (state_tx, state_rx) = watch::channel(CallSnapshot::default());
        let (peer_event_tx, peer_event_rx) = mpsc::unbounded_channel();
        let (encoded_tx, encoded_rx) = mpsc::channel::<EncoderOutput>(8);
        let (encoded_audio_tx, encoded_audio_rx) = mpsc::channel::<AudioEncoderOutput>(32);
        let (remote_videos_tx, remote_videos_rx) =
            watch::channel::<BTreeMap<String, Arc<VideoFrame>>>(BTreeMap::new());
        let (remote_video_event_tx, remote_video_event_rx) = mpsc::unbounded_channel();
        let keyframe_request = Arc::new(AtomicBool::new(false));
        let bitrate_bps = config.video_bitrate_bps;
        let audio_bitrate_bps = config.audio_bitrate_bps;
        let video_bitrate_limit = Arc::new(AtomicU32::new(bitrate_bps.max(1)));
        let video_resolution_limit = Arc::new(AtomicU32::new(QUALITY_RESOLUTION_720P));
        let video_paused = Arc::new(AtomicBool::new(false));
        let microphone_muted = Arc::new(AtomicBool::new(false));
        let (raw_tx, raw_rx) = std::sync::mpsc::sync_channel::<VideoFrame>(1);
        spawn_encoder_worker(
            raw_rx,
            encoded_tx,
            bitrate_bps,
            Arc::clone(&keyframe_request),
            Arc::clone(&video_bitrate_limit),
            Arc::clone(&video_resolution_limit),
            Arc::clone(&video_paused),
        );
        let frame_sink = Some(VideoFrameSink {
            tx: raw_tx,
            dropped: Arc::new(AtomicU64::new(0)),
        });
        let (raw_audio_tx, raw_audio_rx) = std::sync::mpsc::channel::<AudioFrame>();
        spawn_audio_encoder_worker(
            raw_audio_rx,
            encoded_audio_tx,
            audio_bitrate_bps,
            Arc::clone(&microphone_muted),
        );
        let audio_sink = Some(AudioFrameSink { tx: raw_audio_tx });
        let (audio_mixer_tx, audio_mixer_rx) = mpsc::unbounded_channel::<AudioMixerCommand>();
        let (remote_audio_tx, remote_audio_rx) = mpsc::unbounded_channel::<AudioFrame>();
        runtime.spawn(remote_audio_mixer_loop(audio_mixer_rx, remote_audio_tx));

        let local_video = config.local_video;
        let local_audio = config.local_audio;
        let actor = MediaActor {
            config,
            room,
            http,
            events: event_tx,
            state_tx,
            snapshot: CallSnapshot {
                video_resolution_limit: QUALITY_RESOLUTION_720P,
                ..Default::default()
            },
            peers: BTreeMap::new(),
            orphan_candidates: HashMap::new(),
            ice_servers: Vec::new(),
            last_reported_relay: false,
            local_video,
            local_audio,
            microphone_muted,
            keyframe_request,
            peer_event_tx,
            remote_video_event_tx,
            remote_videos_tx,
            remote_videos: BTreeMap::new(),
            audio_mixer_tx,
            video_bitrate_limit,
            video_resolution_limit,
            video_sender_max_bitrate: bitrate_bps.max(1),
            video_paused,
            video_policy: AudioPriorityPolicy::new(bitrate_bps.max(1)),
            quality_policy: VideoQualityController::new(bitrate_bps.max(1)),
            turn_refresh_at: None,
        };
        let task = runtime.spawn(actor.run(
            command_rx,
            room_events,
            peer_event_rx,
            encoded_rx,
            encoded_audio_rx,
            remote_video_event_rx,
        ));

        Ok(Self {
            commands: command_tx,
            events: event_rx,
            state: state_rx,
            frame_sink,
            audio_sink,
            remote_videos: remote_videos_rx,
            remote_audio: Some(remote_audio_rx),
            task,
        })
    }

    /// Sends a join command for `room_id`. Returns immediately; watch the
    /// snapshot/events for the join result.
    pub fn join(
        &self,
        room_id: impl Into<String>,
        password: Option<String>,
    ) -> Result<(), RoomError> {
        let room_id = room_id.into();
        let room_id = room_id.trim();
        if room_id.is_empty() {
            return Err(RoomError::InvalidInput(
                "Room id cannot be empty".to_string(),
            ));
        }
        self.commands
            .send(CallCommand::Join {
                room_id: room_id.to_string(),
                password,
            })
            .map_err(|_| RoomError::Closed)
    }

    pub fn leave(&self) -> Result<(), RoomError> {
        self.commands
            .send(CallCommand::Leave)
            .map_err(|_| RoomError::Closed)
    }

    /// Sends a chat message to the current room. The message is trimmed and must
    /// be 1..=2000 characters; validation errors are returned synchronously.
    pub fn send_chat(&self, text: impl Into<String>) -> Result<(), RoomError> {
        let text = text.into();
        let text = validate_chat_text(&text)?;
        self.commands
            .send(CallCommand::SendChat { text })
            .map_err(|_| RoomError::Closed)
    }

    /// Transfers room admin to `user_id` (admin-only, enforced by the server).
    pub fn set_admin(&self, user_id: impl Into<String>) -> Result<(), RoomError> {
        let user_id = user_id.into();
        let user_id = user_id.trim();
        if user_id.is_empty() {
            return Err(RoomError::InvalidInput(
                "User id cannot be empty".to_string(),
            ));
        }
        self.commands
            .send(CallCommand::SetAdmin {
                user_id: user_id.to_string(),
            })
            .map_err(|_| RoomError::Closed)
    }

    /// Asks the server to close the current room (admin-only, enforced by the
    /// server). The room-closed event cleans up the session.
    pub fn close_room(&self) -> Result<(), RoomError> {
        self.commands
            .send(CallCommand::CloseRoom)
            .map_err(|_| RoomError::Closed)
    }

    /// Enables or disables sending local video for the active call. Enabling
    /// adds a local VP8 track to existing peers and renegotiates them when
    /// needed.
    pub fn set_local_video(&self, enabled: bool) -> Result<(), RoomError> {
        self.commands
            .send(CallCommand::SetLocalVideo(enabled))
            .map_err(|_| RoomError::Closed)
    }

    /// Enables or disables sending local audio for the active call. Enabling
    /// adds a local Opus track to existing peers and renegotiates them when
    /// needed; disabling stops writing audio frames.
    pub fn set_local_audio(&self, enabled: bool) -> Result<(), RoomError> {
        self.commands
            .send(CallCommand::SetLocalAudio(enabled))
            .map_err(|_| RoomError::Closed)
    }

    /// Mutes/unmutes the local microphone while keeping the audio track and
    /// capture device active (the encoder sends silent Opus frames).
    pub fn set_microphone_muted(&self, muted: bool) -> Result<(), RoomError> {
        self.commands
            .send(CallCommand::SetMicrophoneMuted(muted))
            .map_err(|_| RoomError::Closed)
    }

    /// Pushes a raw camera frame into the local VP8 encoder. Returns false when
    /// no local video track is configured or the encoder queue is full.
    pub fn push_video_frame(&self, frame: VideoFrame) -> bool {
        self.frame_sink
            .as_ref()
            .is_some_and(|sink| sink.try_push(frame))
    }

    pub fn frame_sink(&self) -> Option<VideoFrameSink> {
        self.frame_sink.clone()
    }

    /// Pushes a raw 48 kHz stereo microphone frame into the local Opus
    /// encoder. Audio is never dropped because of video backpressure.
    pub fn push_audio_frame(&self, frame: AudioFrame) -> bool {
        self.audio_sink
            .as_ref()
            .is_some_and(|sink| sink.try_push(frame))
    }

    pub fn audio_sink(&self) -> Option<AudioFrameSink> {
        self.audio_sink.clone()
    }

    /// Takes the mixed decoded remote audio receiver. Only one consumer is
    /// allowed; subsequent calls return `None`.
    pub fn take_remote_audio(&mut self) -> Option<mpsc::UnboundedReceiver<AudioFrame>> {
        self.remote_audio.take()
    }

    pub async fn recv(&mut self) -> Option<CallEvent> {
        self.events.recv().await
    }

    pub fn take_events(&mut self) -> mpsc::UnboundedReceiver<CallEvent> {
        let (_, replacement) = mpsc::unbounded_channel();
        std::mem::replace(&mut self.events, replacement)
    }

    pub fn snapshot(&self) -> CallSnapshot {
        self.state.borrow().clone()
    }

    pub fn subscribe(&self) -> watch::Receiver<CallSnapshot> {
        self.state.clone()
    }

    /// Latest decoded remote video frame per peer user id. Frames use
    /// latest-frame semantics and are removed when the peer leaves, the room
    /// ends, or the remote reports its camera off.
    pub fn subscribe_remote_videos(
        &self,
    ) -> watch::Receiver<BTreeMap<String, Arc<VideoFrame>>> {
        self.remote_videos.clone()
    }

    pub async fn shutdown(self) {
        let Self {
            commands, task, ..
        } = self;
        let _ = commands.send(CallCommand::Shutdown);
        let _ = task.await;
    }
}

#[derive(Debug, Clone)]
enum EncoderOutput {
    Frame(EncodedVideoFrame),
    Error(MediaError),
}

#[derive(Debug, Clone)]
enum AudioEncoderOutput {
    Frame(EncodedAudioFrame),
    Error(MediaError),
}

enum AudioMixerCommand {
    Packet {
        user_id: String,
        packet: RemoteAudioPacket,
    },
    RemovePeer(String),
    Clear,
    Shutdown,
}

#[derive(Debug, Clone)]
struct PeerWebRtcEvent {
    user_id: String,
    event: WebRtcEvent,
}

struct PeerRemoteVideoEvent {
    user_id: String,
    frame: Option<Arc<VideoFrame>>,
}

struct PeerEntry {
    peer: WebRtcPeer,
    forward_task: JoinHandle<()>,
    remote_video_task: JoinHandle<()>,
    audio_forward_task: JoinHandle<()>,
    signaling_state: SignalingState,
    connection_state: PeerConnectionState,
    ice_connection_state: IceConnectionState,
    making_offer: bool,
    remote_description_set: bool,
    pending_candidates: VecDeque<MediaIceCandidateInit>,
    local_video: bool,
    local_audio: bool,
    ice_restart_pending: bool,
    renegotiate_pending: bool,
    video_max_bitrate: Option<u32>,
    stats: Option<PeerStats>,
    remote_packets_received: u64,
}

struct MediaActor {
    config: CallMediaConfig,
    room: RoomSession,
    http: RoomHttpClient,
    events: mpsc::UnboundedSender<CallEvent>,
    state_tx: watch::Sender<CallSnapshot>,
    snapshot: CallSnapshot,
    peers: BTreeMap<String, PeerEntry>,
    orphan_candidates: HashMap<String, VecDeque<MediaIceCandidateInit>>,
    ice_servers: Vec<IceServerConfig>,
    last_reported_relay: bool,
    local_video: bool,
    local_audio: bool,
    microphone_muted: Arc<AtomicBool>,
    keyframe_request: Arc<AtomicBool>,
    peer_event_tx: mpsc::UnboundedSender<PeerWebRtcEvent>,
    remote_video_event_tx: mpsc::UnboundedSender<PeerRemoteVideoEvent>,
    remote_videos_tx: watch::Sender<BTreeMap<String, Arc<VideoFrame>>>,
    remote_videos: BTreeMap<String, Arc<VideoFrame>>,
    audio_mixer_tx: mpsc::UnboundedSender<AudioMixerCommand>,
    video_bitrate_limit: Arc<AtomicU32>,
    video_resolution_limit: Arc<AtomicU32>,
    video_sender_max_bitrate: u32,
    video_paused: Arc<AtomicBool>,
    video_policy: AudioPriorityPolicy,
    quality_policy: VideoQualityController,
    turn_refresh_at: Option<tokio::time::Instant>,
}

impl MediaActor {
    fn emit(&self, event: CallEvent) {
        let _ = self.events.send(event);
    }

    fn publish_snapshot(&self) {
        let _ = self.state_tx.send(self.snapshot.clone());
    }

    fn publish_remote_videos(&self) {
        let _ = self.remote_videos_tx.send_replace(self.remote_videos.clone());
    }

    fn remove_remote_video(&mut self, user_id: &str) {
        if self.remote_videos.remove(user_id).is_some() {
            self.publish_remote_videos();
        }
    }

    fn handle_remote_video_event(&mut self, event: PeerRemoteVideoEvent) {
        match event.frame {
            Some(frame) if self.peers.contains_key(&event.user_id) => {
                self.remote_videos.insert(event.user_id, frame);
                self.publish_remote_videos();
            }
            Some(_) | None => self.remove_remote_video(&event.user_id),
        }
    }

    fn self_id(&self) -> Option<String> {
        self.snapshot
            .room
            .self_participant
            .as_ref()
            .map(|participant| participant.user_id.clone())
    }

    fn is_polite(&self, peer_id: &str) -> bool {
        self.self_id()
            .is_some_and(|self_id| is_polite(&self_id, peer_id))
    }

    fn set_notice(&mut self, notice: String) {
        self.snapshot.notice = Some(notice.clone());
        self.publish_snapshot();
        self.emit(CallEvent::Notice(notice));
    }

    async fn run(
        mut self,
        mut commands: mpsc::UnboundedReceiver<CallCommand>,
        mut room_events: mpsc::UnboundedReceiver<RoomEvent>,
        mut peer_events: mpsc::UnboundedReceiver<PeerWebRtcEvent>,
        mut encoded_frames: mpsc::Receiver<EncoderOutput>,
        mut encoded_audio_frames: mpsc::Receiver<AudioEncoderOutput>,
        mut remote_video_events: mpsc::UnboundedReceiver<PeerRemoteVideoEvent>,
    ) {
        let interval = self
            .config
            .stats_interval
            .max(Duration::from_millis(10));
        let mut stats_interval = tokio::time::interval(interval);
        stats_interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        let mut turn_refresh_interval = tokio::time::interval(TURN_REFRESH_CHECK_INTERVAL);
        turn_refresh_interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        let mut encoded_open = true;
        let mut encoded_audio_open = true;

        loop {
            tokio::select! {
                // Audio has strict priority over video: encoded audio is
                // always written before any pending video frame or stats work.
                biased;
                encoded_audio = encoded_audio_frames.recv(), if encoded_audio_open => {
                    match encoded_audio {
                        Some(AudioEncoderOutput::Frame(frame)) => {
                            self.handle_encoded_audio_frame(frame).await;
                        }
                        Some(AudioEncoderOutput::Error(error)) => {
                            self.emit(CallEvent::MediaError(error));
                        }
                        None => encoded_audio_open = false,
                    }
                }
                command = commands.recv() => {
                    match command {
                        Some(CallCommand::Join { room_id, password }) => {
                            self.handle_join(room_id, password).await;
                        }
                        Some(CallCommand::Leave) => self.handle_leave_command().await,
                        Some(CallCommand::SendChat { text }) => {
                            if let Err(error) = self.room.send_chat(text).await {
                                self.emit(CallEvent::Room(RoomEvent::Error(error)));
                            }
                        }
                        Some(CallCommand::SetAdmin { user_id }) => {
                            if let Err(error) = self.room.set_admin(user_id).await {
                                self.emit(CallEvent::Room(RoomEvent::Error(error)));
                            }
                        }
                        Some(CallCommand::CloseRoom) => {
                            if let Err(error) = self.room.close_room().await {
                                self.emit(CallEvent::Room(RoomEvent::Error(error)));
                            }
                        }
                        Some(CallCommand::SetLocalVideo(enabled)) => {
                            self.handle_set_local_video(enabled).await;
                        }
                        Some(CallCommand::SetLocalAudio(enabled)) => {
                            self.handle_set_local_audio(enabled).await;
                        }
                        Some(CallCommand::SetMicrophoneMuted(muted)) => {
                            self.handle_set_microphone_muted(muted).await;
                        }
                        Some(CallCommand::Shutdown) | None => {
                            self.cleanup_all_peers().await;
                            self.orphan_candidates.clear();
                            let _ = self.audio_mixer_tx.send(AudioMixerCommand::Shutdown);
                            let _ = self.room.leave().await;
                            return;
                        }
                    }
                }
                event = room_events.recv() => {
                    match event {
                        Some(event) => self.handle_room_event(event).await,
                        None => {
                            self.cleanup_all_peers().await;
                            return;
                        }
                    }
                }
                peer_event = peer_events.recv() => {
                    if let Some(peer_event) = peer_event {
                        self.handle_peer_event(peer_event).await;
                    }
                }
                remote_video_event = remote_video_events.recv() => {
                    if let Some(remote_video_event) = remote_video_event {
                        self.handle_remote_video_event(remote_video_event);
                    }
                }
                encoded = encoded_frames.recv(), if encoded_open => {
                    match encoded {
                        Some(EncoderOutput::Frame(frame)) => {
                            self.handle_encoded_frame(frame).await;
                        }
                        Some(EncoderOutput::Error(error)) => {
                            self.emit(CallEvent::MediaError(error));
                        }
                        None => encoded_open = false,
                    }
                }
                _ = stats_interval.tick() => self.poll_stats().await,
                _ = turn_refresh_interval.tick() => self.maybe_refresh_turn_credentials().await,
            }
        }
    }

    async fn handle_join(&mut self, room_id: String, password: Option<String>) {
        let connection = self.room.snapshot().connection;
        if matches!(
            connection,
            ConnectionState::Joining
                | ConnectionState::Connecting
                | ConnectionState::Connected
                | ConnectionState::Reconnecting
        ) {
            let error = RoomError::Protocol("already joined a room".to_string());
            self.emit(CallEvent::Room(RoomEvent::Error(error)));
            return;
        }

        self.cleanup_all_peers().await;
        self.orphan_candidates.clear();
        self.last_reported_relay = false;
        self.snapshot = CallSnapshot::default();
        self.snapshot.video_resolution_limit = QUALITY_RESOLUTION_720P;
        self.microphone_muted.store(false, Ordering::Relaxed);
        self.video_policy = AudioPriorityPolicy::new(self.config.video_bitrate_bps.max(1));
        self.quality_policy = VideoQualityController::new(self.config.video_bitrate_bps.max(1));
        self.video_bitrate_limit
            .store(self.config.video_bitrate_bps.max(1), Ordering::Relaxed);
        self.video_resolution_limit
            .store(QUALITY_RESOLUTION_720P, Ordering::Relaxed);
        self.video_sender_max_bitrate = self.config.video_bitrate_bps.max(1);
        self.video_paused.store(false, Ordering::Relaxed);
        self.turn_refresh_at = None;
        self.publish_snapshot();

        self.ice_servers = self.fetch_ice_servers().await;
        if let Err(error) = self.room.join(room_id, password).await {
            self.emit(CallEvent::Room(RoomEvent::Error(error)));
        }
    }

    async fn fetch_ice_servers(&mut self) -> Vec<IceServerConfig> {
        if let Some(servers) = &self.config.ice_servers_override {
            self.turn_refresh_at = None;
            return servers.clone();
        }
        match self.http.turn_credentials().await {
            Ok(credentials) => {
                self.ice_servers_from_credentials(&credentials);
                self.turn_refresh_at = turn_refresh_delay(credentials.expires_at, unix_now_secs())
                    .map(|delay| tokio::time::Instant::now() + delay);
                self.ice_servers.clone()
            }
            Err(_) => {
                self.turn_refresh_at = None;
                self.set_notice(
                    "TURN credentials are unavailable. Using default STUN servers.".to_string(),
                );
                default_ice_servers()
            }
        }
    }

    fn ice_servers_from_credentials(
        &mut self,
        credentials: &gollum_room_protocol::TurnCredentials,
    ) {
        let mut servers = default_ice_servers();
        for server in &credentials.ice_servers {
            servers.push(IceServerConfig {
                urls: server.urls.clone(),
                username: server.username.clone(),
                credential: server.credential.clone(),
            });
        }
        self.ice_servers = servers;
    }

    async fn maybe_refresh_turn_credentials(&mut self) {
        let Some(deadline) = self.turn_refresh_at else {
            return;
        };
        if tokio::time::Instant::now() < deadline {
            return;
        }
        if self.config.ice_servers_override.is_some() {
            self.turn_refresh_at = None;
            return;
        }
        match self.http.turn_credentials().await {
            Ok(credentials) => {
                self.ice_servers_from_credentials(&credentials);
                self.turn_refresh_at = turn_refresh_delay(credentials.expires_at, unix_now_secs())
                    .map(|delay| tokio::time::Instant::now() + delay);
            }
            Err(_) => {
                self.turn_refresh_at = Some(tokio::time::Instant::now() + TURN_REFRESH_RETRY);
            }
        }
    }

    fn request_keyframe(&self) {
        self.keyframe_request.store(true, Ordering::Relaxed);
    }

    async fn send_media_state(&mut self) {
        let microphone = self.local_audio && !self.microphone_muted.load(Ordering::Relaxed);
        if self.snapshot.room.connection == ConnectionState::Connected
            && let Err(error) = self.room.send_media_state(self.local_video, microphone).await
        {
            self.emit(CallEvent::Room(RoomEvent::Error(error)));
        }
    }

    async fn handle_set_local_video(&mut self, enabled: bool) {
        let changed = self.local_video != enabled;
        self.local_video = enabled;
        if changed {
            self.send_media_state().await;
        }
        if !enabled {
            return;
        }
        self.request_keyframe();
        let user_ids: Vec<String> = self.peers.keys().cloned().collect();
        for user_id in user_ids {
            self.enable_peer_video(&user_id).await;
        }
    }

    async fn handle_set_local_audio(&mut self, enabled: bool) {
        let changed = self.local_audio != enabled;
        self.local_audio = enabled;
        if changed {
            self.send_media_state().await;
            self.apply_video_limits().await;
        }
        if !enabled {
            return;
        }
        let user_ids: Vec<String> = self.peers.keys().cloned().collect();
        for user_id in user_ids {
            self.enable_peer_audio(&user_id).await;
        }
    }

    async fn handle_set_microphone_muted(&mut self, muted: bool) {
        if self.microphone_muted.swap(muted, Ordering::Relaxed) != muted {
            self.send_media_state().await;
        }
    }

    async fn enable_peer_audio(&mut self, user_id: &str) {
        let needs_track = self
            .peers
            .get(user_id)
            .is_some_and(|entry| !entry.local_audio);
        if !needs_track {
            return;
        }
        let result = match self.peers.get_mut(user_id) {
            Some(entry) => entry.peer.add_audio_track().await,
            None => return,
        };
        match result {
            Ok(()) => {
                if let Some(entry) = self.peers.get_mut(user_id) {
                    entry.local_audio = true;
                }
                self.sync_peer_snapshots();
                self.publish_snapshot();
                self.renegotiate_peer(user_id).await;
            }
            Err(error) => self.emit(CallEvent::MediaError(error)),
        }
    }

    async fn enable_peer_video(&mut self, user_id: &str) {
        let needs_track = self
            .peers
            .get(user_id)
            .is_some_and(|entry| !entry.local_video);
        if !needs_track {
            return;
        }
        let result = match self.peers.get_mut(user_id) {
            Some(entry) => entry.peer.add_video_track().await,
            None => return,
        };
        match result {
            Ok(()) => {
                if let Some(entry) = self.peers.get_mut(user_id) {
                    entry.local_video = true;
                }
                self.request_keyframe();
                self.apply_sender_bitrates().await;
                self.sync_peer_snapshots();
                self.publish_snapshot();
                self.renegotiate_peer(user_id).await;
            }
            Err(error) => self.emit(CallEvent::MediaError(error)),
        }
    }

    async fn renegotiate_peer(&mut self, user_id: &str) {
        let should_offer = match self.peers.get_mut(user_id) {
            Some(entry) => {
                if entry.making_offer || entry.signaling_state != SignalingState::Stable {
                    entry.renegotiate_pending = true;
                    false
                } else {
                    entry.making_offer = true;
                    entry.renegotiate_pending = false;
                    true
                }
            }
            None => false,
        };
        if !should_offer {
            return;
        }
        let offer = match self.peers.get_mut(user_id) {
            Some(entry) => entry.peer.create_offer().await,
            None => return,
        };
        match offer {
            Ok(sdp) => self.send_signal(user_id, SignalData::Offer { sdp }).await,
            Err(error) => {
                if let Some(entry) = self.peers.get_mut(user_id) {
                    entry.making_offer = false;
                }
                self.emit(CallEvent::MediaError(error));
            }
        }
    }

    async fn handle_leave_command(&mut self) {
        self.cleanup_all_peers().await;
        self.orphan_candidates.clear();
        self.last_reported_relay = false;
        self.snapshot.relay = false;
        self.snapshot.video_degraded = false;
        self.turn_refresh_at = None;
        let _ = self.audio_mixer_tx.send(AudioMixerCommand::Clear);
        self.publish_snapshot();
        if let Err(error) = self.room.leave().await {
            self.emit(CallEvent::Room(RoomEvent::Error(error)));
        }
    }

    async fn handle_room_event(&mut self, event: RoomEvent) {
        self.snapshot.room = self.room.snapshot();
        let self_id = self.self_id();

        match &event {
            RoomEvent::ParticipantJoined(participant) => {
                if Some(participant.user_id.as_str()) != self_id.as_deref() {
                    let user_id = participant.user_id.clone();
                    self.make_offer(&user_id).await;
                }
            }
            RoomEvent::ParticipantLeft { user_id, .. } => {
                if Some(user_id.as_str()) != self_id.as_deref() {
                    let user_id = user_id.clone();
                    self.remove_peer(&user_id).await;
                    self.orphan_candidates.remove(&user_id);
                }
            }
            RoomEvent::Signal { from, data } => {
                let from = from.clone();
                let data = data.clone();
                self.handle_signal(&from, data).await;
            }
            RoomEvent::MediaState {
                from,
                camera,
                ..
            } => {
                if !camera {
                    let from = from.clone();
                    self.remove_remote_video(&from);
                }
            }
            RoomEvent::RoomState(_) => {
                self.cleanup_offline_peers().await;
                self.send_media_state().await;
            }
            RoomEvent::QualityPolicy(_) => {
                self.apply_video_limits().await;
            }
            RoomEvent::Left | RoomEvent::RoomClosed { .. } => {
                self.cleanup_all_peers().await;
                self.orphan_candidates.clear();
                self.last_reported_relay = false;
                self.snapshot.relay = false;
                self.turn_refresh_at = None;
            }
            RoomEvent::ConnectionState(ConnectionState::Closed | ConnectionState::Idle) => {
                self.cleanup_all_peers().await;
            }
            RoomEvent::ConnectionState(ConnectionState::Reconnecting) => {
                // Peer connections may survive a signalling reconnect, but
                // stale frames must be released so the UI shows waiting state
                // until fresh video is decoded.
                if !self.remote_videos.is_empty() {
                    self.remote_videos.clear();
                    self.publish_remote_videos();
                }
                let _ = self.audio_mixer_tx.send(AudioMixerCommand::Clear);
            }
            _ => {}
        }

        self.snapshot.room = self.room.snapshot();
        self.publish_snapshot();
        self.emit(CallEvent::Room(event));
    }

    async fn cleanup_offline_peers(&mut self) {
        let self_id = self.self_id();
        let online: HashSet<String> = self
            .snapshot
            .room
            .participants
            .iter()
            .filter(|participant| participant.online)
            .map(|participant| participant.user_id.clone())
            .collect();
        let stale: Vec<String> = self
            .peers
            .keys()
            .filter(|id| {
                Some(id.as_str()) != self_id.as_deref() && !online.contains(id.as_str())
            })
            .cloned()
            .collect();
        for user_id in stale {
            self.remove_peer(&user_id).await;
            self.orphan_candidates.remove(&user_id);
        }
    }

    async fn cleanup_all_peers(&mut self) {
        let user_ids: Vec<String> = self.peers.keys().cloned().collect();
        for user_id in user_ids {
            self.remove_peer(&user_id).await;
        }
        if !self.remote_videos.is_empty() {
            self.remote_videos.clear();
            self.publish_remote_videos();
        }
        let _ = self.audio_mixer_tx.send(AudioMixerCommand::Clear);
    }

    async fn remove_peer(&mut self, user_id: &str) {
        if let Some(entry) = self.peers.remove(user_id) {
            entry.forward_task.abort();
            entry.remote_video_task.abort();
            entry.audio_forward_task.abort();
            entry.peer.close().await;
            self.sync_peer_snapshots();
            self.publish_snapshot();
        }
        self.remove_remote_video(user_id);
        let _ = self
            .audio_mixer_tx
            .send(AudioMixerCommand::RemovePeer(user_id.to_string()));
    }

    fn sync_peer_snapshots(&mut self) {
        let self_id = self.self_id().unwrap_or_default();
        let peers = self
            .peers
            .iter()
            .map(|(user_id, entry)| {
                (
                    user_id.clone(),
                    PeerCallSnapshot {
                        connection_state: entry.connection_state,
                        ice_connection_state: entry.ice_connection_state,
                        signaling_state: entry.signaling_state,
                        polite: is_polite(&self_id, user_id),
                        remote_description_set: entry.remote_description_set,
                        local_video: entry.local_video,
                        local_audio: entry.local_audio,
                        stats: entry.stats.clone(),
                        remote_packets_received: entry.remote_packets_received,
                    },
                )
            })
            .collect();
        self.snapshot.peers = peers;
    }

    async fn create_peer_entry(&mut self, user_id: &str) -> Result<PeerEntry, MediaError> {
        let (event_tx, mut event_rx) = mpsc::unbounded_channel::<WebRtcEvent>();
        let webrtc_config = WebRtcConfig {
            ice_servers: self.ice_servers.clone(),
            relay_only: self.config.relay_only,
            local_udp_addrs: self.config.local_udp_addrs.clone(),
        };
        let mut peer = WebRtcPeer::connect(webrtc_config, event_tx).await?;
        let remote_audio_rx = peer.take_remote_audio();
        let forward_tx = self.peer_event_tx.clone();
        let owner = user_id.to_string();
        let forward_task = tokio::spawn(async move {
            while let Some(event) = event_rx.recv().await {
                if forward_tx
                    .send(PeerWebRtcEvent {
                        user_id: owner.clone(),
                        event,
                    })
                    .is_err()
                {
                    break;
                }
            }
        });
        let mut remote_video_rx = peer.subscribe_remote_video();
        let remote_video_tx = self.remote_video_event_tx.clone();
        let remote_video_owner = user_id.to_string();
        let remote_video_task = tokio::spawn(async move {
            while remote_video_rx.changed().await.is_ok() {
                let frame = remote_video_rx.borrow_and_update().clone();
                if remote_video_tx
                    .send(PeerRemoteVideoEvent {
                        user_id: remote_video_owner.clone(),
                        frame,
                    })
                    .is_err()
                {
                    break;
                }
            }
        });
        let audio_mixer_tx = self.audio_mixer_tx.clone();
        let audio_owner = user_id.to_string();
        let audio_forward_task = tokio::spawn(async move {
            let Some(mut remote_audio_rx) = remote_audio_rx else {
                return;
            };
            while let Some(packet) = remote_audio_rx.recv().await {
                if audio_mixer_tx
                    .send(AudioMixerCommand::Packet {
                        user_id: audio_owner.clone(),
                        packet,
                    })
                    .is_err()
                {
                    break;
                }
            }
        });
        let pending_candidates = self
            .orphan_candidates
            .remove(user_id)
            .unwrap_or_default();
        Ok(PeerEntry {
            peer,
            forward_task,
            remote_video_task,
            audio_forward_task,
            signaling_state: SignalingState::Stable,
            connection_state: PeerConnectionState::New,
            ice_connection_state: IceConnectionState::New,
            making_offer: false,
            remote_description_set: false,
            pending_candidates,
            local_video: false,
            local_audio: false,
            ice_restart_pending: false,
            renegotiate_pending: false,
            video_max_bitrate: None,
            stats: None,
            remote_packets_received: 0,
        })
    }

    async fn prepare_offerer_media(&self, entry: &mut PeerEntry) -> Result<(), MediaError> {
        if self.local_video {
            entry.peer.add_video_track().await?;
            entry
                .peer
                .set_video_max_bitrate(self.video_sender_max_bitrate)
                .await?;
            entry.local_video = true;
            entry.video_max_bitrate = Some(self.video_sender_max_bitrate);
        } else {
            entry
                .peer
                .add_recvonly_transceiver(MediaKind::Video)
                .await?;
        }
        if self.local_audio {
            entry.peer.add_audio_track().await?;
            entry.local_audio = true;
        } else {
            entry.peer.add_recvonly_transceiver(MediaKind::Audio).await?;
        }
        Ok(())
    }

    async fn make_offer(&mut self, user_id: &str) {
        self.remove_peer(user_id).await;

        let mut entry = match self.create_peer_entry(user_id).await {
            Ok(entry) => entry,
            Err(error) => {
                self.emit(CallEvent::MediaError(error));
                return;
            }
        };
        if let Err(error) = self.prepare_offerer_media(&mut entry).await {
            entry.forward_task.abort();
            entry.remote_video_task.abort();
            entry.audio_forward_task.abort();
            entry.peer.close().await;
            self.emit(CallEvent::MediaError(error));
            return;
        }
        entry.making_offer = true;
        let offer = entry.peer.create_offer().await;
        let sdp = match offer {
            Ok(sdp) => sdp,
            Err(error) => {
                entry.forward_task.abort();
                entry.remote_video_task.abort();
                entry.audio_forward_task.abort();
                entry.peer.close().await;
                self.emit(CallEvent::MediaError(error));
                return;
            }
        };
        self.peers.insert(user_id.to_string(), entry);
        self.sync_peer_snapshots();
        self.publish_snapshot();
        self.send_signal(user_id, SignalData::Offer { sdp }).await;
    }

    async fn handle_signal(&mut self, user_id: &str, data: SignalData) {
        match data {
            SignalData::Offer { sdp } => self.handle_remote_offer(user_id, sdp).await,
            SignalData::Answer { sdp } => self.handle_remote_answer(user_id, sdp).await,
            SignalData::IceCandidate { candidate } => {
                self.handle_remote_candidate(user_id, candidate).await;
            }
        }
    }

    async fn handle_remote_offer(&mut self, user_id: &str, sdp: String) {
        let polite = self.is_polite(user_id);
        let action = match self.peers.get(user_id) {
            Some(entry) => remote_offer_action(polite, entry.making_offer, entry.signaling_state),
            None => RemoteOfferAction::Accept,
        };
        if action == RemoteOfferAction::Ignore {
            return;
        }
        if action == RemoteOfferAction::RollbackAndAccept {
            let result = match self.peers.get_mut(user_id) {
                Some(entry) => {
                    let result = entry.peer.rollback_local_offer().await;
                    entry.making_offer = false;
                    result
                }
                None => Ok(()),
            };
            if let Err(error) = result {
                self.emit(CallEvent::MediaError(error));
            }
        }

        if !self.peers.contains_key(user_id) {
            match self.create_peer_entry(user_id).await {
                Ok(entry) => {
                    self.peers.insert(user_id.to_string(), entry);
                }
                Err(error) => {
                    self.emit(CallEvent::MediaError(error));
                    return;
                }
            }
        }

        let result = match self.peers.get_mut(user_id) {
            Some(entry) => entry.peer.set_remote_offer(sdp).await,
            None => return,
        };
        if let Err(error) = result {
            self.emit(CallEvent::MediaError(error));
            return;
        }
        if let Some(entry) = self.peers.get_mut(user_id) {
            entry.remote_description_set = true;
            entry.making_offer = false;
        }

        // Attach local tracks after applying the remote offer so they bind to
        // the offered transceivers. Audio is attached first because audio has
        // priority over video.
        if self.local_audio {
            let needs_track = self
                .peers
                .get(user_id)
                .is_some_and(|entry| !entry.local_audio);
            if needs_track {
                let result = match self.peers.get_mut(user_id) {
                    Some(entry) => entry.peer.add_audio_track().await,
                    None => Ok(()),
                };
                match result {
                    Ok(()) => {
                        if let Some(entry) = self.peers.get_mut(user_id) {
                            entry.local_audio = true;
                        }
                    }
                    Err(error) => self.emit(CallEvent::MediaError(error)),
                }
            }
        }
        if self.local_video {
            let needs_track = self
                .peers
                .get(user_id)
                .is_some_and(|entry| !entry.local_video);
            if needs_track {
                let result = match self.peers.get_mut(user_id) {
                    Some(entry) => entry.peer.add_video_track().await,
                    None => Ok(()),
                };
                match result {
                    Ok(()) => {
                        if let Some(entry) = self.peers.get_mut(user_id) {
                            entry.local_video = true;
                        }
                    }
                    Err(error) => self.emit(CallEvent::MediaError(error)),
                }
            }
        }

        self.apply_sender_bitrates().await;
        self.flush_pending_candidates(user_id).await;
        let answer = match self.peers.get_mut(user_id) {
            Some(entry) => entry.peer.create_answer().await,
            None => return,
        };
        match answer {
            Ok(sdp) => {
                self.send_signal(user_id, SignalData::Answer { sdp }).await;
                self.request_keyframe();
                self.sync_peer_snapshots();
                self.publish_snapshot();
            }
            Err(error) => self.emit(CallEvent::MediaError(error)),
        }
    }

    async fn handle_remote_answer(&mut self, user_id: &str, sdp: String) {
        let result = match self.peers.get_mut(user_id) {
            Some(entry) => entry.peer.set_remote_answer(sdp).await,
            None => return,
        };
        match result {
            Ok(()) => {
                if let Some(entry) = self.peers.get_mut(user_id) {
                    entry.making_offer = false;
                    entry.remote_description_set = true;
                }
                self.request_keyframe();
                self.flush_pending_candidates(user_id).await;
                self.sync_peer_snapshots();
                self.publish_snapshot();
                let pending = self
                    .peers
                    .get_mut(user_id)
                    .is_some_and(|entry| {
                        if entry.renegotiate_pending
                            && entry.signaling_state == SignalingState::Stable
                            && !entry.making_offer
                        {
                            entry.renegotiate_pending = false;
                            true
                        } else {
                            false
                        }
                    });
                if pending {
                    self.renegotiate_peer(user_id).await;
                }
            }
            Err(error) => self.emit(CallEvent::MediaError(error)),
        }
    }

    async fn handle_remote_candidate(
        &mut self,
        user_id: &str,
        candidate: ProtocolIceCandidateInit,
    ) {
        let candidate = candidate_from_protocol(candidate);
        let applied = match self.peers.get_mut(user_id) {
            Some(entry) if entry.remote_description_set => {
                Some(entry.peer.add_ice_candidate(candidate).await)
            }
            Some(entry) => {
                push_pending_candidate(&mut entry.pending_candidates, candidate);
                None
            }
            None => {
                let queue = self
                    .orphan_candidates
                    .entry(user_id.to_string())
                    .or_default();
                push_pending_candidate(queue, candidate);
                None
            }
        };
        if let Some(Err(error)) = applied {
            self.emit(CallEvent::MediaError(error));
        }
    }

    async fn flush_pending_candidates(&mut self, user_id: &str) {
        loop {
            let candidate = match self.peers.get_mut(user_id) {
                Some(entry) if entry.remote_description_set => {
                    match entry.pending_candidates.pop_front() {
                        Some(candidate) => candidate,
                        None => break,
                    }
                }
                _ => break,
            };
            let result = match self.peers.get_mut(user_id) {
                Some(entry) => Some(entry.peer.add_ice_candidate(candidate).await),
                None => None,
            };
            if let Some(Err(error)) = result {
                self.emit(CallEvent::MediaError(error));
            }
        }
    }

    async fn handle_peer_event(&mut self, peer_event: PeerWebRtcEvent) {
        let PeerWebRtcEvent { user_id, event } = peer_event;
        match event {
            WebRtcEvent::LocalIceCandidate(candidate) => {
                let candidate = candidate_to_protocol(candidate);
                self.send_signal(&user_id, SignalData::IceCandidate { candidate })
                    .await;
            }
            WebRtcEvent::SignalingState(state) => {
                let mut pending_renegotiate = false;
                let updated = if let Some(entry) = self.peers.get_mut(&user_id) {
                    entry.signaling_state = state;
                    if state == SignalingState::Stable {
                        entry.making_offer = false;
                        if entry.renegotiate_pending {
                            entry.renegotiate_pending = false;
                            pending_renegotiate = true;
                        }
                    }
                    true
                } else {
                    false
                };
                if updated {
                    self.sync_peer_snapshots();
                    self.publish_snapshot();
                }
                if pending_renegotiate {
                    self.renegotiate_peer(&user_id).await;
                }
            }
            WebRtcEvent::ConnectionState(state) => {
                let mut restart = false;
                let updated = if let Some(entry) = self.peers.get_mut(&user_id) {
                    entry.connection_state = state;
                    if state == PeerConnectionState::Failed && !entry.ice_restart_pending {
                        entry.ice_restart_pending = true;
                        restart = true;
                    }
                    if state == PeerConnectionState::Connected {
                        entry.ice_restart_pending = false;
                    }
                    true
                } else {
                    false
                };
                if updated {
                    self.emit(CallEvent::PeerConnectionState {
                        user_id: user_id.clone(),
                        state,
                    });
                    self.sync_peer_snapshots();
                    self.publish_snapshot();
                }
                if matches!(state, PeerConnectionState::Failed | PeerConnectionState::Closed) {
                    self.remove_remote_video(&user_id);
                }
                if restart {
                    self.restart_ice(&user_id).await;
                }
            }
            WebRtcEvent::IceConnectionState(state) => {
                let mut restart = false;
                let updated = if let Some(entry) = self.peers.get_mut(&user_id) {
                    let previous = entry.ice_connection_state;
                    entry.ice_connection_state = state;
                    if should_restart_ice(previous, state, entry.ice_restart_pending) {
                        entry.ice_restart_pending = true;
                        restart = true;
                    }
                    if matches!(
                        state,
                        IceConnectionState::Connected | IceConnectionState::Completed
                    ) {
                        entry.ice_restart_pending = false;
                    }
                    true
                } else {
                    false
                };
                if updated {
                    self.emit(CallEvent::PeerIceConnectionState {
                        user_id: user_id.clone(),
                        state,
                    });
                    self.sync_peer_snapshots();
                    self.publish_snapshot();
                }
                if restart {
                    self.restart_ice(&user_id).await;
                }
            }
            WebRtcEvent::IceGatheringState(_) | WebRtcEvent::RemoteTrack { .. } => {}
        }
    }

    async fn restart_ice(&mut self, user_id: &str) {
        let result = match self.peers.get_mut(user_id) {
            Some(entry) => entry.peer.restart_ice().await,
            None => return,
        };
        if let Err(error) = result {
            self.emit(CallEvent::MediaError(error));
            return;
        }

        let should_offer = match self.peers.get_mut(user_id) {
            Some(entry) => {
                if entry.making_offer || entry.signaling_state != SignalingState::Stable {
                    false
                } else {
                    entry.making_offer = true;
                    true
                }
            }
            None => false,
        };
        if !should_offer {
            return;
        }
        let offer = match self.peers.get_mut(user_id) {
            Some(entry) => entry.peer.create_offer().await,
            None => return,
        };
        match offer {
            Ok(sdp) => self.send_signal(user_id, SignalData::Offer { sdp }).await,
            Err(error) => self.emit(CallEvent::MediaError(error)),
        }
    }

    async fn handle_encoded_audio_frame(&mut self, frame: EncodedAudioFrame) {
        if !self.local_audio {
            return;
        }
        let user_ids: Vec<String> = self
            .peers
            .iter()
            .filter(|(_, entry)| {
                entry.local_audio && entry.remote_description_set && !entry.making_offer
            })
            .map(|(user_id, _)| user_id.clone())
            .collect();
        for user_id in user_ids {
            let result = match self.peers.get_mut(&user_id) {
                Some(entry) => entry.peer.write_audio_frame(&frame).await,
                None => continue,
            };
            if let Err(error) = result {
                self.emit(CallEvent::MediaError(error));
            }
        }
    }

    async fn handle_encoded_frame(&mut self, frame: EncodedVideoFrame) {
        let duration = sample_duration(&frame);
        let user_ids: Vec<String> = self
            .peers
            .iter()
            .filter(|(_, entry)| {
                entry.local_video && entry.remote_description_set && !entry.making_offer
            })
            .map(|(user_id, _)| user_id.clone())
            .collect();
        for user_id in user_ids {
            let result = match self.peers.get_mut(&user_id) {
                Some(entry) => entry.peer.write_video_frame(&frame, duration).await,
                None => continue,
            };
            if let Err(error) = result {
                self.emit(CallEvent::MediaError(error));
            }
        }
    }

    async fn poll_stats(&mut self) {
        let user_ids: Vec<String> = self.peers.keys().cloned().collect();
        for user_id in user_ids {
            let result = match self.peers.get_mut(&user_id) {
                Some(entry) => {
                    let stats = entry.peer.stats().await;
                    stats.map(|stats| (stats, entry.peer.remote_packets_received()))
                }
                None => continue,
            };
            match result {
                Ok((stats, remote_packets)) => {
                    if let Some(entry) = self.peers.get_mut(&user_id) {
                        entry.stats = Some(stats);
                        entry.remote_packets_received = remote_packets;
                    }
                }
                Err(error) => self.emit(CallEvent::MediaError(error)),
            }
        }
        self.sync_peer_snapshots();
        self.update_relay_state().await;
        self.apply_video_limits().await;
        self.publish_snapshot();
    }

    async fn apply_video_limits(&mut self) {
        let mut bandwidth_low = false;
        let mut bandwidth_high = false;
        for entry in self.peers.values() {
            let Some(stats) = entry.stats.as_ref() else {
                continue;
            };
            let bandwidth_limited = stats
                .outbound_video
                .as_ref()
                .is_some_and(|video| video.quality_limitation_bandwidth);
            if bandwidth_limited {
                bandwidth_low = true;
            }
            let Some(rate) = stats
                .selected_pair
                .as_ref()
                .map(|pair| pair.available_outgoing_bitrate)
                .filter(|rate| *rate > 0.0)
            else {
                continue;
            };
            if rate < ADAPTIVE_LOW_BITRATE_BPS || bandwidth_limited {
                bandwidth_low = true;
            } else if rate >= ADAPTIVE_HIGH_BITRATE_BPS {
                bandwidth_high = true;
            }
        }
        let quality = self.quality_policy.update(
            self.snapshot.room.quality.as_ref(),
            bandwidth_low,
            bandwidth_high,
        );
        let previous_resolution = self
            .video_resolution_limit
            .swap(quality.resolution_limit, Ordering::Relaxed);
        if previous_resolution != quality.resolution_limit {
            self.request_keyframe();
        }
        if self.snapshot.video_resolution_limit != quality.resolution_limit {
            self.snapshot.video_resolution_limit = quality.resolution_limit;
        }

        let congested = self
            .peers
            .values()
            .any(|entry| entry.stats.as_ref().is_some_and(peer_is_congested));
        let decision = self.video_policy.update(self.local_audio, congested);
        self.video_bitrate_limit
            .store(decision.bitrate_limit_bps.max(1), Ordering::Relaxed);
        self.video_paused.store(decision.pause_video, Ordering::Relaxed);
        if self.snapshot.video_degraded != decision.degraded {
            self.snapshot.video_degraded = decision.degraded;
        }

        let sender_bitrate = quality
            .bitrate_limit_bps
            .min(decision.bitrate_limit_bps.max(1));
        self.video_sender_max_bitrate = sender_bitrate;
        self.apply_sender_bitrates().await;
    }

    async fn apply_sender_bitrates(&mut self) {
        let target = self.video_sender_max_bitrate;
        let user_ids: Vec<String> = self
            .peers
            .iter()
            .filter(|(_, entry)| entry.local_video && entry.video_max_bitrate != Some(target))
            .map(|(user_id, _)| user_id.clone())
            .collect();
        for user_id in user_ids {
            let result = match self.peers.get_mut(&user_id) {
                Some(entry) => entry.peer.set_video_max_bitrate(target).await,
                None => continue,
            };
            match result {
                Ok(()) => {
                    if let Some(entry) = self.peers.get_mut(&user_id) {
                        entry.video_max_bitrate = Some(target);
                    }
                }
                Err(error) => self.emit(CallEvent::MediaError(error)),
            }
        }
    }

    async fn update_relay_state(&mut self) {
        let relay = self
            .peers
            .values()
            .any(|entry| peer_reports_relay(entry));
        if relay != self.last_reported_relay
            && self.snapshot.room.connection == ConnectionState::Connected
        {
            self.last_reported_relay = relay;
            if let Err(error) = self.room.send_relay_state(relay).await {
                self.emit(CallEvent::Room(RoomEvent::Error(error)));
            }
            self.emit(CallEvent::RelayState(relay));
        }
        if self.snapshot.relay != relay {
            self.snapshot.relay = relay;
            self.publish_snapshot();
        }
    }

    async fn send_signal(&mut self, to: &str, data: SignalData) {
        if let Err(error) = self.room.send_signal(to, data).await {
            self.emit(CallEvent::Room(RoomEvent::Error(error)));
        }
    }
}

fn peer_reports_relay(entry: &PeerEntry) -> bool {
    let connected = entry.connection_state == PeerConnectionState::Connected
        || matches!(
            entry.ice_connection_state,
            IceConnectionState::Connected | IceConnectionState::Completed
        );
    aggregate_relay([(
        connected,
        entry.stats.as_ref().is_some_and(|stats| stats.relay),
    )])
}

/// Aggregates relay usage over peers: any connected peer on a relay pair
/// makes the room relayed.
pub(crate) fn aggregate_relay<I>(peers: I) -> bool
where
    I: IntoIterator<Item = (bool, bool)>,
{
    peers
        .into_iter()
        .any(|(connected, relay)| connected && relay)
}

/// Web parity: `polite = self_user_id > peer_id` (lexicographic comparison).
pub(crate) fn is_polite(self_user_id: &str, peer_id: &str) -> bool {
    self_user_id > peer_id
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RemoteOfferAction {
    Accept,
    Ignore,
    RollbackAndAccept,
}

fn remote_offer_action(
    polite: bool,
    making_offer: bool,
    signaling_state: SignalingState,
) -> RemoteOfferAction {
    let conflict = making_offer || signaling_state != SignalingState::Stable;
    if !conflict {
        return RemoteOfferAction::Accept;
    }
    if !polite {
        return RemoteOfferAction::Ignore;
    }
    if making_offer || signaling_state == SignalingState::HaveLocalOffer {
        RemoteOfferAction::RollbackAndAccept
    } else {
        RemoteOfferAction::Accept
    }
}

fn should_restart_ice(
    previous: IceConnectionState,
    next: IceConnectionState,
    pending: bool,
) -> bool {
    next == IceConnectionState::Failed && previous != IceConnectionState::Failed && !pending
}

fn push_pending_candidate(
    queue: &mut VecDeque<MediaIceCandidateInit>,
    candidate: MediaIceCandidateInit,
) {
    if queue.len() >= MAX_PENDING_CANDIDATES {
        queue.pop_front();
    }
    queue.push_back(candidate);
}

fn candidate_from_protocol(candidate: ProtocolIceCandidateInit) -> MediaIceCandidateInit {
    let sdp_mid = candidate
        .sdp_mid
        .map(|mid| mid.trim().to_string())
        .filter(|mid| !mid.is_empty())
        .or_else(|| Some("0".to_string()));
    MediaIceCandidateInit {
        candidate: candidate.candidate,
        sdp_mid,
        sdp_mline_index: candidate
            .sdp_m_line_index
            .and_then(|index| u16::try_from(index).ok()),
        username_fragment: candidate.username_fragment,
    }
}

fn candidate_to_protocol(candidate: MediaIceCandidateInit) -> ProtocolIceCandidateInit {
    ProtocolIceCandidateInit {
        candidate: candidate.candidate,
        sdp_mid: candidate.sdp_mid,
        sdp_m_line_index: candidate.sdp_mline_index.map(u32::from),
        username_fragment: candidate.username_fragment,
    }
}

fn sample_duration(frame: &EncodedVideoFrame) -> Duration {
    let timestamp = frame.timestamp;
    if timestamp.time_base_num > 0 && timestamp.time_base_den > 0 {
        let nanos = u64::from(timestamp.time_base_num).saturating_mul(1_000_000_000)
            / u64::from(timestamp.time_base_den);
        if nanos > 0 {
            return Duration::from_nanos(nanos);
        }
    }
    Duration::from_millis(33)
}

fn frame_fps(frame: &VideoFrame) -> u32 {
    let timestamp = frame.timestamp;
    if timestamp.time_base_num > 0
        && timestamp.time_base_den >= timestamp.time_base_num
        && timestamp.time_base_den % timestamp.time_base_num == 0
    {
        let fps = timestamp.time_base_den / timestamp.time_base_num;
        if (1..=60).contains(&fps) {
            return fps;
        }
    }
    30
}

/// Estimates the input frame rate from consecutive camera timestamps using an
/// exponential moving average. Camera frames carry microsecond timestamps
/// instead of a `1/fps` time base, so the worker updates the encoder rate
/// control once real frame pacing is observed.
fn update_fps_estimate(
    last_micros: &mut Option<u64>,
    average_delta_micros: &mut Option<f64>,
    frame: &VideoFrame,
) -> Option<u32> {
    let current_micros = frame.timestamp.as_micros()?;
    let previous_micros = last_micros.replace(current_micros);
    let delta = current_micros.checked_sub(previous_micros?)?;
    if !(5_000..=500_000).contains(&delta) {
        return None;
    }
    let delta = delta as f64;
    let average = match *average_delta_micros {
        Some(previous) => previous * 0.8 + delta * 0.2,
        None => delta,
    };
    *average_delta_micros = Some(average);
    Some(((1_000_000.0 / average).round() as u32).clamp(1, 60))
}

/// Selects a conservative bitrate target based on the frame's short side,
/// capped by the configured maximum (720p -> 1.5 Mbps, 480p -> 800 kbps).
pub(crate) fn bitrate_for_format(width: u32, height: u32, max_bitrate_bps: u32) -> u32 {
    let short_side = width.min(height);
    let target = if short_side >= 720 {
        1_500_000
    } else if short_side >= 480 {
        800_000
    } else {
        500_000
    };
    target.min(max_bitrate_bps.max(1))
}

fn spawn_encoder_worker(
    raw_rx: std::sync::mpsc::Receiver<VideoFrame>,
    out: mpsc::Sender<EncoderOutput>,
    max_bitrate_bps: u32,
    keyframe_request: Arc<AtomicBool>,
    video_bitrate_limit: Arc<AtomicU32>,
    video_resolution_limit: Arc<AtomicU32>,
    video_paused: Arc<AtomicBool>,
) {
    let _ = std::thread::Builder::new()
        .name("gollum-vp8-encoder".to_string())
        .spawn(move || {
            let mut encoder: Option<Vp8Encoder> = None;
            let mut base_bitrate = max_bitrate_bps.max(1);
            let mut active_bitrate = 0_u32;
            let mut was_paused = false;
            let mut last_micros: Option<u64> = None;
            let mut average_delta_micros: Option<f64> = None;
            while let Ok(raw_frame) = raw_rx.recv() {
                let paused = video_paused.load(Ordering::Relaxed);
                if paused {
                    was_paused = true;
                    continue;
                }
                let resolution_limit = video_resolution_limit.load(Ordering::Relaxed).max(1);
                let frame = scale_frame_to_short_side(&raw_frame, resolution_limit);
                let resolution_changed = encoder.as_ref().is_some_and(|active| {
                    active.width() != frame.width || active.height() != frame.height
                });
                if encoder.is_none() || resolution_changed {
                    base_bitrate = bitrate_for_format(frame.width, frame.height, max_bitrate_bps);
                    let limit = video_bitrate_limit.load(Ordering::Relaxed).max(1);
                    active_bitrate = base_bitrate.min(limit);
                    let config = VideoEncodingConfig {
                        codec: VideoCodec::Vp8,
                        width: frame.width,
                        height: frame.height,
                        fps: frame_fps(&frame),
                        bitrate_bps: active_bitrate,
                    };
                    match Vp8Encoder::new(config) {
                        Ok(active) => {
                            encoder = Some(active);
                            was_paused = false;
                        }
                        Err(error) => {
                            let _ = out.blocking_send(EncoderOutput::Error(error));
                            return;
                        }
                    }
                }
                let Some(active) = encoder.as_mut() else {
                    continue;
                };
                let limit = video_bitrate_limit.load(Ordering::Relaxed).max(1);
                let desired_bitrate = base_bitrate.min(limit);
                if desired_bitrate != active_bitrate {
                    active_bitrate = desired_bitrate;
                    if let Err(error) = active.set_bitrate(desired_bitrate) {
                        let _ = out.blocking_send(EncoderOutput::Error(error));
                        return;
                    }
                    active.request_keyframe();
                }
                if was_paused {
                    was_paused = false;
                    active.request_keyframe();
                }
                if let Some(fps) =
                    update_fps_estimate(&mut last_micros, &mut average_delta_micros, &frame)
                    && fps.abs_diff(active.fps()) >= 2
                    && let Err(error) = active.set_fps(fps)
                {
                    let _ = out.blocking_send(EncoderOutput::Error(error));
                    return;
                }
                if keyframe_request.swap(false, Ordering::Relaxed) {
                    active.request_keyframe();
                }
                match active.encode(&frame) {
                    Ok(Some(encoded)) => {
                        if out
                            .blocking_send(EncoderOutput::Frame(encoded))
                            .is_err()
                        {
                            return;
                        }
                    }
                    Ok(None) => {}
                    Err(error) => {
                        let _ = out.blocking_send(EncoderOutput::Error(error));
                        return;
                    }
                }
            }
        });
}

fn spawn_audio_encoder_worker(
    raw_rx: std::sync::mpsc::Receiver<AudioFrame>,
    out: mpsc::Sender<AudioEncoderOutput>,
    bitrate_bps: u32,
    muted: Arc<AtomicBool>,
) {
    let _ = std::thread::Builder::new()
        .name("gollum-opus-encoder".to_string())
        .spawn(move || {
            let mut encoder = match OpusAudioEncoder::new(bitrate_bps) {
                Ok(encoder) => encoder,
                Err(error) => {
                    let _ = out.blocking_send(AudioEncoderOutput::Error(error));
                    return;
                }
            };
            while let Ok(frame) = raw_rx.recv() {
                let frame = if muted.load(Ordering::Relaxed) {
                    AudioFrame::stereo_48k(vec![0.0; frame.data.len()])
                } else {
                    frame
                };
                match encoder.encode(&frame) {
                    Ok(encoded) => {
                        if out
                            .blocking_send(AudioEncoderOutput::Frame(encoded))
                            .is_err()
                        {
                            return;
                        }
                    }
                    Err(error) => {
                        if out
                            .blocking_send(AudioEncoderOutput::Error(error))
                            .is_err()
                        {
                            return;
                        }
                    }
                }
            }
        });
}

async fn remote_audio_mixer_loop(
    mut commands: mpsc::UnboundedReceiver<AudioMixerCommand>,
    output: mpsc::UnboundedSender<AudioFrame>,
) {
    let mut mixer = RemoteAudioMixer::new();
    let mut ticker = tokio::time::interval(AUDIO_FRAME_DURATION);
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    // The first interval tick is immediate; start the 20 ms clock after it.
    ticker.tick().await;
    loop {
        tokio::select! {
            biased;
            command = commands.recv() => match command {
                Some(AudioMixerCommand::Packet { user_id, packet }) => {
                    mixer.push_packet(&user_id, packet, Instant::now());
                }
                Some(AudioMixerCommand::RemovePeer(user_id)) => mixer.remove_peer(&user_id),
                Some(AudioMixerCommand::Clear) => mixer.clear(),
                Some(AudioMixerCommand::Shutdown) | None => break,
            },
            _ = ticker.tick() => {
                if let Some(frame) = mixer.tick(Instant::now())
                    && output.send(frame).is_err()
                {
                    break;
                }
            }
        }
    }
}

fn unix_now_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs() as i64)
        .unwrap_or(0)
}

fn turn_refresh_delay(expires_at: i64, now_unix: i64) -> Option<Duration> {
    let refresh_at = expires_at.checked_sub(TURN_REFRESH_MARGIN.as_secs() as i64)?;
    if refresh_at <= now_unix {
        return None;
    }
    Some(Duration::from_secs((refresh_at - now_unix) as u64))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct QualityDecision {
    resolution_limit: u32,
    bitrate_limit_bps: u32,
}

/// Applies forced 480p/720p and adaptive 720p–480p quality policies. Forced
/// policies take precedence and reset adaptive counters; adaptive downgrades
/// after consecutive low-bandwidth polls and upgrades after consecutive
/// healthy polls.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct VideoQualityController {
    max_bitrate_bps: u32,
    downgraded: bool,
    low_polls: u8,
    high_polls: u8,
}

impl VideoQualityController {
    fn new(max_bitrate_bps: u32) -> Self {
        Self {
            max_bitrate_bps: max_bitrate_bps.max(1),
            downgraded: false,
            low_polls: 0,
            high_polls: 0,
        }
    }

    fn update(
        &mut self,
        policy: Option<&QualityPolicy>,
        bandwidth_low: bool,
        bandwidth_high: bool,
    ) -> QualityDecision {
        let resolution = match policy {
            Some(policy) if policy.mode == QualityMode::Forced => {
                self.downgraded = false;
                self.low_polls = 0;
                self.high_polls = 0;
                policy.max_resolution
            }
            Some(policy) if policy.mode == QualityMode::Adaptive => {
                if policy.max_resolution == QualityResolution::P480 {
                    self.downgraded = true;
                    self.low_polls = 0;
                    self.high_polls = 0;
                    QualityResolution::P480
                } else {
                    if bandwidth_low {
                        self.low_polls = self.low_polls.saturating_add(1);
                        self.high_polls = 0;
                        if self.low_polls >= ADAPTIVE_DOWNGRADE_POLLS {
                            self.downgraded = true;
                        }
                    } else if bandwidth_high {
                        self.low_polls = 0;
                        self.high_polls = self.high_polls.saturating_add(1);
                        if self.downgraded && self.high_polls >= ADAPTIVE_UPGRADE_POLLS {
                            self.downgraded = false;
                        }
                    } else {
                        self.low_polls = 0;
                        self.high_polls = 0;
                    }
                    if self.downgraded {
                        QualityResolution::P480
                    } else {
                        QualityResolution::P720
                    }
                }
            }
            _ => {
                self.downgraded = false;
                self.low_polls = 0;
                self.high_polls = 0;
                QualityResolution::P720
            }
        };
        self.decision_for(resolution)
    }

    fn decision_for(&self, resolution: QualityResolution) -> QualityDecision {
        let (resolution_limit, target_bitrate) = match resolution {
            QualityResolution::P480 => (QUALITY_RESOLUTION_480P, QUALITY_BITRATE_480P_BPS),
            QualityResolution::P720 => (QUALITY_RESOLUTION_720P, QUALITY_BITRATE_720P_BPS),
        };
        QualityDecision {
            resolution_limit,
            bitrate_limit_bps: target_bitrate.min(self.max_bitrate_bps),
        }
    }
}

fn peer_is_congested(stats: &PeerStats) -> bool {
    if stats.remote_fraction_lost > CONGESTION_LOSS_THRESHOLD
        || stats.remote_round_trip_time > CONGESTION_RTT_THRESHOLD_SECS
    {
        return true;
    }
    stats.selected_pair.as_ref().is_some_and(|pair| {
        pair.available_outgoing_bitrate > 0.0
            && pair.available_outgoing_bitrate < CONGESTION_MIN_AVAILABLE_BITRATE_BPS
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct PriorityDecision {
    bitrate_limit_bps: u32,
    pause_video: bool,
    degraded: bool,
}

/// Audio-first bandwidth policy: when local audio is active and the peer
/// reports congestion, video is first capped to a low floor and then paused
/// entirely, while the audio stream keeps its fixed low-bitrate path. Video is
/// restored only after several healthy polls in a row.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct AudioPriorityPolicy {
    max_video_bitrate_bps: u32,
    degraded: bool,
    paused: bool,
    congested_polls: u8,
    healthy_polls: u8,
}

impl AudioPriorityPolicy {
    fn new(max_video_bitrate_bps: u32) -> Self {
        Self {
            max_video_bitrate_bps: max_video_bitrate_bps.max(1),
            degraded: false,
            paused: false,
            congested_polls: 0,
            healthy_polls: 0,
        }
    }

    fn update(&mut self, audio_active: bool, congested: bool) -> PriorityDecision {
        if !audio_active {
            self.degraded = false;
            self.paused = false;
            self.congested_polls = 0;
            self.healthy_polls = 0;
            return PriorityDecision {
                bitrate_limit_bps: self.max_video_bitrate_bps,
                pause_video: false,
                degraded: false,
            };
        }
        if congested {
            self.congested_polls = self.congested_polls.saturating_add(1);
            self.healthy_polls = 0;
            if self.congested_polls >= VIDEO_DEGRADE_POLLS {
                self.degraded = true;
            }
            if self.congested_polls >= VIDEO_PAUSE_POLLS {
                self.paused = true;
            }
        } else {
            self.congested_polls = 0;
            self.healthy_polls = self.healthy_polls.saturating_add(1);
            if self.degraded && self.healthy_polls >= VIDEO_RECOVER_POLLS {
                self.degraded = false;
                self.paused = false;
            }
        }
        let bitrate_limit_bps = if self.degraded {
            AUDIO_PRIORITY_VIDEO_FLOOR_BPS.min(self.max_video_bitrate_bps)
        } else {
            self.max_video_bitrate_bps
        };
        PriorityDecision {
            bitrate_limit_bps,
            pause_video: self.paused,
            degraded: self.degraded,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn polite_rule_matches_web_lexical_order() {
        assert!(is_polite("user_b", "user_a"));
        assert!(!is_polite("user_a", "user_b"));
        assert!(!is_polite("user_a", "user_a"));
    }

    #[test]
    fn glare_action_matches_web_rules() {
        use RemoteOfferAction::*;
        assert_eq!(
            remote_offer_action(false, false, SignalingState::Stable),
            Accept
        );
        assert_eq!(
            remote_offer_action(false, true, SignalingState::HaveLocalOffer),
            Ignore
        );
        assert_eq!(
            remote_offer_action(true, true, SignalingState::HaveLocalOffer),
            RollbackAndAccept
        );
        assert_eq!(
            remote_offer_action(true, false, SignalingState::Stable),
            Accept
        );
    }

    #[test]
    fn pending_candidate_queue_keeps_latest_entries() {
        let mut queue = VecDeque::new();
        for index in 0..(MAX_PENDING_CANDIDATES as u32 + 5) {
            push_pending_candidate(
                &mut queue,
                MediaIceCandidateInit {
                    candidate: format!("candidate:{index}"),
                    sdp_mid: Some("0".to_string()),
                    sdp_mline_index: Some(0),
                    username_fragment: None,
                },
            );
        }
        assert_eq!(queue.len(), MAX_PENDING_CANDIDATES);
        assert_eq!(
            queue.front().map(|candidate| candidate.candidate.as_str()),
            Some("candidate:5")
        );
        assert_eq!(
            queue.back().map(|candidate| candidate.candidate.as_str()),
            Some(format!("candidate:{}", MAX_PENDING_CANDIDATES + 4).as_str())
        );
    }

    #[test]
    fn relay_aggregation_requires_connected_relay_peer() {
        assert!(!aggregate_relay(Vec::new()));
        assert!(!aggregate_relay([(true, false), (false, true)]));
        assert!(!aggregate_relay([(true, false), (true, false)]));
        assert!(aggregate_relay([(true, false), (true, true)]));
    }

    #[test]
    fn ice_restart_only_triggers_on_failure_transition() {
        assert!(should_restart_ice(
            IceConnectionState::Checking,
            IceConnectionState::Failed,
            false
        ));
        assert!(!should_restart_ice(
            IceConnectionState::Failed,
            IceConnectionState::Failed,
            true
        ));
        assert!(!should_restart_ice(
            IceConnectionState::Connected,
            IceConnectionState::Completed,
            false
        ));
    }

    #[test]
    fn bitrate_respects_resolution_and_cap() {
        assert_eq!(bitrate_for_format(1280, 720, DEFAULT_VIDEO_BITRATE_BPS), 1_500_000);
        assert_eq!(bitrate_for_format(640, 480, DEFAULT_VIDEO_BITRATE_BPS), 800_000);
        assert_eq!(bitrate_for_format(64, 64, DEFAULT_VIDEO_BITRATE_BPS), 500_000);
        assert_eq!(bitrate_for_format(1280, 720, 300_000), 300_000);
    }

    #[test]
    fn candidate_conversion_round_trips_sdp_fields() {
        let protocol = ProtocolIceCandidateInit {
            candidate: "candidate:1 1 udp 1 127.0.0.1 5000 typ host".to_string(),
            sdp_mid: Some(String::new()),
            sdp_m_line_index: Some(0),
            username_fragment: Some("abcd".to_string()),
        };
        let media = candidate_from_protocol(protocol);
        assert_eq!(media.sdp_mid.as_deref(), Some("0"));
        assert_eq!(media.sdp_mline_index, Some(0));
        let back = candidate_to_protocol(media);
        assert_eq!(back.sdp_mid.as_deref(), Some("0"));
        assert_eq!(back.sdp_m_line_index, Some(0));
    }

    #[test]
    fn sample_duration_uses_timestamp_time_base() {
        let frame = EncodedVideoFrame {
            data: Arc::from(vec![0_u8; 8]),
            codec: VideoCodec::Vp8,
            timestamp: gollum_media::core::MediaTimestamp::new(0, 1, 30),
            keyframe: true,
        };
        assert_eq!(sample_duration(&frame), Duration::from_nanos(33_333_333));
    }

    #[test]
    fn fps_detection_uses_frame_time_bases_and_microsecond_deltas() {
        let frame = |timestamp| VideoFrame {
            data: Arc::from(vec![0_u8; 4]),
            width: 1,
            height: 1,
            format: gollum_media::core::PixelFormat::Bgra32,
            timestamp,
        };

        let frame_based = frame(gollum_media::core::MediaTimestamp::new(0, 1, 24));
        assert_eq!(frame_fps(&frame_based), 24);

        let micro_at = |micros| {
            frame(gollum_media::core::MediaTimestamp::new(
                micros,
                1,
                1_000_000,
            ))
        };
        assert_eq!(frame_fps(&micro_at(0)), 30);

        let mut last = None;
        let mut average = None;
        assert_eq!(update_fps_estimate(&mut last, &mut average, &micro_at(0)), None);
        assert_eq!(
            update_fps_estimate(&mut last, &mut average, &micro_at(41_667)),
            Some(24)
        );
        assert_eq!(
            update_fps_estimate(&mut last, &mut average, &micro_at(83_334)),
            Some(24)
        );
    }

    #[test]
    fn audio_priority_protects_audio_by_degrading_then_pausing_video() {
        let mut policy = AudioPriorityPolicy::new(DEFAULT_VIDEO_BITRATE_BPS);

        let first = policy.update(true, true);
        assert!(first.degraded);
        assert!(!first.pause_video);
        assert_eq!(first.bitrate_limit_bps, AUDIO_PRIORITY_VIDEO_FLOOR_BPS);

        let second = policy.update(true, true);
        assert!(second.degraded);
        assert!(second.pause_video);
        assert_eq!(second.bitrate_limit_bps, AUDIO_PRIORITY_VIDEO_FLOOR_BPS);
    }

    #[test]
    fn audio_priority_does_not_degrade_video_without_audio() {
        let mut policy = AudioPriorityPolicy::new(DEFAULT_VIDEO_BITRATE_BPS);
        for _ in 0..5 {
            let decision = policy.update(false, true);
            assert!(!decision.degraded);
            assert!(!decision.pause_video);
            assert_eq!(decision.bitrate_limit_bps, DEFAULT_VIDEO_BITRATE_BPS);
        }
    }

    #[test]
    fn audio_priority_restores_video_after_consecutive_healthy_polls() {
        let mut policy = AudioPriorityPolicy::new(DEFAULT_VIDEO_BITRATE_BPS);
        policy.update(true, true);
        policy.update(true, true);
        assert!(policy.update(true, false).pause_video);
        assert!(policy.update(true, false).degraded);
        let restored = policy.update(true, false);
        assert!(!restored.degraded);
        assert!(!restored.pause_video);
        assert_eq!(restored.bitrate_limit_bps, DEFAULT_VIDEO_BITRATE_BPS);
    }

    #[test]
    fn congestion_detection_uses_loss_rtt_and_available_bitrate() {
        let mut stats = PeerStats::default();
        assert!(!peer_is_congested(&stats));
        stats.remote_fraction_lost = CONGESTION_LOSS_THRESHOLD + 0.01;
        assert!(peer_is_congested(&stats));
        stats.remote_fraction_lost = 0.0;
        stats.remote_round_trip_time = CONGESTION_RTT_THRESHOLD_SECS + 0.1;
        assert!(peer_is_congested(&stats));
        stats.remote_round_trip_time = 0.0;
        stats.selected_pair = Some(gollum_media::webrtc::CandidatePairStats {
            available_outgoing_bitrate: CONGESTION_MIN_AVAILABLE_BITRATE_BPS - 1.0,
            ..Default::default()
        });
        assert!(peer_is_congested(&stats));
        stats.selected_pair.as_mut().expect("pair").available_outgoing_bitrate =
            CONGESTION_MIN_AVAILABLE_BITRATE_BPS + 1.0;
        assert!(!peer_is_congested(&stats));
    }

    fn quality_policy(mode: QualityMode, max_resolution: QualityResolution) -> QualityPolicy {
        QualityPolicy {
            mode,
            max_resolution,
            reason: gollum_room_protocol::QualityPolicyReason::Default,
            relay_count: 0,
            max_participants: 4,
        }
    }

    #[test]
    fn quality_policy_forces_and_adapts_resolution() {
        let mut controller = VideoQualityController::new(DEFAULT_VIDEO_BITRATE_BPS);
        let forced_480 = quality_policy(QualityMode::Forced, QualityResolution::P480);
        let decision = controller.update(Some(&forced_480), false, false);
        assert_eq!(decision.resolution_limit, QUALITY_RESOLUTION_480P);
        assert_eq!(decision.bitrate_limit_bps, QUALITY_BITRATE_480P_BPS);

        let staged = quality_policy(QualityMode::Forced, QualityResolution::P720);
        let decision = controller.update(Some(&staged), false, false);
        assert_eq!(decision.resolution_limit, QUALITY_RESOLUTION_720P);
        assert_eq!(decision.bitrate_limit_bps, QUALITY_BITRATE_720P_BPS);

        let adaptive = quality_policy(QualityMode::Adaptive, QualityResolution::P720);
        assert_eq!(
            controller.update(Some(&adaptive), true, false).resolution_limit,
            QUALITY_RESOLUTION_720P
        );
        let downgraded = controller.update(Some(&adaptive), true, false);
        assert_eq!(downgraded.resolution_limit, QUALITY_RESOLUTION_480P);
        assert_eq!(downgraded.bitrate_limit_bps, QUALITY_BITRATE_480P_BPS);

        assert_eq!(
            controller.update(Some(&adaptive), false, true).resolution_limit,
            QUALITY_RESOLUTION_480P
        );
        assert_eq!(
            controller.update(Some(&adaptive), false, true).resolution_limit,
            QUALITY_RESOLUTION_480P
        );
        let restored = controller.update(Some(&adaptive), false, true);
        assert_eq!(restored.resolution_limit, QUALITY_RESOLUTION_720P);
        assert_eq!(restored.bitrate_limit_bps, QUALITY_BITRATE_720P_BPS);

        let reset = controller.update(None, false, false);
        assert_eq!(reset.resolution_limit, QUALITY_RESOLUTION_720P);
    }

    #[test]
    fn adaptive_quality_policy_never_exceeds_its_max_resolution() {
        let mut controller = VideoQualityController::new(DEFAULT_VIDEO_BITRATE_BPS);
        let adaptive_480 = quality_policy(QualityMode::Adaptive, QualityResolution::P480);
        for _ in 0..ADAPTIVE_UPGRADE_POLLS + 1 {
            let decision = controller.update(Some(&adaptive_480), false, true);
            assert_eq!(decision.resolution_limit, QUALITY_RESOLUTION_480P);
            assert_eq!(decision.bitrate_limit_bps, QUALITY_BITRATE_480P_BPS);
        }
    }

    #[test]
    fn quality_policy_respects_configured_max_bitrate() {
        let mut controller = VideoQualityController::new(300_000);
        let forced_720 = quality_policy(QualityMode::Forced, QualityResolution::P720);
        let decision = controller.update(Some(&forced_720), false, false);
        assert_eq!(decision.resolution_limit, QUALITY_RESOLUTION_720P);
        assert_eq!(decision.bitrate_limit_bps, 300_000);
    }

    #[test]
    fn turn_refresh_delay_schedules_before_expiry() {
        assert_eq!(
            turn_refresh_delay(1_000, 100),
            Some(Duration::from_secs(600))
        );
        assert_eq!(turn_refresh_delay(1_000, 700), None);
        assert_eq!(turn_refresh_delay(1_000, 701), None);
    }
}
