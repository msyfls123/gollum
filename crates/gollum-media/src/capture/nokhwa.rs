//! Nokhwa-backed camera adapter.
//!
//! Nokhwa's camera API is blocking, so every call in this module runs on the
//! capture thread owned by `CaptureSession`. Frames are converted to BGRA32
//! before being handed to the GPUI-free [`VideoFrame`] pipeline.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use image::GenericImageView;
use nokhwa::pixel_format::RgbAFormat;
use nokhwa::utils::{
    ApiBackend, CameraFormat, CameraIndex, CameraInfo, FrameFormat, RequestedFormat,
    RequestedFormatType,
};
use nokhwa::{Camera, NokhwaError, query};

use crate::core::{MediaTimestamp, PixelFormat, VideoFormat, VideoFrame};

use super::{CameraDeviceInfo, CameraSource, CaptureConfig, CaptureError};

/// Formats tried in order for the local preview camera. MJPEG is preferred
/// because it is commonly available at 720p; YUYV/NV12/raw are fallbacks.
const FORMAT_ATTEMPTS: &[FrameFormat] = &[
    FrameFormat::MJPEG,
    FrameFormat::YUYV,
    FrameFormat::NV12,
    FrameFormat::RAWRGB,
    FrameFormat::RAWBGR,
];

pub(super) fn list_devices() -> Result<Vec<CameraDeviceInfo>, CaptureError> {
    let devices = query(ApiBackend::Auto).map_err(map_nokhwa_error)?;
    Ok(devices
        .into_iter()
        .map(|info| CameraDeviceInfo {
            id: device_id_for(&info),
            name: display_name(&info),
            description: info.description().to_string(),
        })
        .collect())
}

pub(super) fn create_source(
    config: &CaptureConfig,
    stop: &Arc<AtomicBool>,
) -> Result<Box<dyn CameraSource>, CaptureError> {
    #[cfg(target_os = "macos")]
    ensure_camera_permission(stop)?;

    let devices = query(ApiBackend::Auto).map_err(map_nokhwa_error)?;
    let selected = select_device(&devices, config.device_id.as_deref())?;
    let (info, index) = selected;

    // Open with any supported format. Nokhwa's `Closest` request only resolves
    // a frame rate when the exact requested resolution exists, which rejects
    // cameras exposing fixed resolutions (for example FaceTime HD only offers
    // 1280x720, 640x480 and 320x240).
    let requested = RequestedFormat::new::<RgbAFormat>(RequestedFormatType::None);
    let mut camera = Camera::new(index.clone(), requested).map_err(map_nokhwa_error)?;

    if let Ok(formats) = camera.compatible_camera_formats() {
        if let Some(selected) = select_camera_format(&formats, config) {
            let decoders = [selected.format()];
            let request =
                RequestedFormat::with_formats(RequestedFormatType::Exact(selected), &decoders);
            // Keep the initially opened format if the backend rejects the change.
            let _ = camera.set_camera_requset(request);
        }
    }

    camera.open_stream().map_err(map_nokhwa_error)?;

    let camera_format = camera.camera_format();
    let format = VideoFormat {
        width: camera_format.width(),
        height: camera_format.height(),
        fps_num: camera_format.frame_rate().max(1),
        fps_den: 1,
        pixel_format: PixelFormat::Bgra32,
    };
    let device = CameraDeviceInfo {
        id: device_id_for(&info),
        name: display_name(&info),
        description: info.description().to_string(),
    };

    Ok(Box::new(NokhwaSource {
        camera,
        device,
        format,
        started_at: Instant::now(),
        rgba_scratch: Vec::new(),
    }))
}

