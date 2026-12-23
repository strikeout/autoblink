//! The content of the pages of the OLED. The firmware fills a view from its state, and `draw`
//! puts the view on the display.

use autoblink_core_midi::scenes::{Event, SceneStatus, ScenesConfig, EXTRA_BASE};
use autoblink_core_midi::tier::Tier;

use crate::menu::{LABEL, ROWS};

/// The characters in one row of the small font (6 pixels wide on a 128-pixel display).
pub const COLS: usize = 21;
/// The characters in one row of the label font (4 pixels wide).
pub const LABEL_COLS: usize = 32;
/// The columns of the waveform: one for each pixel.
pub const WAVE_COLS: usize = 128;

/// One text row of a list page.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Row {
    pub text: String,
    /// The row shows white on black: the cursor, a warning or the master deck.
    pub inverted: bool,
}

impl Row {
    pub fn new(text: &str, inverted: bool) -> Self {
        Self {
            text: cut(text),
            inverted,
        }
    }
}

/// The switch "Who drives the lights" of the page.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Drive {
    #[default]
    Off,
    /// Manual rules: the scene engine plays without the autopilot.
    Rules,
    Auto,
}

impl Drive {
    /// The value of the menu: 0 Off, 1 Rules, 2 Auto.
    pub fn value(self) -> i64 {
        self as i64
    }

    pub fn from_value(v: i64) -> Self {
        match v {
            1 => Drive::Rules,
            2 => Drive::Auto,
            _ => Drive::Off,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Drive::Off => "OFF",
            Drive::Rules => "RULES",
            Drive::Auto => "AUTO",
        }
    }
}

/// The name of a tier in upper case.
pub fn tier_name(t: Tier) -> &'static str {
    match t {
        Tier::Calm => "CALM",
        Tier::Groove => "GROOVE",
        Tier::Peak => "PEAK",
    }
}

/// The text of a pin value of the menu: 0 auto, 1 calm, 2 groove, 3 peak.
pub fn pin_text(v: i64) -> &'static str {
    match v {
        1 => "calm",
        2 => "groove",
        3 => "peak",
        _ => "auto",
    }
}

/// The pin value of the menu for a pinned tier.
pub fn pin_value(pinned: Option<Tier>) -> i64 {
    match pinned {
        None => 0,
        Some(Tier::Calm) => 1,
        Some(Tier::Groove) => 2,
        Some(Tier::Peak) => 3,
    }
}

/// The energy meter: the tier and the energy spot of the night.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Meter {
    pub tier: Tier,
    /// The energy spot, 0 to 100.
    pub spot: u8,
    pub pinned: bool,
}

/// The waveform of the master track.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Wave {
    /// The height of each column, 0 to 255.
    pub cols: [u8; WAVE_COLS],
    /// The column of the playhead.
    pub playhead: Option<u8>,
    /// Bit i is 1 when a phrase starts in column i.
    pub ticks: u128,
    /// Bit i is 1 when a Drop phrase starts in column i.
    pub drops: u128,
}

impl Wave {
    /// Makes the waveform from a PWV4 preview (6 bytes for each column). The height of a column
    /// is the highest energy of the preview columns in it, as `DropGuess::from_preview`
    /// measures it. The loudest column of the track is 255. `None` without a preview.
    pub fn from_preview(preview: &[u8]) -> Option<Wave> {
        let n = preview.len() / 6;
        if n == 0 {
            return None;
        }
        let energy = |c: usize| {
            preview[c * 6..c * 6 + 6]
                .iter()
                .map(|&b| u32::from(b))
                .sum()
        };
        let mut raw = [0u32; WAVE_COLS];
        for (i, r) in raw.iter_mut().enumerate() {
            let a = i * n / WAVE_COLS;
            let b = ((i + 1) * n / WAVE_COLS).max(a + 1);
            *r = (a..b).map(energy).max().unwrap_or(0);
        }
        let top = raw.iter().copied().max().unwrap_or(0).max(1);
        let mut cols = [0u8; WAVE_COLS];
        for (c, r) in cols.iter_mut().zip(raw) {
            *c = (r * 255 / top) as u8;
        }
        Some(Wave {
            cols,
            playhead: None,
            ticks: 0,
            drops: 0,
        })
    }

