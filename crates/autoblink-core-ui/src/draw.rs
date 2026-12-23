//! Draws the pages of the OLED (128 × 64 pixels) on an `embedded-graphics` target. The firmware
//! gives the SSD1306 buffer. The tests and the example `screens` give a `Frame` in RAM.
//!
//! The fonts are FONT_6X10 for the rows (21 characters, 6 rows), FONT_4X6 for the labels
//! (32 characters) and FONT_10X20 for the large BPM.

use autoblink_core_midi::tier::{CALM_BELOW, PEAK_FROM};
use embedded_graphics::mono_font::ascii::{FONT_10X20, FONT_4X6, FONT_6X10};
use embedded_graphics::mono_font::{MonoFont, MonoTextStyle};
use embedded_graphics::pixelcolor::BinaryColor;
use embedded_graphics::prelude::*;
use embedded_graphics::primitives::{Circle, PrimitiveStyle, Rectangle, Triangle};
use embedded_graphics::text::{Baseline, Text};

use crate::menu::Page;
use crate::screen::{DeckRow, Dmx, Lights, Meter, Now, Row, Wave, WAVE_COLS};

pub const WIDTH: i32 = 128;
pub const HEIGHT: i32 = 64;

/// The top of the waveform of the Now page, and its height.
const WAVE_Y: i32 = 11;
const WAVE_H: i32 = 26;
/// The base line of the bars of the DMX page. A bar of 255 is `BAR_H` pixels high.
const BAR_BASE: i32 = 57;
const BAR_H: i32 = 48;

