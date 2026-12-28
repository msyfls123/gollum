//! Fan-out from a capture source to preview and encoder consumers.
//!
//! Preview uses a `watch` slot with latest-frame semantics so a slow UI never
//! accumulates stale frames. The encoder input is a bounded `mpsc` queue that
//! drops incoming frames when full instead of blocking the capture thread.

use std::sync::Arc;

use crate::core::{PixelFormat, VideoFrame};
use tokio::sync::{mpsc, watch};

/// Backpressure policy for the bounded encoder input queue.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EncoderQueuePolicy {
    /// If the queue is full, discard the incoming frame immediately.
    DropIncoming,
}

/// Report returned by [`VideoFanout::publish`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PublishReport {
    /// Whether at least one preview receiver existed for the published frame.
    pub preview_updated: bool,
    /// Whether the frame entered the bounded encoder queue.
    pub encoder_enqueued: bool,
}

/// Fan-out point owned by the capture producer.
pub struct VideoFanout {
    preview_tx: watch::Sender<Option<VideoFrame>>,
    encoder_tx: mpsc::Sender<VideoFrame>,
}

/// Consumer ends returned when a [`VideoFanout`] is created.
pub struct VideoConsumers {
    pub preview_rx: watch::Receiver<Option<VideoFrame>>,
    pub encoder_rx: mpsc::Receiver<VideoFrame>,
}

impl VideoFanout {
    /// Creates a fan-out point with a bounded encoder queue capacity.
    ///
    /// The capacity is clamped to at least one frame.
    pub fn new(encoder_capacity: usize) -> (Self, VideoConsumers) {
        let (preview_tx, preview_rx) = watch::channel(None);
        let (encoder_tx, encoder_rx) = mpsc::channel(encoder_capacity.max(1));

        (
            Self {
                preview_tx,
                encoder_tx,
            },
            VideoConsumers {
                preview_rx,
                encoder_rx,
            },
        )
    }

    /// Publishes to the latest-frame preview slot and attempts to enqueue a
    /// frame for encoding. This method never waits for downstream consumers.
    pub fn publish(&self, frame: VideoFrame, _policy: EncoderQueuePolicy) -> PublishReport {
        let preview_updated = self.preview_tx.receiver_count() > 0;
        self.preview_tx.send_replace(Some(frame.clone()));
        let encoder_enqueued = self.encoder_tx.try_send(frame).is_ok();

        PublishReport {
            preview_updated,
            encoder_enqueued,
        }
    }
}

/// Target dimensions that fit `width x height` inside `max_short_side`,
/// preserving the aspect ratio and keeping both sides even (VP8 requires even
/// dimensions).
pub fn dimensions_for_short_side(width: u32, height: u32, max_short_side: u32) -> (u32, u32) {
    if width == 0 || height == 0 || max_short_side == 0 {
        return (width, height);
    }
    let short_side = width.min(height);
    if short_side <= max_short_side {
        return (width, height);
    }
    let scale = f64::from(max_short_side) / f64::from(short_side);
    let target_width = round_even(f64::from(width) * scale).max(2);
    let target_height = round_even(f64::from(height) * scale).max(2);
    (target_width, target_height)
}

fn round_even(value: f64) -> u32 {
    let rounded = value.round() as u32;
    if rounded.is_multiple_of(2) {
        rounded
    } else {
        rounded + 1
    }
}

/// Downsamples a BGRA32 frame so its short side is at most `max_short_side`.
/// Returns a clone of the frame when it already fits or uses another format.
/// Nearest-neighbour sampling keeps the real-time path allocation-light.
pub fn scale_frame_to_short_side(frame: &VideoFrame, max_short_side: u32) -> VideoFrame {
    let (target_width, target_height) =
        dimensions_for_short_side(frame.width, frame.height, max_short_side);
    if (target_width == frame.width && target_height == frame.height)
        || frame.format != PixelFormat::Bgra32
    {
        return frame.clone();
    }
    let src_stride = frame.width as usize * 4;
    let expected = src_stride.saturating_mul(frame.height as usize);
    if frame.data.len() < expected {
        return frame.clone();
    }
    let dst_stride = target_width as usize * 4;
    let mut data = vec![0u8; dst_stride * target_height as usize];
    for y in 0..target_height {
        let src_y = ((u64::from(y) * u64::from(frame.height)) / u64::from(target_height)) as usize;
        let src_row = &frame.data[src_y * src_stride..(src_y + 1) * src_stride];
        let dst_row = &mut data[y as usize * dst_stride..(y as usize + 1) * dst_stride];
        for x in 0..target_width {
            let src_x = ((u64::from(x) * u64::from(frame.width)) / u64::from(target_width)) as usize;
            dst_row[x as usize * 4..x as usize * 4 + 4]
                .copy_from_slice(&src_row[src_x * 4..src_x * 4 + 4]);
        }
    }
    VideoFrame {
        data: Arc::from(data),
        width: target_width,
        height: target_height,
        format: frame.format,
        timestamp: frame.timestamp,
    }
}


