//! Camera enumeration and a dedicated-thread capture session.
//!
//! The concrete Nokhwa adapter lives behind the `native-camera` feature. The
//! session loop is backend-agnostic so lifecycle, error reporting and drop
//! accounting can be tested without physical camera hardware.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::thread::{self, JoinHandle};

use thiserror::Error;
use tokio::sync::{mpsc, watch};

use crate::core::{VideoFrame, VideoFormat};
use crate::pipeline::{EncoderQueuePolicy, VideoFanout};

#[cfg(feature = "native-camera")]
mod nokhwa;

/// Number of frames the encoder input queue may buffer before drops begin.
pub const ENCODER_QUEUE_CAPACITY: usize = 3;

/// Requested capture settings for the local preview camera.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CaptureConfig {
    /// Stable device identifier previously returned by [`list_camera_devices`].
    /// `None` selects the first available device.
    pub device_id: Option<String>,
    pub width: u32,
    pub height: u32,
    pub fps: u32,
}

impl Default for CaptureConfig {
    fn default() -> Self {
        Self {
            device_id: None,
            width: 960,
            height: 720,
            fps: 24,
        }
    }
}

/// A camera device exposed to the UI.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CameraDeviceInfo {
    /// Stable identifier accepted by [`CaptureConfig::device_id`].
    pub id: String,
    pub name: String,
    pub description: String,
}

/// User-facing capture errors. Messages are English because they surface in UI.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum CaptureError {
    #[error("Camera capture is not available in this build")]
    FeatureDisabled,
    #[error("No camera was found. Connect a camera and try again.")]
    NoDevice,
    #[error("The selected camera is not available. Refresh the camera list and try again.")]
    SelectedDeviceUnavailable,
    #[error("Camera access was denied. Allow camera access in your system privacy settings and try again.")]
    PermissionDenied,
    #[error("Camera access is restricted on this device.")]
    PermissionRestricted,
    #[error("The camera is in use by another application.")]
    DeviceBusy,
    #[error("No compatible camera format was found for the requested settings.")]
    UnsupportedFormat,
    #[error("Camera capture was stopped")]
    Stopped,
    #[error("Invalid camera identifier: {0}")]
    InvalidDevice(String),
    #[error("Unable to start the camera: {0}")]
    Backend(String),
    #[error("Invalid camera frame: {0}")]
    InvalidFrame(String),
    #[error("Unable to create the camera capture thread: {0}")]
    Thread(String),
}

/// Lifecycle events emitted by a capture session.
#[derive(Debug, Clone)]
pub enum CaptureEvent {
    Started {
        device: CameraDeviceInfo,
        format: VideoFormat,
    },
    Failed(CaptureError),
    Stopped,
}

/// Snapshot of capture counters.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CaptureStatsSnapshot {
    /// Frames produced by the capture source.
    pub frames_captured: u64,
    /// Frames published to an active preview consumer.
    pub preview_updates: u64,
    /// Frames dropped because the bounded encoder queue was full or closed.
    pub encoder_dropped_frames: u64,
}

#[derive(Default)]
struct CaptureStatsInner {
    frames_captured: AtomicU64,
    preview_updates: AtomicU64,
    encoder_dropped_frames: AtomicU64,
}

impl CaptureStatsInner {
    fn snapshot(&self) -> CaptureStatsSnapshot {
        CaptureStatsSnapshot {
            frames_captured: self.frames_captured.load(Ordering::Relaxed),
            preview_updates: self.preview_updates.load(Ordering::Relaxed),
            encoder_dropped_frames: self.encoder_dropped_frames.load(Ordering::Relaxed),
        }
    }
}

/// Backend-agnostic camera frame source used by [`CaptureSession`].
///
/// A source is constructed and used entirely on the capture thread, so it does
/// not need to cross thread boundaries itself.
trait CameraSource {
    fn device(&self) -> CameraDeviceInfo;
    fn format(&self) -> VideoFormat;
    fn next_frame(&mut self) -> Result<VideoFrame, CaptureError>;
    fn stop(&mut self);
}

type SourceFactory =
    Box<dyn FnOnce(&CaptureConfig, &Arc<AtomicBool>) -> Result<Box<dyn CameraSource>, CaptureError> + Send>;

/// Consumer ends of a capture session.
pub struct CaptureReceiver {
    pub preview: watch::Receiver<Option<VideoFrame>>,
    pub events: mpsc::UnboundedReceiver<CaptureEvent>,
    /// Bounded queue of full frames for the encoder pipeline. Frames are
    /// dropped when the queue is full or this receiver is gone.
    pub encoder: mpsc::Receiver<VideoFrame>,
}

