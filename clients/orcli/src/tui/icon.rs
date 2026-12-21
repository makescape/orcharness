//! Bloub (github.com/jeremy-prt/bloub, MIT) at rest, drawn in the terminal from
//! `assets/bloub.bin`: its round body on a 24 × 24 pixel grid, two pixels a cell with `▀`
//! (its top in the foreground, its bottom in the background), its eyes looking around at
//! random and blinking. `tools/bloub/render.ts` makes the file from Bloub's own engine:
//! change the script, not the frames.
use super::theme::{self, Palette};
use ratatui::style::{Color, Style};
use ratatui::text::{Line, Span};
use std::time::Duration;

const FRAMES_DATA: &[u8] = include_bytes!("../../assets/bloub.bin");
pub const SIZE: usize = 24;
/// Terminal rows the icon takes: two pixels a row.
pub const ROWS: u16 = (SIZE / 2) as u16;
/// The looks of the file: 7 yaws (left to right) by 5 pitches (low to high).
const YAWS: usize = 7;
const PITCHES: usize = 5;
/// Each look comes with its eyes open, half shut, then shut.
const LIDS: usize = 3;
/// The time a frame shows.
pub const FRAME: Duration = Duration::from_millis(50);
/// Bloub holds a look this long, then turns its eyes to another one.
const HOLD: u128 = 1_800;
/// The turn takes this long, the first part of the hold.
const TURN: u128 = 300;
/// The look straight ahead, shown with reduced motion.
const AHEAD: (usize, usize) = (3, 2);

/// The pixel at `x`, `y` of a frame: a big-endian RGB565 value, 0 where the terminal shows.
/// The frames of the dark palette come first, then those of the light one.
fn pixel(palette: Palette, frame: usize, x: usize, y: usize) -> Option<Color> {
    let set = match palette {
        Palette::Dark => 0,
        Palette::Light => 1,
    };
    let at = (((set * YAWS * PITCHES * LIDS + frame) * SIZE + y) * SIZE + x) * 2;
    let value = u16::from_be_bytes([FRAMES_DATA[at], FRAMES_DATA[at + 1]]);
    if value == 0 {
        return None;
    }
    // Each channel widened back to 8 bits, its high bits repeated in the low ones.
    let (r, g, b) = (value >> 11, (value >> 5) & 0x3f, value & 0x1f);
    Some(Color::Rgb(
        (r << 3 | r >> 2) as u8,
        (g << 2 | g >> 4) as u8,
        (b << 3 | b >> 2) as u8,
    ))
}

/// A number that looks random for each hold, the same each time it is asked (splitmix64).
fn mix(hold: u64) -> u64 {
    let mut z = hold.wrapping_add(0x9e37_79b9_7f4a_7c15);
    z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    z ^ (z >> 31)
}

/// Where Bloub looks during a hold: a yaw and a pitch of the file.
fn look(hold: u64) -> (usize, usize) {
    let draw = mix(hold);
    (
        (draw % YAWS as u64) as usize,
        ((draw >> 8) % PITCHES as u64) as usize,
    )
}

/// The frame due `since` the epoch: the look of the hold, reached by a short turn from the
/// last one, and a blink in one hold out of three. The clock drives it, so no state keeps it.
fn frame_at(since: Duration) -> usize {
    let millis = since.as_millis();
    let hold = (millis / HOLD) as u64;
    let into = millis % HOLD;
    let (from, to) = (look(hold.wrapping_sub(1)), look(hold));
    let step = |from: usize, to: usize| {
        let share = into.min(TURN) as f64 / TURN as f64;
        (from as f64 + (to as f64 - from as f64) * share).round() as usize
    };
    let (yaw, pitch) = (step(from.0, to.0), step(from.1, to.1));
    // Half shut, shut, half shut: three frames in the middle of the hold.
    let blinks = (mix(hold) >> 16).is_multiple_of(3) && into >= HOLD / 2;
    let lid = match blinks {
        true => match (into - HOLD / 2) / FRAME.as_millis() {
            0 | 2 => 1,
            1 => 2,
            _ => 0,
        },
        false => 0,
    };
    (pitch * YAWS + yaw) * LIDS + lid
}