#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::{MediaTimestamp, PixelFormat};
    use std::sync::Arc;

    fn frame(pts: u64) -> VideoFrame {
        VideoFrame {
            data: Arc::from([1_u8, 2, 3]),
            width: 1,
            height: 1,
            format: PixelFormat::Rgb24,
            timestamp: MediaTimestamp::new(pts, 1, 30),
        }
    }

    #[test]
    fn preview_keeps_latest_frame() {
        let (fanout, consumers) = VideoFanout::new(1);
        let first = fanout.publish(frame(1), EncoderQueuePolicy::DropIncoming);
        let second = fanout.publish(frame(2), EncoderQueuePolicy::DropIncoming);

        assert!(first.preview_updated);
        assert!(second.preview_updated);
        let latest = consumers.preview_rx.borrow().clone().unwrap();
        assert_eq!(latest.timestamp.pts, 2);
    }

    #[test]
    fn encoder_queue_is_bounded_and_non_blocking() {
        let (fanout, mut consumers) = VideoFanout::new(1);
        let first = fanout.publish(frame(1), EncoderQueuePolicy::DropIncoming);
        let second = fanout.publish(frame(2), EncoderQueuePolicy::DropIncoming);

        assert!(first.encoder_enqueued);
        assert!(!second.encoder_enqueued);
        assert_eq!(consumers.encoder_rx.try_recv().unwrap().timestamp.pts, 1);
        assert!(consumers.encoder_rx.try_recv().is_err());
    }

    #[test]
    fn preview_without_receivers_reports_not_updated() {
        let (fanout, consumers) = VideoFanout::new(1);
        drop(consumers);
        let report = fanout.publish(frame(1), EncoderQueuePolicy::DropIncoming);
        assert!(!report.preview_updated);
        assert!(!report.encoder_enqueued);
    }

    #[test]
    fn dimensions_fit_short_side_with_even_sides() {
        assert_eq!(dimensions_for_short_side(960, 720, 480), (640, 480));
        assert_eq!(dimensions_for_short_side(1280, 720, 480), (854, 480));
        assert_eq!(dimensions_for_short_side(720, 960, 480), (480, 640));
        assert_eq!(dimensions_for_short_side(960, 720, 720), (960, 720));
        assert_eq!(dimensions_for_short_side(640, 480, 720), (640, 480));
    }

    #[test]
    fn scaling_downsampling_preserves_corner_pixels() {
        let width = 4u32;
        let height = 4u32;
        let mut data = vec![0u8; (width * height * 4) as usize];
        for y in 0..height {
            for x in 0..width {
                let index = ((y * width + x) * 4) as usize;
                data[index] = (x * 10) as u8;
                data[index + 1] = (y * 10) as u8;
                data[index + 2] = 7;
                data[index + 3] = 255;
            }
        }
        let original = VideoFrame {
            data: Arc::from(data),
            width,
            height,
            format: PixelFormat::Bgra32,
            timestamp: MediaTimestamp::new(1, 1, 30),
        };
        let scaled = scale_frame_to_short_side(&original, 2);
        assert_eq!((scaled.width, scaled.height), (2, 2));
        assert_eq!(scaled.data.len(), 16);
        assert_eq!(&scaled.data[0..4], &[0, 0, 7, 255]);
        assert_eq!(&scaled.data[12..16], &[20, 20, 7, 255]);
    }
}