/// Handle for a running capture thread.
///
/// Stopping is explicit so the owner can move it off the UI thread; dropping
/// an unstopped session still signals the thread and joins it.
pub struct CaptureSession {
    stop: Arc<AtomicBool>,
    join: Option<JoinHandle<()>>,
    stats: Arc<CaptureStatsInner>,
}

impl CaptureSession {
    /// Spawns the native camera capture thread.
    pub fn spawn(config: CaptureConfig) -> Result<(Self, CaptureReceiver), CaptureError> {
        Self::spawn_with_factory(config, Box::new(create_source))
    }

    fn spawn_with_factory(
        config: CaptureConfig,
        factory: SourceFactory,
    ) -> Result<(Self, CaptureReceiver), CaptureError> {
        let stop = Arc::new(AtomicBool::new(false));
        let stats = Arc::new(CaptureStatsInner::default());
        let (fanout, consumers) = VideoFanout::new(ENCODER_QUEUE_CAPACITY);
        let (events_tx, events_rx) = mpsc::unbounded_channel();

        let thread_stop = Arc::clone(&stop);
        let thread_stats = Arc::clone(&stats);
        let join = thread::Builder::new()
            .name("gollum-camera".to_string())
            .spawn(move || {
                run_capture(
                    config,
                    factory,
                    thread_stop,
                    fanout,
                    events_tx,
                    thread_stats,
                );
            })
            .map_err(|error| CaptureError::Thread(error.to_string()))?;

        Ok((
            Self {
                stop,
                join: Some(join),
                stats,
            },
            CaptureReceiver {
                preview: consumers.preview_rx,
                events: events_rx,
                encoder: consumers.encoder_rx,
            },
        ))
    }

    /// Returns the latest counters for this session.
    pub fn stats(&self) -> CaptureStatsSnapshot {
        self.stats.snapshot()
    }

    /// Signals the capture thread to stop and waits for it to release the device.
    pub fn stop(mut self) {
        self.stop_and_join();
    }

    fn stop_and_join(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(join) = self.join.take() {
            let _ = join.join();
        }
    }
}

impl Drop for CaptureSession {
    fn drop(&mut self) {
        self.stop_and_join();
    }
}

fn run_capture(
    config: CaptureConfig,
    factory: SourceFactory,
    stop: Arc<AtomicBool>,
    fanout: VideoFanout,
    events: mpsc::UnboundedSender<CaptureEvent>,
    stats: Arc<CaptureStatsInner>,
) {
    let mut source = match factory(&config, &stop) {
        Ok(source) => source,
        Err(error) => {
            let _ = events.send(CaptureEvent::Failed(error));
            let _ = events.send(CaptureEvent::Stopped);
            return;
        }
    };

    let started = CaptureEvent::Started {
        device: source.device(),
        format: source.format(),
    };
    if events.send(started).is_err() {
        source.stop();
        return;
    }

    while !stop.load(Ordering::Relaxed) && !events.is_closed() {
        match source.next_frame() {
            Ok(frame) => {
                if let Err(error) = frame.validate() {
                    let _ = events.send(CaptureEvent::Failed(CaptureError::InvalidFrame(
                        error.to_string(),
                    )));
                    break;
                }

                stats.frames_captured.fetch_add(1, Ordering::Relaxed);
                let report = fanout.publish(frame, EncoderQueuePolicy::DropIncoming);
                if report.preview_updated {
                    stats.preview_updates.fetch_add(1, Ordering::Relaxed);
                }
                if !report.encoder_enqueued {
                    stats
                        .encoder_dropped_frames
                        .fetch_add(1, Ordering::Relaxed);
                }
            }
            Err(CaptureError::Stopped) => break,
            Err(error) => {
                let _ = events.send(CaptureEvent::Failed(error));
                break;
            }
        }
    }

    source.stop();
    drop(source);
    let _ = events.send(CaptureEvent::Stopped);
}

/// Lists available cameras by enumerating the native backend.
pub fn list_camera_devices() -> Result<Vec<CameraDeviceInfo>, CaptureError> {
    #[cfg(feature = "native-camera")]
    {
        nokhwa::list_devices()
    }
    #[cfg(not(feature = "native-camera"))]
    {
        Err(CaptureError::FeatureDisabled)
    }
}