/// Picks the best advertised camera format for the requested settings.
///
/// Formats are ranked by decoder preference, then by how closely the aspect
/// ratio matches the request, then by resolution and frame-rate distance.
fn select_camera_format(
    formats: &[CameraFormat],
    config: &CaptureConfig,
) -> Option<CameraFormat> {
    let aspect_delta = |fmt: &CameraFormat| -> i64 {
        let res = fmt.resolution();
        (i64::from(res.width()) * i64::from(config.height)
            - i64::from(config.width) * i64::from(res.height()))
            .abs()
    };

    formats
        .iter()
        .copied()
        .filter(|fmt| format_rank(fmt.format()).is_some())
        .min_by_key(|fmt| {
            let rank = format_rank(fmt.format()).unwrap_or(usize::MAX);
            let res = fmt.resolution();
            let dx = i64::from(res.width()) - i64::from(config.width);
            let dy = i64::from(res.height()) - i64::from(config.height);
            let resolution_delta = dx * dx + dy * dy;
            let fps_delta = (i64::from(fmt.frame_rate()) - i64::from(config.fps)).unsigned_abs();
            (
                rank,
                aspect_delta(fmt),
                resolution_delta,
                fps_delta,
                std::cmp::Reverse((res.width(), res.height(), fmt.frame_rate())),
            )
        })
}

fn format_rank(format: FrameFormat) -> Option<usize> {
    FORMAT_ATTEMPTS
        .iter()
        .position(|candidate| *candidate == format)
}

fn select_device(
    devices: &[CameraInfo],
    requested_id: Option<&str>,
) -> Result<(CameraInfo, CameraIndex), CaptureError> {
    if let Some(requested_id) = requested_id {
        let requested_index = index_from_device_id(requested_id)?;
        let found = devices.iter().find(|info| {
            device_id_for(info) == requested_id || info.index() == &requested_index
        });
        return match found {
            Some(info) => Ok((info.clone(), stable_index(info))),
            None => Err(CaptureError::SelectedDeviceUnavailable),
        };
    }

    let Some(info) = devices.first() else {
        return Err(CaptureError::NoDevice);
    };
    Ok((info.clone(), stable_index(info)))
}

fn display_name(info: &CameraInfo) -> String {
    let name = info.human_name();
    let trimmed = name.trim();
    if trimmed.is_empty() {
        "Camera".to_string()
    } else {
        trimmed.to_string()
    }
}

/// macOS exposes a unique device id in `misc`; other backends use indices.
fn stable_index(info: &CameraInfo) -> CameraIndex {
    #[cfg(target_os = "macos")]
    {
        let misc = info.misc();
        if !misc.is_empty() {
            return CameraIndex::String(misc);
        }
    }
    info.index().clone()
}

fn device_id_for(info: &CameraInfo) -> String {
    match stable_index(info) {
        CameraIndex::Index(index) => format!("index:{index}"),
        CameraIndex::String(id) => format!("id:{id}"),
    }
}

fn index_from_device_id(id: &str) -> Result<CameraIndex, CaptureError> {
    if let Some(rest) = id.strip_prefix("index:") {
        return rest
            .parse::<u32>()
            .map(CameraIndex::Index)
            .map_err(|_| CaptureError::InvalidDevice(id.to_string()));
    }
    if let Some(rest) = id.strip_prefix("id:") {
        if rest.is_empty() {
            return Err(CaptureError::InvalidDevice(id.to_string()));
        }
        return Ok(CameraIndex::String(rest.to_string()));
    }
    Err(CaptureError::InvalidDevice(id.to_string()))
}

struct NokhwaSource {
    camera: Camera,
    device: CameraDeviceInfo,
    format: VideoFormat,
    started_at: Instant,
    rgba_scratch: Vec<u8>,
}

impl CameraSource for NokhwaSource {
    fn device(&self) -> CameraDeviceInfo {
        self.device.clone()
    }

    fn format(&self) -> VideoFormat {
        self.format
    }

