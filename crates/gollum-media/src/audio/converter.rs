//! Pure-Rust audio format conversion helpers.
//!
//! Device audio is converted to the call audio format: 48 kHz stereo
//! interleaved f32, chunked into 20 ms [`AudioFrame`]s. The helpers are kept
//! independent from `cpal` so they can be unit tested without audio hardware.

use crate::core::{AUDIO_FRAME_SAMPLES, AUDIO_SAMPLE_RATE, AudioFrame};

/// Streaming linear stereo resampler.
///
/// Input and output are interleaved stereo frames. The resampler keeps one
/// input frame for interpolation across chunk boundaries.
#[derive(Debug, Clone)]
pub struct StereoResampler {
    ratio: f64,
    position: f64,
    input: Vec<[f32; 2]>,
}

impl StereoResampler {
    /// Creates a resampler converting audio from `input_rate` to `output_rate`.
    pub fn new(input_rate: u32, output_rate: u32) -> Self {
        let ratio = if output_rate == 0 {
            1.0
        } else {
            input_rate.max(1) as f64 / output_rate as f64
        };
        Self {
            ratio,
            position: 0.0,
            input: Vec::new(),
        }
    }

    /// Feeds interleaved stereo input frames and appends resampled stereo
    /// frames to `out`.
    pub fn push_stereo(&mut self, input: &[[f32; 2]], out: &mut Vec<[f32; 2]>) {
        if input.is_empty() {
            return;
        }
        self.input.extend_from_slice(input);
        if self.ratio == 1.0 {
            out.extend_from_slice(&self.input);
            self.input.clear();
            self.position = 0.0;
            return;
        }
        while self.position + 1.0 < self.input.len() as f64 {
            let index = self.position.floor() as usize;
            let fraction = (self.position - index as f64) as f32;
            let first = self.input[index];
            let second = self.input[index + 1];
            out.push([
                first[0] + (second[0] - first[0]) * fraction,
                first[1] + (second[1] - first[1]) * fraction,
            ]);
            self.position += self.ratio;
        }
        let consumed = self.position.floor() as usize;
        if consumed > 0 {
            let keep_from = consumed.min(self.input.len().saturating_sub(1));
            self.input.drain(0..keep_from);
            self.position -= keep_from as f64;
        }
    }
}

/// Converts arbitrary device channel counts and sample rates into continuous
/// 20 ms 48 kHz stereo [`AudioFrame`]s.
#[derive(Debug, Clone)]
pub struct AudioFormatConverter {
    input_channels: u16,
    resampler: StereoResampler,
    pending: Vec<f32>,
}

impl AudioFormatConverter {
    pub fn new(input_channels: u16, input_rate: u32) -> Self {
        Self {
            input_channels: input_channels.max(1),
            resampler: StereoResampler::new(input_rate, AUDIO_SAMPLE_RATE),
            pending: Vec::new(),
        }
    }

    /// Feeds interleaved device samples and returns every completed 20 ms
    /// stereo frame.
    pub fn push(&mut self, samples: &[f32]) -> Vec<AudioFrame> {
        let channels = usize::from(self.input_channels);
        if channels == 0 || samples.is_empty() {
            return Vec::new();
        }
        let input_frames = samples.len() / channels;
        let mut stereo = Vec::with_capacity(input_frames);
        for frame in samples.chunks_exact(channels) {
            stereo.push(match channels {
                1 => [frame[0], frame[0]],
                _ => [frame[0], frame[1]],
            });
        }
        let mut resampled = Vec::new();
        self.resampler.push_stereo(&stereo, &mut resampled);
        for frame in resampled {
            self.pending.push(frame[0]);
            self.pending.push(frame[1]);
        }
        let mut frames = Vec::new();
        while self.pending.len() >= AUDIO_FRAME_SAMPLES {
            let chunk: Vec<f32> = self.pending.drain(0..AUDIO_FRAME_SAMPLES).collect();
            frames.push(AudioFrame::stereo_48k(chunk));
        }
        frames
    }
}

