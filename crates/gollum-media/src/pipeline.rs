//! Fan-out from a capture source to preview and encoder consumers.
//!
//! Preview uses a `watch` slot with latest-frame semantics so a slow UI never
//! accumulates stale frames. The encoder input is a bounded `mpsc` queue that
//! drops incoming frames when full instead of blocking the capture thread.

use crate::core::VideoFrame;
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
}
