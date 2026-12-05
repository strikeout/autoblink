//! The settings of the light autopilot.
//!
//! The autopilot picks console programs and DMX moves from the music energy. This module holds
//! only the data model. The show keeps it as JSON. No type here has an `f32` field, because LLVM
//! for Xtensa cannot compile one.

use serde::{Deserialize, Serialize};

pub use autoblink_core_midi::tier::*;

use autoblink_core_midi::scenes::Event;

use crate::show::{bounded, clean_to, MAX_NAME};

/// The most console programs of the autopilot.
pub const MAX_PROGRAMS: usize = 32;
/// The most moves of the autopilot. A `u32` bit mask holds the active moves.
pub const MAX_MOVES: usize = 32;
/// The allowed move periods in half beats: 1/2, 1, 2, 4, 8, 16 and 32 beats.
pub const HALF_BEATS: [u8; 7] = [1, 2, 4, 8, 16, 32, 64];

fn yes() -> bool {
    true
}

/// A console program that the autopilot can select with a program change.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Program {
    /// The MIDI program number, 0 to 127.
    pub pc: u8,
    pub name: String,
    pub color: [u8; 3],
    /// The energy of the program, 0 to 100.
    pub spot: u8,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MoveShape {
    Pulse,
    Ramp,
    Sweep,
    Circle,
    Figure8,
    Chase,
    Wave,
    StrobeBurst,
    Blackout,
    Hold,
}

/// The lights that a move drives. `Group` and `Fixture` hold an index into the show.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Target {
    Room,
    Group(u8),
    Fixture(u8),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Param {
    PanTilt,
    Pan,
    Tilt,
    Dimmer,
    Colour,
    Strobe,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Spread {
    Together,
    Fan,
    Mirror,
    Random,
}

/// One DMX move of the autopilot.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Move {
    pub shape: MoveShape,
    pub target: Target,
    pub param: Param,
    /// The period in half beats. `sanitize` snaps it to a value of `HALF_BEATS`.
    pub half_beats: u8,
    /// The size of the move, 0 to 100.
    pub size: u8,
    pub spread: Spread,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub color: Option<[u8; 3]>,
    /// True when the move runs faster at a higher energy.
    #[serde(default = "yes")]
    pub faster: bool,
    /// The phrase bucket of the move. A move without a phrase plays in each phrase of its tier.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub phrase: Option<Event>,
    /// The energy of the move, 0 to 100.
    pub spot: u8,
}

/// How long the lights go dark before a drop.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Blackout {
    Off,
    Beat,
    #[default]
    HalfBar,
    Bar,
}

impl Blackout {
    /// The length of the blackout in beats.
    pub fn beats(self) -> f64 {
        match self {
            Blackout::Off => 0.0,
            Blackout::Beat => 1.0,
            Blackout::HalfBar => 2.0,
            Blackout::Bar => 4.0,
        }
    }
}

/// The settings of the drop effect.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct DropCfg {
    pub blackout: Blackout,
    /// The length of the strobe after the drop, in beats.
    pub strobe_beats: u8,
    /// The least time between two drop strobes, in seconds.
    pub strobe_cooldown_s: u16,
    /// The energy dip that marks a drop.
    pub dip: u8,
}

impl Default for DropCfg {
    fn default() -> Self {
        DropCfg {
            blackout: Blackout::default(),
            strobe_beats: 2,
            strobe_cooldown_s: 120,
            dip: 128,
        }
    }
}

/// The autopilot settings of a show.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Auto {
    pub on: bool,
    /// The MIDI channel of the program changes, 0 to 15.
    pub channel: u8,
    #[serde(deserialize_with = "bounded::<_, _, MAX_PROGRAMS>")]
    pub programs: Vec<Program>,
    #[serde(deserialize_with = "bounded::<_, _, MAX_MOVES>")]
    pub moves: Vec<Move>,
    pub drop: DropCfg,
    /// The colours of the tiers Calm, Groove and Peak.
    pub colors: [[u8; 3]; 3],
}

impl Default for Auto {
    fn default() -> Self {
        Auto {
            on: false,
            channel: 0,
            programs: Vec::new(),
            moves: Vec::new(),
            drop: DropCfg::default(),
            colors: [[255, 140, 40], [0, 224, 255], [255, 40, 140]],
        }
    }
}

/// The value of `HALF_BEATS` that is nearest to `v`. A tie goes to the higher value.
fn snap(v: u8) -> u8 {
    HALF_BEATS
        .iter()
        .rev()
        .copied()
        .min_by_key(|h| h.abs_diff(v))
        .unwrap_or(1)
}

impl Auto {
    /// True when the settings equal the defaults. The show then omits them from its JSON.
    pub fn is_default(&self) -> bool {
        *self == Auto::default()
    }

