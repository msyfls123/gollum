//! CallRoom protocol v1 DTOs.
//!
//! Canonical schema and fixtures are vendored from
//! <https://github.com/msyfls123/protocol/tree/main/room> under
//! `protocol/room/` in this crate. Tests in `tests/fixtures.rs` keep the
//! hand-written serde types aligned with those fixtures.

mod message;
mod model;

pub use message::*;
pub use model::*;
