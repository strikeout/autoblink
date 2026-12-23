//! The OLED status screen: a 128×64 SSD1306 or SSD1315 on I2C0 (SCL IO14, SDA IO15, address
//! 0x3C or 0x3D). An analog joystick flips the pages and changes the settings: VRx on IO39, VRy on
//! IO35 (ADC1), the switch on IO5 with the internal pull-up. The joystick is optional.
//!
//! The `ui` thread runs on core 0 with a low priority. The `midi` and `prolink-rx` threads run on
//! core 1, so a slow I2C write cannot delay them. Until a display answers, the thread looks for
//! it every `RETRY`. The box works without a display.

use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use autoblink_core_dbserver::{phrase_status, PhraseKind};
use autoblink_core_midi::scenes::{Event, ScenesConfig};
use autoblink_core_midi::MidiConfig;
use autoblink_core_prolink::Deck;
use autoblink_core_ui::config::{
    IDX_BEAT_CHANNEL, IDX_BRIGHTNESS, IDX_DMX_IN, IDX_DMX_MODE, IDX_MIC, IDX_ROTATE,
};
use autoblink_core_ui::draw::{self, Screen};
use autoblink_core_ui::joystick;
use autoblink_core_ui::menu::{Action, Menu, Page, Target};
use autoblink_core_ui::screen::{
    self, column, event_name, link_rows, mic_text, pin_text, preset_name, scene_text, DeckRow,
    Drive, Lights, Meter, Now, Wave,
};
use autoblink_core_ui::{BoxConfig, DmxMode};
use esp_idf_svc::hal::adc::attenuation::DB_12;
use esp_idf_svc::hal::adc::oneshot::config::AdcChannelConfig;
use esp_idf_svc::hal::adc::oneshot::{AdcChannelDriver, AdcDriver};
use esp_idf_svc::hal::adc::{ADC1, ADCCH3, ADCCH7, ADCU1};
use esp_idf_svc::hal::cpu::Core;
use esp_idf_svc::hal::gpio::{Gpio14, Gpio15, Gpio35, Gpio39, Gpio5, Input, PinDriver, Pull};
use esp_idf_svc::hal::i2c::{I2cConfig, I2cDriver, I2C0};
use esp_idf_svc::hal::units::Hertz;
use ssd1306::mode::BufferedGraphicsMode;
use ssd1306::prelude::*;
use ssd1306::{I2CDisplayInterface, Ssd1306};

use crate::net::AP_IP;
use crate::settings::Settings;
use crate::State;

type Display<'a> = Ssd1306<
    I2CInterface<&'a mut I2cDriver<'static>>,
    DisplaySize128x64,
    BufferedGraphicsMode<DisplaySize128x64>,
>;

/// The thread reads the joystick this often.
const TICK: Duration = Duration::from_millis(20);

/// The screen shows a new frame every this many ticks (200 ms), and at once after an input. One
/// full frame over I2C at 400 kHz takes about 25 ms.
const FRAME_TICKS: u32 = 10;

/// The Lights page shows a flash for at least this time, so that a short flash is visible.
const FLASH_SHOW_MS: u64 = 300;

/// The I2C addresses of an SSD1306 or SSD1315 module.
const ADDRESSES: [u8; 2] = [0x3C, 0x3D];

/// Without a display, the thread looks for it again after this time.
const RETRY: Duration = Duration::from_secs(5);

/// When no deck plays for this time, the screen goes to the minimum brightness against burn-in.
const DIM_AFTER: Duration = Duration::from_secs(600);

/// The pins of the joystick.
pub struct Joystick {
    pub adc: ADC1<'static>,
    pub x: Gpio39<'static>,
    pub y: Gpio35<'static>,
    pub sw: Gpio5<'static>,
}

/// The settings that the menu shows. The thread reads them without the lock of `Settings`.
struct Values {
    device: Arc<AtomicU8>,
    midi: Arc<Mutex<MidiConfig>>,
    box_cfg: Arc<Mutex<BoxConfig>>,
    scenes: Arc<Mutex<ScenesConfig>>,
}