/// Converts a stereo 48 kHz frame to an arbitrary device channel count and
/// sample rate using the supplied resampler, appending interleaved device
/// samples to `out`.
#[cfg(feature = "audio")]
pub(crate) fn frame_to_device_rate(
    resampler: &mut StereoResampler,
    frame: &AudioFrame,
    output_channels: u16,
    out: &mut Vec<f32>,
) {
    let input = stereo_pairs(frame);
    let mut resampled = Vec::new();
    resampler.push_stereo(&input, &mut resampled);
    for [left, right] in resampled {
        match output_channels {
            1 => out.push((left + right) * 0.5),
            _ => {
                out.push(left);
                out.push(right);
            }
        }
    }
}

#[cfg(feature = "audio")]
fn stereo_pairs(frame: &AudioFrame) -> Vec<[f32; 2]> {
    let channels = usize::from(frame.channels.max(1));
    frame
        .data
        .chunks_exact(channels)
        .map(|samples| match samples {
            [left] => [*left, *left],
            [left, right] => [*left, *right],
            _ => [samples[0], samples[1]],
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::{AUDIO_CHANNELS, AUDIO_FRAME_SAMPLES_PER_CHANNEL};

    fn stereo_sine(frames: usize, rate: u32, frequency: f32) -> Vec<f32> {
        let mut samples = Vec::with_capacity(frames * 2);
        for index in 0..frames {
            let sample =
                0.5 * (2.0 * std::f32::consts::PI * frequency * index as f32 / rate as f32).sin();
            samples.push(sample);
            samples.push(sample);
        }
        samples
    }

    #[test]
    fn converts_stereo_48k_into_exact_frames() {
        let mut converter = AudioFormatConverter::new(AUDIO_CHANNELS, AUDIO_SAMPLE_RATE);
        let input = stereo_sine(AUDIO_FRAME_SAMPLES_PER_CHANNEL * 3, AUDIO_SAMPLE_RATE, 440.0);
        let frames = converter.push(&input);
        assert_eq!(frames.len(), 3);
        for frame in frames {
            assert_eq!(frame.sample_rate, AUDIO_SAMPLE_RATE);
            assert_eq!(frame.channels, AUDIO_CHANNELS);
            assert_eq!(frame.data.len(), AUDIO_FRAME_SAMPLES);
            assert!(frame.rms() > 0.05);
        }
    }

    #[test]
    fn duplicates_mono_input_into_stereo() {
        let mut converter = AudioFormatConverter::new(1, AUDIO_SAMPLE_RATE);
        let input: Vec<f32> = (0..AUDIO_FRAME_SAMPLES_PER_CHANNEL)
            .map(|index| if index % 2 == 0 { 0.5 } else { -0.5 })
            .collect();
        let frames = converter.push(&input);
        assert_eq!(frames.len(), 1);
        assert_eq!(frames[0].data[0], frames[0].data[1]);
        assert_eq!(frames[0].data[2], frames[0].data[3]);
    }

    #[test]
    fn resamples_44100_hz_to_48k_with_continuous_output() {
        let mut converter = AudioFormatConverter::new(2, 44_100);
        let input = stereo_sine(44_100, 44_100, 440.0);
        let mut frames = converter.push(&input);
        // Feed one second; the linear resampler keeps one frame for
        // interpolation, so 50 frames complete with a trailing partial chunk.
        assert!(frames.len() >= 49, "got {} frames", frames.len());
        assert!(frames.iter().all(|frame| frame.data.len() == AUDIO_FRAME_SAMPLES));
        frames.clear();
    }

    #[test]
    fn resampler_handles_chunk_boundaries() {
        let mut resampler = StereoResampler::new(24_000, 48_000);
        let input: Vec<[f32; 2]> = (0..480).map(|index| [index as f32, index as f32]).collect();
        let mut out = Vec::new();
        for chunk in input.chunks(200) {
            resampler.push_stereo(chunk, &mut out);
        }
        assert!(out.len() >= 900, "got {}", out.len());
        assert!(out.windows(2).all(|window| window[1][0] >= window[0][0]));
    }
}
