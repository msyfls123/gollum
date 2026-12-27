//! VP8 encoder backed by the pure-Rust `vp8-encoder` crate.
//!
//! Input frames are converted to I420 before being handed to the encoder. The
//! encoder runs in realtime mode with one frame in and at most one frame out
//! so it can sit directly behind the capture pipeline without look-ahead
//! latency. Using a pure-Rust encoder keeps macOS and Windows builds free of
//! native libvpx/pkg-config requirements.

use vp8_encoder::{EncodeError, Encoder, EncoderConfig, Picture};

use crate::core::{
    EncodedVideoFrame, MediaError, MediaTimestamp, PixelFormat, VideoCodec, VideoEncodingConfig,
    VideoFrame,
};

/// Realtime VP8 encoder.
pub struct Vp8Encoder {
    encoder: Encoder,
    width: u32,
    height: u32,
    fps: u32,
    bitrate_bps: u32,
    next_pts: u64,
    first_frame: bool,
    keyframe_requested: bool,
    i420_scratch: Vec<u8>,
}

impl Vp8Encoder {
    pub fn new(config: VideoEncodingConfig) -> Result<Self, MediaError> {
        if config.codec != VideoCodec::Vp8 {
            return Err(MediaError::Encoder(format!(
                "unsupported video codec {:?}",
                config.codec
            )));
        }
        if config.width == 0 || config.height == 0 {
            return Err(MediaError::InvalidFormat(
                "width and height must be non-zero",
            ));
        }
        if config.width % 2 != 0 || config.height % 2 != 0 {
            return Err(MediaError::InvalidFormat(
                "VP8 dimensions must be even",
            ));
        }
        if config.fps == 0 {
            return Err(MediaError::InvalidFormat("frame rate must be non-zero"));
        }
        if config.bitrate_bps == 0 {
            return Err(MediaError::InvalidFormat("bitrate must be non-zero"));
        }

        let mut encoder_config = EncoderConfig::new(
            config.width,
            config.height,
            config.fps,
            config.bitrate_bps,
        )
        .with_keyframe_interval(Some(config.fps.saturating_mul(2).max(1)));
        // Leave generous headroom above the target bitrate: the pure-Rust
        // rate control drops whole frames when it exceeds its ceiling, so a
        // large keyframe or transient burst should raise the quantizer
        // instead of freezing the video stream.
        encoder_config.max_bitrate_bps = config.bitrate_bps.saturating_mul(3);
        let encoder = Encoder::new(encoder_config).map_err(map_encode_error)?;

        Ok(Self {
            encoder,
            width: config.width,
            height: config.height,
            fps: config.fps,
            bitrate_bps: config.bitrate_bps,
            next_pts: 0,
            first_frame: true,
            keyframe_requested: false,
            i420_scratch: Vec::new(),
        })
    }

    pub fn width(&self) -> u32 {
        self.width
    }

    pub fn height(&self) -> u32 {
        self.height
    }

    pub fn fps(&self) -> u32 {
        self.fps
    }

    /// Updates the target frame rate used by rate control and output
    /// timestamps.
    pub fn set_fps(&mut self, fps: u32) -> Result<(), MediaError> {
        if fps == 0 {
            return Err(MediaError::InvalidFormat("frame rate must be non-zero"));
        }
        if self.fps == fps {
            return Ok(());
        }
        self.fps = fps;
        self.encoder.set_rates(self.bitrate_bps, fps);
        Ok(())
    }

    /// Requests a keyframe for the next encoded frame.
    pub fn request_keyframe(&mut self) {
        self.keyframe_requested = true;
        self.encoder.request_keyframe();
    }

    /// Updates the target bitrate for subsequent frames.
    pub fn set_bitrate(&mut self, bitrate_bps: u32) -> Result<(), MediaError> {
        if bitrate_bps == 0 {
            return Err(MediaError::InvalidFormat("bitrate must be non-zero"));
        }
        self.encoder.set_rates(bitrate_bps, self.fps);
        Ok(())
    }

