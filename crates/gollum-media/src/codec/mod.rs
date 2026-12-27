//! Video/audio codec adapters.

#[cfg(feature = "vp8")]
pub mod vp8;

#[cfg(feature = "vp8")]
pub use vp8::Vp8Encoder;
