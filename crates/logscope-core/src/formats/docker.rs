//! Docker backend (M10c, ADR-0029): the json-file logging driver
//! (`/var/lib/docker/containers/<id>/<id>-json.log`), one object per line:
//! `{"log":"Log line is here\n","stream":"stdout","time":"2019-01-01T11:11:11.111111111Z"}`.
//!
//! Read by the JSON Lines parser: `time` is UTC, `log` is the message without its trailing
//! line terminator, `stream` (and any other field) an attribute. Docker adds no severity,
//! component or process.

use logscope_model::Result;

use super::jsonl::{docker_parser, is_docker_entry};
use super::payload::{EnrichedParser, Payloads};
use super::{DetectionResult, EventParser, FormatBackend, ParserConfig};

pub const DOCKER_FORMAT_ID: &str = "docker";

#[derive(Debug, Clone, Copy, Default)]
pub struct DockerBackend;

impl FormatBackend for DockerBackend {
    fn id(&self) -> &'static str {
        DOCKER_FORMAT_ID
    }

    // 2: payload enrichment (ADR-0070).
    fn version(&self) -> &'static str {
        "2"
    }

    fn probe(&self, sample: &[u8]) -> DetectionResult {
        let mut total = 0u32;
        let mut entries = 0u32;
        for line in sample.split(|b| *b == b'\n') {
            if line.trim_ascii().is_empty() {
                continue;
            }
            total += 1;
            if is_docker_entry(line) {
                entries += 1;
            }
        }
        if total == 0 {
            return DetectionResult::new(0.0, "empty sample");
        }
        DetectionResult::new(
            0.99 * entries as f32 / total as f32,
            format!("{entries}/{total} lines are Docker json-file entries (log, stream, time)"),
        )
    }

    fn create_parser(&self, config: &ParserConfig) -> Result<Box<dyn EventParser>> {
        config.reject_unknown(DOCKER_FORMAT_ID, &[])?;
        Ok(EnrichedParser::boxed(docker_parser(), Payloads::Container))
    }
}
