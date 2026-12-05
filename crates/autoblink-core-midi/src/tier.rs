//! The energy tiers of the light autopilot. The scene rows and the autopilot moves use them.

use serde::{Deserialize, Serialize};

/// A spot below this value is in the tier Calm.
pub const CALM_BELOW: u8 = 34;
/// A spot at or above this value is in the tier Peak.
pub const PEAK_FROM: u8 = 80;

/// The energy band of a spot.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Tier {
    Calm,
    #[default]
    Groove,
    Peak,
}

impl Tier {
    pub const ALL: [Tier; 3] = [Tier::Calm, Tier::Groove, Tier::Peak];

    /// The tier of a spot from 0 to 100.
    pub fn of(spot: u8) -> Tier {
        if spot < CALM_BELOW {
            Tier::Calm
        } else if spot >= PEAK_FROM {
            Tier::Peak
        } else {
            Tier::Groove
        }
    }

    /// True when the spot is in this tier.
    pub fn contains(self, spot: u8) -> bool {
        Tier::of(spot) == self
    }

    /// The next lower tier. Calm has none.
    pub fn below(self) -> Option<Tier> {
        match self {
            Tier::Peak => Some(Tier::Groove),
            Tier::Groove => Some(Tier::Calm),
            Tier::Calm => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tier_bands() {
        assert_eq!(Tier::of(0), Tier::Calm);
        assert_eq!(Tier::of(33), Tier::Calm);
        assert_eq!(Tier::of(34), Tier::Groove);
        assert_eq!(Tier::of(79), Tier::Groove);
        assert_eq!(Tier::of(80), Tier::Peak);
        assert_eq!(Tier::of(100), Tier::Peak);
        assert!(Tier::Peak.contains(90));
        assert!(!Tier::Calm.contains(90));
    }

    #[test]
    fn below_steps_down_to_calm() {
        assert_eq!(Tier::Peak.below(), Some(Tier::Groove));
        assert_eq!(Tier::Groove.below(), Some(Tier::Calm));
        assert_eq!(Tier::Calm.below(), None);
    }
}