    /// Encodes one BGRA32 frame. Returns `None` when rate control skips the
    /// frame.
    pub fn encode(&mut self, frame: &VideoFrame) -> Result<Option<EncodedVideoFrame>, MediaError> {
        frame.validate()?;
        if frame.width != self.width || frame.height != self.height {
            return Err(MediaError::InvalidFormat(
                "frame dimensions do not match encoder configuration",
            ));
        }
        if frame.format != PixelFormat::Bgra32 {
            return Err(MediaError::InvalidFormat(
                "VP8 encoder expects BGRA32 frames",
            ));
        }

        let expected_i420 = self.expected_i420_len();
        if self.i420_scratch.len() != expected_i420 {
            self.i420_scratch.resize(expected_i420, 0);
        }
        bgra_to_i420(
            &frame.data,
            self.width as usize,
            self.height as usize,
            &mut self.i420_scratch,
        )?;

        let picture = Picture::from_i420(&self.i420_scratch, self.width, self.height)
            .ok_or_else(|| MediaError::Encoder("invalid I420 frame buffer".to_string()))?;
        let force_keyframe = self.first_frame || self.keyframe_requested;
        let encoded = self
            .encoder
            .encode(&picture, force_keyframe)
            .map_err(map_encode_error)?;

        let Some(encoded) = encoded else {
            return Ok(None);
        };
        self.first_frame = false;
        self.keyframe_requested = false;

        let pts = self.next_pts;
        self.next_pts = self.next_pts.saturating_add(1);
        Ok(Some(EncodedVideoFrame {
            data: std::sync::Arc::from(encoded.data),
            codec: VideoCodec::Vp8,
            timestamp: MediaTimestamp::new(pts, 1, self.fps),
            keyframe: encoded.keyframe,
        }))
    }

    fn expected_i420_len(&self) -> usize {
        let width = self.width as usize;
        let height = self.height as usize;
        width * height * 3 / 2
    }
}

fn map_encode_error(error: EncodeError) -> MediaError {
    MediaError::Encoder(error.to_string())
}

/// Converts packed BGRA32 pixels to I420 using limited-range BT.601.
fn bgra_to_i420(
    bgra: &[u8],
    width: usize,
    height: usize,
    dest: &mut [u8],
) -> Result<(), MediaError> {
    let expected = width
        .checked_mul(height)
        .and_then(|pixels| pixels.checked_mul(4))
        .ok_or(MediaError::InvalidFormat("frame dimensions overflow"))?;
    if bgra.len() < expected {
        return Err(MediaError::InvalidFormatBuffer {
            format: "BGRA32",
            expected,
            actual: bgra.len(),
        });
    }
    let output_expected = width * height * 3 / 2;
    if dest.len() < output_expected {
        return Err(MediaError::InvalidFormatBuffer {
            format: "I420",
            expected: output_expected,
            actual: dest.len(),
        });
    }

    let (y_plane, chroma) = dest.split_at_mut(width * height);
    let chroma_size = (width / 2) * (height / 2);
    let (u_plane, v_plane) = chroma.split_at_mut(chroma_size);
    let stride = width * 4;
    let chroma_stride = width / 2;

    for row in 0..height / 2 {
        let top = &bgra[row * 2 * stride..(row * 2 + 1) * stride];
        let bottom = &bgra[(row * 2 + 1) * stride..(row * 2 + 2) * stride];
        let y_top_start = row * 2 * width;
        let y_bottom_start = (row * 2 + 1) * width;
        let chroma_row = row * chroma_stride;

        for col in 0..width / 2 {
            let x = col * 2;
            let p0 = &top[x * 4..x * 4 + 4];
            let p1 = &top[x * 4 + 4..x * 4 + 8];
            let p2 = &bottom[x * 4..x * 4 + 4];
            let p3 = &bottom[x * 4 + 4..x * 4 + 8];

            let (b0, g0, r0) = (p0[0] as i32, p0[1] as i32, p0[2] as i32);
            let (b1, g1, r1) = (p1[0] as i32, p1[1] as i32, p1[2] as i32);
            let (b2, g2, r2) = (p2[0] as i32, p2[1] as i32, p2[2] as i32);
            let (b3, g3, r3) = (p3[0] as i32, p3[1] as i32, p3[2] as i32);

            y_plane[y_top_start + x] = rgb_to_y(r0, g0, b0);
            y_plane[y_top_start + x + 1] = rgb_to_y(r1, g1, b1);
            y_plane[y_bottom_start + x] = rgb_to_y(r2, g2, b2);
            y_plane[y_bottom_start + x + 1] = rgb_to_y(r3, g3, b3);

            let r = (r0 + r1 + r2 + r3 + 2) >> 2;
            let g = (g0 + g1 + g2 + g3 + 2) >> 2;
            let b = (b0 + b1 + b2 + b3 + 2) >> 2;
            let chroma_index = chroma_row + col;
            u_plane[chroma_index] = rgb_to_u(r, g, b);
            v_plane[chroma_index] = rgb_to_v(r, g, b);
        }
    }

    Ok(())
}

