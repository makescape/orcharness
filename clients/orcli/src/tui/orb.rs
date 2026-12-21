//! The thinking orb: points spread on a sphere that turns, drawn in braille (each cell two
//! dots wide and four tall), as the dotted orbs of AI interfaces show a model thinking.

/// Points on the sphere, spread evenly (a Fibonacci lattice).
const POINTS: usize = 26;
/// How far the sphere turns at each frame (a quarter of a second), in radians: a turn in
/// about six seconds.
const STEP: f64 = 0.25;

/// The orb at frame `tick`, `columns` cells wide and `rows` tall: the points of the half
/// facing the reader, the sphere turning around its slightly tilted vertical axis.
pub fn rows(tick: usize, columns: usize, rows: usize) -> Vec<String> {
    let (width, height) = (columns * 2, rows * 4);
    let mut dots = vec![vec![false; width]; height];
    let golden = std::f64::consts::PI * (3.0 - 5f64.sqrt());
    let turn = tick as f64 * STEP;
    let tilt: f64 = 0.35;
    for at in 0..POINTS {
        let y = 1.0 - 2.0 * (at as f64 + 0.5) / POINTS as f64;
        let radius = (1.0 - y * y).sqrt();
        let angle = golden * at as f64 + turn;
        let (x, z) = (radius * angle.cos(), radius * angle.sin());
        // Tilted toward the reader, so that the top shows.
        let (y, z) = (
            y * tilt.cos() - z * tilt.sin(),
            y * tilt.sin() + z * tilt.cos(),
        );
        if z < -0.15 {
            continue;
        }
        let column = ((x + 1.0) / 2.0 * (width as f64 - 1.0)).round() as usize;
        let row = ((1.0 - y) / 2.0 * (height as f64 - 1.0)).round() as usize;
        dots[row.min(height - 1)][column.min(width - 1)] = true;
    }
    // Braille: dots 1-2-3-7 down the left column, 4-5-6-8 down the right.
    const BITS: [[u32; 2]; 4] = [[0x01, 0x08], [0x02, 0x10], [0x04, 0x20], [0x40, 0x80]];
    (0..rows)
        .map(|row| {
            (0..columns)
                .map(|column| {
                    let mut bits = 0;
                    for (down, pair) in BITS.iter().enumerate() {
                        for (across, bit) in pair.iter().enumerate() {
                            if dots[row * 4 + down][column * 2 + across] {
                                bits |= bit;
                            }
                        }
                    }
                    char::from_u32(0x2800 + bits).unwrap_or(' ')
                })
                .collect()
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_orb_is_round_and_turns() {
        let first = rows(0, 4, 2);
        assert_eq!(first.len(), 2);
        assert!(first.iter().all(|row| row.chars().count() == 4));
        // Points in each row, and a frame later they moved.
        assert!(first
            .iter()
            .all(|row| row.chars().any(|ch| ch != '\u{2800}')));
        assert_ne!(rows(5, 4, 2), first);
    }
}
