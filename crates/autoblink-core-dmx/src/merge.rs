//! The merge of the engine frame and the frames of the desks. A desk is one `crate::Source`:
//! DMX IN or the network (Art-Net or sACN).
//!
//! The kind of each channel in the show sets its rule:
//! - The highest Dimmer of the desks scales the Dimmer of the engine. Thus a desk fader is the
//!   master level of the box look on that light. A desk Dimmer of 0 makes the light dark.
//!   Without the scale (DMX Mode Pass), the Dimmer uses HTP.
//! - HTP (the highest value wins) applies to the colour channels and the Strobe channel.
//! - LTP (the input that changed the channel last wins) applies to all other channels.
//! - A show without lights uses HTP for each channel.
//!
//! A desk that joins the merge claims each of its channels that is not 0. A desk that leaves
//! gives its LTP channels back to the engine, and the other desks claim their channels again.
//! The `dmx` thread calls `rearm` when a desk comes back after the loss time, or when a new
//! sender takes over. A channel that a desk holds at 0 stays with its owner.

use crate::render::{fixture_channels, Universe};
use crate::show::{Channel, Show, UNIVERSE};

/// The number of desks: DMX IN and the network.
pub const DESKS: usize = 2;

/// One desk input of `Merge::apply`: the frame of the desk and the number of its slots. `None`
/// is a desk that is not in the merge.
pub type DeskFrame<'a> = Option<(&'a Universe, usize)>;

pub struct Merge {
    /// The owner of each LTP channel: 0 is the engine, `1 + k` is desk `k`.
    owner: [u8; UNIVERSE],
    prev_engine: Universe,
    prev: [Universe; DESKS],
    /// True when the desk was in the last merge.
    was: [bool; DESKS],
}

impl Default for Merge {
    fn default() -> Self {
        Self {
            owner: [0; UNIVERSE],
            prev_engine: [0; UNIVERSE],
            prev: [[0; UNIVERSE]; DESKS],
            was: [false; DESKS],
        }
    }
}

/// The merge rule of one channel.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Rule {
    Ltp,
    Htp,
    /// The desks scale the engine value.
    Scale,
}

fn rule(c: Channel, scale: bool) -> Rule {
    use Channel::*;
    match c {
        Dimmer if scale => Rule::Scale,
        Dimmer | Red | Green | Blue | White | Amber | Uv | Strobe => Rule::Htp,
        _ => Rule::Ltp,
    }
}

impl Merge {
    /// Makes the next frame of desk `desk` claim every non-zero channel.
    pub fn rearm(&mut self, desk: usize) {
        self.prev[desk] = [0; UNIVERSE];
    }

