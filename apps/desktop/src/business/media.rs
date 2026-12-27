//! GPUI binding for local media capture and latest-frame preview.
//!
//! The application-wide `MediaService` owns the single active camera capture
//! session (per ADR-007). Capture runs on a dedicated OS thread inside
//! `gollum-media`; this entity only schedules UI-thread updates, converts the
//! latest BGRA frame into a GPUI `RenderImage`, and exposes device/preview
//! state to views.

use std::sync::Arc;

use gpui::{AppContext as _, Context, RenderImage, Task};

use gollum_media::capture::{self, CaptureConfig, CaptureEvent, CaptureSession};
pub use gollum_media::capture::{CameraDeviceInfo, CaptureError, CaptureStatsSnapshot};
pub use gollum_media::core::{PixelFormat, VideoFormat, VideoFrame};

const DEFAULT_PREVIEW_WIDTH: u32 = 960;
const DEFAULT_PREVIEW_HEIGHT: u32 = 720;
const DEFAULT_PREVIEW_FPS: u32 = 24;

/// High-level state of the local preview capture session.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MediaState {
    Idle,
    Starting,
    Running,
    Stopped,
    Failed,
}

/// Application-wide media service shared by all windows.
pub struct MediaService {
    devices: Vec<CameraDeviceInfo>,
    devices_loaded: bool,
    devices_loading: bool,
    devices_error: Option<String>,
    selected_device: Option<String>,
    state: MediaState,
    format: Option<VideoFormat>,
    error: Option<CaptureError>,
    preview: Option<Arc<RenderImage>>,
    stats: CaptureStatsSnapshot,
    capture: Option<CaptureSession>,
    frames_tx: tokio::sync::broadcast::Sender<VideoFrame>,
    generation: u64,
    events_task: Option<Task<()>>,
    preview_task: Option<Task<()>>,
    frames_task: Option<Task<()>>,
}

impl MediaService {
    pub fn new() -> Self {
        let (frames_tx, _) = tokio::sync::broadcast::channel(4);
        Self {
            devices: Vec::new(),
            devices_loaded: false,
            devices_loading: false,
            devices_error: None,
            selected_device: None,
            state: MediaState::Idle,
            format: None,
            error: None,
            preview: None,
            stats: CaptureStatsSnapshot::default(),
            capture: None,
            frames_tx,
            generation: 0,
            events_task: None,
            preview_task: None,
            frames_task: None,
        }
    }

    /// Subscribes to raw captured frames for call encoding. Frames are
    /// broadcast with latest-frame semantics: a slow receiver lags behind
    /// without blocking capture.
    pub fn subscribe_frames(&self) -> tokio::sync::broadcast::Receiver<VideoFrame> {
        self.frames_tx.subscribe()
    }

    pub fn devices(&self) -> &[CameraDeviceInfo] {
        &self.devices
    }

    pub fn devices_loading(&self) -> bool {
        self.devices_loading
    }

    pub fn devices_error(&self) -> Option<&str> {
        self.devices_error.as_deref()
    }

    pub fn selected_device(&self) -> Option<&str> {
        self.selected_device.as_deref()
    }

    pub fn state(&self) -> MediaState {
        self.state.clone()
    }

    pub fn format(&self) -> Option<VideoFormat> {
        self.format
    }

    pub fn error(&self) -> Option<&CaptureError> {
        self.error.as_ref()
    }

    pub fn preview(&self) -> Option<Arc<RenderImage>> {
        self.preview.clone()
    }

    pub fn stats(&self) -> CaptureStatsSnapshot {
        self.stats
    }

    pub fn is_capture_active(&self) -> bool {
        matches!(self.state, MediaState::Starting | MediaState::Running)
    }

    /// Loads camera devices once, when the Calls view first becomes visible.
    pub fn ensure_devices_loaded(&mut self, cx: &mut Context<Self>) {
        if self.devices_loaded || self.devices_loading {
            return;
        }
        self.refresh_devices(cx);
    }

