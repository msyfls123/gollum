//! Microphone capture on a dedicated OS thread via `cpal`.

use std::sync::mpsc;
use std::thread;
use std::time::Duration;

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{FromSample, Sample, SampleFormat, SizedSample};

use super::converter::AudioFormatConverter;
use super::AudioError;
use crate::core::AudioFrame;

/// Configuration for opening a microphone capture session.
#[derive(Debug, Clone, Default)]
pub struct AudioCaptureConfig {
    /// Serialized `cpal::DeviceId`; `None` uses the system default input.
    pub device_id: Option<String>,
}

/// Active microphone capture session.
///
/// The `cpal` stream lives on a dedicated thread because some platform
/// backends require the stream to be created and dropped on the same thread.
pub struct AudioCaptureSession {
    stop_tx: Option<mpsc::Sender<()>>,
    thread: Option<thread::JoinHandle<()>>,
}

impl AudioCaptureSession {
    /// Starts capturing audio and returns the session handle together with a
    /// receiver of 20 ms 48 kHz stereo frames.
    pub fn spawn(
        config: AudioCaptureConfig,
    ) -> Result<(Self, tokio::sync::mpsc::UnboundedReceiver<AudioFrame>), AudioError> {
        let (stop_tx, stop_rx) = mpsc::channel::<()>();
        let (startup_tx, startup_rx) = mpsc::sync_channel::<Result<(), AudioError>>(1);
        let (frame_tx, frame_rx) = tokio::sync::mpsc::unbounded_channel::<AudioFrame>();

        let thread = thread::Builder::new()
            .name("gollum-audio-capture".to_string())
            .spawn(move || run_capture_thread(config, frame_tx, startup_tx, stop_rx))
            .map_err(|error| AudioError::Device(error.to_string()))?;

        match startup_rx.recv_timeout(Duration::from_secs(5)) {
            Ok(Ok(())) => Ok((
                Self {
                    stop_tx: Some(stop_tx),
                    thread: Some(thread),
                },
                frame_rx,
            )),
            Ok(Err(error)) => {
                let _ = thread.join();
                Err(error)
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {
                let _ = stop_tx.send(());
                Err(AudioError::StartTimeout)
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                Err(AudioError::Device("audio capture thread stopped".to_string()))
            }
        }
    }

    /// Stops the stream, releases the microphone and joins the capture thread.
    pub fn stop(mut self) {
        if let Some(stop_tx) = self.stop_tx.take() {
            let _ = stop_tx.send(());
        }
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

impl Drop for AudioCaptureSession {
    fn drop(&mut self) {
        if let Some(stop_tx) = self.stop_tx.take() {
            let _ = stop_tx.send(());
        }
    }
}

fn run_capture_thread(
    config: AudioCaptureConfig,
    frame_tx: tokio::sync::mpsc::UnboundedSender<AudioFrame>,
    startup_tx: mpsc::SyncSender<Result<(), AudioError>>,
    stop_rx: mpsc::Receiver<()>,
) {
    let stream = match open_input(&config, frame_tx) {
        Ok(stream) => stream,
        Err(error) => {
            let _ = startup_tx.send(Err(error));
            return;
        }
    };
    // Report success as soon as the stream is running so the caller can return
    // without waiting for the capture session to stop.
    if startup_tx.send(Ok(())).is_ok() {
        // Keep the stream alive on this thread until stop is requested.
        let _ = stop_rx.recv();
    }
    drop(stream);
}

fn open_input(
    config: &AudioCaptureConfig,
    frame_tx: tokio::sync::mpsc::UnboundedSender<AudioFrame>,
) -> Result<cpal::Stream, AudioError> {
    let host = cpal::default_host();
    let device = match config.device_id.as_deref() {
        Some(id) => {
            let id = id
                .parse::<cpal::DeviceId>()
                .map_err(|error| AudioError::Device(error.to_string()))?;
            host.device_by_id(&id)
                .ok_or(AudioError::NoInputDevice)?
        }
        None => host
            .default_input_device()
            .ok_or(AudioError::NoInputDevice)?,
    };
    let supported = device
        .default_input_config()
        .map_err(|error| AudioError::Device(error.to_string()))?;
    let channels = supported.channels();
    let sample_rate = supported.sample_rate();
    let stream_config = supported.config();

    let stream = match supported.sample_format() {
        SampleFormat::I8 => build_input::<i8>(&device, &stream_config, channels, sample_rate, frame_tx),
        SampleFormat::I16 => build_input::<i16>(&device, &stream_config, channels, sample_rate, frame_tx),
        SampleFormat::I32 => build_input::<i32>(&device, &stream_config, channels, sample_rate, frame_tx),
        SampleFormat::I64 => build_input::<i64>(&device, &stream_config, channels, sample_rate, frame_tx),
        SampleFormat::U8 => build_input::<u8>(&device, &stream_config, channels, sample_rate, frame_tx),
        SampleFormat::U16 => build_input::<u16>(&device, &stream_config, channels, sample_rate, frame_tx),
        SampleFormat::U32 => build_input::<u32>(&device, &stream_config, channels, sample_rate, frame_tx),
        SampleFormat::U64 => build_input::<u64>(&device, &stream_config, channels, sample_rate, frame_tx),
        SampleFormat::F32 => build_input::<f32>(&device, &stream_config, channels, sample_rate, frame_tx),
        SampleFormat::F64 => build_input::<f64>(&device, &stream_config, channels, sample_rate, frame_tx),
        other => Err(AudioError::UnsupportedSampleFormat(other.to_string())),
    }?;
    stream
        .play()
        .map_err(|error| AudioError::Device(error.to_string()))?;
    Ok(stream)
}

fn build_input<T>(
    device: &cpal::Device,
    config: &cpal::StreamConfig,
    channels: u16,
    sample_rate: u32,
    frame_tx: tokio::sync::mpsc::UnboundedSender<AudioFrame>,
) -> Result<cpal::Stream, AudioError>
where
    T: SizedSample,
    f32: FromSample<T>,
{
    let mut converter = AudioFormatConverter::new(channels, sample_rate);
    device
        .build_input_stream::<T, _, _>(
            config.clone(),
            move |data: &[T], _: &cpal::InputCallbackInfo| {
                let mut samples = Vec::with_capacity(data.len());
                for sample in data {
                    samples.push(f32::from_sample(*sample));
                }
                for frame in converter.push(&samples) {
                    if frame_tx.send(frame).is_err() {
                        break;
                    }
                }
            },
            move |_error: cpal::Error| {},
            None,
        )
        .map_err(|error| AudioError::Device(error.to_string()))
}