    /// Merges the frames of `desks` into `engine` in place, by the kinds of `show`. A desk does
    /// not scale a Dimmer at or after its slots. With `scale` false, the Dimmer uses HTP.
    pub fn apply(
        &mut self,
        show: &Show,
        desks: [DeskFrame; DESKS],
        scale: bool,
        engine: &mut Universe,
    ) {
        let lit = !show.fixtures.is_empty();
        let mut rules = [if lit { Rule::Ltp } else { Rule::Htp }; UNIVERSE];
        for f in &show.fixtures {
            for (i, c) in fixture_channels(f) {
                rules[i] = rule(c, scale);
            }
        }
        if (0..DESKS).any(|k| self.was[k] && desks[k].is_none()) {
            // The LTP channels of a desk that left go back to the engine.
            for (k, d) in desks.iter().enumerate() {
                if d.is_none() {
                    let me = k as u8 + 1;
                    self.owner
                        .iter_mut()
                        .filter(|o| **o == me)
                        .for_each(|o| *o = 0);
                }
            }
            self.prev = [[0; UNIVERSE]; DESKS];
        }
        for (k, d) in desks.iter().enumerate() {
            self.was[k] = d.is_some();
            if d.is_none() {
                // The desk claims its channels when it joins.
                self.rearm(k);
            }
        }
        for i in 0..UNIVERSE {
            if engine[i] != self.prev_engine[i] {
                self.owner[i] = 0;
            }
            for (k, (f, _)) in desks
                .iter()
                .enumerate()
                .filter_map(|(k, d)| Some((k, (*d)?)))
            {
                if f[i] != self.prev[k][i] {
                    self.owner[i] = k as u8 + 1;
                }
            }
        }
        self.prev_engine = *engine;
        for (k, (f, _)) in desks
            .iter()
            .enumerate()
            .filter_map(|(k, d)| Some((k, (*d)?)))
        {
            self.prev[k] = *f;
        }
        for i in 0..UNIVERSE {
            // The highest value of the desks that send this slot.
            let top = desks
                .iter()
                .flatten()
                .filter(|(_, slots)| i < *slots)
                .map(|(f, _)| f[i])
                .max();
            match rules[i] {
                Rule::Scale => {
                    if let Some(t) = top {
                        engine[i] = (u32::from(engine[i]) * u32::from(t) / 255) as u8;
                    }
                }
                Rule::Htp => engine[i] = engine[i].max(top.unwrap_or(0)),
                Rule::Ltp => {
                    let owner = usize::from(self.owner[i]).checked_sub(1);
                    if let Some((f, _)) = owner.and_then(|k| desks[k]) {
                        engine[i] = f[i];
                    }
                }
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

    /// Merges with one desk (index 0) or none.
    fn one(m: &mut Merge, s: &Show, desk: Option<&Universe>, e: &mut Universe) {
        m.apply(s, [desk.map(|d| (d, UNIVERSE)), None], true, e);
    }

    #[test]
    fn the_desk_dimmer_scales_the_engine_dimmer() {
        let s = show(&[Channel::Dimmer]);
        let mut m = Merge::default();
        for (desk, out) in [(128, 100), (255, 200), (0, 0)] {
            let mut e = frame(&[200]);
            one(&mut m, &s, Some(&frame(&[desk])), &mut e);
            assert_eq!(e[0], out);
        }
    }

    #[test]
    fn the_highest_desk_dimmer_scales() {
        let s = show(&[Channel::Dimmer]);
        let mut m = Merge::default();
        let (a, b) = (frame(&[51]), frame(&[128]));
        let mut e = frame(&[200]);
        m.apply(&s, [Some((&a, 1)), Some((&b, 1))], true, &mut e);
        assert_eq!(e[0], 100);
    }

    #[test]
    fn without_the_scale_the_dimmer_is_htp() {
        let s = show(&[Channel::Dimmer]);
        let mut m = Merge::default();
        let (a, b) = (frame(&[51]), frame(&[128]));
        let mut e = frame(&[0]);
        m.apply(&s, [Some((&a, 1)), Some((&b, 1))], false, &mut e);
        assert_eq!(e[0], 128);
    }

    #[test]
    fn a_dimmer_after_the_desk_frame_keeps_the_engine_value() {
        let s = show(&[Channel::Dimmer]);
        let mut m = Merge::default();
        let mut e = frame(&[200]);
        m.apply(&s, [Some((&frame(&[]), 0)), None], true, &mut e);
        assert_eq!(e[0], 200);
    }

    #[test]
    fn htp_on_colour_and_strobe() {
        let s = show(&[Channel::Red, Channel::Strobe]);
        let mut m = Merge::default();
        let (a, b) = (frame(&[200, 30]), frame(&[50, 90]));
        let mut e = frame(&[100, 60]);
        m.apply(&s, [Some((&a, 2)), Some((&b, 2))], true, &mut e);
        assert_eq!((e[0], e[1]), (200, 90));
    }

    #[test]
    fn a_show_without_lights_is_htp() {
        let s = Show::default();
        let mut m = Merge::default();
        let a = frame(&[0, 90]);
        let mut e = frame(&[40, 10]);
        one(&mut m, &s, Some(&a), &mut e);
        assert_eq!((e[0], e[1]), (40, 90));
    }

    #[test]
    fn ltp_on_pan() {
        let s = show(&[Channel::Pan]);
        let mut m = Merge::default();
        let mut e = frame(&[10]);
        one(&mut m, &s, None, &mut e);
        let a = frame(&[50]);
        let mut e = frame(&[10]);
        one(&mut m, &s, Some(&a), &mut e);
        assert_eq!(e[0], 50);
        let mut e = frame(&[60]);
        one(&mut m, &s, Some(&a), &mut e);
        assert_eq!(e[0], 60);
    }

    #[test]
    fn unpatched_channel_is_ltp() {
        let s = show(&[Channel::Dimmer]);
        let mut m = Merge::default();
        let mut e = frame(&[0, 0, 90]);
        one(&mut m, &s, None, &mut e);
        let a = frame(&[0, 0, 40]);
        let mut e = frame(&[0, 0, 90]);
        one(&mut m, &s, Some(&a), &mut e);
        assert_eq!(e[2], 40);
    }

    #[test]
    fn fog_is_ltp() {
        let s = show(&[Channel::Fog]);
        let mut m = Merge::default();
        let mut e = frame(&[200]);
        one(&mut m, &s, None, &mut e);
        let a = frame(&[50]);
        let mut e = frame(&[200]);
        one(&mut m, &s, Some(&a), &mut e);
        assert_eq!(e[0], 50);
    }

    #[test]
    fn same_frame_change_gives_the_desk() {
        let s = show(&[Channel::Pan]);
        let mut m = Merge::default();
        let mut e = frame(&[10]);
        one(&mut m, &s, None, &mut e);
        let a = frame(&[50]);
        let mut e = frame(&[60]);
        one(&mut m, &s, Some(&a), &mut e);
        assert_eq!(e[0], 50);
    }

    #[test]
    fn no_desk_gives_the_engine_and_a_new_desk_claims_its_channels() {
        let s = show(&[Channel::Pan]);
        let mut m = Merge::default();
        let a = frame(&[50]);
        let mut e = frame(&[10]);
        one(&mut m, &s, Some(&a), &mut e);
        assert_eq!(e[0], 50);
        let mut e = frame(&[10]);
        one(&mut m, &s, None, &mut e);
        assert_eq!(e[0], 10);
        assert_eq!(m.owner[0], 0);
        let mut e = frame(&[10]);
        one(&mut m, &s, Some(&a), &mut e);
        assert_eq!(e[0], 50);
    }

    #[test]
    fn the_desk_that_changed_last_wins_an_ltp_channel() {
        let s = show(&[Channel::Pan]);
        let mut m = Merge::default();
        let (a, b) = (frame(&[50]), frame(&[90]));
        let mut e = frame(&[10]);
        // Both desks join in one frame. The network desk (index 1) comes last and wins.
        m.apply(&s, [Some((&a, 1)), Some((&b, 1))], true, &mut e);
        assert_eq!(e[0], 90);
        let a = frame(&[60]);
        let mut e = frame(&[10]);
        m.apply(&s, [Some((&a, 1)), Some((&b, 1))], true, &mut e);
        assert_eq!(e[0], 60);
    }

    #[test]
    fn a_desk_that_leaves_gives_its_channels_back() {
        let s = show(&[Channel::Pan, Channel::Tilt]);
        let mut m = Merge::default();
        let (a, b) = (frame(&[0, 70]), frame(&[90, 0]));
        let mut e = frame(&[10, 20]);
        m.apply(&s, [None, Some((&b, 2))], true, &mut e);
        assert_eq!((e[0], e[1]), (90, 20));
        // DMX IN joins and claims the tilt. Then it changes the pan.
        let mut e = frame(&[10, 20]);
        m.apply(&s, [Some((&a, 2)), Some((&b, 2))], true, &mut e);
        assert_eq!((e[0], e[1]), (90, 70));
        let a = frame(&[30, 70]);
        let mut e = frame(&[10, 20]);
        m.apply(&s, [Some((&a, 2)), Some((&b, 2))], true, &mut e);
        assert_eq!((e[0], e[1]), (30, 70));
        // DMX IN leaves. The network desk claims its pan again, and the tilt goes to the engine.
        let mut e = frame(&[10, 20]);
        m.apply(&s, [None, Some((&b, 2))], true, &mut e);
        assert_eq!((e[0], e[1]), (90, 20));
    }
}
