//! Draws each page of the OLED with sample data and writes it as a PNG file:
//! `.context/oled/<name>.png` at 4 times the size, and all pages in `sheet.png`.
//!
//! cargo run -p autoblink-core-ui --example screens

use std::fs::{self, File};
use std::io::BufWriter;
use std::path::{Path, PathBuf};

use autoblink_core_midi::tier::Tier;
use autoblink_core_ui::draw::{screen, Frame, Screen, HEIGHT, WIDTH};
use autoblink_core_ui::joystick::Input;
use autoblink_core_ui::menu::{Menu, Page, Target};
use autoblink_core_ui::screen::{
    desk_text, dmx_head, link_rows, mic_text, pin_text, DeckRow, Dmx, Drive, Lights, Meter, Now,
    Wave,
};

/// The pixels of one OLED pixel in the PNG, and the gap between two OLED pixels.
const SCALE: usize = 4;
const LIT: [u8; 3] = [205, 235, 255];
const DARK: [u8; 3] = [8, 10, 14];

/// A track of 400 s at 128 BPM. The phrases are (start bar, name, energy). A bar is 1.875 s.
const PHRASES: [(u32, &str, u32); 7] = [
    (0, "INTRO", 70),
    (32, "BUILD", 110),
    (48, "DROP", 210),
    (80, "BREAK", 55),
    (96, "BUILD", 120),
    (104, "DROP", 220),
    (136, "OUTRO", 80),
];
const LEN_MS: u32 = 400_000;
const BAR_MS: u32 = 1_875;

/// A PWV4 preview of 600 columns with the energy of the phrases and some noise.
fn preview() -> Vec<u8> {
    let mut seed = 7u32;
    (0..600u32)
        .flat_map(|c| {
            let ms = c * LEN_MS / 600;
            let bar = ms / BAR_MS;
            let (start, _, e) = PHRASES.iter().rev().find(|p| p.0 <= bar).unwrap();
            // A build rises to the drop.
            let e = if PHRASES.iter().any(|p| p.0 == *start && p.1 == "BUILD") {
                e + (bar - start) * 6
            } else {
                *e
            };
            seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12_345);
            let noise = (seed >> 16) % 50;
            [((e + noise).min(255)) as u8; 6]
        })
        .collect()
}

fn wave(playhead_ms: u32) -> Wave {
    let mut w = Wave::from_preview(&preview()).unwrap();
    for (bar, name, _) in PHRASES {
        w.mark(bar * BAR_MS, LEN_MS, name == "DROP");
    }
    w.playhead = autoblink_core_ui::screen::column(playhead_ms, LEN_MS);
    w
}

fn meter(tier: Tier, spot: u8, pinned: bool) -> Option<Meter> {
    Some(Meter { tier, spot, pinned })
}

/// The pages of the menu, on page `p`, after the inputs.
fn menu(p: Page, inputs: &[Input], current: &impl Fn(Target) -> i64) -> Menu {
    let mut m = Menu::new();
    while m.page() != p {
        m.input(Input::Right, 0, current);
    }
    for &i in inputs {
        m.input(i, 0, current);
    }
    m
}

fn text(t: Target, v: i64) -> String {
    match t {
        Target::Drive => Drive::from_value(v).label().into(),
        Target::Pin => pin_text(v).into(),
        Target::Setting(110) => ["Off", "Box only", "Merge", "Pass"][v as usize % 4].into(),
        Target::Setting(112 | 119 | 120) => if v != 0 { "On" } else { "Off" }.into(),
        Target::Setting(_) => v.to_string(),
    }
}

fn current(t: Target) -> i64 {
    match t {
        Target::Drive => 2,
        Target::Pin => 0,
        Target::Setting(2) => 7,
        Target::Setting(9) => 1,
        Target::Setting(110) => 2,
        Target::Setting(112) => 1,
        Target::Setting(119) => 1,
        Target::Setting(111) => 1,
        Target::Setting(121) => 255,
        _ => 0,
    }
}