    /// Re-enumerates cameras off the UI thread.
    pub fn refresh_devices(&mut self, cx: &mut Context<Self>) {
        if self.devices_loading {
            return;
        }
        self.devices_loading = true;
        self.devices_error = None;
        cx.notify();

        let task = cx.background_spawn(async move { capture::list_camera_devices() });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |service, cx| {
                service.devices_loading = false;
                service.devices_loaded = true;
                match result {
                    Ok(devices) => {
                        service.devices = devices;
                        service.devices_error = None;
                        let still_available = service.selected_device.as_deref().is_some_and(|id| {
                            service.devices.iter().any(|device| device.id == id)
                        });
                        if !still_available {
                            service.selected_device =
                                service.devices.first().map(|device| device.id.clone());
                        }
                    }
                    Err(error) => {
                        service.devices.clear();
                        service.selected_device = None;
                        service.devices_error = Some(error.to_string());
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub fn select_device(&mut self, device_id: String, cx: &mut Context<Self>) {
        if self.is_capture_active() {
            return;
        }
        if self.devices.iter().any(|device| device.id == device_id) {
            self.selected_device = Some(device_id);
            cx.notify();
        }
    }

    /// Starts or restarts the local camera preview.
    pub fn start_camera(&mut self, cx: &mut Context<Self>) {
        if self.is_capture_active() {
            return;
        }

        self.cancel_tasks();
        if let Some(capture) = self.capture.take() {
            stop_session_off_thread(capture);
        }
        self.generation = self.generation.wrapping_add(1);
        let generation = self.generation;

        self.error = None;
        self.format = None;
        self.preview = None;
        self.stats = CaptureStatsSnapshot::default();
        self.state = MediaState::Starting;
        cx.notify();

        let config = CaptureConfig {
            device_id: self.selected_device.clone(),
            width: DEFAULT_PREVIEW_WIDTH,
            height: DEFAULT_PREVIEW_HEIGHT,
            fps: DEFAULT_PREVIEW_FPS,
        };
        let (session, receiver) = match CaptureSession::spawn(config) {
            Ok(result) => result,
            Err(error) => {
                self.fail(error, cx);
                return;
            }
        };
        self.capture = Some(session);
        let mut events_rx = receiver.events;
        let mut preview_rx = receiver.preview;
        let mut encoder_rx = receiver.encoder;

        let events_task = cx.spawn(async move |this, cx| {
            while let Some(event) = events_rx.recv().await {
                let terminal = matches!(&event, CaptureEvent::Stopped);
                let updated = this.update(cx, |service, cx| {
                    if service.generation != generation {
                        return;
                    }
                    service.handle_capture_event(event, cx);
                });
                if updated.is_err() || terminal {
                    break;
                }
            }
        });
        self.events_task = Some(events_task);

        let preview_task = cx.spawn(async move |this, cx| {
            while preview_rx.changed().await.is_ok() {
                let frame = preview_rx.borrow_and_update().clone();
                let Some(frame) = frame else {
                    continue;
                };
                let conversion = cx.background_spawn(async move { preview_image_from_frame(&frame) });
                let result = conversion.await;
                let updated = this.update(cx, |service, cx| {
                    if service.generation != generation {
                        return;
                    }
                    match result {
                        Ok(image) => {
                            if let Some(capture) = &service.capture {
                                service.stats = capture.stats();
                            }
                            service.preview = Some(image);
                            cx.notify();
                        }
                        Err(message) => {
                            service.preview = None;
                            service.state = MediaState::Failed;
                            service.error = Some(CaptureError::InvalidFrame(message));
                            service.format = None;
                            if let Some(capture) = service.capture.take() {
                                stop_session_off_thread(capture);
                            }
                            cx.notify();
                        }
                    }
                });
                if updated.is_err() {
                    break;
                }
            }
        });
        self.preview_task = Some(preview_task);

        let frames_tx = self.frames_tx.clone();
        let frames_task = cx.spawn(async move |_this, _cx| {
            while let Some(frame) = encoder_rx.recv().await {
                let _ = frames_tx.send(frame);
            }
        });
        self.frames_task = Some(frames_task);
    }

    /// Stops the local camera preview and releases the camera.
    pub fn stop_camera(&mut self, cx: &mut Context<Self>) {
        self.generation = self.generation.wrapping_add(1);
        self.cancel_tasks();
        if let Some(capture) = self.capture.take() {
            stop_session_off_thread(capture);
        }
        self.preview = None;
        self.format = None;
        self.error = None;
        self.stats = CaptureStatsSnapshot::default();
        self.state = MediaState::Stopped;
        cx.notify();
    }

    /// Called when the Calls view is released: camera access must not outlive
    /// the preview surface.
    pub fn release_preview(&mut self, cx: &mut Context<Self>) {
        if self.capture.is_some() || self.is_capture_active() {
            self.stop_camera(cx);
        }
    }

    fn cancel_tasks(&mut self) {
        self.events_task = None;
        self.preview_task = None;
        self.frames_task = None;
    }

    fn fail(&mut self, error: CaptureError, cx: &mut Context<Self>) {
        self.state = MediaState::Failed;
        self.format = None;
        self.preview = None;
        self.error = Some(error);
        cx.notify();
    }

    fn handle_capture_event(&mut self, event: CaptureEvent, cx: &mut Context<Self>) {
        match event {
            CaptureEvent::Started { device, format } => {
                self.state = MediaState::Running;
                self.format = Some(format);
                self.error = None;
                if self.devices.iter().any(|item| item.id == device.id) {
                    self.selected_device = Some(device.id);
                }
                if let Some(capture) = &self.capture {
                    self.stats = capture.stats();
                }
                cx.notify();
            }
            CaptureEvent::Failed(error) => {
                self.fail(error, cx);
            }
            CaptureEvent::Stopped => {
                self.preview = None;
                self.format = None;
                if !matches!(self.state, MediaState::Failed) {
                    self.state = MediaState::Stopped;
                }
                cx.notify();
            }
        }
    }
}

impl Default for MediaService {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for MediaService {
    fn drop(&mut self) {
        self.events_task = None;
        self.preview_task = None;
        self.frames_task = None;
        if let Some(capture) = self.capture.take() {
            stop_session_off_thread(capture);
        }
    }
}

/// Stops a capture session on a short-lived helper thread so the UI thread is
/// never blocked while the camera thread finishes its blocking frame call.
fn stop_session_off_thread(session: CaptureSession) {
    std::thread::Builder::new()
        .name("gollum-camera-stop".to_string())
        .spawn(move || session.stop())
        .ok();
}

/// Converts a BGRA32 frame into a GPUI `RenderImage` for on-screen display.
///
/// GPUI's `RenderImage` stores BGRA bytes in an `RgbaImage` buffer, so the
/// capture pipeline targets BGRA32 directly and no per-channel conversion is
/// required here. GPUI 0.3 has no element-level horizontal flip, so display
/// images are mirrored here: both the local self-view and remote video tiles
/// are mirrored, while the original `frame` bytes sent to the encoder remain
/// untouched.
pub(crate) fn preview_image_from_frame(frame: &VideoFrame) -> Result<Arc<RenderImage>, String> {
    if frame.format != PixelFormat::Bgra32 {
        return Err(format!(
            "Unsupported preview pixel format: {}",
            frame.format.label()
        ));
    }
    let expected = (frame.width as usize)
        .checked_mul(frame.height as usize)
        .and_then(|pixels| pixels.checked_mul(4))
        .ok_or_else(|| "Camera frame dimensions are too large".to_string())?;
    if frame.data.len() != expected {
        return Err("Camera frame size does not match its dimensions".to_string());
    }
    let mut data = frame.data.to_vec();
    mirror_bgra_horizontal(&mut data, frame.width as usize);
    let buffer = image::RgbaImage::from_raw(frame.width, frame.height, data)
        .ok_or_else(|| "Unable to build the preview image".to_string())?;
    Ok(Arc::new(RenderImage::new([image::Frame::new(buffer)])))
}

fn mirror_bgra_horizontal(data: &mut [u8], width: usize) {
    let stride = width * 4;
    for row in data.chunks_exact_mut(stride) {
        for x in 0..width / 2 {
            let left = x * 4;
            let right = (width - 1 - x) * 4;
            for channel in 0..4 {
                row.swap(left + channel, right + channel);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gollum_media::core::MediaTimestamp;

    fn bgra_frame(width: u32, height: u32) -> VideoFrame {
        VideoFrame {
            data: Arc::from(vec![1_u8, 2, 3, 255].repeat((width * height) as usize)),
            width,
            height,
            format: PixelFormat::Bgra32,
            timestamp: MediaTimestamp::new(0, 1, 24),
        }
    }

    #[test]
    fn converts_bgra_frame_to_render_image() {
        let frame = bgra_frame(2, 2);
        let image = preview_image_from_frame(&frame).expect("render image");
        assert_eq!(image.frame_count(), 1);
        let size = image.size(0);
        assert_eq!((size.width.0, size.height.0), (2, 2));
        assert_eq!(image.as_bytes(0), Some(frame.data.as_ref()));
    }

    #[test]
    fn mirrors_bgra_rows_horizontally_for_display() {
        let mut frame = bgra_frame(3, 2);
        let pixels: Vec<u8> = (0..3_u8)
            .flat_map(|x| [x, x + 10, x + 20, 255])
            .collect();
        frame.data = Arc::from(pixels.repeat(2));
        let image = preview_image_from_frame(&frame).expect("render image");
        let bytes = image.as_bytes(0).expect("image bytes");
        let expected_row: Vec<u8> = [2_u8, 1, 0]
            .into_iter()
            .flat_map(|x| [x, x + 10, x + 20, 255])
            .collect();
        assert_eq!(bytes, expected_row.repeat(2).as_slice());
        assert_ne!(bytes, frame.data.as_ref());
    }

    #[test]
    fn rejects_mismatched_frame_buffer() {
        let mut frame = bgra_frame(2, 2);
        frame.data = Arc::from(vec![0_u8; 8]);
        assert!(preview_image_from_frame(&frame).is_err());
    }

    #[test]
    fn rejects_non_bgra_frame() {
        let mut frame = bgra_frame(2, 2);
        frame.format = PixelFormat::Rgb24;
        assert!(preview_image_from_frame(&frame).is_err());
    }

    #[test]
    fn new_service_starts_idle() {
        let service = MediaService::new();
        assert_eq!(service.state(), MediaState::Idle);
        assert!(!service.is_capture_active());
        assert_eq!(service.devices().len(), 0);
        assert!(service.preview().is_none());
    }
}
