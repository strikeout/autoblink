//! The DMX modes and the frame reader of DMX IN. `autoblink_core_dmx::Merge` merges the desks
//! with the box.

use serde::{Deserialize, Serialize};

/// What the box sends on DMX OUT.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DmxMode {
    /// The box sends no frames.
    Off,
    /// The box sends its effects and ignores the desks.
    BoxOnly,
    /// The box merges the desks (DMX IN, Art-Net and sACN) with its effects.
    #[default]
    Merge,
    /// The box merges the desks and sends them without its effects.
    Pass,
}

impl DmxMode {
    pub const ALL: [DmxMode; 4] = [Self::Off, Self::BoxOnly, Self::Merge, Self::Pass];

    /// The text for the page and the display.
    pub fn label(self) -> &'static str {
        match self {
            Self::Off => "Off",
            Self::BoxOnly => "Box only",
            Self::Merge => "Merge",
            Self::Pass => "Pass",
        }
    }

    /// The name in the status message.
    pub fn key(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::BoxOnly => "box_only",
            Self::Merge => "merge",
            Self::Pass => "pass",
        }
    }

    /// The next mode for `dir` 1, the previous mode for `dir` -1. The list wraps.
    pub fn step(self, dir: i8) -> Self {
        let i = Self::ALL.iter().position(|&m| m == self).unwrap_or(0);
        let n = Self::ALL.len();
        Self::ALL[if dir < 0 {
            (i + n - 1) % n
        } else {
            (i + 1) % n
        }]
    }
}

/// The fewest channels of a good frame. DMX512 lets a transmitter send fewer than 24 slots when it
/// makes the time from break to break at least 1204 µs.
pub const MIN_CHANNELS: usize = 1;

/// Returns the channels of a received frame, or `None` when the frame is not good.
///
/// `rx` has the bytes from one frame end to the next. The ESP32 UART stores a 0x00 byte for a
/// break, and a long break can give one byte for each break event. Thus the function removes up
/// to `breaks` 0x00 bytes from the end. A removed 0x00 that was a channel does no harm, because
/// the caller sets the missing channels to 0.
pub fn frame_channels(rx: &[u8], breaks: usize) -> Option<&[u8]> {
    let mut frame = rx;
    for _ in 0..breaks {
        match frame.split_last() {
            Some((0, rest)) => frame = rest,
            _ => break,
        }
    }
    // Byte 0 is the start code. Only start code 0 has dimmer data.
    match frame.split_first() {
        Some((0, channels)) if (MIN_CHANNELS..=512).contains(&channels.len()) => Some(channels),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_frame_loses_its_break_bytes() {
        let mut rx = vec![0u8; 514];
        rx[512] = 7;
        assert_eq!(
            frame_channels(&rx, 1).map(|c| (c.len(), c[511])),
            Some((512, 7))
        );
        // Two break events and two 0x00 bytes.
        let mut rx = vec![0u8; 515];
        rx[1] = 9;
        assert_eq!(
            frame_channels(&rx, 2).map(|c| (c.len(), c[0])),
            Some((512, 9))
        );
        // Without a break byte, a 0 channel goes. The caller sets it to 0 again.
        assert_eq!(frame_channels(&[0u8; 513], 1).map(<[u8]>::len), Some(511));
    }

    #[test]
    fn a_frame_with_few_channels_is_good() {
        // The start code, 3 channels and the break byte.
        assert_eq!(
            frame_channels(&[0, 10, 20, 30, 0], 1),
            Some(&[10, 20, 30][..])
        );
    }

    #[test]
    fn an_empty_long_or_other_frame_is_rejected() {
        // The start code and the break byte.
        assert_eq!(frame_channels(&[0u8; 2], 1), None);
        assert_eq!(frame_channels(&[0u8; 515], 1), None);
        let mut rx = [0u8; 514];
        rx[0] = 0xCC;
        assert_eq!(frame_channels(&rx, 1), None);
    }

    #[test]
    fn step_wraps() {
        assert_eq!(DmxMode::Off.step(-1), DmxMode::Pass);
        assert_eq!(DmxMode::Pass.step(1), DmxMode::Off);
        assert_eq!(DmxMode::BoxOnly.step(1), DmxMode::Merge);
    }
}