impl Values {
    /// The present value of an item of the menu.
    fn number(&self, state: &State, t: Target) -> i64 {
        let cfg = || self.box_cfg.lock().unwrap().clone();
        match t {
            Target::Drive => self.drive(state).value(),
            Target::Pin => screen::pin_value(auto(state).pinned),
            Target::Setting(2) => self.device.load(Ordering::Relaxed).into(),
            Target::Setting(9) => i64::from(self.midi.lock().unwrap().note_channel) + 1,
            Target::Setting(IDX_DMX_MODE) => {
                let mode = cfg().dmx_mode;
                DmxMode::ALL.iter().position(|&m| m == mode).unwrap_or(0) as i64
            }
            Target::Setting(IDX_BEAT_CHANNEL) => cfg().beat_channel.into(),
            Target::Setting(IDX_DMX_IN) => cfg().dmx_in.into(),
            Target::Setting(IDX_MIC) => cfg().mic.into(),
            Target::Setting(IDX_ROTATE) => cfg().rotate.into(),
            Target::Setting(IDX_BRIGHTNESS) => cfg().brightness.into(),
            Target::Setting(_) => 0,
        }
    }

    /// The driver of the lights, as the driver bar of the page shows it.
    fn drive(&self, state: &State) -> Drive {
        #[cfg(feature = "dmx")]
        if state.show.lock().unwrap().auto.on {
            return Drive::Auto;
        }
        #[cfg(not(feature = "dmx"))]
        let _ = state;
        if self.scenes.lock().unwrap().enabled {
            Drive::Rules
        } else {
            Drive::Off
        }
    }

    /// The shown text of the value `v` of an item.
    fn text(&self, t: Target, v: i64) -> String {
        match t {
            Target::Drive => Drive::from_value(v).label().into(),
            Target::Pin => pin_text(v).into(),
            Target::Setting(IDX_DMX_MODE) => DmxMode::ALL
                .get(v as usize)
                .map_or("?", |m| m.label())
                .into(),
            Target::Setting(IDX_DMX_IN | IDX_MIC | IDX_ROTATE) => {
                if v != 0 { "On" } else { "Off" }.into()
            }
            Target::Setting(_) => v.to_string(),
        }
    }
}

/// Starts the `ui` thread. It finds the display, then draws on it.
pub fn start(
    i2c: I2C0<'static>,
    sda: Gpio15<'static>,
    scl: Gpio14<'static>,
    joystick: Joystick,
    state: Arc<State>,
    settings: Arc<Mutex<Settings>>,
) -> anyhow::Result<()> {
    let mut i2c = I2cDriver::new(i2c, sda, scl, &I2cConfig::new().baudrate(Hertz(400_000)))?;
    let (values, ssid) = {
        let s = settings.lock().unwrap();
        let values = Values {
            device: s.device_number.clone(),
            midi: s.midi.clone(),
            box_cfg: s.box_cfg.clone(),
            scenes: s.scenes.clone(),
        };
        // The WiFi settings apply after a restart, so the start value stays right.
        (values, s.ssid().to_string())
    };
    // 1.32.3 used 4876 bytes of the stack (/mem). The waveform and the drawing code of 1.47.0 add
    // about 1 KB (an estimate). Measure it again with /mem on the Now page.
    crate::spawn_rt(c"ui", 7680, 3, Some(Core::Core0), move || {
        let ui = Ui {
            state: &state,
            settings: &settings,
            values: &values,
            ssid: &ssid,
        };
        let mut warned = false;
        loop {
            for addr in ADDRESSES {
                // The display struct holds the 1 KB frame buffer. It goes on the heap, not on
                // the stack of the thread. On the stack, it overflowed the 5 KB stack of 1.24.0.
                let mut display = Box::new(
                    Ssd1306::new(
                        I2CDisplayInterface::new_custom_address(&mut i2c, addr),
                        DisplaySize128x64,
                        DisplayRotation::Rotate0,
                    )
                    .into_buffered_graphics_mode(),
                );
                if display.init().is_ok() {
                    log::info!("The OLED answers at I2C address {addr:#04x}");
                    ui.run(display, joystick);
                }
            }
            if !warned {
                warned = true;
                log::warn!(
                    "No OLED at I2C address 0x3C or 0x3D. {} The firmware tries again every {} s.",
                    scan(&mut i2c),
                    RETRY.as_secs()
                );
            }
            thread::sleep(RETRY);
        }
    })?;
    Ok(())
}

