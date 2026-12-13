//! Trigrams over bytes, ASCII lowercased: one index serves case-sensitive and
//! case-insensitive queries; the regex check restores exactness.
/// Three ASCII-folded bytes packed into the low 24 bits.
pub type Trigram = u32;

fn fold(b: u8) -> u8 {
    b.to_ascii_lowercase()
}

/// Folds each byte to ASCII lowercase and packs them in their original order.
pub fn of(a: u8, b: u8, c: u8) -> Trigram {
    (fold(a) as u32) << 16 | (fold(b) as u32) << 8 | fold(c) as u32
}

/// Trigrams of a literal string; empty when it is shorter than 3 bytes.
pub fn of_literal(text: &[u8]) -> Vec<Trigram> {
    let mut out: Vec<Trigram> = text.windows(3).map(|w| of(w[0], w[1], w[2])).collect();
    out.sort_unstable();
    out.dedup();
    out
}

/// Distinct trigrams of a file, sorted. `seen` is a 2^24-bit scratch set,
/// cleared before returning so a thread can reuse it.
pub fn of_file(text: &[u8], seen: &mut [u64]) -> Vec<Trigram> {
    let mut out = Vec::new();
    for w in text.windows(3) {
        let t = of(w[0], w[1], w[2]);
        let (word, bit) = ((t >> 6) as usize, 1u64 << (t & 63));
        if seen[word] & bit == 0 {
            seen[word] |= bit;
            out.push(t);
        }
    }
    for &t in &out {
        seen[(t >> 6) as usize] = 0;
    }
    out.sort_unstable();
    out
}

/// The 2^24-bit set `of_file` needs, one per thread.
pub fn scratch() -> Vec<u64> {
    vec![0; 1 << 18]
}
