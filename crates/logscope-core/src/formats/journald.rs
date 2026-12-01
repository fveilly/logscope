//! journald backend (M10a, ADR-0027): `journalctl -o json`, one JSON object per entry.
//!
//! The entries are read by the JSON Lines parser with the journal's field names (see
//! `jsonl::Mapping::journald`): `_SOURCE_REALTIME_TIMESTAMP` or `__REALTIME_TIMESTAMP`
//! (decimal microseconds, UTC), `PRIORITY` (0 emerg to 7 debug), `SYSLOG_IDENTIFIER` (or
//! `_COMM`, `_SYSTEMD_UNIT`), `MESSAGE`, `_PID` (or `SYSLOG_PID`) and `TID`. A non-UTF-8
//! message is an array of byte values; a value too large for journalctl is `null` (the event
//! is then partial). Multi-valued fields stay compact JSON attributes.

use logscope_model::Result;

use super::jsonl::{is_journal_entry, journald_parser};
use super::{DetectionResult, EventParser, FormatBackend, ParserConfig};

pub const JOURNALD_FORMAT_ID: &str = "journald";

#[derive(Debug, Clone, Copy, Default)]
pub struct JournaldBackend;

impl FormatBackend for JournaldBackend {
    fn id(&self) -> &'static str {
        JOURNALD_FORMAT_ID
    }

    fn version(&self) -> &'static str {
        "1"
    }

    fn probe(&self, sample: &[u8]) -> DetectionResult {
        let mut total = 0u32;
        let mut entries = 0u32;
        for line in sample.split(|b| *b == b'\n') {
            if line.trim_ascii().is_empty() {
                continue;
            }
            total += 1;
            if is_journal_entry(line) {
                entries += 1;
            }
        }
        if total == 0 {
            return DetectionResult::new(0.0, "empty sample");
        }
        DetectionResult::new(
            0.99 * entries as f32 / total as f32,
            format!("{entries}/{total} lines are journal entries (__REALTIME_TIMESTAMP, MESSAGE)"),
        )
    }

    fn create_parser(&self, config: &ParserConfig) -> Result<Box<dyn EventParser>> {
        config.reject_unknown(JOURNALD_FORMAT_ID, &[])?;
        Ok(journald_parser())
    }
}
