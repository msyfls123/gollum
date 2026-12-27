//! Remote audio packet jitter buffering, Opus decoding and mixing.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use crate::codec::OpusAudioDecoder;
use crate::core::{AUDIO_FRAME_SAMPLES, AudioFrame, MediaError};

/// Jitter buffer delay before starting playout for a peer.
pub const AUDIO_JITTER_BUFFER_DELAY: Duration = Duration::from_millis(40);
/// Maximum number of packet-loss-concealment frames emitted for one sequence
/// gap before jumping to the next available packet.
pub const MAX_CONCEALMENT_FRAMES: u32 = 4;
/// Number of concealment frames emitted when the peer stops sending packets
/// before we consider the peer audio inactive.
const MAX_TRAILING_CONCEALMENT: u32 = 5;

/// One Opus RTP payload received from a remote peer.
#[derive(Debug, Clone)]
pub struct RemoteAudioPacket {
    pub sequence_number: u16,
    pub timestamp: u32,
    pub payload: Arc<[u8]>,
}

impl RemoteAudioPacket {
    pub fn new(sequence_number: u16, timestamp: u32, payload: impl Into<Arc<[u8]>>) -> Self {
        Self {
            sequence_number,
            timestamp,
            payload: payload.into(),
        }
    }
}

struct PeerAudioState {
    decoder: OpusAudioDecoder,
    packets: BTreeMap<u64, (Instant, RemoteAudioPacket)>,
    highest_seq: Option<u64>,
    next_seq: Option<u64>,
    ready_at: Option<Instant>,
    started: bool,
    trailing_concealment: u32,
}

impl PeerAudioState {
    fn new() -> Result<Self, MediaError> {
        Ok(Self {
            decoder: OpusAudioDecoder::new()?,
            packets: BTreeMap::new(),
            highest_seq: None,
            next_seq: None,
            ready_at: None,
            started: false,
            trailing_concealment: 0,
        })
    }

    fn extend_sequence(&mut self, sequence: u16) -> u64 {
        let Some(highest) = self.highest_seq else {
            let extended = u64::from(sequence);
            self.highest_seq = Some(extended);
            return extended;
        };
        let raw_highest = highest as u16;
        let difference = sequence.wrapping_sub(raw_highest) as i16;
        let extended = (highest as i64 + i64::from(difference)).max(0) as u64;
        self.highest_seq = Some(highest.max(extended));
        extended
    }

    fn push_packet(&mut self, packet: RemoteAudioPacket, now: Instant) {
        let sequence = self.extend_sequence(packet.sequence_number);
        self.packets.entry(sequence).or_insert((now, packet));
        if self.packets.len() > 128 {
            // Bound reorder buffering; drop the oldest stale packet.
            if let Some(first) = self.packets.keys().next().copied() {
                self.packets.remove(&first);
            }
        }
    }

    fn is_active(&self) -> bool {
        self.started
    }

    fn tick(&mut self, now: Instant) -> Option<AudioFrame> {
        if self.packets.is_empty() {
            if self.started && self.trailing_concealment < MAX_TRAILING_CONCEALMENT {
                self.trailing_concealment += 1;
                return self.decoder.decode_plc().ok();
            }
            self.started = false;
            self.next_seq = None;
            self.ready_at = None;
            self.trailing_concealment = 0;
            return None;
        }

        self.trailing_concealment = 0;
        if self.next_seq.is_none() {
            let first = *self.packets.keys().next()?;
            self.next_seq = Some(first);
            self.ready_at = Some(now + AUDIO_JITTER_BUFFER_DELAY);
            self.started = true;
            return None;
        }
        if let Some(ready_at) = self.ready_at
            && now < ready_at
        {
            return None;
        }
        self.ready_at = None;

        let expected = self.next_seq?;
        if self.packets.contains_key(&expected) {
            let (_, packet) = self.packets.remove(&expected)?;
            self.next_seq = Some(expected + 1);
            return Some(self.decoder.decode(&packet.payload).ok()?);
        }

        let next_available = *self.packets.keys().next()?;
        if next_available > expected {
            let gap = next_available - expected;
            if gap <= u64::from(MAX_CONCEALMENT_FRAMES) {
                self.next_seq = Some(expected + 1);
                return self.decoder.decode_plc().ok();
            }
            // Lost too many packets to conceal; resynchronise to the next one.
            self.next_seq = Some(next_available);
            return self.tick(now);
        }
        None
    }
}

/// Mixes decoded audio from all remote peers into continuous 20 ms stereo
/// frames. Each call to [`RemoteAudioMixer::tick`] should run on a 20 ms
/// clock; frames from peers with missing packets use Opus PLC.
pub struct RemoteAudioMixer {
    peers: BTreeMap<String, PeerAudioState>,
}

impl RemoteAudioMixer {
    pub fn new() -> Self {
        Self {
            peers: BTreeMap::new(),
        }
    }

