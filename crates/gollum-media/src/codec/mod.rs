//! Video/audio codec adapters.

#[cfg(feature = "opus")]
pub mod opus;
#[cfg(feature = "vp8")]
pub mod vp8;
#[cfg(feature = "vp8")]
pub mod vp8_decode;

#[cfg(feature = "opus")]
pub use opus::{OpusAudioDecoder, OpusAudioEncoder};
#[cfg(feature = "vp8")]
pub use vp8::Vp8Encoder;
#[cfg(feature = "vp8")]
pub use vp8_decode::Vp8Decoder;