    /// Cut the settings to the limits. A move that names a missing group or fixture is dropped.
    pub fn sanitize(&mut self, show_fixtures: usize, show_groups: usize) {
        self.channel = self.channel.min(15);
        self.programs.truncate(MAX_PROGRAMS);
        for p in &mut self.programs {
            p.pc = p.pc.min(127);
            p.spot = p.spot.min(100);
            clean_to(&mut p.name, MAX_NAME);
        }
        self.moves.retain(|m| match m.target {
            Target::Room => true,
            Target::Group(g) => usize::from(g) < show_groups,
            Target::Fixture(f) => usize::from(f) < show_fixtures,
        });
        self.moves.truncate(MAX_MOVES);
        for m in &mut self.moves {
            if !m.phrase.is_some_and(Event::is_bucket) {
                m.phrase = None;
            }
            m.half_beats = snap(m.half_beats);
            m.size = m.size.min(100);
            m.spot = m.spot.min(100);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::show::Show;

    fn mv(target: Target) -> Move {
        Move {
            shape: MoveShape::Pulse,
            target,
            param: Param::Dimmer,
            half_beats: 4,
            size: 50,
            spread: Spread::Together,
            color: None,
            faster: true,
            phrase: None,
            spot: 50,
        }
    }

    fn prog(i: u8) -> Program {
        Program {
            pc: i,
            name: format!("p{i}"),
            color: [1, 2, 3],
            spot: 10,
        }
    }

    #[test]
    fn old_show_has_default_auto() {
        let s = Show::from_json(
            br#"{"fixtures":[{"name":"P","address":1,"channels":["dimmer"]}],"groups":[],"looks":[],"idle":null}"#,
        );
        assert!(s.auto.is_default());
        assert!(!s.fixtures[0].console);
        let j = serde_json::to_string(&s).unwrap();
        assert!(!j.contains("auto"));
        assert!(!j.contains("console"));
    }

    #[test]
    fn auto_round_trip() {
        let mut s = Show::from_json(
            br#"{"fixtures":[{"name":"P","address":1,"channels":["dimmer"],"console":true}],
                 "groups":[{"name":"g","fixtures":[0]}],"looks":[],"idle":null}"#,
        );
        assert!(s.fixtures[0].console);
        s.auto.on = true;
        s.auto.programs = vec![prog(1), prog(2)];
        let mut m = mv(Target::Group(0));
        m.color = Some([9, 8, 7]);
        s.auto.moves = vec![m, mv(Target::Room)];
        let j = serde_json::to_vec(&s).unwrap();
        assert_eq!(Show::from_json(&j), s);
    }

    #[test]
    fn auto_sanitize() {
        let mut a = Auto {
            channel: 20,
            programs: (0..40).map(prog).collect(),
            moves: vec![
                mv(Target::Group(9)),
                mv(Target::Fixture(40)),
                mv(Target::Group(1)),
                mv(Target::Fixture(0)),
            ],
            ..Auto::default()
        };
        a.programs[0].pc = 200;
        a.programs[0].spot = 150;
        a.programs[0].name = "x".repeat(30);
        a.moves[2].half_beats = 3;
        a.moves[2].size = 180;
        a.sanitize(2, 2);
        assert_eq!(a.programs.len(), 32);
        assert_eq!(a.programs[0].pc, 127);
        assert_eq!(a.programs[0].spot, 100);
        assert_eq!(a.channel, 15);
        assert_eq!(a.programs[0].name.chars().count(), 16);
        assert_eq!(a.moves.len(), 2);
        assert_eq!(a.moves[0].half_beats, 4);
        assert_eq!(a.moves[0].size, 100);
    }

    #[test]
    fn half_beats_snap() {
        assert_eq!(snap(0), 1);
        assert_eq!(snap(3), 4);
        assert_eq!(snap(5), 4);
        assert_eq!(snap(6), 8);
        assert_eq!(snap(200), 64);
    }

    #[test]
    fn old_show_with_a_pin_loads() {
        // Firmware 1.32 and older stored a PIN. The field is gone, and serde ignores it.
        let s = Show::from_json(br#"{"fixtures":[],"auto":{"on":true,"pin":"1234"}}"#);
        assert!(s.auto.on);
    }

    #[test]
    fn target_json() {
        assert_eq!(serde_json::to_string(&Target::Room).unwrap(), "\"room\"");
        assert_eq!(
            serde_json::to_string(&Target::Group(1)).unwrap(),
            "{\"group\":1}"
        );
        assert_eq!(
            serde_json::to_string(&Target::Fixture(3)).unwrap(),
            "{\"fixture\":3}"
        );
    }

    #[test]
    fn faster_defaults_true() {
        let m: Move = serde_json::from_str(
            r#"{"shape":"pulse","target":"room","param":"dimmer","half_beats":2,"size":5,"spread":"fan","spot":1}"#,
        )
        .unwrap();
        assert!(m.faster);
    }

    #[test]
    fn move_phrase_round_trip() {
        let mut m = mv(Target::Room);
        m.phrase = Some(Event::Drop);
        let j = serde_json::to_string(&m).unwrap();
        assert!(j.contains(r#""phrase":"drop""#));
        assert_eq!(serde_json::from_str::<Move>(&j).unwrap(), m);
        assert!(!serde_json::to_string(&mv(Target::Room))
            .unwrap()
            .contains("phrase"));
    }

    #[test]
    fn sanitize_drops_a_non_bucket_phrase() {
        let mut a = Auto {
            moves: vec![mv(Target::Room)],
            ..Auto::default()
        };
        a.moves[0].phrase = Some(Event::Beat);
        a.sanitize(0, 0);
        assert_eq!(a.moves[0].phrase, None);
    }
}
