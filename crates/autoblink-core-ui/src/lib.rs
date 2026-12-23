//! The logic of the box hardware of the ESP32 firmware: the DMX modes, the box settings and the
//! pages of the OLED. The code has no I/O, so the host tests can run it.

pub mod config;
pub mod dmx;
pub mod draw;
pub mod joystick;
pub mod menu;
pub mod screen;

pub use config::BoxConfig;
pub use dmx::{frame_channels, DmxMode};