    /// Marks a phrase start at `ms` of a track of `len_ms`. `drop` marks a Drop phrase.
    pub fn mark(&mut self, ms: u32, len_ms: u32, drop: bool) {
        if let Some(c) = column(ms, len_ms) {
            self.ticks |= 1 << c;
            if drop {
                self.drops |= 1 << c;
            }
        }
    }
}

/// The column of the waveform at `ms` of a track of `len_ms`.
pub fn column(ms: u32, len_ms: u32) -> Option<u8> {
    (len_ms > 0 && ms < len_ms)
        .then(|| (u64::from(ms) * WAVE_COLS as u64 / u64::from(len_ms)) as u8)
}

/// The Now page.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Now {
    /// The number of the master deck.
    pub master: Option<u8>,
    /// True while the mic of the box is the master.
    pub mic: bool,
    /// The BPM of the master. 0 when it is not known.
    pub bpm: f64,
    /// The beat in the bar, 1 to 4. 0 when it is not known.
    pub beat: u8,
    pub wave: Option<Wave>,
    /// The phrase of the master deck ("DROP"), or the state of the mic master ("MIC LOCKED").
    pub phrase: Option<String>,
    /// The part of the phrase that played, 0 to 1. The page draws it as a bar.
    pub phrase_progress: Option<f32>,
    /// The time to the end of the track.
    pub left_s: Option<u32>,
    /// The bars to a known drop.
    pub drop_bars: Option<u16>,
    pub drive: Drive,
    /// `None` without the autopilot (a firmware without DMX).
    pub meter: Option<Meter>,
    /// The text of a blink code of the status LED that tells of a fault.
    pub problem: Option<&'static str>,
    /// The address of the page.
    pub ip: Option<String>,
}

/// From this number of bars before a known drop, the Now page shows the count.
pub const DROP_SHOW_BARS: u16 = 8;
/// The characters of the phrase name before the phrase bar of the Now page.
pub const PHRASE_NAME: usize = 6;

impl Now {
    /// The source of the beat: "D2", "MIC" or "NO BEAT".
    pub fn source(&self) -> String {
        match self.master {
            _ if self.mic => "MIC".into(),
            Some(n) => format!("D{n}"),
            None => "NO BEAT".into(),
        }
    }

    pub fn bpm_text(&self) -> String {
        if self.bpm > 0.0 {
            format!("{:.1}", self.bpm)
        } else {
            "---.-".into()
        }
    }

    /// The row under the waveform: the drop count (inverted), the phrase, or the address. With
    /// a phrase progress, the name has at most `PHRASE_NAME` characters, and the page draws the
    /// bar between the name and the time.
    pub fn phrase_row(&self) -> Row {
        let left = self
            .left_s
            .map_or(String::new(), |s| format!("-{}:{:02}", s / 60, s % 60));
        match self.drop_bars.filter(|&b| b <= DROP_SHOW_BARS) {
            Some(b) => {
                let unit = if b == 1 { "BAR" } else { "BARS" };
                Row::new(&pair(&format!("DROP IN {b} {unit}"), &left, COLS), true)
            }
            None => match (&self.phrase, self.master, &self.ip) {
                (Some(p), _, _) if self.phrase_progress.is_some() => {
                    let name: String = ascii(p).chars().take(PHRASE_NAME).collect();
                    Row::new(&pair(&name, &left, COLS), false)
                }
                (Some(p), _, _) => Row::new(&pair(&ascii(p), &left, COLS), false),
                (None, None, Some(ip)) => Row::new(ip, false),
                _ => Row::new(&left, false),
            },
        }
    }

    /// The label of the meter: the tier while the autopilot drives, else the driver.
    pub fn meter_label(&self, m: &Meter) -> &'static str {
        match self.drive {
            Drive::Auto => tier_name(m.tier),
            d => d.label(),
        }
    }
}

