//! The pages of the OLED and the input of the stick. The web page keeps all the settings. The box
//! has only the settings and the controls that a user changes at the booth.
//!
//! Left and right flip the pages. After a flip, the name of the page shows for `TOAST_MS`.
//! On Lights and Setup, up and down move the cursor, and a push starts an edit. In an edit, up and
//! down change the shown value, a push applies it, and left or right cancel it. A push of the
//! stick never changes a setting by accident. On DMX, up and down show the previous or the next
//! 16 channels.
//!
//! The menu gives an `Action` for each change. The firmware sends the action through the same
//! functions as the page commands, so the side effects stay the same.

use crate::config::{
    IDX_BEAT_CHANNEL, IDX_BRIGHTNESS, IDX_DMX_IN, IDX_DMX_MODE, IDX_MIC, IDX_ROTATE,
};
use crate::joystick::Input;
use crate::screen::{pair, Row, COLS};

/// The text rows of the display (6 rows of 10 pixels).
pub const ROWS: usize = 6;
/// Without an input for this time, an edit stops and the Setup page goes back to Now.
const TIMEOUT_MS: u64 = 15_000;
/// The name of the page shows for this time after a flip.
const TOAST_MS: u64 = 1_000;
/// The channels on one screen of the DMX page.
pub const DMX_WINDOW: u16 = 16;
/// The channels of a DMX universe.
const UNIVERSE: u16 = 512;
/// The width of the label column of the Lights page.
pub const LABEL: usize = 6;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Page {
    /// The waveform, the beat and the energy of the room.
    #[default]
    Now,
    /// The driver of the lights, the pin of the tier, and what the lights do.
    Lights,
    /// The DMX input next to the DMX output, 16 channels at a time.
    Dmx,
    Decks,
    /// The beat source, the clock, the mic and the network.
    Link,
    Setup,
}

impl Page {
    /// The pages in the order of the right flips.
    pub const ALL: [Page; 6] = [
        Page::Now,
        Page::Lights,
        Page::Dmx,
        Page::Decks,
        Page::Link,
        Page::Setup,
    ];

    pub fn title(self) -> &'static str {
        match self {
            Page::Now => "NOW",
            Page::Lights => "LIGHTS",
            Page::Dmx => "DMX",
            Page::Decks => "DECKS",
            Page::Link => "LINK",
            Page::Setup => "SETUP",
        }
    }

    /// The text of the toast after a flip: "LIGHTS            2/6".
    pub fn toast(self) -> String {
        let n = Page::ALL.iter().position(|&p| p == self).unwrap_or(0) + 1;
        pair(self.title(), &format!("{n}/{}", Page::ALL.len()), COLS)
    }
}

/// The value that an item changes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Target {
    /// The setting with this index.
    Setting(usize),
    /// The driver of the lights: 0 Off, 1 Rules, 2 Auto.
    Drive,
    /// The pin of the tier: 0 auto, 1 calm, 2 groove, 3 peak.
    Pin,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// A number from `lo` to `hi`. Up and down step it by `step`.
    Number { lo: i64, hi: i64, step: i64 },
    /// One of `n` values (0 to n - 1). Up and down wrap around.
    Choice { n: i64 },
    /// A push asks for a confirmation. The second push restarts the box.
    Restart,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Item {
    pub label: &'static str,
    pub target: Target,
    pub kind: Kind,
}

const fn number(label: &'static str, idx: usize, lo: i64, hi: i64, step: i64) -> Item {
    Item {
        label,
        target: Target::Setting(idx),
        kind: Kind::Number { lo, hi, step },
    }
}

const fn choice(label: &'static str, target: Target, n: i64) -> Item {
    Item {
        label,
        target,
        kind: Kind::Choice { n },
    }
}

/// The items of the Lights page. The pin applies only while the autopilot drives the lights.
pub const LIGHTS: [Item; 2] = [
    choice("Drive", Target::Drive, 3),
    choice("Pin", Target::Pin, 4),
];

/// The items of the Setup page. Each value applies only on a push, because a change of the
/// device number makes the virtual CDJ join the network again.
pub const SETUP: [Item; 9] = [
    number("Device Number", 2, 1, 15, 1),
    number("Note Channel", 9, 1, 16, 1),
    choice("DMX Mode", Target::Setting(IDX_DMX_MODE), 4),
    choice("DMX IN", Target::Setting(IDX_DMX_IN), 2),
    choice("Mic", Target::Setting(IDX_MIC), 2),
    // ponytail: the beat channel steps by 1 (150 ms per step while held). Add an acceleration
    // if the users set high channels from the box.
    number("DMX Beat Ch", IDX_BEAT_CHANNEL, 1, 512, 1),
    number("Brightness", IDX_BRIGHTNESS, 1, 255, 16),
    choice("Rotate 180", Target::Setting(IDX_ROTATE), 2),
    Item {
        label: "Restart",
        target: Target::Setting(0),
        kind: Kind::Restart,
    },
];