    pub fn push_packet(&mut self, user_id: &str, packet: RemoteAudioPacket, now: Instant) {
        if let Some(state) = self.peers.get_mut(user_id) {
            state.push_packet(packet, now);
            return;
        }
        if let Ok(mut state) = PeerAudioState::new() {
            state.push_packet(packet, now);
            self.peers.insert(user_id.to_string(), state);
        }
    }

    /// Removes a peer and releases its Opus decoder state.
    pub fn remove_peer(&mut self, user_id: &str) {
        self.peers.remove(user_id);
    }

    /// Removes all peer decoder and jitter buffer state.
    pub fn clear(&mut self) {
        self.peers.clear();
    }

    pub fn is_empty(&self) -> bool {
        self.peers.is_empty()
    }

    /// Advances one 20 ms audio clock tick and returns a mixed frame when at
    /// least one peer is actively playing audio.
    pub fn tick(&mut self, now: Instant) -> Option<AudioFrame> {
        let mut mixed = vec![0.0_f32; AUDIO_FRAME_SAMPLES];
        let mut active = false;
        for state in self.peers.values_mut() {
            if state.is_active() {
                active = true;
            }
            if let Some(frame) = state.tick(now) {
                active = true;
                for (output, sample) in mixed.iter_mut().zip(frame.data.iter()) {
                    *output = (*output + *sample).clamp(-1.0, 1.0);
                }
            }
        }
        active.then(|| AudioFrame::stereo_48k(mixed))
    }
}

impl Default for RemoteAudioMixer {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::codec::OpusAudioEncoder;
    use crate::core::{AUDIO_FRAME_SAMPLES_PER_CHANNEL, AUDIO_SAMPLE_RATE};

    fn sine_frame() -> AudioFrame {
        let mut data = Vec::with_capacity(AUDIO_FRAME_SAMPLES_PER_CHANNEL * 2);
        for index in 0..AUDIO_FRAME_SAMPLES_PER_CHANNEL {
            let sample = 0.4
                * (2.0 * std::f32::consts::PI * 440.0 * index as f32 / AUDIO_SAMPLE_RATE as f32)
                    .sin();
            data.push(sample);
            data.push(sample);
        }
        AudioFrame::stereo_48k(data)
    }

    #[test]
    fn decodes_and_mixes_remote_packets_after_jitter_delay() {
        let mut encoder = OpusAudioEncoder::new(32_000).expect("encoder");
        let mut mixer = RemoteAudioMixer::new();
        let start = Instant::now();
        for sequence in 0..4_u16 {
            let encoded = encoder.encode(&sine_frame()).expect("encode");
            mixer.push_packet(
                "peer_a",
                RemoteAudioPacket::new(sequence, u32::from(sequence) * 960, encoded.data),
                start,
            );
        }

        let mut now = start;
        let mut audible_frames = 0;
        for _ in 0..15 {
            if let Some(frame) = mixer.tick(now) {
                assert_eq!(frame.data.len(), AUDIO_FRAME_SAMPLES);
                if frame.rms() > 0.01 {
                    audible_frames += 1;
                }
            }
            now += Duration::from_millis(20);
        }
        assert!(
            audible_frames >= 3,
            "decoded mix should carry audible audio (got {audible_frames} frames)"
        );
    }

    #[test]
    fn conceals_missing_sequence_numbers() {
        let mut encoder = OpusAudioEncoder::new(32_000).expect("encoder");
        let mut mixer = RemoteAudioMixer::new();
        let start = Instant::now();
        let first = encoder.encode(&sine_frame()).expect("encode");
        let third = encoder.encode(&sine_frame()).expect("encode");
        mixer.push_packet(
            "peer_a",
            RemoteAudioPacket::new(1, 0, first.data),
            start,
        );
        mixer.push_packet(
            "peer_a",
            RemoteAudioPacket::new(3, 1920, third.data),
            start,
        );

        assert!(mixer.tick(start).is_none());
        let mut now = start + AUDIO_JITTER_BUFFER_DELAY;
        let frame_one = mixer.tick(now).expect("first frame");
        assert_eq!(frame_one.data.len(), AUDIO_FRAME_SAMPLES);
        now += Duration::from_millis(20);
        let concealed = mixer.tick(now).expect("plc frame");
        assert_eq!(concealed.data.len(), AUDIO_FRAME_SAMPLES);
        now += Duration::from_millis(20);
        let frame_three = mixer.tick(now).expect("third frame");
        assert_eq!(frame_three.data.len(), AUDIO_FRAME_SAMPLES);
    }

    #[test]
    fn remove_peer_releases_decoder_state() {
        let mut encoder = OpusAudioEncoder::new(32_000).expect("encoder");
        let mut mixer = RemoteAudioMixer::new();
        let start = Instant::now();
        let encoded = encoder.encode(&sine_frame()).expect("encode");
        mixer.push_packet(
            "peer_a",
            RemoteAudioPacket::new(0, 0, encoded.data),
            start,
        );
        assert!(!mixer.is_empty());
        mixer.remove_peer("peer_a");
        assert!(mixer.is_empty());
        assert!(mixer.tick(start + AUDIO_JITTER_BUFFER_DELAY).is_none());
    }
}
