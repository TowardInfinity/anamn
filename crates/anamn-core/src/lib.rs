//! anamn-core: domain, storage (SQLCipher+FTS5), and recommendation.
//!
//! WP1a adds the encrypted-store spike ([`store`]); the rest lands in WP1+.

pub mod cue;
pub mod fs;
pub mod keystore;
pub mod maintain;
pub mod portable;
pub mod recall;
pub mod recommend;
pub mod salience;
pub mod scrub;
pub mod sketch;
pub mod store;
pub mod timeintent;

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