/// The Lights page, under the two item rows of the menu.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Lights {
    pub meter: Option<Meter>,
    /// The scene row and its preset: "DROP > 2 Strobe".
    pub scene: String,
    /// The preset of a flash: "1 Wash".
    pub flash: Option<String>,
    /// The moves of the autopilot that run.
    pub moves: Vec<&'static str>,
    pub drop_bars: Option<u16>,
}

impl Lights {
    /// The info rows: tier, scene, moves, drop. The firmware draws the meter in the tier row.
    pub fn rows(&self) -> [Row; 4] {
        let tier = self.meter.map_or("-", |m| tier_name(m.tier)).to_string();
        let scene = match &self.flash {
            Some(f) => Row::new(&format!("{:<LABEL$}* {f}", "Scene"), true),
            None => Row::new(&format!("{:<LABEL$}{}", "Scene", self.scene), false),
        };
        let drop = self
            .drop_bars
            .map_or("-".into(), |b| format!("in {b} bars"));
        [
            Row::new(&format!("{:<LABEL$}{tier}", "Tier"), false),
            scene,
            Row::new(
                &format!("{:<LABEL$}{}", "Moves", fit(&self.moves, COLS - LABEL)),
                false,
            ),
            Row::new(&format!("{:<LABEL$}{drop}", "Drop"), false),
        ]
    }
}

/// Puts names into `width` characters with a space between them. The names that do not fit
/// show as "+n". No names give "-".
pub fn fit(names: &[&str], width: usize) -> String {
    if names.is_empty() {
        return "-".into();
    }
    let mut out = String::new();
    for (i, n) in names.iter().enumerate() {
        let rest = names.len() - i - 1;
        let more = if rest > 0 {
            format!(" +{rest}")
        } else {
            String::new()
        };
        let sep = if out.is_empty() { "" } else { " " };
        if out.len() + sep.len() + n.len() + more.len() > width {
            let more = format!("+{}", names.len() - i);
            return if out.is_empty() {
                more
            } else {
                format!("{out} {more}")
            };
        }
        out.push_str(sep);
        out.push_str(n);
    }
    out
}

/// The DMX page: 16 channels of the input next to the output.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Dmx {
    /// The label row: the mode and the state of the two desks.
    pub head: String,
    /// The first channel, 0 for channel 1.
    pub from: u16,
    /// The highest value of the desks in the merge.
    pub input: [u8; 16],
    pub output: [u8; 16],
    /// The channel (1 to 512) and the value of the last change in the output.
    pub last: Option<(u16, u8)>,
}

/// The label row of the DMX page: "MERGE  IN live  NET sACN held". `net` has the protocol.
pub fn dmx_head(mode: &str, din: &str, net: &str) -> String {
    let t = format!("{}  IN {din}  NET {net}", mode.to_uppercase());
    t.chars().take(LABEL_COLS).collect()
}

/// The state of one desk for the DMX page. `on` is false when the setting turns the desk off.
/// `state` is the state of the source ("live", "held"), `None` before the first frame.
pub fn desk_text(on: bool, state: Option<&str>, merged: bool) -> String {
    match (on, state) {
        (false, _) => "off".into(),
        (true, None) => "-".into(),
        (true, Some(_)) if !merged => "left".into(),
        (true, Some(s)) => s.into(),
    }
}

/// The text of a blink code of the status LED (see the table in AGENTS.md).
pub fn blink_text(blinks: u64) -> &'static str {
    match blinks {
        1 => "No network address",
        2 => "Joining Pro DJ Link",
        3 => "No player found",
        4 => "WiFi join failed",
        _ => "Error",
    }
}

/// The blink codes that tell of a fault. Code 2 is the join of the virtual CDJ: the beats arrive
/// already, so it is no fault.
pub fn problem(blinks: Option<u64>) -> Option<&'static str> {
    blinks.filter(|&b| b != 2).map(blink_text)
}

/// Cuts a text to one row.
fn cut(t: &str) -> String {
    t.chars().take(COLS).collect()
}

