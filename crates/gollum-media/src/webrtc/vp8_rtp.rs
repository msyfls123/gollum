//! VP8 RTP depacketization and access-unit assembly for remote video.
//!
//! Remote video arrives as RTP packets carrying the RFC 7741 VP8 payload
//! descriptor. Packets are assembled into complete raw VP8 frames (starting at
//! the frame tag) for [`crate::codec::Vp8Decoder`]. Loss or discontinuities
//! discard the partial frame and flag that a keyframe should be requested.

use rtc::rtp::codec::vp8::Vp8Packet;
use rtc::rtp::packet::Packet;
use rtc::rtp::packetizer::Depacketizer;

use crate::core::MediaTimestamp;

/// One complete VP8 access unit recovered from RTP packets.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Vp8AccessUnit {
    pub data: Vec<u8>,
    pub timestamp: MediaTimestamp,
}

/// Reassembles VP8 RTP packets into access units.
#[derive(Debug, Default)]
pub struct Vp8RtpAssembler {
    buffer: Vec<u8>,
    in_frame: bool,
    expected_seq: Option<u16>,
    rtp_timestamp: u32,
    needs_keyframe: bool,
}

impl Vp8RtpAssembler {
    pub fn new() -> Self {
        Self::default()
    }

    /// Returns whether a discontinuity/keyframe need was detected since the
    /// last call to [`Self::take_needs_keyframe`].
    pub fn take_needs_keyframe(&mut self) -> bool {
        std::mem::take(&mut self.needs_keyframe)
    }

    /// Drops any partially assembled frame.
    pub fn reset(&mut self) {
        self.buffer.clear();
        self.in_frame = false;
        self.expected_seq = None;
    }

    /// Feeds one RTP packet and returns a complete VP8 frame when the marker
    /// bit closes the current picture.
    pub fn push_packet(&mut self, packet: &Packet) -> Option<Vp8AccessUnit> {
        // Use a fresh descriptor parser per packet: the crate parser keeps
        // optional-field flags between calls, which can misparse a packet
        // without extended controls after one that had them.
        let mut vp8 = Vp8Packet::default();
        let payload = match vp8.depacketize(&packet.payload) {
            Ok(payload) => payload,
            Err(_) => {
                self.reset();
                self.needs_keyframe = true;
                return None;
            }
        };

        let sequence = packet.header.sequence_number;
        let start = vp8.s == 1;
        if start {
            if self.in_frame {
                self.needs_keyframe = true;
            }
            self.buffer.clear();
            self.buffer.extend_from_slice(&payload);
            self.in_frame = true;
            self.rtp_timestamp = packet.header.timestamp;
            self.expected_seq = Some(sequence.wrapping_add(1));
        } else {
            if !self.in_frame {
                return None;
            }
            if self
                .expected_seq
                .is_some_and(|expected| expected != sequence)
            {
                self.reset();
                self.needs_keyframe = true;
                return None;
            }
            self.buffer.extend_from_slice(&payload);
            self.expected_seq = Some(sequence.wrapping_add(1));
        }

        if !packet.header.marker {
            return None;
        }

        self.in_frame = false;
        self.expected_seq = None;
        if self.buffer.is_empty() {
            return None;
        }
        let data = std::mem::take(&mut self.buffer);
        Some(Vp8AccessUnit {
            data,
            timestamp: MediaTimestamp::new(u64::from(self.rtp_timestamp), 1, 90_000),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use bytes::Bytes;
    use rtc::rtp::header::Header;

    fn packet(sequence: u16, marker: bool, start: bool, body: &[u8]) -> Packet {
        let mut payload = Vec::with_capacity(body.len() + 1);
        payload.push(if start { 0x10 } else { 0x00 });
        payload.extend_from_slice(body);
        Packet {
            header: Header {
                version: 2,
                marker,
                payload_type: 96,
                sequence_number: sequence,
                timestamp: 90_000,
                ssrc: 7,
                ..Default::default()
            },
            payload: Bytes::from(payload),
        }
    }

    #[test]
    fn assembles_packets_until_marker() {
        let mut assembler = Vp8RtpAssembler::new();
        assert!(assembler.push_packet(&packet(10, false, true, b"abc")).is_none());
        let unit = assembler
            .push_packet(&packet(11, true, false, b"def"))
            .expect("frame closed by marker");
        assert_eq!(unit.data, b"abcdef");
        assert_eq!(unit.timestamp, MediaTimestamp::new(90_000, 1, 90_000));
        let next = assembler
            .push_packet(&packet(12, true, true, b"next"))
            .expect("single packet frame");
        assert_eq!(next.data, b"next");
        assert!(!assembler.take_needs_keyframe());
    }

    #[test]
    fn sequence_gap_discards_partial_frame_and_requests_keyframe() {
        let mut assembler = Vp8RtpAssembler::new();
        assert!(assembler.push_packet(&packet(1, false, true, b"abc")).is_none());
        assert!(assembler.push_packet(&packet(3, true, false, b"def")).is_none());
        assert!(assembler.take_needs_keyframe());
        assert!(assembler.push_packet(&packet(4, true, false, b"ghi")).is_none());
        let unit = assembler
            .push_packet(&packet(5, true, true, b"next"))
            .expect("new frame after reset");
        assert_eq!(unit.data, b"next");
    }

    #[test]
    fn continuation_without_start_is_ignored() {
        let mut assembler = Vp8RtpAssembler::new();
        assert!(assembler.push_packet(&packet(1, true, false, b"abc")).is_none());
        assert!(!assembler.take_needs_keyframe());
    }
}