/// Returns a text with the I2C addresses that answer, for the log.
fn scan(i2c: &mut I2cDriver<'static>) -> String {
    let found: Vec<String> = (0x08..0x78u8)
        .filter(|&a| i2c.write(a, &[], 10).is_ok())
        .map(|a| format!("{a:#04x}"))
        .collect();
    if found.is_empty() {
        "No I2C device answers. Examine SDA (IO15), SCL (IO14), VCC (3V3) and GND.".into()
    } else {
        format!("Other I2C devices answer: {}.", found.join(", "))
    }
}

struct Ui<'a> {
    state: &'a State,
    settings: &'a Mutex<Settings>,
    values: &'a Values,
    /// The name of the own WiFi network.
    ssid: &'a str,
}

impl Ui<'_> {
    fn run(&self, mut display: Box<Display<'_>>, pins: Joystick) -> ! {
        // The ADC driver must live as long as its channel drivers.
        let Joystick { adc, x, y, sw } = pins;
        let adc = AdcDriver::new(adc);
        let mut stick = match adc.as_ref() {
            Ok(adc) => stick(adc, x, y, sw).map_err(|e| e.to_string()),
            Err(e) => Err(e.to_string()),
        }
        .inspect_err(|e| {
            log::warn!("The joystick is off: {e}. The status screen works without it.")
        })
        .ok();
        let mut joy = joystick::Joystick::new();
        let mut menu = Menu::new();
        let mut rotate = false;
        // 0 is not a valid setting, so the first frame sets the brightness.
        let mut brightness = 0u8;
        let mut active = Instant::now();
        let mut failed = false;
        let mut tick = 0u32;
        // The preset of the last flash and the time when the thread saw it.
        let mut shown_flash: Option<(u8, u64)> = None;
        loop {
            let now = self.state.now_ms();
            // ESP32 errata 3.11: a power-on of ADC1 pulls IO36 (DMX IN) and IO39 low for about
            // 80 ns. The oneshot driver of ESP-IDF 5.5 keeps ADC1 on while the unit exists, so
            // the reads cause no power-on.
            let input = stick.as_mut().and_then(|(x, y, sw)| {
                let (xv, yv) = (x.read_raw().ok()?, y.read_raw().ok()?);
                let calibrated = joy.center().is_some();
                let input = joy.update(xv, yv, sw.is_low(), now);
                if let Some((cx, cy)) = joy.center().filter(|_| !calibrated) {
                    log::info!("Joystick center: x {cx}, y {cy}");
                }
                if let Some(i) = input {
                    log::info!("Joystick {i:?} (x {xv}, y {yv}) on page {:?}", menu.page());
                }
                input
            });
            // A flash can be shorter than one frame. The thread looks for it at each tick and
            // shows it for `FLASH_SHOW_MS`.
            if menu.page() == Page::Lights {
                if let Some(p) = self.state.midi.lock().unwrap().scene.flash {
                    shown_flash = Some((p, now));
                }
            }
            if let Some(input) = input {
                active = Instant::now();
                self.apply(menu.input(input, now, |t| self.values.number(self.state, t)));
                // Draw the change at once.
                tick = 0;
            }
            menu.tick(now);
            if tick % FRAME_TICKS == 0 {
                if is_playing(self.state) {
                    active = Instant::now();
                }
                let (want_rotate, want_brightness) = {
                    let cfg = self.values.box_cfg.lock().unwrap();
                    (cfg.rotate, cfg.brightness)
                };
                let want_brightness = if active.elapsed() >= DIM_AFTER {
                    1
                } else {
                    want_brightness
                };
                let mut result = Ok(());
                // After a write error, the display can have lost its power and its settings.
                // Initialize it again, and send the rotation and the brightness again.
                if failed {
                    result = display.init();
                    rotate = false;
                    brightness = 0;
                }
                if want_rotate != rotate {
                    rotate = want_rotate;
                    let r = if rotate {
                        DisplayRotation::Rotate180
                    } else {
                        DisplayRotation::Rotate0
                    };
                    result = result.and(display.set_rotation(r));
                }
                if want_brightness != brightness {
                    brightness = want_brightness;
                    result = result.and(display.set_brightness(Brightness::custom(2, brightness)));
                }
                display.clear_buffer();
                let flash = shown_flash
                    .filter(|&(_, t)| now.saturating_sub(t) < FLASH_SHOW_MS)
                    .map(|f| f.0);
                self.draw_page(&mut display, &menu, flash);
                result = result.and(display.flush());
                // Log only the change, not each frame. A loose wire can fail each frame.
                if result.is_err() != failed {
                    failed = result.is_err();
                    match result {
                        Err(e) => log::warn!("The OLED does not answer: {e:?}"),
                        Ok(()) => log::info!("The OLED answers again"),
                    }
                }
            }
            tick = tick.wrapping_add(1);
            thread::sleep(TICK);
        }
    }

    /// Draws the page of the menu. Only the data of that page is read from the state.
    fn draw_page(&self, display: &mut Display<'_>, menu: &Menu, flash: Option<u8>) {
        let state = self.state;
        let toast = menu.toast(state.now_ms());
        let rows = || {
            menu.rows(
                |t, v| self.values.text(t, v),
                |t| self.values.number(state, t),
            )
        };
        match menu.page() {
            Page::Now => {
                let now = now_view(state, self.values.drive(state));
                draw::screen(display, &Screen::Now(&now), toast);
            }
            Page::Lights => {
                let info = self.lights(flash);
                draw::screen(display, &Screen::Lights(&rows(), &info), toast);
            }
            Page::Dmx => {
                #[cfg(feature = "dmx")]
                draw::screen(
                    display,
                    &Screen::Dmx(&self.dmx_view(menu.dmx_from())),
                    toast,
                );
                #[cfg(not(feature = "dmx"))]
                {
                    let text = [screen::Row::new("No DMX in this build", false)];
                    draw::screen(display, &Screen::Rows(&text), toast);
                }
            }
            Page::Decks => draw::screen(display, &Screen::Decks(&deck_rows(state)), toast),
            Page::Link => draw::screen(display, &Screen::Rows(&self.link()), toast),
            Page::Setup => draw::screen(display, &Screen::Rows(&rows()), toast),
        }
    }

    /// The info rows of the Lights page. Each lock is taken alone.
    fn lights(&self, flash: Option<u8>) -> Lights {
        let a = auto(self.state);
        let status = self.state.midi.lock().unwrap().scene;
        // The text is built under the scenes lock: a copy of the scenes every 200 ms gives many
        // heap blocks.
        let (scene, flash) = {
            let cfg = self.values.scenes.lock().unwrap();
            (
                scene_text(&cfg, &status),
                flash.map(|p| preset_name(&cfg, p)),
            )
        };
        Lights {
            meter: a.meter,
            scene,
            flash,
            moves: moves(self.state),
            drop_bars: a.drop_bars,
        }
    }

    /// The DMX page from channel `from` + 1.
    #[cfg(feature = "dmx")]
    fn dmx_view(&self, from: u16) -> screen::Dmx {
        use autoblink_core_dmx::{Proto, SourceState};
        let word = |s: Option<SourceState>| {
            s.map(|s| match s {
                SourceState::Live => "live",
                SourceState::Held => "held",
                SourceState::Fading => "fading",
                SourceState::Black => "black",
            })
        };
        self.state.dmx_live.view_from.store(from, Ordering::Relaxed);
        // One lock only. A second lock in the same statement can wait for the first forever.
        let (mode, dmx_in) = {
            let cfg = self.values.box_cfg.lock().unwrap();
            (cfg.dmx_mode.label(), cfg.dmx_in)
        };
        let s = self.state.dmx_status.lock().unwrap();
        let net = screen::desk_text(true, word(s.hold), s.merged[1]);
        let net = match s.source {
            Some(Proto::Artnet) => format!("Art-Net {net}"),
            Some(Proto::Sacn) => format!("sACN {net}"),
            // The network desk is never DMX IN.
            Some(Proto::DmxIn) | None => net,
        };
        let din = screen::desk_text(dmx_in, word(s.in_hold), s.merged[0]);
        // After a step of the stick, the `dmx` thread needs one frame for the new channels.
        let view = Some(s.view).filter(|v| v.from == from).unwrap_or_default();
        screen::Dmx {
            head: screen::dmx_head(mode, &din, &net),
            from,
            input: view.input,
            output: view.output,
            last: s.last_change,
        }
    }

    fn link(&self) -> Vec<screen::Row> {
        let state = self.state;
        let master = state.tracker.lock().unwrap().master().map(|d| d.num);
        let beat = match master {
            _ if state.mic_master.load(Ordering::Relaxed) => "Mic".into(),
            Some(n) => format!("Deck {n}"),
            None => "none".into(),
        };
        let clock = state.midi.lock().unwrap().clock_state;
        let mic = {
            let m = state.mic.lock().unwrap();
            mic_text(m.enabled, m.state.label(), m.confidence, m.offset_ms)
        };
        let iface = state.iface.lock().unwrap().clone();
        let problem = screen::problem(crate::led::blinks(state));
        link_rows(
            &beat,
            clock,
            &mic,
            &iface,
            self.ssid,
            &AP_IP.to_string(),
            problem,
        )
    }

    /// Sets the driver of the lights, like the driver bar of the page.
    fn set_drive(&self, drive: Drive) {
        log::info!("Lights driver {} from the OLED", drive.label());
        #[cfg(feature = "dmx")]
        {
            let on = drive == Drive::Auto;
            let mut show = self.state.show.lock().unwrap();
            if show.auto.on != on {
                show.auto.on = on;
                drop(show);
                // The `midi` thread copies the settings again. The main loop writes the show to
                // the flash, because a write needs more stack than this thread has.
                self.state.show_rev.fetch_add(1, Ordering::Relaxed);
                self.state.show_dirty.store(true, Ordering::Relaxed);
            }
        }
        // The scene engine sends the console notes in Rules and in Auto.
        // Clone first: `set_scenes` takes the scenes lock.
        let mut cfg = self.values.scenes.lock().unwrap().clone();
        if cfg.enabled != (drive != Drive::Off) {
            cfg.enabled = !cfg.enabled;
            self.settings.lock().unwrap().set_scenes(cfg);
            crate::webui::scenes_changed();
        }
    }

    /// Does a change of the menu with the functions of the page commands. Then the page gets the
    /// new settings.
    fn apply(&self, action: Option<Action>) {
        let result = match action {
            None => return,
            Some(Action::Restart) => {
                log::info!("Restart from the menu of the OLED");
                crate::restart_soon().map_err(|e| e.to_string())
            }
            Some(Action::Set { idx, value }) => {
                self.settings.lock().unwrap().set(idx, &value.to_string())
            }
            Some(Action::Drive(v)) => return self.set_drive(Drive::from_value(v.into())),
            Some(Action::Pin(v)) => {
                // The `midi` thread takes the pin at its next pass.
                #[cfg(feature = "dmx")]
                self.state.auto_pin.store(v, Ordering::Relaxed);
                #[cfg(not(feature = "dmx"))]
                let _ = v;
                return;
            }
        };
        match result {
            Ok(()) => crate::webui::settings_changed(),
            Err(e) => log::warn!("The menu cannot change the setting: {e}"),
        }
    }
}