    fn next_frame(&mut self) -> Result<VideoFrame, CaptureError> {
        let buffer = self.camera.frame().map_err(map_nokhwa_error)?;
        let resolution = buffer.resolution();
        let mut width = resolution.width();
        let mut height = resolution.height();
        if width == 0 || height == 0 {
            return Err(CaptureError::InvalidFrame(
                "camera returned empty dimensions".to_string(),
            ));
        }

        let bgra = if buffer.source_frame_format() == FrameFormat::MJPEG {
            let decoded = image::load_from_memory_with_format(
                buffer.buffer(),
                image::ImageFormat::Jpeg,
            )
            .map_err(|error| {
                CaptureError::InvalidFrame(format!("Unable to decode MJPEG frame: {error}"))
            })?;
            let (decoded_width, decoded_height) = decoded.dimensions();
            width = decoded_width;
            height = decoded_height;
            match decoded {
                image::DynamicImage::ImageRgb8(image) => rgb_bytes_to_bgra(image.as_raw()),
                image::DynamicImage::ImageRgba8(image) => {
                    rgba_bytes_to_bgra(image.as_raw())
                }
                other => rgba_bytes_to_bgra(other.to_rgba8().as_raw()),
            }
        } else {
            let expected = (width as usize)
                .checked_mul(height as usize)
                .and_then(|pixels| pixels.checked_mul(4))
                .ok_or_else(|| {
                    CaptureError::InvalidFrame("camera frame dimensions overflow".to_string())
                })?;
            if self.rgba_scratch.len() != expected {
                self.rgba_scratch.resize(expected, 0);
            }
            buffer
                .decode_image_to_buffer::<RgbAFormat>(&mut self.rgba_scratch)
                .map_err(|error| {
                    CaptureError::InvalidFrame(format!("Unable to convert camera frame: {error}"))
                })?;
            rgba_bytes_to_bgra(&self.rgba_scratch)
        };

        let elapsed = self.started_at.elapsed();
        let micros = u64::try_from(elapsed.as_micros()).unwrap_or(u64::MAX);
        let frame = VideoFrame {
            data: Arc::from(bgra),
            width,
            height,
            format: PixelFormat::Bgra32,
            timestamp: MediaTimestamp::new(micros, 1, 1_000_000),
        };
        frame
            .validate()
            .map_err(|error| CaptureError::InvalidFrame(error.to_string()))?;
        Ok(frame)
    }

    fn stop(&mut self) {
        // `Camera` owns the backend stream; dropping the source stops and
        // releases the device through Nokhwa's `Drop` implementation.
    }
}

fn rgba_bytes_to_bgra(rgba: &[u8]) -> Vec<u8> {
    let mut bgra = vec![0u8; rgba.len()];
    for (dst, src) in bgra.chunks_exact_mut(4).zip(rgba.chunks_exact(4)) {
        dst[0] = src[2];
        dst[1] = src[1];
        dst[2] = src[0];
        dst[3] = src[3];
    }
    bgra
}

fn rgb_bytes_to_bgra(rgb: &[u8]) -> Vec<u8> {
    let pixels = rgb.len() / 3;
    let mut bgra = vec![0u8; pixels * 4];
    for (dst, src) in bgra.chunks_exact_mut(4).zip(rgb.chunks_exact(3)) {
        dst[0] = src[2];
        dst[1] = src[1];
        dst[2] = src[0];
        dst[3] = 255;
    }
    bgra
}

fn is_fulfill_error(error: &NokhwaError) -> bool {
    error.to_string().to_lowercase().contains("fulfill")
}

fn map_nokhwa_error(error: NokhwaError) -> CaptureError {
    if is_fulfill_error(&error) {
        return CaptureError::UnsupportedFormat;
    }
    match &error {
        NokhwaError::OpenDeviceError(_, reason)
            if reason == "Not Found" || reason == "Device is null" =>
        {
            CaptureError::SelectedDeviceUnavailable
        }
        _ => map_error_text(error.to_string()),
    }
}

fn map_error_text(message: String) -> CaptureError {
    let lower = message.to_lowercase();
    if lower.contains("restricted") {
        CaptureError::PermissionRestricted
    } else if lower.contains("permission")
        || lower.contains("denied")
        || lower.contains("not authorized")
        || lower.contains("unauthorized")
        || lower.contains("authorization")
    {
        CaptureError::PermissionDenied
    } else if lower.contains("busy")
        || lower.contains("in use")
        || lower.contains("being used")
    {
        CaptureError::DeviceBusy
    } else if lower.contains("device is null") {
        CaptureError::SelectedDeviceUnavailable
    } else {
        CaptureError::Backend(message)
    }
}

