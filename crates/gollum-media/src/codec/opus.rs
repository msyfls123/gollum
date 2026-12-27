//! Opus audio codec backed by the pure-Rust `opus-rs` crate.
//!
//! Call audio uses 48 kHz stereo 20 ms frames. Using a pure-Rust Opus encoder
//! and decoder keeps macOS and Windows builds free of native libopus,
//! CMake and pkg-config requirements, matching the pure-Rust VP8 stack.

use opus_rs::{Application, OpusDecoder as RawOpusDecoder, OpusEncoder as RawOpusEncoder, Signal};

use crate::core::{
    AUDIO_CHANNELS, AUDIO_FRAME_DURATION, AUDIO_FRAME_SAMPLES, AUDIO_FRAME_SAMPLES_PER_CHANNEL,
    AUDIO_SAMPLE_RATE, AudioFrame, EncodedAudioFrame, MediaError,
};

/// Default Opus bitrate for call audio. Audio is prioritised over video under
/// congestion, so a fixed, low bandwidth budget keeps speech reliable even
/// when video has to degrade or pause.
pub const OPUS_AUDIO_BITRATE_BPS: u32 = 32_000;

/// Assumed packet loss percentage for Opus in-band FEC and rate control.
pub const OPUS_EXPECTED_PACKET_LOSS_PERCENT: i32 = 10;

const OPUS_MAX_PACKET_BYTES: usize = 1276;

/// Realtime Opus encoder for 48 kHz stereo 20 ms frames.
pub struct OpusAudioEncoder {
    encoder: RawOpusEncoder,
}

impl OpusAudioEncoder {
    pub fn new(bitrate_bps: u32) -> Result<Self, MediaError> {
        let mut encoder = RawOpusEncoder::new(
            AUDIO_SAMPLE_RATE as i32,
            usize::from(AUDIO_CHANNELS),
            Application::Voip,
        )
        .map_err(|error| MediaError::Encoder(error.to_string()))?;
        encoder.bitrate_bps = bitrate_bps.max(6_000) as i32;
        encoder.use_cbr = true;
        encoder.use_inband_fec = true;
        encoder.packet_loss_perc = OPUS_EXPECTED_PACKET_LOSS_PERCENT;
        encoder.complexity = 5;
        encoder.set_signal(Signal::Voice);
        encoder.set_dtx(false);
        Ok(Self { encoder })
    }

    pub fn bitrate_bps(&self) -> u32 {
        self.encoder.bitrate_bps.max(0) as u32
    }

    pub fn encode(&mut self, frame: &AudioFrame) -> Result<EncodedAudioFrame, MediaError> {
        frame.validate()?;
        if frame.channels != AUDIO_CHANNELS
            || frame.data.len() != AUDIO_FRAME_SAMPLES
        {
            return Err(MediaError::InvalidFormat(
                "Opus encoder expects 20 ms 48 kHz stereo frames",
            ));
        }
        let mut output = [0_u8; OPUS_MAX_PACKET_BYTES];
        let bytes = self
            .encoder
            .encode(
                frame.data.as_ref(),
                AUDIO_FRAME_SAMPLES_PER_CHANNEL,
                &mut output,
            )
            .map_err(|error| MediaError::Encoder(error.to_string()))?;
        Ok(EncodedAudioFrame {
            data: std::sync::Arc::from(&output[..bytes]),
            duration: AUDIO_FRAME_DURATION,
        })
    }
}

/// Realtime Opus decoder producing 48 kHz stereo 20 ms frames.
pub struct OpusAudioDecoder {
    decoder: RawOpusDecoder,
}

impl OpusAudioDecoder {
    pub fn new() -> Result<Self, MediaError> {
        let decoder = RawOpusDecoder::new(
            AUDIO_SAMPLE_RATE as i32,
            usize::from(AUDIO_CHANNELS),
        )
        .map_err(|error| MediaError::Decoder(error.to_string()))?;
        Ok(Self { decoder })
    }

    /// Decodes one Opus packet. Output is always a 20 ms stereo frame; short
    /// packets are zero-padded to the 20 ms frame boundary.
    pub fn decode(&mut self, packet: &[u8]) -> Result<AudioFrame, MediaError> {
        let mut pcm = vec![0.0_f32; AUDIO_FRAME_SAMPLES];
        self.decoder
            .decode(
                packet,
                AUDIO_FRAME_SAMPLES_PER_CHANNEL,
                &mut pcm,
            )
            .map_err(|error| MediaError::Decoder(error.to_string()))?;
        Ok(AudioFrame::stereo_48k(pcm))
    }

    /// Conceals a lost packet using Opus packet loss concealment.
    pub fn decode_plc(&mut self) -> Result<AudioFrame, MediaError> {
        self.decode(&[])
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::MediaError;

    fn sine_frame(frequency: f32) -> AudioFrame {
        let mut data = Vec::with_capacity(AUDIO_FRAME_SAMPLES);
        for index in 0..AUDIO_FRAME_SAMPLES_PER_CHANNEL {
            let phase = 2.0 * std::f32::consts::PI * frequency * index as f32
                / AUDIO_SAMPLE_RATE as f32;
            let sample = 0.4 * phase.sin();
            data.push(sample);
            data.push(sample);
        }
        AudioFrame::stereo_48k(data)
    }

    #[test]
    fn encodes_and_decodes_audio_frames() {
        let mut encoder = OpusAudioEncoder::new(OPUS_AUDIO_BITRATE_BPS).expect("encoder");
        let mut decoder = OpusAudioDecoder::new().expect("decoder");
        let mut last = None;
        for _ in 0..8 {
            let encoded = encoder.encode(&sine_frame(440.0)).expect("encode");
            assert!(!encoded.data.is_empty());
            assert_eq!(encoded.duration, AUDIO_FRAME_DURATION);
            last = Some(decoder.decode(&encoded.data).expect("decode"));
        }
        let decoded = last.expect("decoded frame");
        assert_eq!(decoded.sample_rate, AUDIO_SAMPLE_RATE);
        assert_eq!(decoded.channels, AUDIO_CHANNELS);
        assert_eq!(decoded.data.len(), AUDIO_FRAME_SAMPLES);
        assert!(decoded.rms() > 0.05, "decoded audio should not be silent");
    }

    #[test]
    fn rejects_non_stereo_frames() {
        let mut encoder = OpusAudioEncoder::new(OPUS_AUDIO_BITRATE_BPS).expect("encoder");
        let frame = AudioFrame {
            data: std::sync::Arc::from(vec![0.0_f32; AUDIO_FRAME_SAMPLES_PER_CHANNEL]),
            sample_rate: AUDIO_SAMPLE_RATE,
            channels: 1,
        };
        assert!(matches!(
            encoder.encode(&frame),
            Err(MediaError::InvalidFormat(_))
        ));
    }

    #[test]
    fn packet_loss_concealment_succeeds_after_audio() {
        let mut encoder = OpusAudioEncoder::new(OPUS_AUDIO_BITRATE_BPS).expect("encoder");
        let mut decoder = OpusAudioDecoder::new().expect("decoder");
        let encoded = encoder.encode(&sine_frame(300.0)).expect("encode");
        decoder.decode(&encoded.data).expect("decode");
        let concealed = decoder.decode_plc().expect("plc");
        assert_eq!(concealed.data.len(), AUDIO_FRAME_SAMPLES);
    }
}