/// VRx (IO39) is channel 3 of ADC1, VRy (IO35) is channel 7.
type Stick<'a> = (
    AdcChannelDriver<'static, ADCCH3<ADCU1>, &'a AdcDriver<'static, ADCU1>>,
    AdcChannelDriver<'static, ADCCH7<ADCU1>, &'a AdcDriver<'static, ADCU1>>,
    PinDriver<'static, Input>,
);

/// Opens the two ADC channels at 12 dB (0 to about 3.1 V) and the switch input.
fn stick<'a>(
    adc: &'a AdcDriver<'static, ADCU1>,
    x: Gpio39<'static>,
    y: Gpio35<'static>,
    sw: Gpio5<'static>,
) -> anyhow::Result<Stick<'a>> {
    let cfg = AdcChannelConfig {
        attenuation: DB_12,
        ..Default::default()
    };
    Ok((
        AdcChannelDriver::new(adc, x, &cfg)?,
        AdcChannelDriver::new(adc, y, &cfg)?,
        PinDriver::input(sw, Pull::Up)?,
    ))
}

/// The autopilot values of the screen. All are empty in a build without DMX.
#[derive(Default)]
struct AutoView {
    meter: Option<Meter>,
    pinned: Option<autoblink_core_midi::tier::Tier>,
    drop_bars: Option<u16>,
}