/// A change that the firmware must do.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    /// Set setting `idx` to `value`.
    Set {
        idx: usize,
        value: i64,
    },
    /// Set the driver of the lights: 0 Off, 1 Rules, 2 Auto.
    Drive(u8),
    /// Pin a tier: 0 auto, 1 calm, 2 groove, 3 peak.
    Pin(u8),
    Restart,
}

#[derive(Debug, Default)]
pub struct Menu {
    page: usize,
    /// The cursor of the Lights page and of the Setup page.
    sel: [usize; 2],
    /// The shown value of the edit of the item at the cursor.
    edit: Option<i64>,
    confirm: bool,
    last_ms: u64,
    /// The time of the last flip.
    flip_ms: Option<u64>,
    /// The first channel of the DMX page, 0 to 496.
    dmx_from: u16,
}

impl Menu {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn page(&self) -> Page {
        Page::ALL[self.page]
    }

    /// The page whose name shows as a toast, during `TOAST_MS` after a flip.
    pub fn toast(&self, now_ms: u64) -> Option<Page> {
        self.flip_ms
            .filter(|&t| now_ms.saturating_sub(t) < TOAST_MS)
            .map(|_| self.page())
    }

    /// The first channel of the DMX page, 0 for channel 1.
    pub fn dmx_from(&self) -> u16 {
        self.dmx_from
    }

    /// The items of the shown page, and the index of its cursor.
    fn list(&self) -> Option<(&'static [Item], usize)> {
        match self.page() {
            Page::Lights => Some((&LIGHTS, 0)),
            Page::Setup => Some((&SETUP, 1)),
            _ => None,
        }
    }

    /// The number of items that the cursor can reach. The pin needs the autopilot.
    fn reach(items: &[Item], current: &impl Fn(Target) -> i64) -> usize {
        if items[0].target == Target::Drive && current(Target::Drive) != 2 {
            1
        } else {
            items.len()
        }
    }

    /// Stops an edit or a confirmation, and leaves the Setup page, after `TIMEOUT_MS` without an
    /// input. The other pages stay, so that a user can keep the DMX page open.
    pub fn tick(&mut self, now_ms: u64) {
        if now_ms.saturating_sub(self.last_ms) < TIMEOUT_MS {
            return;
        }
        self.edit = None;
        self.confirm = false;
        if self.page() == Page::Setup {
            self.page = 0;
        }
    }

    /// Takes one input. `current` gives the present value of a target.
    pub fn input(
        &mut self,
        input: Input,
        now_ms: u64,
        current: impl Fn(Target) -> i64,
    ) -> Option<Action> {
        self.last_ms = now_ms;
        if self.confirm {
            self.confirm = false;
            return (input == Input::Select).then_some(Action::Restart);
        }
        if let Some((items, list)) = self.list() {
            let reach = Self::reach(items, &current);
            let sel = &mut self.sel[list];
            *sel = (*sel).min(reach - 1);
            let item = items[*sel];
            if let Some(v) = self.edit {
                match input {
                    Input::Select => {
                        self.edit = None;
                        return Some(match item.target {
                            Target::Setting(idx) => Action::Set { idx, value: v },
                            Target::Drive => Action::Drive(v as u8),
                            Target::Pin => Action::Pin(v as u8),
                        });
                    }
                    Input::Left | Input::Right => self.edit = None,
                    Input::Up | Input::Down => {
                        let up = input == Input::Up;
                        self.edit = Some(match item.kind {
                            Kind::Number { lo, hi, step } => {
                                (if up { v + step } else { v - step }).clamp(lo, hi)
                            }
                            Kind::Choice { n } => (v + if up { 1 } else { n - 1 }) % n,
                            Kind::Restart => v,
                        });
                    }
                }
                return None;
            }
            match input {
                Input::Up => *sel = (*sel + reach - 1) % reach,
                Input::Down => *sel = (*sel + 1) % reach,
                Input::Select => match item.kind {
                    Kind::Restart => self.confirm = true,
                    _ => self.edit = Some(current(item.target)),
                },
                Input::Left | Input::Right => self.flip(input, now_ms),
            }
            return None;
        }
        match input {
            Input::Left | Input::Right => self.flip(input, now_ms),
            Input::Up if self.page() == Page::Dmx => {
                self.dmx_from = (self.dmx_from + UNIVERSE - DMX_WINDOW) % UNIVERSE;
            }
            Input::Down if self.page() == Page::Dmx => {
                self.dmx_from = (self.dmx_from + DMX_WINDOW) % UNIVERSE;
            }
            _ => {}
        }
        None
    }

