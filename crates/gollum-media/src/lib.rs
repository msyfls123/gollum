//! GPUI-free media capture, frame types, and fan-out pipeline.
//!
//! `gollum-media` owns the device-facing media abstractions used by the
//! desktop application. It never depends on GPUI: preview frames are exposed
//! as owned [`core::VideoFrame`] values, and capture runs on a dedicated
//! blocking thread behind the `native-camera` feature.

pub mod audio;
pub mod capture;
#[cfg(any(feature = "vp8", feature = "opus"))]
pub mod codec;
pub mod core;
pub mod pipeline;
#[cfg(feature = "webrtc")]
pub mod webrtc;