fn auto(state: &State) -> AutoView {
    #[cfg(feature = "dmx")]
    if let Some(a) = *state.auto_status.lock().unwrap() {
        return AutoView {
            meter: Some(Meter {
                tier: a.tier,
                spot: a.spot,
                // A pin acts only while the autopilot drives.
                pinned: a.on && a.pinned.is_some(),
            }),
            pinned: a.pinned,
            drop_bars: a.drop_in_beats.filter(|&b| b > 0).map(|b| b.div_ceil(4)),
        };
    }
    #[cfg(not(feature = "dmx"))]
    let _ = state;
    AutoView::default()
}

/// The names of the moves that run, each name once. Empty while the autopilot is off.
fn moves(state: &State) -> Vec<&'static str> {
    #[cfg_attr(not(feature = "dmx"), allow(unused_mut))]
    let mut names = Vec::new();
    #[cfg(feature = "dmx")]
    {
        use autoblink_core_dmx::MoveShape;
        let mask = state
            .auto_status
            .lock()
            .unwrap()
            .filter(|a| a.on)
            .map_or(0, |a| a.moves);
        let show = state.show.lock().unwrap();
        for (i, m) in show.auto.moves.iter().enumerate().take(32) {
            let name = match m.shape {
                MoveShape::Pulse => "Pulse",
                MoveShape::Ramp => "Ramp",
                MoveShape::Sweep => "Sweep",
                MoveShape::Circle => "Circle",
                MoveShape::Figure8 => "Figure8",
                MoveShape::Chase => "Chase",
                MoveShape::Wave => "Wave",
                MoveShape::StrobeBurst => "Strobe",
                MoveShape::Blackout => "Blackout",
                MoveShape::Hold => "Hold",
            };
            if mask >> i & 1 != 0 && !names.contains(&name) {
                names.push(name);
            }
        }
    }
    #[cfg(not(feature = "dmx"))]
    let _ = state;
    names
}

