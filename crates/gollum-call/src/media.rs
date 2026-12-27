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
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use gollum_auth::auth::SessionCookie;
use gollum_media::codec::Vp8Encoder;
use gollum_media::core::{
    EncodedVideoFrame, MediaError, VideoCodec, VideoEncodingConfig, VideoFrame,
};
use gollum_media::webrtc::{
    IceCandidateInit as MediaIceCandidateInit, IceConnectionState, IceServerConfig, MediaKind,
    PeerConnectionState, PeerStats, SignalingState, WebRtcConfig, WebRtcEvent, WebRtcPeer,
};
use gollum_room_protocol::{IceCandidateInit as ProtocolIceCandidateInit, SignalData};
use tokio::sync::{mpsc, watch};
use tokio::task::JoinHandle;

use crate::error::RoomError;
use crate::http::RoomHttpClient;
use crate::model::{ConnectionState, RoomEvent, RoomSnapshot};
use crate::session::{RoomSession, RoomSessionConfig};

/// Default STUN server used when TURN credentials are unavailable.
pub const DEFAULT_STUN_URLS: &[&str] = &["stun:stun.l.google.com:19302"];

/// Maximum number of remote ICE candidates buffered per peer before the
/// remote description is applied (keeps the most recent candidates).
pub const MAX_PENDING_CANDIDATES: usize = 50;

/// Default interval between peer statistics polls and `relay-state` updates.
pub const DEFAULT_STATS_INTERVAL: Duration = Duration::from_secs(5);

/// Default maximum VP8 video bitrate (720p target).
pub const DEFAULT_VIDEO_BITRATE_BPS: u32 = 1_500_000;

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
    pub local_udp_addrs: Vec<String>,
    /// When `Some`, these ICE servers are used verbatim and `/api/turn-credentials`
    /// is not requested. Tests use `Some(Vec::new())` with loopback sockets.
    pub ice_servers_override: Option<Vec<IceServerConfig>>,
    pub stats_interval: Duration,
    pub video_bitrate_bps: u32,
}