/// Bloub as [`ROWS`] lines of [`SIZE`] cells, in the current palette: the frame due now, or
/// its eyes open straight ahead when `moving` is false.
pub fn lines(moving: bool) -> Vec<Line<'static>> {
    let frame = match moving {
        true => frame_at(
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default(),
        ),
        false => (AHEAD.1 * YAWS + AHEAD.0) * LIDS,
    };
    lines_of(theme::current(), frame)
}

fn lines_of(palette: Palette, frame: usize) -> Vec<Line<'static>> {
    // Bloub's own colours: not theme tokens, so they are set as they are.
    (0..SIZE)
        .step_by(2)
        .map(|row| {
            let spans = (0..SIZE).map(|column| {
                let top = pixel(palette, frame, column, row);
                let bottom = pixel(palette, frame, column, row + 1);
                match (top, bottom) {
                    (None, None) => Span::raw(" "),
                    (Some(top), None) => Span::styled("▀", Style::new().fg(top)),
                    (None, Some(bottom)) => Span::styled("▄", Style::new().fg(bottom)),
                    (Some(top), Some(bottom)) => Span::styled("▀", Style::new().fg(top).bg(bottom)),
                }
            });
            Line::from(spans.collect::<Vec<_>>())
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const FRAMES: usize = YAWS * PITCHES * LIDS;

    fn holes(frame: usize) -> usize {
        // The empty pixels inside the body's square: its eyes.
        (6..18)
            .flat_map(|y| (6..18).map(move |x| (x, y)))
            .filter(|&(x, y)| pixel(Palette::Dark, frame, x, y).is_none())
            .count()
    }

    #[test]
    fn the_file_holds_every_frame_of_both_palettes() {
        assert_eq!(FRAMES_DATA.len(), 2 * FRAMES * SIZE * SIZE * 2);
        for palette in [Palette::Dark, Palette::Light] {
            for frame in [0, FRAMES - 1] {
                let lines = lines_of(palette, frame);
                assert_eq!(lines.len(), usize::from(ROWS));
                assert!(lines.iter().all(|line| line.width() == SIZE));
            }
        }
    }

    /// The body is cream on a dark terminal and ink on a light one; its eyes are holes that
    /// close in a blink.
    #[test]
    fn bloub_has_its_body_and_eyes_that_blink() {
        let ahead = (AHEAD.1 * YAWS + AHEAD.0) * LIDS;
        let count = |palette, colour| {
            (0..SIZE * SIZE)
                .filter(|at| pixel(palette, ahead, at % SIZE, at / SIZE) == Some(colour))
                .count()
        };
        assert!(count(Palette::Dark, Color::Rgb(255, 251, 255)) > 300);
        assert!(count(Palette::Light, Color::Rgb(8, 8, 8)) > 300);
        let (open, half, shut) = (holes(ahead), holes(ahead + 1), holes(ahead + 2));
        assert!(open > half && half > shut, "{open} {half} {shut}");
        // The eyes move with the look.
        assert_ne!(
            (0..SIZE * SIZE)
                .map(|at| pixel(Palette::Dark, 0, at % SIZE, at / SIZE))
                .collect::<Vec<_>>(),
            (0..SIZE * SIZE)
                .map(|at| pixel(Palette::Dark, ahead, at % SIZE, at / SIZE))
                .collect::<Vec<_>>()
        );
    }

    /// A hold keeps its look once the turn is over, the next hold may move it, and a blink
    /// closes the eyes for three frames at most.
    #[test]
    fn the_eyes_wander_and_blink_on_the_clock() {
        let at = |millis| frame_at(Duration::from_millis(millis));
        let hold = 40 * HOLD as u64;
        assert_eq!(at(hold + 400) / LIDS, at(hold + 800) / LIDS);
        let looks: std::collections::HashSet<_> =
            (0..20).map(|n| at(n * HOLD as u64 + 400) / LIDS).collect();
        assert!(looks.len() > 5, "{looks:?}");
        let shut = (0..200)
            .flat_map(|n| {
                (0..HOLD as u64)
                    .step_by(50)
                    .map(move |m| n * HOLD as u64 + m)
            })
            .filter(|&millis| at(millis) % LIDS != 0)
            .count();
        assert!(shut > 0 && shut <= 200 * 3, "{shut}");
    }
}