/// True while a deck or the mic gives the beat.
fn is_playing(state: &State) -> bool {
    let now = state.now_ms();
    state.mic_master.load(Ordering::Relaxed)
        || state
            .tracker
            .lock()
            .unwrap()
            .master()
            .is_some_and(|d| d.is_playing(now))
}

/// The bucket of a phrase kind (DROP, BREAK), as the page shows it, or the rekordbox name.
fn bucket_name(kind: PhraseKind) -> String {
    kind.code()
        .and_then(Event::bucket)
        .map_or_else(|| kind.to_string(), event_name)
}

/// The Now page. Each lock is taken alone.
fn now_view(state: &State, drive: Drive) -> Now {
    let a = auto(state);
    let base = Now {
        drive,
        meter: a.meter,
        ..Default::default()
    };
    let mic = state
        .mic_master
        .load(Ordering::Relaxed)
        .then(|| *state.mic.lock().unwrap())
        .and_then(|v| Some((v, v.grid?)));
    if let Some((v, g)) = mic {
        // The mic gives the beat without a player, so a missing player is no fault here. The Link
        // page still shows it.
        return Now {
            master: Some(v.device),
            mic: true,
            bpm: g.bpm(),
            beat: g.current(state.now_us() as f64).0,
            phrase: Some(format!("MIC {}", v.state.label().to_uppercase())),
            ..base
        };
    }
    let problem = screen::problem(crate::led::blinks(state));
    let ip = state.link.lock().unwrap().map(|l| l.ip.to_string());
    let Some(d) = state.tracker.lock().unwrap().master().cloned() else {
        return Now {
            problem,
            ip,
            ..base
        };
    };
    let scene_phrase = state.midi.lock().unwrap().scene.phrase;
    let (wave, phrase) = track_view(state, &d);
    Now {
        master: Some(d.num),
        bpm: d.bpm,
        beat: d.beat,
        wave,
        // A track without rekordbox phrases has the guess of the scene engine.
        phrase_progress: phrase.as_ref().map(|p| p.1),
        phrase: phrase.map(|p| p.0).or(scene_phrase.map(event_name)),
        left_s: left_s(&d),
        drop_bars: a.drop_bars,
        problem,
        ip,
        ..base
    }
}

