//! Explicit command execution and stdout/stderr capture (`logscope run`).
//!
//! M0: skeleton. Linux implementation in M5.1, Windows in M6.2 (spec section 11.4, ADR 0007).

/// Schema version of the data serialised by this component.
pub const SCHEMA_VERSION: u32 = 0;

#[cfg(test)]
mod tests {
    #[test]
    fn schema_version_is_unreleased() {
        assert_eq!(super::SCHEMA_VERSION, 0);
    }
}