fn main() {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../.context/oled");
    fs::create_dir_all(&dir).unwrap();
    let mut shots: Vec<(&str, Frame)> = Vec::new();
    let mut shot = |name: &'static str, s: Screen, toast: Option<Page>| {
        let mut f = Frame::default();
        screen(&mut f, &s, toast);
        shots.push((name, f));
    };

    // Now: deck 2 in the first drop, the autopilot at Groove.
    let now = Now {
        master: Some(2),
        mic: false,
        bpm: 128.0,
        beat: 3,
        wave: Some(wave(60 * BAR_MS)),
        phrase: Some("DROP".into()),
        phrase_progress: Some(0.375),
        left_s: Some((LEN_MS - 60 * BAR_MS) / 1000),
        drop_bars: None,
        drive: Drive::Auto,
        meter: meter(Tier::Groove, 62, false),
        problem: None,
        ip: None,
    };
    shot("1-now", Screen::Now(&now), None);
    let near = Now {
        wave: Some(wave(100 * BAR_MS)),
        phrase: Some("BUILD".into()),
        left_s: Some((LEN_MS - 100 * BAR_MS) / 1000),
        drop_bars: Some(4),
        beat: 1,
        meter: meter(Tier::Peak, 88, true),
        ..now.clone()
    };
    shot("1-now-drop-soon", Screen::Now(&near), None);
    let mic = Now {
        master: Some(7),
        mic: true,
        bpm: 126.0,
        beat: 2,
        wave: None,
        phrase: Some("MIC LOCKED".into()),
        phrase_progress: None,
        left_s: None,
        drive: Drive::Rules,
        meter: meter(Tier::Calm, 21, false),
        ..now.clone()
    };
    shot("1-now-mic", Screen::Now(&mic), None);
    let fault = Now {
        master: None,
        bpm: 0.0,
        beat: 0,
        wave: None,
        phrase: None,
        phrase_progress: None,
        left_s: None,
        problem: Some("No player found"),
        ip: Some("192.168.1.1".into()),
        ..now.clone()
    };
    shot("1-now-fault", Screen::Now(&fault), None);

    // Lights: the autopilot, then a pin edit.
    let info = Lights {
        meter: meter(Tier::Groove, 62, false),
        scene: "DROP > 2 Strobe".into(),
        flash: None,
        moves: vec!["Circle", "Chase", "Pulse"],
        drop_bars: None,
    };
    let m = menu(Page::Lights, &[], &current);
    let rows = m.rows(text, current);
    shot("2-lights", Screen::Lights(&rows, &info), Some(Page::Lights));
    let m = menu(
        Page::Lights,
        &[Input::Down, Input::Select, Input::Up, Input::Up, Input::Up],
        &current,
    );
    let rows = m.rows(text, current);
    let flash = Lights {
        flash: Some("1 Wash".into()),
        drop_bars: Some(16),
        ..info.clone()
    };
    shot("2-lights-pin-edit", Screen::Lights(&rows, &flash), None);
    let rules = |t: Target| if t == Target::Drive { 1 } else { current(t) };
    let m = menu(Page::Lights, &[], &rules);
    let rows = m.rows(text, rules);
    let manual = Lights {
        meter: meter(Tier::Calm, 20, false),
        scene: "INTRO > 1 Wash".into(),
        moves: vec![],
        ..info.clone()
    };
    shot("2-lights-rules", Screen::Lights(&rows, &manual), None);

    // DMX: two bars at 1 and 17 with a desk fader at 50 % (Merge scales the box Dimmer).
    let mut dmx = Dmx {
        head: dmx_head(
            "Merge",
            &desk_text(true, Some("live"), true),
            &format!("sACN {}", desk_text(true, Some("held"), true)),
        ),
        from: 0,
        last: Some((1, 100)),
        ..Default::default()
    };
    // Bar 1: Dimmer, colour preset, strobe, program, speed. Bar 2 from channel 9 on this screen.
    dmx.input[..5].copy_from_slice(&[128, 0, 0, 0, 0]);
    dmx.output[..5].copy_from_slice(&[100, 0, 40, 0, 0]);
    dmx.input[8..13].copy_from_slice(&[128, 30, 0, 0, 0]);
    dmx.output[8..13].copy_from_slice(&[100, 30, 40, 0, 0]);
    dmx.input[14] = 255;
    dmx.output[14] = 255;
    shot("3-dmx", Screen::Dmx(&dmx), Some(Page::Dmx));
    shot("3-dmx-no-toast", Screen::Dmx(&dmx), None);

    // Decks.
    let decks = [
        DeckRow {
            num: 1,
            master: false,
            playing: false,
            bpm: 126.0,
            pitch: -1.6,
            progress: Some(0.08),
            left_s: Some(400),
        },
        DeckRow {
            num: 2,
            master: true,
            playing: true,
            bpm: 128.0,
            pitch: 0.0,
            progress: Some(0.28),
            left_s: Some(287),
        },
        DeckRow {
            num: 3,
            master: false,
            playing: false,
            bpm: 0.0,
            pitch: 0.0,
            progress: None,
            left_s: None,
        },
    ];
    shot("4-decks", Screen::Decks(&decks), None);

    // Link.
    let link = link_rows(
        "Deck 2",
        "lock",
        &mic_text(true, "listening", 0, 31),
        "Ethernet 169.254.12.40 · WiFi 192.168.1.105",
        "autoblink-3F2A",
        "192.168.1.1",
        None,
    );
    shot("5-link", Screen::Rows(&link), None);
    let link_fault = link_rows(
        "none",
        "idle",
        &mic_text(true, "no_mic", 0, 0),
        "Ethernet: no address",
        "autoblink-3F2A",
        "192.168.1.1",
        Some("No player found"),
    );
    shot("5-link-fault", Screen::Rows(&link_fault), None);

    // Setup: the list, an edit, and the restart question.
    let m = menu(Page::Setup, &[Input::Down, Input::Down], &current);
    shot("6-setup", Screen::Rows(&m.rows(text, current)), None);
    let m = menu(
        Page::Setup,
        &[
            Input::Down,
            Input::Down,
            Input::Down,
            Input::Select,
            Input::Up,
        ],
        &current,
    );
    shot("6-setup-edit", Screen::Rows(&m.rows(text, current)), None);

    for (name, f) in &shots {
        let (w, h, rgb) = image(&[f], 1);
        png(&dir.join(format!("{name}.png")), w, h, &rgb);
    }
    let frames: Vec<&Frame> = shots.iter().map(|s| &s.1).collect();
    let (w, h, rgb) = image(&frames, 2);
    png(&dir.join("sheet.png"), w, h, &rgb);
    for (name, _) in &shots {
        println!("{}", dir.join(format!("{name}.png")).display());
    }
    println!("{}", dir.join("sheet.png").display());
}

