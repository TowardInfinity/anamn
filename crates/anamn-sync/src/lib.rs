//! anamn-sync: outbox/inbox sync stubs.
//!
//! WP0 stub only. Filesystem transport lands in WP6; Worker+D1 in WP8.

/// WP0 smoke helper.
pub fn hello() -> &'static str {
    "anamn-sync ok"
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hello_smoke() {
        assert_eq!(hello(), "anamn-sync ok");
    }
}
