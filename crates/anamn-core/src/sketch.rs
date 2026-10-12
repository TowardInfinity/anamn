//! Deterministic binary embedding sketches (epic #201 item 10).
//!
//! A body is reduced to a 256-bit SimHash over token bigrams: each feature
//! hashes to 256 bits, and every sketch bit is the sign of that feature's
//! contribution to it. Similar bodies land a small Hamming distance apart,
//! so a linear popcount scan is an offline, keyless "more like this" — no
//! vector database, no ANN, no network, no provider.
//!
//! The sketch is a ranking aid, never a gate: the FTS index stays
//! authoritative and every existing path is byte-identical unless
//! `search --sketch` asks for this one.

/// Bits per sketch (32 bytes).
pub const SKETCH_BITS: usize = 256;
/// Bytes per sketch.
pub const SKETCH_BYTES: usize = SKETCH_BITS / 8;

/// Per-lane hash seeds, so the four 64-bit lanes are independent rather
/// than the same 64 bits repeated four times. The first is the standard
/// FNV-1a offset basis.
const SEEDS: [u64; 4] = [
    0xcbf29ce484222325,
    0x9e3779b97f4a7c15,
    0x100000001b3,
    0xff51afd7ed558ccd,
];

/// FNV-1a 64 starting from `seed`.
fn fnv(seed: u64, bytes: &[u8]) -> u64 {
    let mut h = seed;
    for b in bytes {
        h ^= *b as u64;
        h = h.wrapping_mul(0x100000001b3);
    }
    h
}

/// Lowercase alphanumeric tokens of three or more chars — the same shape
/// `maintain` uses, so both agree on what counts as content.
fn tokens(body: &str) -> Vec<String> {
    body.split(|c: char| !c.is_alphanumeric())
        .map(|t| t.to_lowercase())
        .filter(|t| t.chars().count() >= 3)
        .collect()
}

/// The 256-bit SimHash of a body. A body with no usable token gives the
/// all-zero sketch; [`is_empty`] flags it and the search arm skips such
/// rows instead of ranking them against every real one.
pub fn sketch(body: &str) -> [u8; SKETCH_BYTES] {
    let toks = tokens(body);
    if toks.is_empty() {
        return [0u8; SKETCH_BYTES];
    }
    // Unigrams carry the words; bigrams add word order. Both are needed:
    // a one-token query has no bigram, so without its unigram it would
    // share nothing with a body that contains that word (review fix).
    let mut features: Vec<String> = toks.clone();
    if toks.len() > 1 {
        features.extend(toks.windows(2).map(|w| format!("{} {}", w[0], w[1])));
    }
    let mut sums = [0i32; SKETCH_BITS];
    for f in &features {
        let bytes = f.as_bytes();
        for (lane, seed) in SEEDS.iter().enumerate() {
            let h = fnv(*seed, bytes);
            for bit in 0..64 {
                if h & (1u64 << bit) != 0 {
                    sums[lane * 64 + bit] += 1;
                } else {
                    sums[lane * 64 + bit] -= 1;
                }
            }
        }
    }
    let mut out = [0u8; SKETCH_BYTES];
    for (i, s) in sums.iter().enumerate() {
        if *s > 0 {
            out[i / 8] |= 1 << (i % 8);
        }
    }
    out
}

/// True when a sketch carries no signal, i.e. the body had no usable
/// token. The search arm skips these rather than ranking them against
/// every real row (a tie-heavy sketch can drift toward all-zero).
pub fn is_empty(sk: &[u8; SKETCH_BYTES]) -> bool {
    sk.iter().all(|b| *b == 0)
}

/// Hamming distance in bits: 0 identical, 256 opposite.
pub fn hamming(a: &[u8; SKETCH_BYTES], b: &[u8; SKETCH_BYTES]) -> u32 {
    a.iter().zip(b).map(|(x, y)| (x ^ y).count_ones()).sum()
}

/// Similarity in `0.0..=1.0` derived from the Hamming distance.
pub fn similarity(a: &[u8; SKETCH_BYTES], b: &[u8; SKETCH_BYTES]) -> f64 {
    1.0 - hamming(a, b) as f64 / SKETCH_BITS as f64
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn identical_bodies_are_zero_apart_and_stable() {
        let a = sketch("the quick brown fox jumps over");
        let b = sketch("the quick brown fox jumps over");
        assert_eq!(hamming(&a, &b), 0);
        assert_eq!(similarity(&a, &b), 1.0);
        // Deterministic across calls and across casing/punctuation.
        assert_eq!(a, sketch("THE quick, brown fox! jumps over"));
    }

    #[test]
    fn similar_bodies_are_closer_than_unrelated_ones() {
        let base = sketch("the quick brown fox jumps over the lazy dog");
        let near = sketch("the quick brown fox jumps over a lazy dog");
        let far = sketch("entirely different ledger of beets and carrots");
        let near_d = hamming(&base, &near);
        let far_d = hamming(&base, &far);
        assert!(near_d < far_d, "near {near_d} should beat far {far_d}");
        assert!(similarity(&base, &near) > similarity(&base, &far));
    }

    #[test]
    fn tokenless_bodies_get_the_zero_sketch() {
        let empty = sketch("");
        assert_eq!(empty, [0u8; SKETCH_BYTES]);
        assert_eq!(sketch("a b c"), [0u8; SKETCH_BYTES], "short tokens");
        // The zero sketch is far from a real one, so it never ranks near.
        let real = sketch("alpha beta gamma delta");
        assert!(hamming(&empty, &real) > SKETCH_BITS as u32 / 4);
    }

    #[test]
    fn a_single_token_is_closer_to_bodies_that_contain_it() {
        let q = sketch("wisteria");
        let hit = sketch("the wisteria blooms in spring");
        let miss = sketch("entirely different ledger of beets");
        assert!(
            hamming(&q, &hit) < hamming(&q, &miss),
            "hit {} vs miss {}",
            hamming(&q, &hit),
            hamming(&q, &miss)
        );
    }

    #[test]
    fn empty_sketches_are_flagged() {
        assert!(is_empty(&sketch("")));
        assert!(!is_empty(&sketch("alpha beta gamma")));
    }

    #[test]
    fn one_token_bodies_still_sketch() {
        let a = sketch("wisteria");
        let b = sketch("wisteria");
        assert_eq!(a, b);
        assert_ne!(a, [0u8; SKETCH_BYTES]);
    }
}