fn create_source(
    config: &CaptureConfig,
    stop: &Arc<AtomicBool>,
) -> Result<Box<dyn CameraSource>, CaptureError> {
    #[cfg(feature = "native-camera")]
    {
        nokhwa::create_source(config, stop)
    }
    #[cfg(not(feature = "native-camera"))]
    {
        let _ = (config, stop);
        Err(CaptureError::FeatureDisabled)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::{MediaTimestamp, PixelFormat};
    use std::sync::atomic::AtomicUsize;
    use std::time::Duration;

    struct MockSource {
        state: Arc<MockState>,
    }

    #[derive(Default)]
    struct MockState {
        frames: AtomicUsize,
        stopped: AtomicBool,
        fail_after: Option<usize>,
    }

    impl CameraSource for MockSource {
        fn device(&self) -> CameraDeviceInfo {
            CameraDeviceInfo {
                id: "index:0".to_string(),
                name: "Mock Camera".to_string(),
                description: "Test camera".to_string(),
            }
        }

        fn format(&self) -> VideoFormat {
            VideoFormat {
                width: 2,
                height: 2,
                fps_num: 24,
                fps_den: 1,
                pixel_format: PixelFormat::Bgra32,
            }
        }

        fn next_frame(&mut self) -> Result<VideoFrame, CaptureError> {
            if self.state.stopped.load(Ordering::Relaxed) {
                return Err(CaptureError::Stopped);
            }
            std::thread::sleep(Duration::from_millis(2));
            let index = self.state.frames.fetch_add(1, Ordering::Relaxed);
            if let Some(limit) = self.state.fail_after {
                if index >= limit {
                    return Err(CaptureError::Backend("simulated failure".to_string()));
                }
            }
            Ok(VideoFrame {
                data: Arc::from(vec![index as u8; 16]),
                width: 2,
                height: 2,
                format: PixelFormat::Bgra32,
                timestamp: MediaTimestamp::new(index as u64, 1, 24),
            })
        }

        fn stop(&mut self) {
            self.state.stopped.store(true, Ordering::Relaxed);
        }
    }

    fn mock_factory(state: Arc<MockState>) -> SourceFactory {
        Box::new(move |_config, _stop| {
            Ok(Box::new(MockSource {
                state: Arc::clone(&state),
            }) as Box<dyn CameraSource>)
        })
    }

    async fn next_event(
        events: &mut mpsc::UnboundedReceiver<CaptureEvent>,
    ) -> CaptureEvent {
        tokio::time::timeout(Duration::from_secs(2), events.recv())
            .await
            .expect("timed out waiting for capture event")
            .expect("capture event channel closed")
    }

    #[tokio::test]
    async fn publishes_latest_frame_and_counts_drops() {
        let state = Arc::new(MockState::default());
        let (session, mut receiver) =
            CaptureSession::spawn_with_factory(CaptureConfig::default(), mock_factory(state.clone()))
                .expect("spawn mock capture");

        match next_event(&mut receiver.events).await {
            CaptureEvent::Started { device, format } => {
                assert_eq!(device.name, "Mock Camera");
                assert_eq!(format.width, 2);
            }
            other => panic!("unexpected event: {other:?}"),
        }

        tokio::time::timeout(Duration::from_secs(2), async {
            loop {
                if state.frames.load(Ordering::Relaxed) >= 6 {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .expect("mock frames were not produced");

        let frame = receiver.preview.borrow().clone().expect("preview frame");
        assert_eq!(frame.width, 2);
        assert_eq!(frame.height, 2);
        let stats = session.stats();
        assert!(stats.frames_captured >= 6);
        assert!(stats.preview_updates >= 6);
        assert!(stats.encoder_dropped_frames >= 3);

        session.stop();
        assert!(state.stopped.load(Ordering::Relaxed));
        let event = next_event(&mut receiver.events).await;
        assert!(matches!(event, CaptureEvent::Stopped));
    }

    #[tokio::test]
    async fn reports_frame_errors_and_stops() {
        let state = Arc::new(MockState {
            fail_after: Some(1),
            ..Default::default()
        });
        let (_session, mut receiver) =
            CaptureSession::spawn_with_factory(CaptureConfig::default(), mock_factory(state))
                .expect("spawn mock capture");

        assert!(matches!(
            next_event(&mut receiver.events).await,
            CaptureEvent::Started { .. }
        ));
        match next_event(&mut receiver.events).await {
            CaptureEvent::Failed(CaptureError::Backend(message)) => {
                assert!(message.contains("simulated failure"));
            }
            other => panic!("unexpected event: {other:?}"),
        }
        assert!(matches!(
            next_event(&mut receiver.events).await,
            CaptureEvent::Stopped
        ));
    }

    #[test]
    fn default_config_matches_web_4_3_target() {
        let config = CaptureConfig::default();
        assert_eq!((config.width, config.height, config.fps), (960, 720, 24));
    }
}
