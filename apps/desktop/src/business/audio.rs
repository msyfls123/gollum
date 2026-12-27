//! GPUI binding for microphone capture and remote audio playback.
//!
//! The application-wide `AudioService` owns the single active microphone
//! capture session and the call audio output stream (per ADR-007). Capture and
//! playback run on dedicated OS threads inside `gollum-media`; this entity only
//! schedules UI updates, broadcasts 20 ms microphone frames to the active call,
//! and tracks microphone/remote levels for the Calls view.

use std::time::{Duration, Instant};

use gpui::{AppContext as _, Context, Task};

use gollum_media::audio::{AudioCaptureConfig, AudioCaptureSession, AudioError, AudioPlayback};
pub use gollum_media::audio::AudioFrame;

const FRAME_CHANNEL_CAPACITY: usize = 64;
const LEVEL_NOTIFY_INTERVAL: Duration = Duration::from_millis(100);

/// High-level state of the local microphone capture session.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MicrophoneState {
    Idle,
    Starting,
    Running,
    Stopped,
    Failed,
}

/// Application-wide audio service shared by all windows.
pub struct AudioService {
    state: MicrophoneState,
    muted: bool,
    error: Option<AudioError>,
    volume: f32,
    remote_volume: f32,
    capture: Option<AudioCaptureSession>,
    frames_tx: tokio::sync::broadcast::Sender<AudioFrame>,
    frames_task: Option<Task<()>>,
    playback: Option<AudioPlayback>,
    playback_error: Option<String>,
    playback_generation: u64,
    playback_starting: bool,
    generation: u64,
    last_input_notify: Option<Instant>,
    last_remote_notify: Option<Instant>,
}

impl AudioService {
    pub fn new() -> Self {
        let (frames_tx, _) = tokio::sync::broadcast::channel(FRAME_CHANNEL_CAPACITY);
        Self {
            state: MicrophoneState::Idle,
            muted: false,
            error: None,
            volume: 0.0,
            remote_volume: 0.0,
            capture: None,
            frames_tx,
            frames_task: None,
            playback: None,
            playback_error: None,
            playback_generation: 0,
            playback_starting: false,
            generation: 0,
            last_input_notify: None,
            last_remote_notify: None,
        }
    }

    /// Subscribes to raw 20 ms microphone frames for call encoding. Frames are
    /// broadcast with a generous bounded queue; audio is prioritised over
    /// video, so the call forwarder pushes them into an unbounded encoder
    /// queue immediately.
    pub fn subscribe_frames(&self) -> tokio::sync::broadcast::Receiver<AudioFrame> {
        self.frames_tx.subscribe()
    }

    pub fn state(&self) -> MicrophoneState {
        self.state
    }

    pub fn is_capture_active(&self) -> bool {
        matches!(self.state, MicrophoneState::Starting | MicrophoneState::Running)
    }

    pub fn is_muted(&self) -> bool {
        self.muted
    }

    pub fn error(&self) -> Option<&AudioError> {
        self.error.as_ref()
    }

    pub fn volume(&self) -> f32 {
        self.volume
    }

    pub fn remote_volume(&self) -> f32 {
        self.remote_volume
    }

    pub fn playback_error(&self) -> Option<&str> {
        self.playback_error.as_deref()
    }

    pub fn is_playback_active(&self) -> bool {
        self.playback.is_some()
    }

    pub fn set_muted(&mut self, muted: bool, cx: &mut Context<Self>) {
        if self.muted != muted {
            self.muted = muted;
            cx.notify();
        }
    }

    /// Starts local microphone capture.
    pub fn start_microphone(&mut self, cx: &mut Context<Self>) {
        if self.is_capture_active() {
            return;
        }
        self.generation = self.generation.wrapping_add(1);
        let generation = self.generation;
        self.frames_task = None;
        if let Some(capture) = self.capture.take() {
            stop_capture_off_thread(capture);
        }

        self.error = None;
        self.volume = 0.0;
        self.last_input_notify = None;
        self.state = MicrophoneState::Starting;
        cx.notify();

        // Opening a cpal input device can block (OS permission prompt, audio
        // stack setup), so keep it off the GPUI thread.
        let spawn_task = cx.background_spawn(async move {
            AudioCaptureSession::spawn(AudioCaptureConfig::default())
        });
        let frames_tx = self.frames_tx.clone();
        let task = cx.spawn(async move |this, cx| {
            let result = spawn_task.await;
            let started = this.update(cx, |service, cx| {
                if service.generation != generation {
                    // Dropping the result stops the newly created session
                    // through `AudioCaptureSession::drop`.
                    return None;
                }
                match result {
                    Ok((capture, frames_rx)) => {
                        service.capture = Some(capture);
                        service.error = None;
                        Some(frames_rx)
                    }
                    Err(error) => {
                        service.fail(error, cx);
                        None
                    }
                }
            });
            let Ok(Some(mut frames_rx)) = started else {
                return;
            };

            while let Some(frame) = frames_rx.recv().await {
                let level = frame.rms();
                let _ = frames_tx.send(frame);
                let updated = this.update(cx, |service, cx| {
                    if service.generation != generation {
                        return;
                    }
                    if service.state == MicrophoneState::Starting {
                        service.state = MicrophoneState::Running;
                        cx.notify();
                    }
                    let now = Instant::now();
                    if service
                        .last_input_notify
                        .is_none_or(|last| now.duration_since(last) >= LEVEL_NOTIFY_INTERVAL)
                    {
                        service.last_input_notify = Some(now);
                        service.volume = level;
                        cx.notify();
                    }
                });
                if updated.is_err() {
                    return;
                }
            }
            let _ = this.update(cx, |service, cx| {
                if service.generation == generation && service.is_capture_active() {
                    service.state = MicrophoneState::Failed;
                    service.error = Some(AudioError::Device(
                        "Microphone capture stopped unexpectedly".to_string(),
                    ));
                    service.capture = None;
                    service.volume = 0.0;
                    cx.notify();
                }
            });
        });
        self.frames_task = Some(task);
    }

