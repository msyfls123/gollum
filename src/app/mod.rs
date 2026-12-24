//! Application lifecycle, window tracking, and platform shell integration.

pub mod controller;
pub mod menu;
#[cfg(target_os = "windows")]
pub mod tray;