    fn flip(&mut self, input: Input, now_ms: u64) {
        let n = Page::ALL.len();
        self.page = if input == Input::Left {
            (self.page + n - 1) % n
        } else {
            (self.page + 1) % n
        };
        self.flip_ms = Some(now_ms);
    }

    /// Makes the item rows of the Lights page or the Setup page. The row at the cursor is
    /// inverted. `text` gives the shown text of a value.
    pub fn rows(
        &self,
        text: impl Fn(Target, i64) -> String,
        current: impl Fn(Target) -> i64,
    ) -> Vec<Row> {
        if self.confirm {
            return [
                "Restart the box?",
                "",
                "Push: restart",
                "Left/right: cancel",
            ]
            .map(|t| Row::new(t, false))
            .into();
        }
        let Some((items, list)) = self.list() else {
            return Vec::new();
        };
        let reach = Self::reach(items, &current);
        let sel = self.sel[list].min(reach - 1);
        let first = sel
            .saturating_sub(ROWS - 1)
            .min(items.len().saturating_sub(ROWS));
        items
            .iter()
            .enumerate()
            .skip(first)
            .take(ROWS)
            .map(|(i, item)| {
                let value = match (i == sel, self.edit, item.kind) {
                    (_, _, Kind::Restart) => String::new(),
                    _ if i >= reach => "-".into(),
                    (true, Some(v), _) => format!("[{}]", text(item.target, v)),
                    _ => text(item.target, current(item.target)),
                };
                let line = match self.page() {
                    Page::Lights => format!("{:<LABEL$}{value}", item.label),
                    _ => pair(item.label, &value, COLS),
                };
                Row::new(line.trim_end(), i == sel)
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(_: Target, v: i64) -> String {
        v.to_string()
    }

    /// The values of a box with the autopilot on and all the settings at `v`.
    fn auto(v: i64) -> impl Fn(Target) -> i64 {
        move |t| if t == Target::Drive { 2 } else { v }
    }

    /// A menu on page `p`.
    fn on(p: Page) -> Menu {
        let mut m = Menu::new();
        while m.page() != p {
            m.input(Input::Right, 0, |_| 0);
        }
        m
    }

    #[test]
    fn left_and_right_flip_the_pages_in_a_ring() {
        let mut m = Menu::new();
        for p in &Page::ALL[1..] {
            m.input(Input::Right, 0, |_| 0);
            assert_eq!(m.page(), *p);
        }
        m.input(Input::Right, 0, |_| 0);
        assert_eq!(m.page(), Page::Now);
        m.input(Input::Left, 0, |_| 0);
        assert_eq!(m.page(), Page::Setup);
    }

    #[test]
    fn up_down_and_push_do_nothing_on_an_info_page() {
        for p in [Page::Now, Page::Decks, Page::Link] {
            let mut m = on(p);
            for i in [Input::Up, Input::Down, Input::Select] {
                assert_eq!(m.input(i, 0, |_| 0), None);
                assert_eq!(m.page(), p);
            }
        }
    }

    #[test]
    fn the_toast_shows_the_page_after_a_flip() {
        let mut m = Menu::new();
        assert_eq!(m.toast(0), None);
        m.input(Input::Right, 5_000, |_| 0);
        assert_eq!(m.toast(5_999), Some(Page::Lights));
        assert_eq!(m.toast(6_000), None);
        assert_eq!(Page::Lights.toast(), "LIGHTS            2/6");
        assert_eq!(Page::Lights.toast().len(), COLS);
    }

    #[test]
    fn the_dmx_page_steps_16_channels_and_wraps() {
        let mut m = on(Page::Dmx);
        assert_eq!(m.dmx_from(), 0);
        m.input(Input::Down, 0, |_| 0);
        assert_eq!(m.dmx_from(), 16);
        m.input(Input::Up, 0, |_| 0);
        m.input(Input::Up, 0, |_| 0);
        assert_eq!(m.dmx_from(), 496);
        m.input(Input::Down, 0, |_| 0);
        assert_eq!(m.dmx_from(), 0);
    }

    #[test]
    fn the_lights_page_sets_the_driver_and_the_pin() {
        let mut m = on(Page::Lights);
        // Drive: Auto, push, down to Rules, push.
        assert_eq!(m.input(Input::Select, 1, auto(0)), None);
        m.input(Input::Down, 2, auto(0));
        assert_eq!(m.rows(text, auto(0))[0].text, "Drive [1]");
        assert_eq!(m.input(Input::Select, 3, auto(0)), Some(Action::Drive(1)));
        // Pin: down to the pin, push, up twice, push.
        m.input(Input::Down, 4, auto(0));
        m.input(Input::Select, 5, auto(0));
        m.input(Input::Up, 6, auto(0));
        m.input(Input::Up, 7, auto(0));
        assert_eq!(m.input(Input::Select, 8, auto(0)), Some(Action::Pin(2)));
        let rows = m.rows(text, auto(0));
        assert_eq!(rows.len(), 2);
        assert!(!rows[0].inverted && rows[1].inverted);
    }

    #[test]
    fn the_pin_needs_the_autopilot() {
        let mut m = on(Page::Lights);
        let rules = |t| if t == Target::Drive { 1 } else { 0 };
        m.input(Input::Down, 1, rules);
        let rows = m.rows(text, rules);
        assert!(rows[0].inverted);
        assert_eq!(rows[1].text, "Pin   -");
        assert_eq!(m.input(Input::Select, 2, rules), None);
        assert_eq!(m.input(Input::Select, 3, rules), Some(Action::Drive(1)));
    }

    #[test]
    fn a_value_applies_only_on_the_push() {
        let mut m = on(Page::Setup);
        // The cursor starts on Device Number.
        assert_eq!(m.input(Input::Select, 1, |_| 7), None);
        assert_eq!(m.input(Input::Up, 2, |_| 7), None);
        assert_eq!(m.input(Input::Up, 3, |_| 7), None);
        let rows = m.rows(text, |_| 7);
        assert!(rows[0].inverted);
        assert!(rows[0].text.starts_with("Device Number"));
        assert!(rows[0].text.ends_with("[9]"));
        assert_eq!(
            m.input(Input::Select, 4, |_| 7),
            Some(Action::Set { idx: 2, value: 9 })
        );
        // The value stays in its range.
        m.input(Input::Select, 5, |_| 14);
        for t in 0..5 {
            m.input(Input::Up, 6 + t, |_| 14);
        }
        assert_eq!(
            m.input(Input::Select, 20, |_| 14),
            Some(Action::Set { idx: 2, value: 15 })
        );
    }

    #[test]
    fn left_or_right_cancels_an_edit_and_stays_on_the_page() {
        let mut m = on(Page::Setup);
        m.input(Input::Down, 1, |_| 0);
        m.input(Input::Down, 2, |_| 0);
        m.input(Input::Select, 3, |_| 2);
        m.input(Input::Down, 4, |_| 2);
        assert!(m.rows(text, |_| 2)[2].text.ends_with("[1]"));
        assert_eq!(m.input(Input::Left, 5, |_| 2), None);
        assert_eq!(m.page(), Page::Setup);
        assert!(m.rows(text, |_| 2)[2].text.ends_with('2'));
    }

    #[test]
    fn a_choice_wraps_around() {
        let mut m = on(Page::Setup);
        m.input(Input::Down, 1, |_| 0);
        m.input(Input::Down, 2, |_| 0);
        m.input(Input::Select, 3, |_| 3);
        m.input(Input::Up, 4, |_| 3);
        assert_eq!(
            m.input(Input::Select, 5, |_| 3),
            Some(Action::Set { idx: 110, value: 0 })
        );
    }

    #[test]
    fn restart_needs_a_confirmation() {
        let mut m = on(Page::Setup);
        m.input(Input::Up, 1, |_| 0);
        assert_eq!(m.input(Input::Select, 2, |_| 0), None);
        assert_eq!(m.rows(text, |_| 0)[0].text, "Restart the box?");
        assert_eq!(m.input(Input::Right, 3, |_| 0), None);
        assert_eq!(m.page(), Page::Setup);
        m.input(Input::Select, 4, |_| 0);
        assert_eq!(m.input(Input::Select, 5, |_| 0), Some(Action::Restart));
    }

    #[test]
    fn the_timeout_stops_an_edit_and_leaves_the_setup() {
        let mut m = on(Page::Setup);
        m.input(Input::Select, 1, |_| 7);
        m.tick(15_000);
        assert_eq!(m.page(), Page::Setup);
        m.tick(15_001);
        assert_eq!(m.page(), Page::Now);
        // Another page stays.
        let mut m = on(Page::Dmx);
        m.tick(60_000);
        assert_eq!(m.page(), Page::Dmx);
    }

    #[test]
    fn the_list_scrolls_to_the_selected_item() {
        let mut m = on(Page::Setup);
        m.input(Input::Up, 1, |_| 0);
        let rows = m.rows(text, |_| 0);
        assert_eq!(rows.len(), ROWS);
        assert_eq!(rows[ROWS - 1].text, "Restart");
        assert!(rows[ROWS - 1].inverted);
        assert!(rows.iter().all(|r| r.text.chars().count() <= COLS));
    }
}
