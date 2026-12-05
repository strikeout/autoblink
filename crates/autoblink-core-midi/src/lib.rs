//! The MIDI output logic of the ESP32 firmware: the settings, the clock and the note and CC
//! mapper. The code has no clock and no I/O. The caller gives the time in microseconds and
//! sends the `Out` messages, so the host tests can run it.
//!
//! The behaviour follows the host (`host/src/midi/`). The firmware has no mixer data, so it has
//! no No Bass note.

pub mod clock;
pub mod config;
pub mod guess;
pub mod mapper;
pub mod scenes;
pub mod settings;
pub mod tier;

pub use clock::Clock;
pub use config::{Cc, MidiConfig, CC_COUNT};
pub use mapper::{Mapper, Phrase, Smoother, Snapshot};
pub use settings::SettingItem;

pub const CLOCK: u8 = 0xF8;
pub const START: u8 = 0xFA;
pub const CONTINUE: u8 = 0xFB;
pub const STOP: u8 = 0xFC;

/// One MIDI message for the output.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Out {
    /// A one-byte realtime message: `CLOCK`, `START`, `CONTINUE` or `STOP`.
    Realtime(u8),
    /// Song Position Pointer, in sixteenth notes.
    SongPosition(u16),
    /// A note on, followed at once by its note off. The channel is 0-based.
    Note { ch: u8, note: u8, vel: u8 },
    /// A note on without its note off. The channel is 0-based.
    NoteOn { ch: u8, note: u8, vel: u8 },
    /// A note off. The channel is 0-based.
    NoteOff { ch: u8, note: u8 },
    /// A control change. The channel is 0-based.
    Cc { ch: u8, num: u8, val: u8 },
    /// A program change. The channel is 0-based, and the program is 0 to 127.
    Program { ch: u8, prog: u8 },
    /// The scenes end a note without a MIDI message. A newer note on replaces the note on a
    /// controller that shows one preset at a time. A receiver with layers, such as the DMX
    /// engine, ends the note. The channel is 0-based.
    Release { ch: u8, note: u8 },
}

impl Out {
    /// Writes the bytes of the message into `buf` and returns their number. With `off_vel0`, a
    /// note off is a note on with velocity 0 (`MidiConfig::off_vel0`).
    pub fn encode(self, buf: &mut [u8; 6], off_vel0: bool) -> usize {
        let off = if off_vel0 { 0x90 } else { 0x80 };
        match self {
            Out::Realtime(b) => {
                buf[0] = b;
                1
            }
            Out::SongPosition(pos) => {
                *buf = [0xF2, (pos & 0x7f) as u8, ((pos >> 7) & 0x7f) as u8, 0, 0, 0];
                3
            }
            Out::Note { ch, note, vel } => {
                let (ch, note) = (ch & 0x0f, note & 0x7f);
                *buf = [0x90 | ch, note, vel & 0x7f, off | ch, note, 0];
                6
            }
            Out::NoteOn { ch, note, vel } => {
                *buf = [0x90 | (ch & 0x0f), note & 0x7f, vel & 0x7f, 0, 0, 0];
                3
            }
            Out::NoteOff { ch, note } => {
                *buf = [off | (ch & 0x0f), note & 0x7f, 0, 0, 0, 0];
                3
            }
            Out::Cc { ch, num, val } => {
                *buf = [0xB0 | (ch & 0x0f), num & 0x7f, val & 0x7f, 0, 0, 0];
                3
            }
            Out::Program { ch, prog } => {
                *buf = [0xC0 | (ch & 0x0f), prog & 0x7f, 0, 0, 0, 0];
                2
            }
            Out::Release { .. } => 0,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn program_encodes() {
        let mut buf = [0u8; 6];
        let n = Out::Program { ch: 2, prog: 11 }.encode(&mut buf, false);
        assert_eq!(&buf[..n], &[0xC2, 11]);
        let n = Out::Program { ch: 2, prog: 200 }.encode(&mut buf, true);
        assert_eq!(&buf[..n], &[0xC2, 72]);
    }

    #[test]
    fn release_sends_no_midi() {
        let mut buf = [0u8; 6];
        assert_eq!(Out::Release { ch: 2, note: 11 }.encode(&mut buf, true), 0);
    }
}