/// Puts the frames in a grid of `cols` columns with a gap. Each OLED pixel is a 3 × 3 square
/// with a gap of 1, as on the glass.
fn image(frames: &[&Frame], cols: usize) -> (u32, u32, Vec<u8>) {
    const GAP: usize = 24;
    let (fw, fh) = (WIDTH as usize * SCALE, HEIGHT as usize * SCALE);
    let rows = frames.len().div_ceil(cols);
    let w = cols * fw + (cols + 1) * GAP;
    let h = rows * fh + (rows + 1) * GAP;
    let mut rgb = vec![40u8; w * h * 3];
    for (k, f) in frames.iter().enumerate() {
        let (ox, oy) = (GAP + (k % cols) * (fw + GAP), GAP + (k / cols) * (fh + GAP));
        for y in 0..fh {
            for x in 0..fw {
                let lit =
                    f.0[y / SCALE][x / SCALE] && x % SCALE != SCALE - 1 && y % SCALE != SCALE - 1;
                let c = if lit { LIT } else { DARK };
                let i = ((oy + y) * w + ox + x) * 3;
                rgb[i..i + 3].copy_from_slice(&c);
            }
        }
    }
    (w as u32, h as u32, rgb)
}

fn png(path: &Path, w: u32, h: u32, rgb: &[u8]) {
    let mut enc = png::Encoder::new(BufWriter::new(File::create(path).unwrap()), w, h);
    enc.set_color(png::ColorType::Rgb);
    enc.set_depth(png::BitDepth::Eight);
    enc.write_header().unwrap().write_image_data(rgb).unwrap();
}