/// Puts `label` on the left and `value` on the right of a row of `width` characters. A long
/// label is cut, so that one space stays between the two.
pub fn pair(label: &str, value: &str, width: usize) -> String {
    let value: String = value.chars().take(width).collect();
    let room = width - value.chars().count();
    let label: String = label.chars().take(room.saturating_sub(1)).collect();
    format!("{label:<room$}{value}")
}

/// Replaces each character that the ASCII fonts of the OLED cannot show with "?".
pub fn ascii(t: &str) -> String {
    t.chars()
        .map(|c| {
            if c.is_ascii() && !c.is_ascii_control() {
                c
            } else {
                '?'
            }
        })
        .collect()
}

/// One deck of the Decks page.
#[derive(Debug, Clone, PartialEq)]
pub struct DeckRow {
    pub num: u8,
    pub master: bool,
    pub playing: bool,
    pub bpm: f64,
    /// The pitch in percent.
    pub pitch: f64,
    /// The playhead in the track, 0 to 1.
    pub progress: Option<f32>,
    /// The time to the end of the track.
    pub left_s: Option<u32>,
}

impl DeckRow {
    /// The text of the deck: "1   128.0 +0.0%  -3:12". The firmware draws the play state into
    /// the two spaces after the number.
    pub fn text(&self) -> String {
        let bpm = if self.bpm > 0.0 {
            format!("{:5.1}", self.bpm)
        } else {
            "  ---".into()
        };
        let left = self
            .left_s
            .map_or(String::new(), |s| format!("-{}:{:02}", s / 60, s % 60));
        pair(
            &format!("{}   {bpm} {:+.1}%", self.num, self.pitch),
            &left,
            COLS,
        )
        .trim_end()
        .into()
    }
}

/// The Link page: the beat source with the clock, the mic, the interfaces, the own WiFi network
/// with the address of the page, and a fault. `iface` has the parts with " · " between them.
pub fn link_rows(
    beat: &str,
    clock: &str,
    mic: &str,
    iface: &str,
    ssid: &str,
    page: &str,
    problem: Option<&str>,
) -> Vec<Row> {
    let mut rows = vec![
        Row::new(
            &pair(&format!("Beat {beat}"), &format!("clk {clock}"), COLS),
            false,
        ),
        Row::new(&format!("Mic  {mic}"), false),
    ];
    rows.extend(
        iface
            .split(" · ")
            .filter(|p| !p.is_empty())
            // "Ethernet 169.254.12.40" has 22 characters.
            .map(|p| Row::new(&p.replacen("Ethernet", "Eth", 1), false)),
    );
    rows.push(Row::new(&format!("AP {ssid}"), false));
    rows.push(Row::new(&format!("Page {page}"), false));
    if let Some(p) = problem {
        rows.truncate(ROWS - 1);
        rows.push(Row::new(&format!("! {p}"), true));
    }
    rows.truncate(ROWS);
    rows
}

/// The mic for the Link page: "locked 92% +31ms", "no module" or "off".
pub fn mic_text(enabled: bool, state: &str, confidence: u8, offset_ms: i16) -> String {
    match state {
        _ if !enabled => "off".into(),
        "no_mic" => "no module".into(),
        "locked" | "flywheel" => format!("{state} {confidence}% {offset_ms:+}ms"),
        s => s.into(),
    }
}

/// The name of an event in upper case, as the page shows it: "DROP", "BREAK".
pub fn event_name(e: Event) -> String {
    format!("{e:?}").to_uppercase()
}

/// The number and the name of a preset: "3 Strobe", or "X1 Fog" for an extra note.
pub fn preset_name(cfg: &ScenesConfig, preset: u8) -> String {
    let (num, label) = match preset.checked_sub(EXTRA_BASE) {
        Some(k) => (
            format!("X{}", u16::from(k) + 1),
            cfg.extra.get(usize::from(k)).map(|x| x.label.as_str()),
        ),
        None => (
            (u16::from(preset) + 1).to_string(),
            cfg.labels.get(usize::from(preset)).map(String::as_str),
        ),
    };
    match label.filter(|l| !l.is_empty()) {
        Some(l) => format!("{num} {}", ascii(l)),
        None => num,
    }
}

