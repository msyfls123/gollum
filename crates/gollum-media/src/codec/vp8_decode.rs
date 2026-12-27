//! VP8 decoder backed by the pure-Rust `vp8-decoder` crate.
//!
//! Input is one raw VP8 access unit (after RTP depacketization). Output is a
//! BGRA32 [`VideoFrame`] ready for the same preview/rendering path as local
//! camera frames. Decoding runs on a dedicated worker thread in the WebRTC
//! adapter and never touches GPUI.

use std::sync::Arc;

use vp8_decoder::{Decoder, Picture};

use crate::core::{MediaError, MediaTimestamp, PixelFormat, VideoFrame};

/// Realtime VP8 decoder producing BGRA32 frames.
pub struct Vp8Decoder {
    decoder: Decoder,
}

impl Default for Vp8Decoder {
    fn default() -> Self {
        Self::new()
    }
}

impl Vp8Decoder {
    /// A decoder waiting for its first keyframe.
    pub fn new() -> Self {
        Self {
            decoder: Decoder::new(),
        }
    }

    /// Decodes one raw VP8 frame. Returns `Ok(None)` for reference-only
    /// (non-displayed) frames. Any error leaves the decoder waiting for the
    /// next keyframe; callers should request a keyframe from the sender.
    pub fn decode(
        &mut self,
        data: &[u8],
        timestamp: MediaTimestamp,
    ) -> Result<Option<VideoFrame>, MediaError> {
        match self.decoder.decode(data) {
            Ok(Some(picture)) => Ok(Some(picture_to_bgra(picture, timestamp)?)),
            Ok(None) => Ok(None),
            Err(error) => Err(MediaError::Decoder(error.to_string())),
        }
    }
}

fn picture_to_bgra(
    picture: Picture<'_>,
    timestamp: MediaTimestamp,
) -> Result<VideoFrame, MediaError> {
    let width = picture.width;
    let height = picture.height;
    if width == 0 || height == 0 {
        return Err(MediaError::InvalidFormat(
            "decoded frame has zero dimensions",
        ));
    }
    let (w, h) = (width as usize, height as usize);
    let cw = w.div_ceil(2);
    let ch = h.div_ceil(2);
    if picture.y_stride < w
        || picture.uv_stride < cw
        || picture.y.len() < (h - 1) * picture.y_stride + w
        || picture.u.len() < (ch - 1) * picture.uv_stride + cw
        || picture.v.len() < (ch - 1) * picture.uv_stride + cw
    {
        return Err(MediaError::InvalidFormat(
            "decoded picture planes are too small",
        ));
    }

    let mut bgra = vec![0u8; w * h * 4];
    for y in 0..h {
        let y_row = &picture.y[y * picture.y_stride..];
        let chroma_row = (y / 2) * picture.uv_stride;
        let dst_row = &mut bgra[y * w * 4..(y + 1) * w * 4];
        for x in 0..w {
            let chroma_x = x / 2;
            let y_value = i32::from(y_row[x]) - 16;
            let u_value = i32::from(picture.u[chroma_row + chroma_x]) - 128;
            let v_value = i32::from(picture.v[chroma_row + chroma_x]) - 128;
            let r = ((298 * y_value + 409 * v_value + 128) >> 8).clamp(0, 255) as u8;
            let g = ((298 * y_value - 100 * u_value - 208 * v_value + 128) >> 8)
                .clamp(0, 255) as u8;
            let b = ((298 * y_value + 516 * u_value + 128) >> 8).clamp(0, 255) as u8;
            let pixel = &mut dst_row[x * 4..x * 4 + 4];
            pixel[0] = b;
            pixel[1] = g;
            pixel[2] = r;
            pixel[3] = 255;
        }
    }

    let frame = VideoFrame {
        data: Arc::from(bgra),
        width,
        height,
        format: PixelFormat::Bgra32,
        timestamp,
    };
    frame.validate()?;
    Ok(frame)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::codec::Vp8Encoder;
    use crate::core::{VideoCodec, VideoEncodingConfig};

    fn bgra_frame(width: u32, height: u32, b: u8, g: u8, r: u8) -> VideoFrame {
        let mut data = vec![0u8; (width * height * 4) as usize];
        for pixel in data.chunks_exact_mut(4) {
            pixel[0] = b;
            pixel[1] = g;
            pixel[2] = r;
            pixel[3] = 255;
        }
        VideoFrame {
            data: Arc::from(data),
            width,
            height,
            format: PixelFormat::Bgra32,
            timestamp: MediaTimestamp::new(0, 1, 30),
        }
    }

    #[test]
    fn decodes_encoded_keyframe_to_bgra() {
        let mut encoder = Vp8Encoder::new(VideoEncodingConfig {
            codec: VideoCodec::Vp8,
            width: 64,
            height: 64,
            fps: 30,
            bitrate_bps: 500_000,
        })
        .expect("encoder");
        let mut decoder = Vp8Decoder::new();
        let input = bgra_frame(64, 64, 60, 120, 200);
        let encoded = encoder
            .encode(&input)
            .expect("encode")
            .expect("first frame is keyframe");
        let decoded = decoder
            .decode(&encoded.data, MediaTimestamp::new(0, 1, 30))
            .expect("decode")
            .expect("displayed frame");

        assert_eq!((decoded.width, decoded.height), (64, 64));
        assert_eq!(decoded.format, PixelFormat::Bgra32);
        assert_eq!(decoded.data.len(), 64 * 64 * 4);
        let pixel = &decoded.data[..4];
        assert!((i32::from(pixel[0]) - 60).abs() <= 20);
        assert!((i32::from(pixel[1]) - 120).abs() <= 20);
        assert!((i32::from(pixel[2]) - 200).abs() <= 20);
        assert_eq!(pixel[3], 255);
    }

    #[test]
    fn interframe_before_keyframe_is_rejected() {
        let mut decoder = Vp8Decoder::new();
        // A non-keyframe tag (bit 0 = 1) with version 0.
        let error = decoder
            .decode(&[0x01, 0x00, 0x00], MediaTimestamp::new(0, 1, 30))
            .expect_err("interframe without keyframe must fail");
        assert!(matches!(error, MediaError::Decoder(_)));
    }
}
