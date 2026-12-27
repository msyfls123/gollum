//! Media data types shared by capture, pipeline, encoding and rendering.

use std::sync::Arc;
use std::time::Duration;

use thiserror::Error;

/// Sample rate used for captured, encoded and decoded call audio.
pub const AUDIO_SAMPLE_RATE: u32 = 48_000;
/// Channel count used for call audio (interleaved stereo).
pub const AUDIO_CHANNELS: u16 = 2;
/// Frame duration used for Opus packets (20 ms).
pub const AUDIO_FRAME_DURATION: Duration = Duration::from_millis(20);
/// Samples per channel in one 20 ms frame at 48 kHz.
pub const AUDIO_FRAME_SAMPLES_PER_CHANNEL: usize = 960;
/// Interleaved samples in one 20 ms stereo frame at 48 kHz.
pub const AUDIO_FRAME_SAMPLES: usize = AUDIO_FRAME_SAMPLES_PER_CHANNEL * AUDIO_CHANNELS as usize;

/// Pixel layout of a [`VideoFrame`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PixelFormat {
    Rgb24,
    Bgra32,
    Nv12,
    I420,
    Mjpeg,
}

impl PixelFormat {
    /// Bytes per pixel for packed formats, or `None` for planar/encoded layouts.
    pub const fn bytes_per_pixel(self) -> Option<usize> {
        match self {
            Self::Rgb24 => Some(3),
            Self::Bgra32 => Some(4),
            Self::Nv12 | Self::I420 | Self::Mjpeg => None,
        }
    }

    /// Human-readable format name for diagnostics.
    pub const fn label(self) -> &'static str {
        match self {
            Self::Rgb24 => "RGB24",
            Self::Bgra32 => "BGRA32",
            Self::Nv12 => "NV12",
            Self::I420 => "I420",
            Self::Mjpeg => "MJPEG",
        }
    }
}

/// Monotonic media timestamp, not wall-clock time.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MediaTimestamp {
    /// Monotonic ticks.
    pub pts: u64,
    pub time_base_num: u32,
    pub time_base_den: u32,
}

impl MediaTimestamp {
    pub const fn new(pts: u64, time_base_num: u32, time_base_den: u32) -> Self {
        Self {
            pts,
            time_base_num,
            time_base_den,
        }
    }

    /// Converts the timestamp to microseconds when the time base allows it.
    pub fn as_micros(self) -> Option<u64> {
        if self.time_base_num == 0 || self.time_base_den == 0 {
            return None;
        }
        let numerator = u128::from(self.pts) * u128::from(self.time_base_num) * 1_000_000;
        let value = numerator / u128::from(self.time_base_den);
        u64::try_from(value).ok()
    }
}

/// Owned, immutable video frame.
#[derive(Debug, Clone)]
pub struct VideoFrame {
    pub data: Arc<[u8]>,
    pub width: u32,
    pub height: u32,
    pub format: PixelFormat,
    pub timestamp: MediaTimestamp,
}

impl VideoFrame {
    /// Validates dimensions, timestamp time base, and packed buffer size.
    pub fn validate(&self) -> Result<(), MediaError> {
        if self.width == 0 || self.height == 0 {
            return Err(MediaError::InvalidFormat(
                "width and height must be non-zero",
            ));
        }
        if self.timestamp.time_base_num == 0 || self.timestamp.time_base_den == 0 {
            return Err(MediaError::InvalidFormat("time base must be non-zero"));
        }
        if self.data.is_empty() {
            return Err(MediaError::InvalidFormat("frame data is empty"));
        }
        if let Some(bpp) = self.format.bytes_per_pixel() {
            let expected = (self.width as usize)
                .checked_mul(self.height as usize)
                .and_then(|pixels| pixels.checked_mul(bpp));
            match expected {
                Some(expected) if self.data.len() >= expected => {}
                Some(expected) => {
                    return Err(MediaError::InvalidFormatBuffer {
                        format: self.format.label(),
                        expected,
                        actual: self.data.len(),
                    });
                }
                None => return Err(MediaError::InvalidFormat("frame dimensions overflow")),
            }
        }
        Ok(())
    }

    /// Row stride in bytes for packed formats.
    pub fn row_bytes(&self) -> Option<usize> {
        self.format
            .bytes_per_pixel()
            .and_then(|bpp| (self.width as usize).checked_mul(bpp))
    }
}

/// Video codecs supported by the first media milestones.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VideoCodec {
    Vp8,
    H264,
    Vp9,
    Av1,
}

/// One encoded access unit (codec frame), not an RTP packet.
#[derive(Debug, Clone)]
pub struct EncodedVideoFrame {
    pub data: Arc<[u8]>,
    pub codec: VideoCodec,
    pub timestamp: MediaTimestamp,
    pub keyframe: bool,
}

/// Owned, immutable audio frame with interleaved f32 samples.
#[derive(Debug, Clone)]
pub struct AudioFrame {
    pub data: Arc<[f32]>,
    pub sample_rate: u32,
    pub channels: u16,
}

