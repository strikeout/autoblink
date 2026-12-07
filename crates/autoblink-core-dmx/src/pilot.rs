//! The pilot of the light autopilot.
//!
//! The pilot reads the energy of the night and the phrase events. At a phrase change it picks one
//! move for each target. Before a drop it starts the build, and on the
//! drop it hits. The pilot has no clock: the caller gives `now_ms`. The path of `tick` allocates
//! nothing.

use autoblink_core_midi::scenes::Event;

use crate::auto::{Auto, Move, Target, Tier, CALM_BELOW, MAX_MOVES, PEAK_FROM};
use crate::night::{raw_energy, Night};

/// A pin of a tier ends after this time.
pub const PIN_MS: u64 = 30 * 60 * 1000;
/// The build starts at most this many beats before a known drop.
pub const BUILD_BEATS: f64 = 64.0;
/// Without a phrase event for this many beats, the pilot picks again.
pub const REPICK_BEATS: f64 = 64.0;
/// The spot must cross a tier border by more than this value to change the tier.
const HYSTERESIS: u8 = 4;
/// A build that is this long past its drop time ends without a drop.
const LATE_DROP_MS: u64 = 2000;
/// The BPM for the timers when the BPM is not valid.
const FALLBACK_BPM: f64 = 120.0;
/// The mark of an empty place in a history.
const NONE: u8 = u8::MAX;

/// A set of the scene events, one bit for each entry of `Event::ALL`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct EventSet(pub u32);

impl EventSet {
    fn bit(e: Event) -> u32 {
        let i = Event::ALL.iter().position(|&x| x == e).unwrap_or(0);
        1 << i
    }

    pub fn insert(&mut self, e: Event) {
        self.0 |= Self::bit(e);
    }

    pub fn contains(self, e: Event) -> bool {
        self.0 & Self::bit(e) != 0
    }

    /// An event is in the set when its counter changed. The counters wrap.
    pub fn from_counts(prev: &[u8; 16], now: &[u8; 16]) -> EventSet {
        let mut s = EventSet(0);
        for (i, e) in Event::ALL.iter().enumerate() {
            if prev[i] != now[i] {
                s.insert(*e);
            }
        }
        s
    }

    fn has_phrase_event(self) -> bool {
        Event::ALL
            .iter()
            .any(|&e| e.is_phrase_event() && !e.is_overlay() && self.contains(e))
    }
}

