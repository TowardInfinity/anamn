//! anamn-core: domain, storage (SQLCipher+FTS5), and recommendation.
//!
//! WP0 stub only. Real implementation lands in WP1+ (see WP1a spike gate).

/// WP0 smoke helper. Returns a static greeting so `cargo test` has
/// something to assert before the domain exists.
pub fn hello() -> &'static str {
    "anamn-core ok"
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hello_smoke() {
        assert_eq!(hello(), "anamn-core ok");
    }
}