/// The content of one page.
pub enum Screen<'a> {
    Now(&'a Now),
    /// The two item rows of the menu, then the info rows.
    Lights(&'a [Row], &'a Lights),
    Dmx(&'a Dmx),
    Decks(&'a [DeckRow]),
    /// The Link page and the Setup page.
    Rows(&'a [Row]),
}

/// Draws a page on a clear target. `toast` puts the name of the page over the top row.
pub fn screen<D: DrawTarget<Color = BinaryColor>>(d: &mut D, s: &Screen, toast: Option<Page>) {
    match s {
        Screen::Now(n) => now(d, n),
        Screen::Lights(items, info) => lights(d, items, info),
        Screen::Dmx(v) => dmx(d, v),
        Screen::Decks(rows) => decks(d, rows),
        Screen::Rows(rows) => {
            for (i, r) in rows.iter().enumerate() {
                row(d, 10 * i as i32, r);
            }
        }
    }
    if let Some(p) = toast {
        row(d, 0, &Row::new(&p.toast(), true));
    }
}

fn now<D: DrawTarget<Color = BinaryColor>>(d: &mut D, n: &Now) {
    let top = match n.wave {
        Some(_) => format!("{} {}", n.source(), n.bpm_text()),
        None => n.source(),
    };
    text(d, &top, 0, 0, &FONT_6X10, BinaryColor::On);
    // The beat in the bar: four dots, the dot of the present beat is full.
    for i in 1..=4u8 {
        let style = if i == n.beat {
            PrimitiveStyle::with_fill(BinaryColor::On)
        } else {
            PrimitiveStyle::with_stroke(BinaryColor::On, 1)
        };
        let x = 93 + 9 * i32::from(i - 1);
        let _ = Circle::new(Point::new(x, 1), 7).into_styled(style).draw(d);
    }
    match &n.wave {
        Some(w) => wave(d, w),
        None => {
            let t = n.bpm_text();
            let x = (WIDTH - 10 * t.len() as i32) / 2;
            text(d, &t, x, 15, &FONT_10X20, BinaryColor::On);
        }
    }
    let phrase = n.phrase_row();
    row(d, 42, &phrase);
    if let Some(p) = n.phrase_progress.filter(|_| !phrase.inverted) {
        // The phrase bar between the name and the time.
        let _ = Rectangle::new(Point::new(40, 44), Size::new(54, 6))
            .into_styled(PrimitiveStyle::with_stroke(BinaryColor::On, 1))
            .draw(d);
        fill(
            d,
            41,
            45,
            (p.clamp(0.0, 1.0) * 52.0) as i32,
            4,
            BinaryColor::On,
        );
    }
    match (n.problem, n.meter) {
        (Some(p), _) => row(d, 54, &Row::new(&format!("! {p}"), true)),
        (None, Some(m)) => {
            let label = n.meter_label(&m);
            if m.pinned {
                // A pinned tier shows inverted.
                fill(d, 0, 54, 6 * label.len() as i32 + 1, 10, BinaryColor::On);
                text(d, label, 1, 54, &FONT_6X10, BinaryColor::Off);
            } else {
                text(d, label, 0, 54, &FONT_6X10, BinaryColor::On);
            }
            meter(d, 42, 54, 64, &m);
        }
        (None, None) => {}
    }
}

/// The waveform: a mirrored bar for each column. The played part shows each second pixel. The
/// playhead is a full line with a gap on each side. Under the waveform, a tick marks each phrase
/// start, and a triangle marks each drop.
fn wave<D: DrawTarget<Color = BinaryColor>>(d: &mut D, w: &Wave) {
    let mid = WAVE_Y + WAVE_H / 2;
    let half = WAVE_H / 2;
    let play = w.playhead.map(i32::from);
    let pixels = (0..WAVE_COLS as i32).flat_map(|x| {
        let h = (i32::from(w.cols[x as usize]) * half + 254) / 255;
        let at_play = play == Some(x);
        let gap = play.is_some_and(|p| (x - p).abs() == 1);
        let played = play.is_some_and(|p| x < p);
        let (top, bottom) = if at_play {
            (WAVE_Y, WAVE_Y + WAVE_H - 1)
        } else {
            (mid - h, mid + h)
        };
        (top..=bottom)
            .filter(move |&y| !gap && (!played || (x + y) % 2 == 0))
            .map(move |y| Pixel(Point::new(x, y), BinaryColor::On))
    });
    let _ = d.draw_iter(pixels);
    let ticks = WAVE_Y + WAVE_H + 1;
    for x in 0..WAVE_COLS as i32 {
        let bit = 1u128 << x;
        if w.drops & bit != 0 {
            let _ = Triangle::new(
                Point::new(x - 2, ticks),
                Point::new(x + 2, ticks),
                Point::new(x, ticks + 2),
            )
            .into_styled(PrimitiveStyle::with_fill(BinaryColor::On))
            .draw(d);
        } else if w.ticks & bit != 0 {
            fill(d, x, ticks, 1, 3, BinaryColor::On);
        }
    }
}

/// The energy meter at `x`, `w` pixels wide, in the text row at `y`: a frame with the spot
/// filled, a mark at each tier border, and the spot number at the right edge.
fn meter<D: DrawTarget<Color = BinaryColor>>(d: &mut D, x: i32, y: i32, w: i32, m: &Meter) {
    let inner = w - 2;
    let _ = Rectangle::new(Point::new(x, y + 1), Size::new(w as u32, 8))
        .into_styled(PrimitiveStyle::with_stroke(BinaryColor::On, 1))
        .draw(d);
    let end = inner * i32::from(m.spot.min(100)) / 100;
    fill(d, x + 1, y + 2, end, 6, BinaryColor::On);
    for border in [CALM_BELOW, PEAK_FROM] {
        let at = inner * i32::from(border) / 100;
        let c = if at < end {
            BinaryColor::Off
        } else {
            BinaryColor::On
        };
        fill(d, x + 1 + at, y + 2, 1, 6, c);
    }
    let spot = m.spot.to_string();
    text(
        d,
        &spot,
        WIDTH - 6 * spot.len() as i32,
        y,
        &FONT_6X10,
        BinaryColor::On,
    );
}

fn lights<D: DrawTarget<Color = BinaryColor>>(d: &mut D, items: &[Row], info: &Lights) {
    for (i, r) in items.iter().enumerate() {
        row(d, 10 * i as i32, r);
    }
    for (i, r) in info.rows().iter().enumerate() {
        row(d, 10 * (items.len() + i) as i32, r);
    }
    if let Some(m) = info.meter {
        // The meter after "Tier  GROOVE".
        meter(d, 76, 10 * items.len() as i32, 30, &m);
    }
}

/// The DMX page: for each channel, the input as a frame and the output as a full bar.
fn dmx<D: DrawTarget<Color = BinaryColor>>(d: &mut D, v: &Dmx) {
    text(d, &v.head, 0, 0, &FONT_4X6, BinaryColor::On);
    let height = |v: u8| (i32::from(v) * BAR_H + 254) / 255;
    for (c, (&i, &o)) in v.input.iter().zip(&v.output).enumerate() {
        let x = 8 * c as i32;
        let h = height(i);
        if h >= 3 {
            let _ = Rectangle::new(Point::new(x, BAR_BASE - h), Size::new(3, h as u32))
                .into_styled(PrimitiveStyle::with_stroke(BinaryColor::On, 1))
                .draw(d);
        } else {
            fill(d, x, BAR_BASE - h, 3, h, BinaryColor::On);
        }
        let h = height(o);
        fill(d, x + 4, BAR_BASE - h, 3, h, BinaryColor::On);
    }
    let dots = (0..WIDTH)
        .step_by(2)
        .map(|x| Pixel(Point::new(x, BAR_BASE), BinaryColor::On));
    let _ = d.draw_iter(dots);
    let y = BAR_BASE + 1;
    text(
        d,
        &(v.from + 1).to_string(),
        0,
        y,
        &FONT_4X6,
        BinaryColor::On,
    );
    text(
        d,
        &(v.from + 9).to_string(),
        64,
        y,
        &FONT_4X6,
        BinaryColor::On,
    );
    if let Some((ch, val)) = v.last {
        let t = format!("ch{ch}={val}");
        text(
            d,
            &t,
            WIDTH - 4 * t.len() as i32,
            y,
            &FONT_4X6,
            BinaryColor::On,
        );
    }
}

/// The Decks page: 16 pixels for each deck. The row of the master deck is inverted. Under each
/// row, a bar shows the playhead in the track.
fn decks<D: DrawTarget<Color = BinaryColor>>(d: &mut D, rows: &[DeckRow]) {
    if rows.is_empty() {
        text(d, "No player found", 19, 27, &FONT_6X10, BinaryColor::On);
        return;
    }
    for (i, r) in rows.iter().take(4).enumerate() {
        let y = 16 * i as i32;
        let c = if r.master {
            fill(d, 0, y, WIDTH, 10, BinaryColor::On);
            BinaryColor::Off
        } else {
            BinaryColor::On
        };
        text(d, &r.text(), 0, y, &FONT_6X10, c);
        if r.playing {
            let _ = Triangle::new(
                Point::new(12, y + 1),
                Point::new(12, y + 8),
                Point::new(16, y + 4),
            )
            .into_styled(PrimitiveStyle::with_fill(c))
            .draw(d);
        } else {
            fill(d, 12, y + 2, 2, 6, c);
            fill(d, 15, y + 2, 2, 6, c);
        }
        if let Some(p) = r.progress {
            let dots = (0..WIDTH)
                .step_by(2)
                .map(|x| Pixel(Point::new(x, y + 12), BinaryColor::On));
            let _ = d.draw_iter(dots);
            let w = (p.clamp(0.0, 1.0) * WIDTH as f32) as i32;
            fill(d, 0, y + 11, w, 3, BinaryColor::On);
        }
    }
}

/// A text row of 10 pixels. An inverted row is a white bar with black text.
fn row<D: DrawTarget<Color = BinaryColor>>(d: &mut D, y: i32, r: &Row) {
    let c = if r.inverted {
        fill(d, 0, y, WIDTH, 10, BinaryColor::On);
        BinaryColor::Off
    } else {
        BinaryColor::On
    };
    text(d, &r.text, 0, y, &FONT_6X10, c);
}

fn text<D: DrawTarget<Color = BinaryColor>>(
    d: &mut D,
    t: &str,
    x: i32,
    y: i32,
    font: &MonoFont,
    c: BinaryColor,
) {
    let style = MonoTextStyle::new(font, c);
    let _ = Text::with_baseline(t, Point::new(x, y), style, Baseline::Top).draw(d);
}

fn fill<D: DrawTarget<Color = BinaryColor>>(
    d: &mut D,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    c: BinaryColor,
) {
    if w > 0 && h > 0 {
        let _ = Rectangle::new(Point::new(x, y), Size::new(w as u32, h as u32))
            .into_styled(PrimitiveStyle::with_fill(c))
            .draw(d);
    }
}

/// A frame buffer in RAM, for the tests and the example `screens`.
pub struct Frame(pub [[bool; WIDTH as usize]; HEIGHT as usize]);

impl Default for Frame {
    fn default() -> Self {
        Self([[false; WIDTH as usize]; HEIGHT as usize])
    }
}

impl OriginDimensions for Frame {
    fn size(&self) -> Size {
        Size::new(WIDTH as u32, HEIGHT as u32)
    }
}

impl DrawTarget for Frame {
    type Color = BinaryColor;
    type Error = core::convert::Infallible;

    fn draw_iter<I: IntoIterator<Item = Pixel<BinaryColor>>>(
        &mut self,
        pixels: I,
    ) -> Result<(), Self::Error> {
        for Pixel(p, c) in pixels {
            if (0..WIDTH).contains(&p.x) && (0..HEIGHT).contains(&p.y) {
                self.0[p.y as usize][p.x as usize] = c.is_on();
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use autoblink_core_midi::tier::Tier;

    fn lit(f: &Frame, x: i32, y: i32) -> bool {
        f.0[y as usize][x as usize]
    }

    #[test]
    fn the_dmx_bars_show_the_input_and_the_output() {
        let mut v = Dmx::default();
        v.input[0] = 255;
        v.output[0] = 128;
        v.output[1] = 255;
        let mut f = Frame::default();
        screen(&mut f, &Screen::Dmx(&v), None);
        // Channel 1: a frame of 48 pixels, hollow in the middle.
        assert!(lit(&f, 0, BAR_BASE - 48) && lit(&f, 2, BAR_BASE - 1));
        assert!(!lit(&f, 1, BAR_BASE - 10));
        // The output bars are full: 128 gives 25 pixels, 255 gives 48.
        assert!(lit(&f, 5, BAR_BASE - 25) && !lit(&f, 5, BAR_BASE - 26));
        assert!(lit(&f, 13, BAR_BASE - 48));
        // Channel 3 is 0 and has no bar.
        assert!(!lit(&f, 16, BAR_BASE - 1) && !lit(&f, 20, BAR_BASE - 1));
    }

    #[test]
    fn the_meter_fills_the_spot_and_marks_the_borders() {
        let n = Now {
            meter: Some(Meter {
                tier: Tier::Groove,
                spot: 50,
                pinned: false,
            }),
            ..Default::default()
        };
        let mut f = Frame::default();
        screen(&mut f, &Screen::Now(&n), None);
        // 62 inner pixels: the spot 50 fills 31. The border 34 is a black line in the fill, the
        // border 80 a white line in the empty part.
        assert!(lit(&f, 43, 58) && lit(&f, 43 + 30, 58) && !lit(&f, 43 + 32, 58));
        assert!(!lit(&f, 43 + 62 * 34 / 100, 58));
        assert!(lit(&f, 43 + 62 * 80 / 100, 58));
    }

    #[test]
    fn the_toast_covers_the_top_row() {
        let mut f = Frame::default();
        screen(&mut f, &Screen::Rows(&[]), Some(Page::Dmx));
        assert!(lit(&f, 127, 0) && lit(&f, 127, 9) && !lit(&f, 127, 10));
    }
}