#[inline]
fn rgb_to_y(r: i32, g: i32, b: i32) -> u8 {
    (((66 * r + 129 * g + 25 * b + 128) >> 8) + 16).clamp(0, 255) as u8
}

#[inline]
fn rgb_to_u(r: i32, g: i32, b: i32) -> u8 {
    (((-38 * r - 74 * g + 112 * b + 128) >> 8) + 128).clamp(0, 255) as u8
}

#[inline]
fn rgb_to_v(r: i32, g: i32, b: i32) -> u8 {
    (((112 * r - 94 * g - 18 * b + 128) >> 8) + 128).clamp(0, 255) as u8
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    fn bgra_frame(width: u32, height: u32, value: u8) -> VideoFrame {
        VideoFrame {
            data: Arc::from(vec![value; (width * height * 4) as usize]),
            width,
            height,
            format: PixelFormat::Bgra32,
            timestamp: MediaTimestamp::new(0, 1, 30),
        }
    }

    #[test]
    fn converts_black_and_white_bgra_to_limited_range_i420() {
        let mut black = vec![0_u8; 4 * 4 * 3 / 2];
        bgra_to_i420(&[0_u8; 4 * 4 * 4], 4, 4, &mut black).unwrap();
        assert_eq!(&black[..16], &[16_u8; 16]);
        assert_eq!(&black[16..], &[128_u8; 8]);

        let mut white = vec![0_u8; 4 * 4 * 3 / 2];
        bgra_to_i420(&[255_u8; 4 * 4 * 4], 4, 4, &mut white).unwrap();
        assert_eq!(&white[..16], &[235_u8; 16]);
        assert_eq!(&white[16..], &[128_u8; 8]);
    }

    #[test]
    fn rejects_invalid_dimensions_and_codecs() {
        let base = VideoEncodingConfig {
            codec: VideoCodec::Vp8,
            width: 64,
            height: 64,
            fps: 30,
            bitrate_bps: 500_000,
        };
        assert!(Vp8Encoder::new(base).is_ok());

        let mut odd = base;
        odd.width = 63;
        assert!(Vp8Encoder::new(odd).is_err());

        let mut wrong_codec = base;
        wrong_codec.codec = VideoCodec::Vp9;
        assert!(Vp8Encoder::new(wrong_codec).is_err());
    }

    #[test]
    fn encodes_keyframes_and_tracks_bitrate_control() {
        let config = VideoEncodingConfig {
            codec: VideoCodec::Vp8,
            width: 64,
            height: 64,
            fps: 30,
            bitrate_bps: 300_000,
        };
        let mut encoder = Vp8Encoder::new(config).unwrap();
        let frame = bgra_frame(64, 64, 128);

        let first = encoder.encode(&frame).unwrap().expect("first frame");
        assert_eq!(first.codec, VideoCodec::Vp8);
        assert!(first.keyframe);
        assert!(!first.data.is_empty());
        assert_eq!(first.timestamp, MediaTimestamp::new(0, 1, 30));

        let second = encoder.encode(&frame).unwrap().expect("second frame");
        assert_eq!(second.timestamp, MediaTimestamp::new(1, 1, 30));

        encoder.request_keyframe();
        let third = encoder.encode(&frame).unwrap().expect("third frame");
        assert!(third.keyframe);

        encoder.set_bitrate(150_000).unwrap();
        assert!(encoder.encode(&frame).unwrap().is_some());
    }

    #[test]
    fn updates_frame_rate_for_timestamps_and_rate_control() {
        let config = VideoEncodingConfig {
            codec: VideoCodec::Vp8,
            width: 64,
            height: 64,
            fps: 30,
            bitrate_bps: 300_000,
        };
        let mut encoder = Vp8Encoder::new(config).unwrap();
        let frame = bgra_frame(64, 64, 128);

        encoder.encode(&frame).unwrap().expect("first frame");
        encoder.set_fps(24).unwrap();
        assert_eq!(encoder.fps(), 24);
        let next = encoder.encode(&frame).unwrap().expect("frame after fps change");
        assert_eq!(next.timestamp, MediaTimestamp::new(1, 1, 24));
        assert!(encoder.set_fps(0).is_err());
    }
}
