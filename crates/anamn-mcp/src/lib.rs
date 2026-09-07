//! anamn-mcp: stdio MCP server stubs.
//!
//! WP0 stub only. Real MCP implementation lands in WP5.

/// WP0 smoke helper.
pub fn hello() -> &'static str {
    "anamn-mcp ok"
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hello_smoke() {
        assert_eq!(hello(), "anamn-mcp ok");
    }
}