/// The time to the end of the track.
fn left_s(d: &Deck) -> Option<u32> {
    d.track_len_ms
        .zip(d.playhead_ms)
        .map(|(len, pos)| len.saturating_sub(pos) / 1000)
}

/// The waveform of the track of deck `d`, and the name and the progress of its phrase.
fn track_view(state: &State, d: &Deck) -> (Option<Wave>, Option<(String, f32)>) {
    let tracks = state.tracks.0.lock().unwrap();
    let Some(t) = tracks
        .get(&d.num)
        .filter(|t| t.rekordbox_id == d.track.rekordbox_id && t.rekordbox_id != 0)
    else {
        return (None, None);
    };
    let wave = t.overview.as_ref().and_then(|o| {
        let mut w = Wave::from_preview(&o.preview)?;
        if let Some(len) = d.track_len_ms {
            w.playhead = d.playhead_ms.and_then(|p| column(p, len));
            for p in &o.phrases {
                let drop = p.kind.code().and_then(Event::bucket) == Some(Event::Drop);
                w.mark(p.start_ms, len, drop);
            }
        }
        Some(w)
    });
    let phrase = match (&t.structure, d.beat_count) {
        (Some(Ok(ss)), Some(bc)) => {
            phrase_status(ss, bc).map(|p| (bucket_name(p.kind), p.progress as f32))
        }
        _ => None,
    };
    (wave, phrase)
}

/// The rows of the Decks page, sorted by deck number.
fn deck_rows(state: &State) -> Vec<DeckRow> {
    let now = state.now_ms();
    let tracker = state.tracker.lock().unwrap();
    let master = tracker.master().map(|d| d.num);
    let mut rows: Vec<DeckRow> = tracker
        .decks()
        .iter()
        .map(|d| DeckRow {
            num: d.num,
            master: Some(d.num) == master,
            playing: d.is_playing(now),
            bpm: d.bpm,
            pitch: d.pitch,
            progress: d
                .track_len_ms
                .filter(|&len| len > 0)
                .zip(d.playhead_ms)
                .map(|(len, pos)| pos as f32 / len as f32),
            left_s: left_s(d),
        })
        .collect();
    // The stable sort of std has a frame of 4 KB.
    rows.sort_unstable_by_key(|r| r.num);
    rows
}