impl AudioFrame {
    /// Builds a 20 ms stereo frame at 48 kHz from interleaved samples.
    pub fn stereo_48k(data: Vec<f32>) -> Self {
        Self {
            data: Arc::from(data),
            sample_rate: AUDIO_SAMPLE_RATE,
            channels: AUDIO_CHANNELS,
        }
    }

    /// A 20 ms silent stereo frame at 48 kHz.
    pub fn silence() -> Self {
        Self::stereo_48k(vec![0.0; AUDIO_FRAME_SAMPLES])
    }

    pub fn samples_per_channel(&self) -> usize {
        if self.channels == 0 {
            0
        } else {
            self.data.len() / usize::from(self.channels)
        }
    }

    pub fn validate(&self) -> Result<(), MediaError> {
        if self.sample_rate != AUDIO_SAMPLE_RATE {
            return Err(MediaError::InvalidFormat(
                "audio frames must be 48 kHz",
            ));
        }
        if self.channels == 0 || self.channels > 2 {
            return Err(MediaError::InvalidFormat(
                "audio frames must have one or two channels",
            ));
        }
        if self.data.is_empty()
            || self.data.len() % usize::from(self.channels) != 0
        {
            return Err(MediaError::InvalidFormat(
                "audio frame buffer must match its channel count",
            ));
        }
        Ok(())
    }

    /// Root-mean-square level normalized to 0.0..=1.0.
    pub fn rms(&self) -> f32 {
        if self.data.is_empty() {
            return 0.0;
        }
        let energy: f32 = self
            .data
            .iter()
            .map(|sample| {
                let sample = sample.clamp(-1.0, 1.0);
                sample * sample
            })
            .sum();
        (energy / self.data.len() as f32).sqrt().clamp(0.0, 1.0)
    }
}

/// One encoded Opus packet ready to be written to a WebRTC track.
#[derive(Debug, Clone)]
pub struct EncodedAudioFrame {
    pub data: Arc<[u8]>,
    pub duration: Duration,
}

/// Negotiated camera format.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VideoFormat {
    pub width: u32,
    pub height: u32,
    pub fps_num: u32,
    pub fps_den: u32,
    pub pixel_format: PixelFormat,
}

impl VideoFormat {
    /// Rounded frame rate in frames per second.
    pub fn fps(self) -> u32 {
        if self.fps_den == 0 {
            return 0;
        }
        self.fps_num / self.fps_den
    }
}

/// Encoder configuration for later milestones.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VideoEncodingConfig {
    pub codec: VideoCodec,
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    /// Target bits per second.
    pub bitrate_bps: u32,
}

/// Errors produced by frame validation or media processing.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum MediaError {
    #[error("Invalid media format: {0}")]
    InvalidFormat(&'static str),
    #[error("Invalid {format} frame buffer: expected at least {expected} bytes, got {actual}")]
    InvalidFormatBuffer {
        format: &'static str,
        expected: usize,
        actual: usize,
    },
    #[error("Media source stopped")]
    SourceStopped,
    #[error("Encoder error: {0}")]
    Encoder(String),
    #[error("Decoder error: {0}")]
    Decoder(String),
    #[error("WebRTC error: {0}")]
    WebRtc(String),
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frame(width: u32, height: u32, format: PixelFormat, len: usize) -> VideoFrame {
        VideoFrame {
            data: Arc::from(vec![0_u8; len]),
            width,
            height,
            format,
            timestamp: MediaTimestamp::new(1, 1, 30),
        }
    }

    #[test]
    fn validates_frame_metadata() {
        let frame = frame(2, 2, PixelFormat::Rgb24, 12);
        assert!(frame.validate().is_ok());
        assert_eq!(frame.row_bytes(), Some(6));
    }

    #[test]
    fn rejects_zero_dimensions() {
        let frame = frame(0, 2, PixelFormat::Rgb24, 12);
        assert_eq!(
            frame.validate().unwrap_err(),
            MediaError::InvalidFormat("width and height must be non-zero")
        );
    }

    #[test]
    fn rejects_zero_time_base() {
        let mut frame = frame(2, 2, PixelFormat::Bgra32, 16);
        frame.timestamp = MediaTimestamp::new(0, 1, 0);
        assert_eq!(
            frame.validate().unwrap_err(),
            MediaError::InvalidFormat("time base must be non-zero")
        );
    }

    #[test]
    fn rejects_short_packed_frame_buffer() {
        let frame = frame(2, 2, PixelFormat::Bgra32, 12);
        assert_eq!(
            frame.validate().unwrap_err(),
            MediaError::InvalidFormatBuffer {
                format: "BGRA32",
                expected: 16,
                actual: 12,
            }
        );
    }

    #[test]
    fn accepts_encoded_frame_with_arbitrary_size() {
        let frame = frame(2, 2, PixelFormat::Mjpeg, 3);
        assert!(frame.validate().is_ok());
        assert_eq!(frame.row_bytes(), None);
    }

    #[test]
    fn converts_timestamp_to_micros() {
        assert_eq!(MediaTimestamp::new(1, 1, 30).as_micros(), Some(33_333));
        assert_eq!(MediaTimestamp::new(2_500, 1, 1_000_000).as_micros(), Some(2_500));
    }
}