    /// Stops microphone capture and releases the input device.
    pub fn stop_microphone(&mut self, cx: &mut Context<Self>) {
        self.generation = self.generation.wrapping_add(1);
        self.frames_task = None;
        if let Some(capture) = self.capture.take() {
            stop_capture_off_thread(capture);
        }
        self.error = None;
        self.volume = 0.0;
        self.last_input_notify = None;
        self.state = MicrophoneState::Stopped;
        cx.notify();
    }

    /// Opens the output device for remote call audio without blocking the UI
    /// thread. Failures are exposed through [`AudioService::playback_error`].
    pub fn start_playback(&mut self, cx: &mut Context<Self>) {
        if self.playback.is_some() || self.playback_starting {
            return;
        }
        self.playback_generation = self.playback_generation.wrapping_add(1);
        let generation = self.playback_generation;
        self.playback_starting = true;
        self.playback_error = None;
        cx.notify();

        let start_task = cx.background_spawn(async move { AudioPlayback::start() });
        let task = cx.spawn(async move |this, cx| {
            let result = start_task.await;
            let _ = this.update(cx, |service, cx| {
                if service.playback_generation != generation {
                    if let Ok(playback) = result {
                        stop_playback_off_thread(playback);
                    }
                    return;
                }
                service.playback_starting = false;
                match result {
                    Ok(playback) => {
                        service.playback = Some(playback);
                        service.playback_error = None;
                        service.remote_volume = 0.0;
                        service.last_remote_notify = None;
                    }
                    Err(error) => {
                        service.playback_error = Some(error.to_string());
                    }
                }
                cx.notify();
            });
        });
        task.detach();
    }

    /// Stops remote audio playback and releases the output device.
    pub fn stop_playback(&mut self, cx: &mut Context<Self>) {
        self.playback_generation = self.playback_generation.wrapping_add(1);
        self.playback_starting = false;
        if let Some(playback) = self.playback.take() {
            stop_playback_off_thread(playback);
        }
        self.remote_volume = 0.0;
        self.last_remote_notify = None;
        cx.notify();
    }

    /// Queues one decoded remote audio frame for playback and updates the
    /// remote level for the UI.
    pub fn push_remote_audio(&mut self, frame: AudioFrame, cx: &mut Context<Self>) {
        let level = frame.rms();
        if let Some(playback) = self.playback.as_mut() {
            playback.push_frame(&frame);
        }
        let now = Instant::now();
        if self
            .last_remote_notify
            .is_none_or(|last| now.duration_since(last) >= LEVEL_NOTIFY_INTERVAL)
        {
            self.last_remote_notify = Some(now);
            self.remote_volume = level;
            cx.notify();
        }
    }

    /// Called when the Calls view is released: microphone and playback must not
    /// outlive the view.
    pub fn release(&mut self, cx: &mut Context<Self>) {
        if matches!(self.state, MicrophoneState::Starting) || self.capture.is_some() || self.is_capture_active() {
            self.stop_microphone(cx);
        }
        if self.playback.is_some() || self.playback_starting {
            self.stop_playback(cx);
        }
    }

    fn fail(&mut self, error: AudioError, cx: &mut Context<Self>) {
        self.state = MicrophoneState::Failed;
        self.error = Some(error);
        self.volume = 0.0;
        cx.notify();
    }
}

impl Default for AudioService {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for AudioService {
    fn drop(&mut self) {
        self.frames_task = None;
        if let Some(capture) = self.capture.take() {
            stop_capture_off_thread(capture);
        }
        if let Some(playback) = self.playback.take() {
            stop_playback_off_thread(playback);
        }
    }
}

fn stop_capture_off_thread(session: AudioCaptureSession) {
    std::thread::Builder::new()
        .name("gollum-audio-stop".to_string())
        .spawn(move || session.stop())
        .ok();
}

fn stop_playback_off_thread(playback: AudioPlayback) {
    std::thread::Builder::new()
        .name("gollum-playback-stop".to_string())
        .spawn(move || playback.stop())
        .ok();
}
