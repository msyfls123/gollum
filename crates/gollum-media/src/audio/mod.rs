//! Independent audio capture, playback, format conversion and remote audio
//! mixing.
//!
//! Audio is modelled separately from the video pipeline: it uses its own
//! 20 ms frames, continuous clocked mixing instead of latest-frame semantics,
//! and never shares queues with [`crate::core::VideoFrame`].

mod converter;
#[cfg(feature = "audio")]
mod input;
#[cfg(feature = "opus")]
mod mixer;
#[cfg(feature = "audio")]
mod output;

use thiserror::Error;

pub use converter::{AudioFormatConverter, StereoResampler};
#[cfg(feature = "audio")]
pub use input::{AudioCaptureConfig, AudioCaptureSession};
#[cfg(feature = "opus")]
pub use mixer::{RemoteAudioMixer, RemoteAudioPacket};
#[cfg(feature = "audio")]
pub use output::AudioPlayback;

pub use crate::core::{
    AUDIO_CHANNELS, AUDIO_FRAME_DURATION, AUDIO_FRAME_SAMPLES, AUDIO_FRAME_SAMPLES_PER_CHANNEL,
    AUDIO_SAMPLE_RATE, AudioFrame,
};

/// Errors produced by audio device access.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum AudioError {
    #[error("No audio input device was found")]
    NoInputDevice,
    #[error("No audio output device was found")]
    NoOutputDevice,
    #[error("Unsupported audio sample format: {0}")]
    UnsupportedSampleFormat(String),
    #[error("Audio device error: {0}")]
    Device(String),
    #[error("Audio device did not start in time")]
    StartTimeout,
}