impl CallMediaConfig {
    pub fn new(room: RoomSessionConfig) -> Self {
        Self {
            room,
            relay_only: false,
            local_video: false,
            local_udp_addrs: vec!["0.0.0.0:0".to_string()],
            ice_servers_override: None,
            stats_interval: DEFAULT_STATS_INTERVAL,
            video_bitrate_bps: DEFAULT_VIDEO_BITRATE_BPS,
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
    SetLocalVideo(bool),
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

/// CallRoom session with WebRTC media transport.
pub struct CallMediaSession {
    commands: mpsc::UnboundedSender<CallCommand>,
    events: mpsc::UnboundedReceiver<CallEvent>,
    state: watch::Receiver<CallSnapshot>,
    frame_sink: Option<VideoFrameSink>,
    remote_videos: watch::Receiver<BTreeMap<String, Arc<VideoFrame>>>,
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
        let (remote_videos_tx, remote_videos_rx) =
            watch::channel::<BTreeMap<String, Arc<VideoFrame>>>(BTreeMap::new());
        let (remote_video_event_tx, remote_video_event_rx) = mpsc::unbounded_channel();
        let keyframe_request = Arc::new(AtomicBool::new(false));
        let (raw_tx, raw_rx) = std::sync::mpsc::sync_channel::<VideoFrame>(1);
        let bitrate_bps = config.video_bitrate_bps;
        spawn_encoder_worker(
            raw_rx,
            encoded_tx,
            bitrate_bps,
            Arc::clone(&keyframe_request),
        );
        let frame_sink = Some(VideoFrameSink {
            tx: raw_tx,
            dropped: Arc::new(AtomicU64::new(0)),
        });

        let local_video = config.local_video;
        let actor = MediaActor {
            config,
            room,
            http,
            events: event_tx,
            state_tx,
            snapshot: CallSnapshot::default(),
            peers: BTreeMap::new(),
            orphan_candidates: HashMap::new(),
            ice_servers: Vec::new(),
            last_reported_relay: false,
            local_video,
            keyframe_request,
            peer_event_tx,
            remote_video_event_tx,
            remote_videos_tx,
            remote_videos: BTreeMap::new(),
        };
        let task = runtime.spawn(actor.run(
            command_rx,
            room_events,
            peer_event_rx,
            encoded_rx,
            remote_video_event_rx,
        ));

        Ok(Self {
            commands: command_tx,
            events: event_rx,
            state: state_rx,
            frame_sink,
            remote_videos: remote_videos_rx,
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

    /// Enables or disables sending local video for the active call. Enabling
    /// adds a local VP8 track to existing peers and renegotiates them when
    /// needed.
    pub fn set_local_video(&self, enabled: bool) -> Result<(), RoomError> {
        self.commands
            .send(CallCommand::SetLocalVideo(enabled))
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
    signaling_state: SignalingState,
    connection_state: PeerConnectionState,
    ice_connection_state: IceConnectionState,
    making_offer: bool,
    remote_description_set: bool,
    pending_candidates: VecDeque<MediaIceCandidateInit>,
    local_video: bool,
    ice_restart_pending: bool,
    renegotiate_pending: bool,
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
    keyframe_request: Arc<AtomicBool>,
    peer_event_tx: mpsc::UnboundedSender<PeerWebRtcEvent>,
    remote_video_event_tx: mpsc::UnboundedSender<PeerRemoteVideoEvent>,
    remote_videos_tx: watch::Sender<BTreeMap<String, Arc<VideoFrame>>>,
    remote_videos: BTreeMap<String, Arc<VideoFrame>>,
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
        mut remote_video_events: mpsc::UnboundedReceiver<PeerRemoteVideoEvent>,
    ) {
        let interval = self
            .config
            .stats_interval
            .max(Duration::from_millis(10));
        let mut stats_interval = tokio::time::interval(interval);
        stats_interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        let mut encoded_open = true;

        loop {
            tokio::select! {
                command = commands.recv() => {
                    match command {
                        Some(CallCommand::Join { room_id, password }) => {
                            self.handle_join(room_id, password).await;
                        }
                        Some(CallCommand::Leave) => self.handle_leave_command().await,
                        Some(CallCommand::SetLocalVideo(enabled)) => {
                            self.handle_set_local_video(enabled).await;
                        }
                        Some(CallCommand::Shutdown) | None => {
                            self.cleanup_all_peers().await;
                            self.orphan_candidates.clear();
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
        self.publish_snapshot();

        self.ice_servers = self.fetch_ice_servers().await;
        if let Err(error) = self.room.join(room_id, password).await {
            self.emit(CallEvent::Room(RoomEvent::Error(error)));
        }
    }

    async fn fetch_ice_servers(&mut self) -> Vec<IceServerConfig> {
        if let Some(servers) = &self.config.ice_servers_override {
            return servers.clone();
        }
        match self.http.turn_credentials().await {
            Ok(credentials) => {
                let mut servers = default_ice_servers();
                for server in credentials.ice_servers {
                    servers.push(IceServerConfig {
                        urls: server.urls,
                        username: server.username,
                        credential: server.credential,
                    });
                }
                servers
            }
            Err(_) => {
                self.set_notice(
                    "TURN credentials are unavailable. Using default STUN servers.".to_string(),
                );
                default_ice_servers()
            }
        }
    }

    fn request_keyframe(&self) {
        self.keyframe_request.store(true, Ordering::Relaxed);
    }

    async fn send_media_state(&mut self) {
        if self.snapshot.room.connection == ConnectionState::Connected
            && let Err(error) = self.room.send_media_state(self.local_video, false).await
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
            RoomEvent::Left | RoomEvent::RoomClosed { .. } => {
                self.cleanup_all_peers().await;
                self.orphan_candidates.clear();
                self.last_reported_relay = false;
                self.snapshot.relay = false;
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
    }

    async fn remove_peer(&mut self, user_id: &str) {
        if let Some(entry) = self.peers.remove(user_id) {
            entry.forward_task.abort();
            entry.remote_video_task.abort();
            entry.peer.close().await;
            self.sync_peer_snapshots();
            self.publish_snapshot();
        }
        self.remove_remote_video(user_id);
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
        let peer = WebRtcPeer::connect(webrtc_config, event_tx).await?;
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
        let pending_candidates = self
            .orphan_candidates
            .remove(user_id)
            .unwrap_or_default();
        Ok(PeerEntry {
            peer,
            forward_task,
            remote_video_task,
            signaling_state: SignalingState::Stable,
            connection_state: PeerConnectionState::New,
            ice_connection_state: IceConnectionState::New,
            making_offer: false,
            remote_description_set: false,
            pending_candidates,
            local_video: false,
            ice_restart_pending: false,
            renegotiate_pending: false,
            stats: None,
            remote_packets_received: 0,
        })
    }

    async fn prepare_offerer_media(&self, entry: &mut PeerEntry) -> Result<(), MediaError> {
        if self.local_video {
            entry.peer.add_video_track().await?;
            entry.local_video = true;
        } else {
            entry
                .peer
                .add_recvonly_transceiver(MediaKind::Video)
                .await?;
        }
        entry.peer.add_recvonly_transceiver(MediaKind::Audio).await?;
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

        // Attach the local track after applying the remote offer so it binds to
        // the offered video transceiver.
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
        self.publish_snapshot();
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
) {
    let _ = std::thread::Builder::new()
        .name("gollum-vp8-encoder".to_string())
        .spawn(move || {
            let mut encoder: Option<Vp8Encoder> = None;
            let mut last_micros: Option<u64> = None;
            let mut average_delta_micros: Option<f64> = None;
            while let Ok(frame) = raw_rx.recv() {
                if encoder.is_none() {
                    let config = VideoEncodingConfig {
                        codec: VideoCodec::Vp8,
                        width: frame.width,
                        height: frame.height,
                        fps: frame_fps(&frame),
                        bitrate_bps: bitrate_for_format(
                            frame.width,
                            frame.height,
                            max_bitrate_bps,
                        ),
                    };
                    match Vp8Encoder::new(config) {
                        Ok(active) => encoder = Some(active),
                        Err(error) => {
                            let _ = out.blocking_send(EncoderOutput::Error(error));
                            return;
                        }
                    }
                }
                let Some(active) = encoder.as_mut() else {
                    continue;
                };
                if let Some(fps) =
                    update_fps_estimate(&mut last_micros, &mut average_delta_micros, &frame)
                    && fps.abs_diff(active.fps()) >= 2
                    && let Err(error) = active.set_fps(fps)
                {
                    let _ = out.blocking_send(EncoderOutput::Error(error));
                    return;
                }
                if frame.width != active.width() || frame.height != active.height() {
                    continue;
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
}
