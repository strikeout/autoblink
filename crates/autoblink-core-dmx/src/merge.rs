//! The merge of the engine frame and the frame of the outside source (`crate::Source`).
//!
//! The first frame of a source claims every non-zero channel. The `dmx` thread calls `rearm`
//! when the source comes back after the loss time, or when a new sender takes over. A channel
//! that the desk holds at 0 stays with the engine.
//!
//! The Dimmer of the source scales the Dimmer of the engine. Thus the desk fader is the master
//! level of the box look on that light. A desk Dimmer of 0 makes the light dark.
//! HTP (the higher value wins) applies to the colour channels and the Strobe channel.
//! LTP (the source that changed the channel last wins) applies to all other channels.

use crate::render::{fixture_channels, Universe};
use crate::show::{Channel, Show, UNIVERSE};

pub struct Merge {
    /// True when Art-Net owns the channel (LTP).
    art_owns: [bool; UNIVERSE],
    prev_engine: Universe,
    prev_artnet: Universe,
}

impl Default for Merge {
    fn default() -> Self {
        Self {
            art_owns: [false; UNIVERSE],
            prev_engine: [0; UNIVERSE],
            prev_artnet: [0; UNIVERSE],
        }
    }
}

/// The merge rule of one channel.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Rule {
    Ltp,
    Htp,
    /// The source scales the engine value.
    Scale,
}

fn rule(c: Channel) -> Rule {
    use Channel::*;
    match c {
        Dimmer => Rule::Scale,
        Red | Green | Blue | White | Amber | Uv | Strobe => Rule::Htp,
        _ => Rule::Ltp,
    }
}

impl Merge {
    /// Makes the next frame of the source claim every non-zero channel.
    pub fn rearm(&mut self) {
        self.prev_artnet = [0; UNIVERSE];
    }

    /// Merges `artnet` (the output frame of the source) into `engine` in place, by the kinds of
    /// `show`. `None` is no source. `slots` is the number of channels in the source frame. The
    /// source does not scale a Dimmer at or after `slots`.
    pub fn apply(
        &mut self,
        show: &Show,
        artnet: Option<&Universe>,
        slots: usize,
        engine: &mut Universe,
    ) {
        let Some(art) = artnet else {
            self.art_owns = [false; UNIVERSE];
            self.prev_engine = *engine;
            self.prev_artnet = [0; UNIVERSE];
            return;
        };
        let mut rules = [Rule::Ltp; UNIVERSE];
        for f in &show.fixtures {
            for (i, c) in fixture_channels(f) {
                rules[i] = rule(c);
            }
        }
        for i in 0..UNIVERSE {
            if engine[i] != self.prev_engine[i] {
                self.art_owns[i] = false;
            }
            if art[i] != self.prev_artnet[i] {
                self.art_owns[i] = true;
            }
        }
        self.prev_engine = *engine;
        self.prev_artnet = *art;
        for i in 0..UNIVERSE {
            match rules[i] {
                Rule::Scale if i < slots => {
                    engine[i] = (u32::from(engine[i]) * u32::from(art[i]) / 255) as u8;
                }
                Rule::Scale => {}
                Rule::Htp => engine[i] = engine[i].max(art[i]),
                Rule::Ltp if self.art_owns[i] => engine[i] = art[i],
                Rule::Ltp => {}
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::show::Fixture;

    fn show(channels: &[Channel]) -> Show {
        Show {
            fixtures: vec![Fixture {
                name: String::new(),
                address: 1,
                channels: channels.to_vec(),
                ofl: None,
                console: false,
            }],
            ..Show::default()
        }
    }

    fn frame(v: &[u8]) -> Universe {
        let mut u = [0; UNIVERSE];
        u[..v.len()].copy_from_slice(v);
        u
    }

    #[test]
    fn the_source_dimmer_scales_the_engine_dimmer() {
        let s = show(&[Channel::Dimmer]);
        let mut m = Merge::default();
        for (desk, out) in [(128, 100), (255, 200), (0, 0)] {
            let mut e = frame(&[200]);
            m.apply(&s, Some(&frame(&[desk])), UNIVERSE, &mut e);
            assert_eq!(e[0], out);
        }
    }

    #[test]
    fn a_dimmer_after_the_source_frame_keeps_the_engine_value() {
        let s = show(&[Channel::Dimmer]);
        let mut m = Merge::default();
        let mut e = frame(&[200]);
        m.apply(&s, Some(&frame(&[])), 0, &mut e);
        assert_eq!(e[0], 200);
    }

    #[test]
    fn htp_on_colour_and_strobe() {
        let s = show(&[Channel::Red, Channel::Strobe]);
        let mut m = Merge::default();
        let a = frame(&[200, 30]);
        let mut e = frame(&[100, 60]);
        m.apply(&s, Some(&a), UNIVERSE, &mut e);
        assert_eq!((e[0], e[1]), (200, 60));
    }

    #[test]
    fn ltp_on_pan() {
        let s = show(&[Channel::Pan]);
        let mut m = Merge::default();
        let mut e = frame(&[10]);
        m.apply(&s, None, UNIVERSE, &mut e);
        let a = frame(&[50]);
        let mut e = frame(&[10]);
        m.apply(&s, Some(&a), UNIVERSE, &mut e);
        assert_eq!(e[0], 50);
        let mut e = frame(&[60]);
        m.apply(&s, Some(&a), UNIVERSE, &mut e);
        assert_eq!(e[0], 60);
    }

    #[test]
    fn unpatched_channel_is_ltp() {
        let s = show(&[Channel::Dimmer]);
        let mut m = Merge::default();
        let mut e = frame(&[0, 0, 90]);
        m.apply(&s, None, UNIVERSE, &mut e);
        let a = frame(&[0, 0, 40]);
        let mut e = frame(&[0, 0, 90]);
        m.apply(&s, Some(&a), UNIVERSE, &mut e);
        assert_eq!(e[2], 40);
    }

    #[test]
    fn fog_is_ltp() {
        let s = show(&[Channel::Fog]);
        let mut m = Merge::default();
        let mut e = frame(&[200]);
        m.apply(&s, None, UNIVERSE, &mut e);
        let a = frame(&[50]);
        let mut e = frame(&[200]);
        m.apply(&s, Some(&a), UNIVERSE, &mut e);
        assert_eq!(e[0], 50);
    }

    #[test]
    fn same_frame_change_gives_artnet() {
        let s = show(&[Channel::Pan]);
        let mut m = Merge::default();
        let mut e = frame(&[10]);
        m.apply(&s, None, UNIVERSE, &mut e);
        let a = frame(&[50]);
        let mut e = frame(&[60]);
        m.apply(&s, Some(&a), UNIVERSE, &mut e);
        assert_eq!(e[0], 50);
    }

    #[test]
    fn no_source_gives_the_engine_and_a_new_source_claims_its_channels() {
        let s = show(&[Channel::Pan]);
        let mut m = Merge::default();
        let a = frame(&[50]);
        let mut e = frame(&[10]);
        m.apply(&s, Some(&a), UNIVERSE, &mut e);
        assert_eq!(e[0], 50);
        let mut e = frame(&[10]);
        m.apply(&s, None, UNIVERSE, &mut e);
        assert_eq!(e[0], 10);
        assert!(!m.art_owns[0]);
        let mut e = frame(&[10]);
        m.apply(&s, Some(&a), UNIVERSE, &mut e);
        assert_eq!(e[0], 50);
    }
}