#[cfg(target_os = "macos")]
fn ensure_camera_permission(stop: &Arc<AtomicBool>) -> Result<(), CaptureError> {
    if nokhwa::nokhwa_check() {
        return Ok(());
    }

    let (sender, receiver) = std::sync::mpsc::sync_channel::<bool>(1);
    nokhwa::nokhwa_initialize(move |granted| {
        let _ = sender.try_send(granted);
    });

    loop {
        if stop.load(Ordering::Relaxed) {
            return Err(CaptureError::Stopped);
        }
        match receiver.recv_timeout(Duration::from_millis(50)) {
            Ok(true) => return Ok(()),
            Ok(false) => return Err(CaptureError::PermissionDenied),
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => continue,
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                if nokhwa::nokhwa_check() {
                    return Ok(());
                }
                return Err(CaptureError::PermissionDenied);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn device_ids_round_trip() {
        assert_eq!(
            index_from_device_id("index:3").unwrap(),
            CameraIndex::Index(3)
        );
        assert_eq!(
            index_from_device_id("id:face-time").unwrap(),
            CameraIndex::String("face-time".to_string())
        );
        assert!(matches!(
            index_from_device_id("missing"),
            Err(CaptureError::InvalidDevice(_))
        ));
    }

    #[test]
    fn selects_closest_fixed_resolution_and_prefers_format_order() {
        let formats = [
            CameraFormat::new_from(1280, 720, FrameFormat::YUYV, 30),
            CameraFormat::new_from(640, 480, FrameFormat::YUYV, 30),
            CameraFormat::new_from(320, 240, FrameFormat::YUYV, 30),
        ];
        let config = CaptureConfig {
            device_id: None,
            width: 960,
            height: 720,
            fps: 24,
        };
        let selected = select_camera_format(&formats, &config).expect("a format is selected");
        assert_eq!((selected.resolution().width(), selected.resolution().height()), (640, 480));
        assert_eq!(selected.frame_rate(), 30);

        let with_mjpeg = [
            CameraFormat::new_from(1280, 720, FrameFormat::YUYV, 30),
            CameraFormat::new_from(1280, 720, FrameFormat::MJPEG, 30),
        ];
        let config = CaptureConfig {
            device_id: None,
            width: 1280,
            height: 720,
            fps: 30,
        };
        let selected = select_camera_format(&with_mjpeg, &config).expect("a format is selected");
        assert_eq!(selected.format(), FrameFormat::MJPEG);

        assert!(select_camera_format(&[], &config).is_none());
    }

    #[test]
    fn converts_rgba_to_bgra() {
        let rgba = [10_u8, 20, 30, 255, 40, 50, 60, 128];
        assert_eq!(
            rgba_bytes_to_bgra(&rgba),
            vec![30, 20, 10, 255, 60, 50, 40, 128]
        );
    }

    #[test]
    fn converts_rgb_to_bgra() {
        let rgb = [10_u8, 20, 30, 40, 50, 60];
        assert_eq!(
            rgb_bytes_to_bgra(&rgb),
            vec![30, 20, 10, 255, 60, 50, 40, 255]
        );
    }

    #[test]
    fn maps_common_backend_errors() {
        assert_eq!(
            map_error_text("Permission denied by system".to_string()),
            CaptureError::PermissionDenied
        );
        assert_eq!(
            map_error_text("Device is busy".to_string()),
            CaptureError::DeviceBusy
        );
        assert_eq!(
            map_error_text("Camera is restricted".to_string()),
            CaptureError::PermissionRestricted
        );
        assert_eq!(
            map_nokhwa_error(NokhwaError::InitializeError {
                backend: ApiBackend::Auto,
                error: "Failed to fulfill requested format".to_string(),
            }),
            CaptureError::UnsupportedFormat
        );
    }
}
