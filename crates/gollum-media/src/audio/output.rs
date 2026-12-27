//! Remote audio playback on a dedicated OS thread via `cpal`.

use std::collections::VecDeque;
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{FromSample, SampleFormat, SizedSample};

use super::converter::{StereoResampler, frame_to_device_rate};
use super::AudioError;
use crate::core::{AUDIO_SAMPLE_RATE, AudioFrame};

const MAX_PLAYBACK_SECONDS: usize = 2;

#[derive(Debug, Clone, Copy)]
struct OutputFormat {
    sample_rate: u32,
    channels: u16,
}

struct PlaybackShared {
    queue: VecDeque<f32>,
    max_samples: usize,
}

/// Plays decoded remote 48 kHz stereo audio frames through the default output
/// device. Frames are resampled to the device format and queued in a bounded
/// ring; underruns play silence.
pub struct AudioPlayback {
    stop_tx: Option<mpsc::Sender<()>>,
    thread: Option<thread::JoinHandle<()>>,
    shared: Arc<Mutex<PlaybackShared>>,
    resampler: StereoResampler,
    device_channels: u16,
}

impl AudioPlayback {
    /// Opens the default output device and starts the playback stream.
    pub fn start() -> Result<Self, AudioError> {
        let (stop_tx, stop_rx) = mpsc::channel::<()>();
        let (startup_tx, startup_rx) = mpsc::sync_channel::<Result<OutputFormat, AudioError>>(1);
        let shared = Arc::new(Mutex::new(PlaybackShared {
            queue: VecDeque::new(),
            max_samples: 0,
        }));
        let shared_for_thread = Arc::clone(&shared);

        let thread = thread::Builder::new()
            .name("gollum-audio-playback".to_string())
            .spawn(move || run_playback_thread(shared_for_thread, startup_tx, stop_rx))
            .map_err(|error| AudioError::Device(error.to_string()))?;

        match startup_rx.recv_timeout(Duration::from_secs(5)) {
            Ok(Ok(format)) => {
                let max_samples = (format.sample_rate as usize)
                    .saturating_mul(usize::from(format.channels))
                    .saturating_mul(MAX_PLAYBACK_SECONDS);
                if let Ok(mut shared) = shared.lock() {
                    shared.max_samples = max_samples;
                }
                Ok(Self {
                    stop_tx: Some(stop_tx),
                    thread: Some(thread),
                    shared,
                    resampler: StereoResampler::new(AUDIO_SAMPLE_RATE, format.sample_rate),
                    device_channels: format.channels,
                })
            }
            Ok(Err(error)) => {
                let _ = thread.join();
                Err(error)
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {
                let _ = stop_tx.send(());
                Err(AudioError::StartTimeout)
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                Err(AudioError::Device("audio playback thread stopped".to_string()))
            }
        }
    }

    /// Queues one decoded 48 kHz stereo frame for playback.
    pub fn push_frame(&mut self, frame: &AudioFrame) {
        let mut converted = Vec::new();
        frame_to_device_rate(
            &mut self.resampler,
            frame,
            self.device_channels,
            &mut converted,
        );
        if converted.is_empty() {
            return;
        }
        if let Ok(mut shared) = self.shared.lock() {
            let max_samples = shared.max_samples;
            shared.queue.extend(converted);
            if max_samples > 0 && shared.queue.len() > max_samples {
                let excess = shared.queue.len() - max_samples;
                shared.queue.drain(0..excess);
            }
        }
    }

    /// Stops playback and releases the output device.
    pub fn stop(mut self) {
        if let Some(stop_tx) = self.stop_tx.take() {
            let _ = stop_tx.send(());
        }
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

impl Drop for AudioPlayback {
    fn drop(&mut self) {
        if let Some(stop_tx) = self.stop_tx.take() {
            let _ = stop_tx.send(());
        }
    }
}

fn run_playback_thread(
    shared: Arc<Mutex<PlaybackShared>>,
    startup_tx: mpsc::SyncSender<Result<OutputFormat, AudioError>>,
    stop_rx: mpsc::Receiver<()>,
) {
    match open_output(shared) {
        Ok((format, stream)) => {
            if startup_tx.send(Ok(format)).is_ok() {
                // Keep the stream alive on this thread until stop is requested.
                let _ = stop_rx.recv();
            }
            drop(stream);
        }
        Err(error) => {
            let _ = startup_tx.send(Err(error));
        }
    }
}

fn open_output(
    shared: Arc<Mutex<PlaybackShared>>,
) -> Result<(OutputFormat, cpal::Stream), AudioError> {
    let host = cpal::default_host();
    let device = host
        .default_output_device()
        .ok_or(AudioError::NoOutputDevice)?;
    let supported = device
        .default_output_config()
        .map_err(|error| AudioError::Device(error.to_string()))?;
    let channels = supported.channels();
    let sample_rate = supported.sample_rate();
    let stream_config = supported.config();

    let stream = match supported.sample_format() {
        SampleFormat::I8 => build_output::<i8>(&device, &stream_config, shared),
        SampleFormat::I16 => build_output::<i16>(&device, &stream_config, shared),
        SampleFormat::I32 => build_output::<i32>(&device, &stream_config, shared),
        SampleFormat::I64 => build_output::<i64>(&device, &stream_config, shared),
        SampleFormat::U8 => build_output::<u8>(&device, &stream_config, shared),
        SampleFormat::U16 => build_output::<u16>(&device, &stream_config, shared),
        SampleFormat::U32 => build_output::<u32>(&device, &stream_config, shared),
        SampleFormat::U64 => build_output::<u64>(&device, &stream_config, shared),
        SampleFormat::F32 => build_output::<f32>(&device, &stream_config, shared),
        SampleFormat::F64 => build_output::<f64>(&device, &stream_config, shared),
        other => Err(AudioError::UnsupportedSampleFormat(other.to_string())),
    }?;
    stream
        .play()
        .map_err(|error| AudioError::Device(error.to_string()))?;
    Ok((
        OutputFormat {
            sample_rate,
            channels,
        },
        stream,
    ))
}

fn build_output<T>(
    device: &cpal::Device,
    config: &cpal::StreamConfig,
    shared: Arc<Mutex<PlaybackShared>>,
) -> Result<cpal::Stream, AudioError>
where
    T: SizedSample + FromSample<f32>,
{
    device
        .build_output_stream::<T, _, _>(
            config.clone(),
            move |data: &mut [T], _: &cpal::OutputCallbackInfo| {
                let mut guard = shared.try_lock().ok();
                for sample in data.iter_mut() {
                    let value = guard
                        .as_mut()
                        .and_then(|shared| shared.queue.pop_front())
                        .unwrap_or(0.0);
                    *sample = T::from_sample(value);
                }
            },
            move |_error: cpal::Error| {},
            None,
        )
        .map_err(|error| AudioError::Device(error.to_string()))
}