/// The scene for the Lights page: "DROP > 2 Strobe", "-" without a scene, "off" while the
/// scene engine is off.
pub fn scene_text(cfg: &ScenesConfig, s: &SceneStatus) -> String {
    if !cfg.enabled {
        return "off".into();
    }
    let Some((e, row)) = s.row.and_then(|e| Some((e, cfg.row_for(e, s.lookup)?))) else {
        return "-".into();
    };
    match s.step.filter(|&i| i < row.len()) {
        Some(i) => format!("{} > {}", event_name(e), preset_name(cfg, row.preset(i))),
        None => event_name(e),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pair_puts_the_value_on_the_right_and_cuts_the_label() {
        assert_eq!(pair("Mode", "Merge", 12), "Mode   Merge");
        assert_eq!(pair("A long label", "1234", 10), "A lon 1234");
        assert_eq!(pair("A long label", "1234", 10).len(), 10);
    }

    #[test]
    fn the_wave_folds_the_preview_to_128_columns() {
        // 600 columns: the energy rises with the column, column 599 is the loudest.
        let preview: Vec<u8> = (0..600u32)
            .flat_map(|c| [(c * 255 / 599) as u8; 6])
            .collect();
        let w = Wave::from_preview(&preview).unwrap();
        assert_eq!(w.cols[127], 255);
        assert!(w.cols[0] < 3);
        assert!(w.cols.windows(2).all(|p| p[0] <= p[1]));
        // A short preview fills each column.
        let w = Wave::from_preview(&[100; 60]).unwrap();
        assert!(w.cols.iter().all(|&c| c == 255));
        assert_eq!(Wave::from_preview(&[]), None);
    }

    #[test]
    fn a_phrase_mark_goes_into_its_column() {
        let mut w = Wave::from_preview(&[1; 6]).unwrap();
        w.mark(0, 200_000, false);
        w.mark(150_000, 200_000, true);
        w.mark(200_000, 200_000, true);
        assert_eq!(w.ticks, 1 | 1 << 96);
        assert_eq!(w.drops, 1 << 96);
        assert_eq!(column(199_999, 200_000), Some(127));
        assert_eq!(column(5, 0), None);
    }

    #[test]
    fn the_now_row_shows_the_drop_count_the_phrase_or_the_address() {
        let mut n = Now {
            master: Some(2),
            phrase: Some("CHORUS 3".into()),
            left_s: Some(192),
            drop_bars: Some(12),
            ..Default::default()
        };
        assert_eq!(n.phrase_row(), Row::new("CHORUS 3        -3:12", false));
        n.phrase_progress = Some(0.5);
        assert_eq!(n.phrase_row().text, "CHORUS          -3:12");
        n.drop_bars = Some(4);
        assert_eq!(n.phrase_row(), Row::new("DROP IN 4 BARS  -3:12", true));
        let n = Now {
            ip: Some("192.168.1.1".into()),
            ..Default::default()
        };
        assert_eq!(n.phrase_row().text, "192.168.1.1");
        assert_eq!(n.source(), "NO BEAT");
        assert_eq!(n.bpm_text(), "---.-");
    }

    #[test]
    fn the_meter_label_is_the_tier_only_in_auto() {
        let m = Meter {
            tier: Tier::Peak,
            spot: 90,
            pinned: false,
        };
        let mut n = Now {
            drive: Drive::Auto,
            ..Default::default()
        };
        assert_eq!(n.meter_label(&m), "PEAK");
        n.drive = Drive::Rules;
        assert_eq!(n.meter_label(&m), "RULES");
    }

    #[test]
    fn fit_shows_the_names_that_fit() {
        assert_eq!(fit(&[], 15), "-");
        assert_eq!(fit(&["Circle", "Sweep"], 15), "Circle Sweep");
        assert_eq!(fit(&["Circle", "Sweep", "Pulse"], 15), "Circle Sweep +1");
        assert_eq!(
            fit(&["StrobeBurst", "Figure8", "Chase"], 15),
            "StrobeBurst +2"
        );
    }

    #[test]
    fn the_dmx_head_shows_the_two_desks() {
        assert_eq!(
            dmx_head("Merge", &desk_text(true, Some("live"), true), "sACN held"),
            "MERGE  IN live  NET sACN held"
        );
        assert_eq!(desk_text(false, Some("live"), true), "off");
        assert_eq!(desk_text(true, None, false), "-");
        assert_eq!(desk_text(true, Some("held"), false), "left");
        assert!(dmx_head("Box only", "fading", "Art-Net fading").len() <= LABEL_COLS);
    }

    #[test]
    fn the_deck_row_leaves_room_for_the_play_state() {
        let r = DeckRow {
            num: 2,
            master: true,
            playing: true,
            bpm: 127.96,
            pitch: 1.24,
            progress: Some(0.5),
            left_s: Some(400),
        };
        assert_eq!(r.text(), "2   128.0 +1.2% -6:40");
        let r = DeckRow {
            bpm: 0.0,
            pitch: -12.5,
            left_s: None,
            ..r
        };
        assert_eq!(r.text(), "2     --- -12.5%");
    }

    #[test]
    fn the_link_page_ends_with_the_fault() {
        let rows = link_rows(
            "Deck 2",
            "lock",
            "locked 92% +31ms",
            "Ethernet 169.254.1.2 · WiFi 192.168.1.104",
            "autoblink-D06D",
            "192.168.1.1",
            Some("No player found"),
        );
        assert_eq!(rows[0].text, "Beat Deck 2  clk lock");
        assert_eq!(rows[3].text, "WiFi 192.168.1.104");
        assert_eq!(rows[4].text, "AP autoblink-D06D");
        assert_eq!(rows[5], Row::new("! No player found", true));
        assert!(rows.iter().all(|r| r.text.len() <= COLS));
    }

    #[test]
    fn the_mic_text_shows_the_lock() {
        assert_eq!(mic_text(true, "locked", 92, 31), "locked 92% +31ms");
        assert_eq!(mic_text(true, "no_mic", 0, 0), "no module");
        assert_eq!(mic_text(false, "locked", 92, 31), "off");
    }

    fn scenes() -> ScenesConfig {
        serde_json::from_str(
            r#"{"enabled":true,"channel":0,"first_note":36,"count":4,"one_at_a_time":true,
            "labels":["Wash","Strobe Rot","",""],"extra":[{"note":90,"label":"Fog"}],
            "rows":[{"event":"drop","presets":[1,2,32]}]}"#,
        )
        .unwrap()
    }

    #[test]
    fn the_scene_shows_the_row_and_its_preset() {
        let mut cfg = scenes();
        let s = SceneStatus {
            row: Some(Event::Drop),
            step: Some(0),
            ..Default::default()
        };
        assert_eq!(scene_text(&cfg, &s), "DROP > 2 Strobe Rot");
        let s = SceneStatus { step: Some(2), ..s };
        assert_eq!(scene_text(&cfg, &s), "DROP > X1 Fog");
        assert_eq!(scene_text(&cfg, &SceneStatus::default()), "-");
        cfg.enabled = false;
        assert_eq!(scene_text(&cfg, &s), "off");
        assert_eq!(preset_name(&scenes(), 2), "3");
    }

    #[test]
    fn the_lights_rows_show_a_flash_inverted() {
        let l = Lights {
            scene: "DROP > 2".into(),
            flash: Some("1 Wash".into()),
            moves: vec!["Circle"],
            drop_bars: Some(8),
            ..Default::default()
        };
        let rows = l.rows();
        assert_eq!(rows[0].text, "Tier  -");
        assert_eq!(rows[1], Row::new("Scene * 1 Wash", true));
        assert_eq!(rows[2].text, "Moves Circle");
        assert_eq!(rows[3].text, "Drop  in 8 bars");
    }
}