pub struct PilotInput {
    pub now_ms: u64,
    pub playing: bool,
    pub bpm: f64,
    /// The track energy at the playhead (`DropGuess::energy_at`).
    pub track_energy: Option<u8>,
    /// The phrase events that the scene engine gave in this tick, also without presets.
    pub events: EventSet,
    /// The start time of the next Drop phrase, when the rekordbox phrases give it.
    pub drop_at_ms: Option<u64>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Action {
    /// Bit i is set when `auto.moves[i]` runs.
    Moves(u32),
    Energy {
        tier: Tier,
        spot: u8,
    },
    Build {
        from_ms: u64,
        drop_at_ms: Option<u64>,
    },
    Hit {
        strobe: bool,
    },
    /// The build ends without a drop (stop, track change).
    EndBuild,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PilotStatus {
    pub tier: Tier,
    pub spot: u8,
    pub pinned: Option<Tier>,
    pub moves: u32,
    pub drop_in_beats: Option<u16>,
    /// The spot of each bin of the raw energy (`Night::spots`). It changes once each second.
    pub spots: [u8; 32],
}

pub struct Pilot {
    night: Night,
    tier: Option<Tier>,
    spot: u8,
    pin: Option<(Tier, u64)>,
    /// The history of a target sits at the index of its first move.
    move_hist: [[u8; 2]; MAX_MOVES],
    move_plays: [u16; MAX_MOVES],
    rng: u64,
    last_phrase_ms: Option<u64>,
    build_open: bool,
    build_drop_ms: Option<u64>,
    last_strobe_ms: Option<u64>,
    last_moves: u32,
    /// The last phrase bucket. A repick without a phrase event uses it.
    phrase: Option<Event>,
    /// The spots of the night and the time of their last update.
    spots: [u8; 32],
    spots_ms: Option<u64>,
    last_now: u64,
    last_bpm: f64,
    last_drop_at: Option<u64>,
}

impl Default for Pilot {
    fn default() -> Self {
        Pilot {
            night: Night::default(),
            tier: None,
            spot: 50,
            pin: None,
            move_hist: [[NONE; 2]; MAX_MOVES],
            move_plays: [0; MAX_MOVES],
            rng: 0,
            last_phrase_ms: None,
            build_open: false,
            build_drop_ms: None,
            last_strobe_ms: None,
            last_moves: 0,
            phrase: None,
            spots: [50; 32],
            spots_ms: None,
            last_now: 0,
            last_bpm: 0.0,
            last_drop_at: None,
        }
    }
}

/// The length of a beat in milliseconds. A BPM of 0 or less counts as 120 BPM.
fn beat_ms(bpm: f64) -> f64 {
    60_000.0 / if bpm > 0.0 { bpm } else { FALLBACK_BPM }
}

/// The tier after a phrase change. The spot must cross a border by more than `HYSTERESIS`.
fn follow(cur: Tier, spot: u8) -> Tier {
    let stay = match cur {
        Tier::Calm => spot <= CALM_BELOW + HYSTERESIS,
        Tier::Groove => spot + HYSTERESIS >= CALM_BELOW && spot <= PEAK_FROM + HYSTERESIS,
        Tier::Peak => spot + HYSTERESIS >= PEAK_FROM,
    };
    if stay {
        cur
    } else {
        Tier::of(spot)
    }
}

/// Writes the candidate moves of one target into `c` and gives their number. The candidates are
/// the first set that is not empty. The sets are the moves of the phrase, of its family and
/// without a phrase. In each of them, the tier comes first, then Groove.
fn move_cands(
    moves: &[Move],
    target: Target,
    phrase: Option<Event>,
    tier: Tier,
    c: &mut [u8; MAX_MOVES],
) -> usize {
    let mut fill = |ph: Option<Event>, t: Tier| {
        let mut k = 0;
        for (j, m) in moves.iter().enumerate() {
            if m.target == target && m.phrase == ph && t.contains(m.spot) {
                c[k] = j as u8;
                k += 1;
            }
        }
        k
    };
    // The fallback tree of the scene rows: the phrase, its family, then the moves without a
    // phrase. In each node, the tier, then Groove.
    let nodes = [phrase, phrase.and_then(Event::family), None];
    let tiers = [Some(tier), (tier != Tier::Groove).then_some(Tier::Groove)];
    for (i, node) in nodes.into_iter().enumerate() {
        if node.is_none() && i < 2 {
            continue;
        }
        for t in tiers.into_iter().flatten() {
            let k = fill(node, t);
            if k > 0 {
                return k;
            }
        }
    }
    0
}

/// Picks one of the candidates. It skips the last two picks (the last pick when only two
/// candidates exist), then takes the lowest play count and breaks a tie at random.
fn pick(cands: &[u8], hist: &mut [u8; 2], plays: &mut [u16], rng: &mut u64) -> Option<u8> {
    let n = cands.len();
    if n == 0 {
        return None;
    }
    let mut pool = [0u8; MAX_MOVES];
    let mut m = 0;
    for &c in cands {
        let skip = match n {
            1 => false,
            2 => c == hist[0],
            _ => c == hist[0] || c == hist[1],
        };
        if !skip {
            pool[m] = c;
            m += 1;
        }
    }
    let least = pool[..m].iter().map(|&c| plays[usize::from(c)]).min()?;
    let mut ties = [0u8; MAX_MOVES];
    let mut t = 0;
    for &c in &pool[..m] {
        if plays[usize::from(c)] == least {
            ties[t] = c;
            t += 1;
        }
    }
    *rng ^= *rng << 13;
    *rng ^= *rng >> 7;
    *rng ^= *rng << 17;
    let chosen = ties[(*rng % t as u64) as usize];
    plays[usize::from(chosen)] = plays[usize::from(chosen)].saturating_add(1);
    hist[1] = hist[0];
    hist[0] = chosen;
    Some(chosen)
}

impl Pilot {
    pub fn night(&self) -> &Night {
        &self.night
    }

    pub fn set_night(&mut self, night: Night) {
        self.night = night;
    }

    /// Pins a tier for `PIN_MS`. `None` clears the pin at once. The tier changes at the next
    /// phrase change.
    pub fn pin(&mut self, tier: Option<Tier>, now_ms: u64) {
        self.pin = tier.map(|t| (t, now_ms));
    }

    pub fn status(&self) -> PilotStatus {
        let drop_in_beats = self.last_drop_at.filter(|&d| d > self.last_now).map(|d| {
            let b = (d - self.last_now) as f64 / beat_ms(self.last_bpm);
            b.min(f64::from(u16::MAX)) as u16
        });
        PilotStatus {
            tier: self.tier.unwrap_or_default(),
            spot: self.spot,
            pinned: self.pin.map(|p| p.0),
            moves: self.last_moves,
            drop_in_beats,
            spots: self.spots,
        }
    }

    /// The tier that the next phrase gets with this BPM and track energy. It gives the pin, or
    /// the current tier after the hysteresis. It gives `None` before the first tick.
    pub fn tier_now(&self, bpm: f64, track_energy: Option<u8>) -> Option<Tier> {
        let cur = self.tier?;
        let spot = self.night.spot(raw_energy(bpm, track_energy));
        Some(self.pin.map_or_else(|| follow(cur, spot), |p| p.0))
    }

    pub fn tick(&mut self, auto: &Auto, input: &PilotInput, out: &mut impl FnMut(Action)) {
        let now = input.now_ms;
        if self.rng == 0 {
            self.rng = (now ^ 0x9E37_79B9_7F4A_7C15) | 1;
        }
        self.last_now = now;
        self.last_bpm = input.bpm;
        self.last_drop_at = input.drop_at_ms;
        if self
            .pin
            .is_some_and(|(_, set)| now.saturating_sub(set) >= PIN_MS)
        {
            self.pin = None;
        }

        let raw = raw_energy(input.bpm, input.track_energy);
        if self.night.sample(raw, input.playing, now) {
            self.move_hist = [[NONE; 2]; MAX_MOVES];
            self.move_plays = [0; MAX_MOVES];
        }
        let spot = self.night.spot(raw);
        if self
            .spots_ms
            .is_none_or(|t| now.saturating_sub(t) >= 1000 || now < t)
        {
            self.spots_ms = Some(now);
            self.spots = self.night.spots();
        }
        let ev = input.events;
        let pin_tier = self.pin.map(|p| p.0);
        let drop_on = matches!(pin_tier, None | Some(Tier::Peak));

        // The build ends at a stop, a track change, a pin that turns the drop off, or a drop that
        // does not come. A build without a drop time also ends at the next bucket that is not
        // a Build or a Drop.
        if self.build_open {
            let gone = match self.build_drop_ms {
                Some(d) => {
                    (input.drop_at_ms.is_none() && now + 1000 < d)
                        || now > d.saturating_add(LATE_DROP_MS)
                }
                None => [Event::Intro, Event::Groove, Event::Break, Event::Outro]
                    .iter()
                    .any(|&e| ev.contains(e)),
            };
            if !input.playing
                || !drop_on
                || gone
                || ev.contains(Event::Stop)
                || ev.contains(Event::TrackLoad)
            {
                self.end_build(out);
            }
        }
        if !input.playing {
            self.last_phrase_ms = None;
            return;
        }

        let first = self.tier.is_none();
        if first {
            let t = pin_tier.unwrap_or_else(|| Tier::of(spot));
            self.tier = Some(t);
            self.spot = spot;
            out(Action::Energy { tier: t, spot });
        }
        let last_phrase = *self.last_phrase_ms.get_or_insert(now);

        if drop_on {
            self.build(input, out);
        }

        let is_drop = drop_on && ev.contains(Event::Drop);
        let repick = (now.saturating_sub(last_phrase)) as f64 >= REPICK_BEATS * beat_ms(input.bpm);
        if !(ev.has_phrase_event() || repick) {
            return;
        }
        self.last_phrase_ms = Some(now);
        let cur = self.tier.unwrap_or_default();
        let tier = pin_tier.unwrap_or_else(|| follow(cur, spot));
        self.tier = Some(tier);
        self.spot = spot;
        out(Action::Energy { tier, spot });
        if let Some(e) = Event::ALL
            .iter()
            .copied()
            .find(|&e| e.is_bucket() && ev.contains(e))
        {
            self.phrase = Some(e);
        }
        self.pick_all(auto, tier, out);
        if is_drop {
            let cooldown = u64::from(auto.drop.strobe_cooldown_s) * 1000;
            let strobe = self
                .last_strobe_ms
                .is_none_or(|l| now.saturating_sub(l) >= cooldown);
            if strobe {
                self.last_strobe_ms = Some(now);
            }
            self.build_open = false;
            self.build_drop_ms = None;
            out(Action::Hit { strobe });
        }
    }

    fn end_build(&mut self, out: &mut impl FnMut(Action)) {
        self.build_open = false;
        self.build_drop_ms = None;
        out(Action::EndBuild);
    }

    /// Starts the build for a known drop in the window, or for a Build event without a drop time.
    fn build(&mut self, input: &PilotInput, out: &mut impl FnMut(Action)) {
        let now = input.now_ms;
        let future = input.drop_at_ms.filter(|&d| d > now);
        if let Some(d) = future {
            let in_window = (d - now) as f64 <= BUILD_BEATS * beat_ms(input.bpm);
            // A drift of the estimate within one bar is the same drop.
            let bar_ms = (4.0 * beat_ms(input.bpm)) as u64;
            let same =
                self.build_open && self.build_drop_ms.is_some_and(|b| b.abs_diff(d) < bar_ms);
            if same {
                self.build_drop_ms = Some(d);
            } else if in_window {
                self.build_open = true;
                self.build_drop_ms = Some(d);
                out(Action::Build {
                    from_ms: now,
                    drop_at_ms: Some(d),
                });
            }
        } else if input.events.contains(Event::Build) && !self.build_open {
            self.build_open = true;
            self.build_drop_ms = None;
            out(Action::Build {
                from_ms: now,
                drop_at_ms: None,
            });
        }
    }

    /// Picks the moves of a tier and sends them.
    fn pick_all(&mut self, auto: &Auto, tier: Tier, out: &mut impl FnMut(Action)) {
        let moves = &auto.moves[..auto.moves.len().min(MAX_MOVES)];
        let mut mask = 0u32;
        for i in 0..moves.len() {
            let target = moves[i].target;
            // Handle each target once, at its first move.
            if moves[..i].iter().any(|m| m.target == target) {
                continue;
            }
            let mut c = [0u8; MAX_MOVES];
            let k = move_cands(moves, target, self.phrase, tier, &mut c);
            if let Some(j) = pick(
                &c[..k],
                &mut self.move_hist[i],
                &mut self.move_plays,
                &mut self.rng,
            ) {
                mask |= 1 << j;
            }
        }
        self.last_moves = mask;
        out(Action::Moves(mask));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::auto::{MoveShape, Param, Spread};

    fn mv(target: Target, spot: u8) -> Move {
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
            spot,
        }
    }

    fn input(now_ms: u64, events: &[Event]) -> PilotInput {
        let mut e = EventSet::default();
        for &x in events {
            e.insert(x);
        }
        PilotInput {
            now_ms,
            playing: true,
            bpm: 90.0,
            track_energy: None,
            events: e,
            drop_at_ms: None,
        }
    }

    fn run(p: &mut Pilot, a: &Auto, i: &PilotInput) -> Vec<Action> {
        let mut v = Vec::new();
        p.tick(a, i, &mut |x| v.push(x));
        v
    }

    /// The indices of the moves that a tick picked.
    fn picked(v: &[Action]) -> Vec<u8> {
        v.iter()
            .filter_map(|a| match a {
                Action::Moves(m) => Some(*m),
                _ => None,
            })
            .flat_map(|m| (0..32u8).filter(move |i| (m >> i) & 1 == 1))
            .collect()
    }

    /// Room moves at the spots of the three tiers: 0 to 2 Calm, 3 to 5 Groove, 6 to 8 Peak.
    fn tiered() -> Auto {
        only(&[10, 15, 20, 50, 55, 60, 85, 90, 95])
    }

    /// One Room move for each spot.
    fn only(spots: &[u8]) -> Auto {
        Auto {
            moves: spots.iter().map(|&s| mv(Target::Room, s)).collect(),
            ..Auto::default()
        }
    }

    #[test]
    fn picks_move_of_tier_on_phrase_change() {
        let a = tiered();
        let mut p = Pilot::default();
        let v = run(&mut p, &a, &input(1000, &[Event::Intro]));
        let pc = picked(&v);
        assert_eq!(pc.len(), 1);
        assert!([0, 1, 2].contains(&pc[0]), "{pc:?}");
        assert_eq!(p.status().tier, Tier::Calm);
    }

    #[test]
    fn never_repeats_last_two() {
        let a = only(&[10, 11, 12, 13]);
        let mut p = Pilot::default();
        let mut picks = Vec::new();
        for k in 0..40 {
            let v = run(&mut p, &a, &input(1000 + k * 10, &[Event::Groove]));
            picks.extend(picked(&v));
        }
        assert_eq!(picks.len(), 40);
        for i in 2..picks.len() {
            assert_ne!(picks[i], picks[i - 1]);
            assert_ne!(picks[i], picks[i - 2]);
        }
    }

    #[test]
    fn prefers_least_played() {
        let a = only(&[10, 11, 12]);
        let mut p = Pilot::default();
        for k in 0..30 {
            run(&mut p, &a, &input(1000 + k * 10, &[Event::Groove]));
        }
        assert_eq!(&p.move_plays[..3], &[10, 10, 10]);
    }

    #[test]
    fn pick_small_lists() {
        let mut p = Pilot::default();
        let v = run(&mut p, &Auto::default(), &input(1000, &[Event::Groove]));
        assert!(picked(&v).is_empty());
        assert!(v.contains(&Action::Moves(0)));

        let a = only(&[10]);
        let mut p = Pilot::default();
        for k in 0..4 {
            let v = run(&mut p, &a, &input(1000 + k * 10, &[Event::Groove]));
            assert_eq!(picked(&v), vec![0]);
        }

        let a = only(&[10, 12]);
        let mut p = Pilot::default();
        let mut picks = Vec::new();
        for k in 0..6 {
            let v = run(&mut p, &a, &input(1000 + k * 10, &[Event::Groove]));
            picks.extend(picked(&v));
        }
        for w in picks.windows(2) {
            assert_ne!(w[0], w[1]);
        }
    }

    #[test]
    fn one_move_per_target() {
        let a = Auto {
            moves: vec![
                mv(Target::Group(0), 50),
                mv(Target::Group(0), 55),
                mv(Target::Group(1), 50),
                mv(Target::Room, 50),
            ],
            ..Auto::default()
        };
        let mut p = Pilot::default();
        p.pin(Some(Tier::Groove), 0);
        let v = run(&mut p, &a, &input(1000, &[Event::Groove]));
        let mask = v
            .iter()
            .find_map(|x| match x {
                Action::Moves(m) => Some(*m),
                _ => None,
            })
            .unwrap();
        assert_eq!(mask.count_ones(), 3);
        assert_eq!((mask & 0b11).count_ones(), 1);
        assert_eq!(mask & 0b1100, 0b1100);
        assert_eq!(p.status().moves, mask);
    }

    #[test]
    fn repicks_without_phrase_events() {
        // At 120 BPM, the spot of a new night is in Groove.
        let a = only(&[50, 55]);
        let mut p = Pilot::default();
        let mut i = input(1000, &[]);
        i.bpm = 120.0;
        assert!(picked(&run(&mut p, &a, &i)).is_empty());
        i.now_ms = 1000 + 31_990;
        assert!(picked(&run(&mut p, &a, &i)).is_empty());
        i.now_ms = 1000 + 32_000;
        assert_eq!(picked(&run(&mut p, &a, &i)).len(), 1);
    }

    #[test]
    fn tier_hysteresis() {
        assert_eq!(follow(Tier::Calm, 36), Tier::Calm);
        assert_eq!(follow(Tier::Calm, 38), Tier::Calm);
        assert_eq!(follow(Tier::Calm, 39), Tier::Groove);
        assert_eq!(follow(Tier::Groove, 31), Tier::Groove);
        assert_eq!(follow(Tier::Groove, 29), Tier::Calm);
        assert_eq!(follow(Tier::Groove, 84), Tier::Groove);
        assert_eq!(follow(Tier::Groove, 85), Tier::Peak);
        assert_eq!(follow(Tier::Peak, 76), Tier::Peak);
        assert_eq!(follow(Tier::Peak, 75), Tier::Groove);
        assert_eq!(follow(Tier::Calm, 99), Tier::Peak);
    }

    #[test]
    fn pin_holds_and_expires() {
        let a = tiered();
        let mut p = Pilot::default();
        run(&mut p, &a, &input(0, &[]));
        p.pin(Some(Tier::Peak), 0);
        assert_eq!(p.status().pinned, Some(Tier::Peak));
        let v = run(&mut p, &a, &input(10, &[Event::Groove]));
        assert!([6, 7, 8].contains(&picked(&v)[0]));
        assert_eq!(p.status().tier, Tier::Peak);
        let v = run(&mut p, &a, &input(PIN_MS + 1, &[Event::Groove]));
        assert!([0, 1, 2].contains(&picked(&v)[0]));
        assert_eq!(p.status().pinned, None);
        p.pin(Some(Tier::Peak), PIN_MS + 1);
        p.pin(None, PIN_MS + 2);
        assert_eq!(p.status().pinned, None);
    }

    fn builds(v: &[Action]) -> Vec<Action> {
        v.iter()
            .copied()
            .filter(|a| matches!(a, Action::Build { .. }))
            .collect()
    }

    #[test]
    fn build_before_known_drop() {
        let a = tiered();
        let mut p = Pilot::default();
        let mut i = input(1000, &[]);
        i.bpm = 128.0;
        i.drop_at_ms = Some(31_000);
        let v = run(&mut p, &a, &i);
        assert_eq!(
            builds(&v),
            vec![Action::Build {
                from_ms: 1000,
                drop_at_ms: Some(31_000)
            }]
        );
        i.now_ms = 1010;
        assert!(builds(&run(&mut p, &a, &i)).is_empty());
        assert_eq!(p.status().drop_in_beats, Some(63));
        // A drop farther away than the window starts no build.
        let mut q = Pilot::default();
        let mut j = input(1000, &[]);
        j.bpm = 128.0;
        j.drop_at_ms = Some(32_000);
        assert!(builds(&run(&mut q, &a, &j)).is_empty());
    }

    #[test]
    fn drifting_drop_time_is_the_same_drop() {
        let a = tiered();
        let mut p = Pilot::default();
        let mut i = input(1000, &[]);
        i.bpm = 128.0;
        i.drop_at_ms = Some(31_000);
        assert_eq!(builds(&run(&mut p, &a, &i)).len(), 1);
        i.now_ms = 1010;
        i.drop_at_ms = Some(31_900);
        assert!(builds(&run(&mut p, &a, &i)).is_empty());
        assert_eq!(p.build_drop_ms, Some(31_900));
        i.now_ms = 5000;
        i.drop_at_ms = Some(33_800);
        assert_eq!(builds(&run(&mut p, &a, &i)).len(), 1);
    }

    #[test]
    fn overlay_events_are_no_phrase_change() {
        let a = tiered();
        let mut p = Pilot::default();
        run(&mut p, &a, &input(1000, &[]));
        for e in [Event::PhraseChange, Event::Fill] {
            let v = run(&mut p, &a, &input(1010, &[e]));
            assert!(picked(&v).is_empty(), "{e:?}");
        }
    }

    #[test]
    fn build_from_guess() {
        let a = tiered();
        let mut p = Pilot::default();
        let v = run(&mut p, &a, &input(1000, &[Event::Build]));
        assert_eq!(
            builds(&v),
            vec![Action::Build {
                from_ms: 1000,
                drop_at_ms: None
            }]
        );
        assert!(builds(&run(&mut p, &a, &input(1010, &[Event::Build]))).is_empty());
    }

    fn hit(v: &[Action]) -> Option<bool> {
        v.iter().find_map(|a| match a {
            Action::Hit { strobe } => Some(*strobe),
            _ => None,
        })
    }

    #[test]
    fn drop_hits_with_strobe_cooldown() {
        let a = tiered();
        let mut p = Pilot::default();
        let t = 1000;
        assert_eq!(hit(&run(&mut p, &a, &input(t, &[Event::Drop]))), Some(true));
        let v = run(&mut p, &a, &input(t + 60_000, &[Event::Drop]));
        assert_eq!(hit(&v), Some(false));
        let v = run(&mut p, &a, &input(t + 121_000, &[Event::Drop]));
        assert_eq!(hit(&v), Some(true));
    }

    #[test]
    fn calm_pin_turns_off_drop() {
        let a = tiered();
        let mut p = Pilot::default();
        p.pin(Some(Tier::Calm), 0);
        let v = run(&mut p, &a, &input(1000, &[Event::Build]));
        assert!(builds(&v).is_empty());
        let v = run(&mut p, &a, &input(1010, &[Event::Drop]));
        assert_eq!(hit(&v), None);
        assert!([0, 1, 2].contains(&picked(&v)[0]));
    }

    #[test]
    fn peak_pin_keeps_drop() {
        let a = tiered();
        let mut p = Pilot::default();
        p.pin(Some(Tier::Peak), 0);
        let v = run(&mut p, &a, &input(1000, &[Event::Build]));
        assert_eq!(builds(&v).len(), 1);
        let v = run(&mut p, &a, &input(1010, &[Event::Drop]));
        assert_eq!(hit(&v), Some(true));
    }

    #[test]
    fn stop_ends_build() {
        let a = tiered();
        let mut p = Pilot::default();
        run(&mut p, &a, &input(1000, &[Event::Build]));
        let mut i = input(1010, &[]);
        i.playing = false;
        assert_eq!(run(&mut p, &a, &i), vec![Action::EndBuild]);
        assert!(run(&mut p, &a, &i).is_empty());
    }

    #[test]
    fn guessed_build_ends_at_next_bucket() {
        let a = tiered();
        let mut p = Pilot::default();
        run(&mut p, &a, &input(1000, &[Event::Build]));
        assert!(!run(&mut p, &a, &input(1010, &[Event::Build])).contains(&Action::EndBuild));
        let v = run(&mut p, &a, &input(1020, &[Event::Groove]));
        assert!(v.contains(&Action::EndBuild));
        assert!(!p.build_open);
        // A build with a known drop time does not end at a bucket event.
        let mut q = Pilot::default();
        let mut i = input(1000, &[]);
        i.bpm = 128.0;
        i.drop_at_ms = Some(31_000);
        run(&mut q, &a, &i);
        i.now_ms = 1010;
        i.events.insert(Event::Break);
        assert!(!run(&mut q, &a, &i).contains(&Action::EndBuild));
    }

    #[test]
    fn drop_ends_build_without_end_action() {
        let a = tiered();
        let mut p = Pilot::default();
        run(&mut p, &a, &input(1000, &[Event::Build]));
        let v = run(&mut p, &a, &input(1010, &[Event::Drop]));
        assert!(!v.contains(&Action::EndBuild));
        assert!(!p.build_open);
    }

    #[test]
    fn energy_goes_out_at_first_tick() {
        let a = tiered();
        let mut p = Pilot::default();
        let v = run(&mut p, &a, &input(1000, &[]));
        assert!(matches!(
            v[0],
            Action::Energy {
                tier: Tier::Calm,
                ..
            }
        ));
        assert!(run(&mut p, &a, &input(1010, &[])).is_empty());
    }

    #[test]
    fn event_set_from_counts() {
        let mut now = [0u8; 16];
        now[3] = 1;
        let s = EventSet::from_counts(&[0; 16], &now);
        assert!(s.contains(Event::Drop));
        assert!(!s.contains(Event::Build));
        let mut prev = [0u8; 16];
        prev[2] = 255;
        let s = EventSet::from_counts(&prev, &[0; 16]);
        assert!(s.contains(Event::Build));
    }

    fn mvp(target: Target, phrase: Option<Event>, spot: u8) -> Move {
        Move {
            phrase,
            ..mv(target, spot)
        }
    }

    fn mask_of(v: &[Action]) -> Option<u32> {
        v.iter().rev().find_map(|a| match a {
            Action::Moves(m) => Some(*m),
            _ => None,
        })
    }

    fn moves_only(moves: Vec<Move>) -> Auto {
        Auto {
            moves,
            ..Auto::default()
        }
    }

    #[test]
    fn cell_move_replaces_only_its_target() {
        let a = moves_only(vec![
            mvp(Target::Room, None, 90),
            mvp(Target::Group(0), None, 90),
            mvp(Target::Room, Some(Event::Drop), 90),
        ]);
        let mut p = Pilot::default();
        p.pin(Some(Tier::Peak), 0);
        assert_eq!(
            mask_of(&run(&mut p, &a, &input(1000, &[Event::Drop]))),
            Some(0b110)
        );
        assert_eq!(
            mask_of(&run(&mut p, &a, &input(9000, &[Event::Groove]))),
            Some(0b011)
        );
    }

    #[test]
    fn phrase_move_falls_back_to_groove_then_family_then_any() {
        let a = moves_only(vec![
            mvp(Target::Room, Some(Event::Drop), 10),
            mvp(Target::Room, Some(Event::High), 50),
            mvp(Target::Room, None, 90),
        ]);
        let mut p = Pilot::default();
        p.pin(Some(Tier::Peak), 0);
        // Drop at Peak and Groove has nothing. High at Peak has nothing. High at Groove wins.
        assert_eq!(
            mask_of(&run(&mut p, &a, &input(1000, &[Event::Drop]))),
            Some(0b010)
        );
        // Intro is not in High: it falls back to Any at Peak.
        assert_eq!(
            mask_of(&run(&mut p, &a, &input(9000, &[Event::Intro]))),
            Some(0b100)
        );
    }

    #[test]
    fn calm_takes_the_groove_moves_before_any_phrase() {
        let a = moves_only(vec![
            mvp(Target::Room, Some(Event::Build), 50),
            mvp(Target::Room, None, 10),
        ]);
        let mut p = Pilot::default();
        p.pin(Some(Tier::Calm), 0);
        assert_eq!(
            mask_of(&run(&mut p, &a, &input(1000, &[Event::Build]))),
            Some(0b01)
        );
    }

    #[test]
    fn drop_uses_the_real_tier() {
        let a = moves_only(vec![
            mvp(Target::Room, Some(Event::Drop), 50),
            mvp(Target::Room, Some(Event::Drop), 90),
        ]);
        let mut p = Pilot::default();
        let mut i = input(1000, &[Event::Drop]);
        i.bpm = 118.0;
        let v = run(&mut p, &a, &i);
        assert_eq!(p.status().tier, Tier::Groove);
        assert_eq!(mask_of(&v), Some(0b01));
        assert!(v.iter().any(|x| matches!(x, Action::Hit { .. })));
    }

    #[test]
    fn repick_keeps_the_last_phrase() {
        let a = moves_only(vec![
            mvp(Target::Room, Some(Event::Drop), 90),
            mvp(Target::Room, None, 90),
        ]);
        let mut p = Pilot::default();
        p.pin(Some(Tier::Peak), 0);
        assert_eq!(
            mask_of(&run(&mut p, &a, &input(1000, &[Event::Drop]))),
            Some(0b01)
        );
        let later = 1000 + (64.0 * 60_000.0 / 90.0) as u64 + 1;
        assert_eq!(mask_of(&run(&mut p, &a, &input(later, &[]))), Some(0b01));
    }

    #[test]
    fn tier_now_matches_the_next_phrase_tier() {
        let a = Auto::default();
        let mut p = Pilot::default();
        assert_eq!(p.tier_now(118.0, None), None);
        let mut i = input(1000, &[Event::Groove]);
        i.bpm = 118.0;
        run(&mut p, &a, &i);
        assert_eq!(p.status().tier, Tier::Groove);
        assert_eq!(p.tier_now(118.0, None), Some(Tier::Groove));
        assert_eq!(p.tier_now(150.0, None), Some(Tier::Peak));
        i.now_ms = 2000;
        i.bpm = 150.0;
        let v = run(&mut p, &a, &i);
        assert!(v.iter().any(|x| matches!(
            x,
            Action::Energy {
                tier: Tier::Peak,
                ..
            }
        )));
        p.pin(Some(Tier::Calm), 2000);
        assert_eq!(p.tier_now(150.0, None), Some(Tier::Calm));
    }

    #[test]
    fn status_gives_the_spots_of_the_night() {
        let mut p = Pilot::default();
        run(&mut p, &Auto::default(), &input(1000, &[]));
        assert_eq!(p.status().spots, p.night().spots());
    }
}
