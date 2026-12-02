//! FFmpeg's `-progress` output (M10f, ADR-0036): the `key=value` blocks `print_report`
//! (`fftools/ffmpeg.c`) writes to the `-progress` URL, usually `pipe:1`, every
//! `-stats_period` (0.5 s by default).
//!
//! One event per block, up to its `progress=continue` or `progress=end` line:
//! - component `progress` and severity info, like the `\r` reports of the `ffmpeg` backend;
//! - the same numeric attributes as those reports, so a comparison sees one pattern: `frame`,
//!   `fps`, `q` (the first `stream_F_S_q`), `size_kib` (from `total_size` in bytes), `time_s`
//!   (from `out_time_us`), `bitrate_kbits`, `speed`, `dup`, `drop`, and `progress`;
//! - other keys (a second stream's `stream_0_1_q`, keys of later versions) as text attributes;
//! - `N/A` values left out.
//!
//! A block that no `progress=` line ends (an interrupted encode) is a partial event. Lines that
//! are not `key=value` (stderr mixed in with `-progress pipe:2`) are unparsed.

use logscope_model::{
    AttrValue, Error, LineRange, ParseQuality, ParsedEvent, RawSpan, Result, Severity,
};

use super::{DetectionResult, EventParser, EventSink, FormatBackend, ParserConfig};
use crate::ingest::InputRecord;

pub const FFMPEG_PROGRESS_FORMAT_ID: &str = "ffmpeg-progress";
const MAX_BLOCK_LEN: usize = 64 * 1024;

/// `key=value` with a lowercase key of letters, digits and `_`.
fn key_value(line: &[u8]) -> Option<(&str, &str)> {
    let text = std::str::from_utf8(line).ok()?;
    let (key, value) = text.split_once('=')?;
    let valid = !key.is_empty()
        && key
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_');
    valid.then_some((key, value.trim()))
}

fn is_end(line: &[u8]) -> bool {
    matches!(key_value(line), Some(("progress", _)))
}

#[derive(Debug, Clone, Copy, Default)]
pub struct FfmpegProgressBackend;

impl FormatBackend for FfmpegProgressBackend {
    fn id(&self) -> &'static str {
        FFMPEG_PROGRESS_FORMAT_ID
    }

    fn version(&self) -> &'static str {
        "1"
    }

    fn probe(&self, sample: &[u8]) -> DetectionResult {
        let (mut total, mut pairs, mut ends) = (0u32, 0u32, 0u32);
        for line in sample.split(|b| *b == b'\n') {
            let line = line.strip_suffix(b"\r").unwrap_or(line);
            if line.trim_ascii().is_empty() {
                continue;
            }
            total += 1;
            match key_value(line) {
                Some(("progress", "continue" | "end")) => {
                    pairs += 1;
                    ends += 1;
                }
                Some(_) => pairs += 1,
                None => {}
            }
        }
        if ends == 0 {
            return DetectionResult::new(0.0, "no `progress=` line");
        }
        DetectionResult::new(
            0.95 * pairs as f32 / total as f32,
            format!("{ends} progress block(s), {pairs}/{total} key=value lines"),
        )
    }

    fn create_parser(&self, config: &ParserConfig) -> Result<Box<dyn EventParser>> {
        config.reject_unknown(FFMPEG_PROGRESS_FORMAT_ID, &[])?;
        Ok(Box::new(FfmpegProgressParser { block: None }))
    }
}

struct Block {
    start: u64,
    bytes: Vec<u8>,
    lines: LineRange,
    last_terminator: u8,
    ended: bool,
}

struct FfmpegProgressParser {
    block: Option<Block>,
}

fn num(s: &str) -> Option<f64> {
    s.trim().parse().ok()
}

impl FfmpegProgressParser {
    fn flush(&mut self, out: &mut dyn EventSink) -> Result<()> {
        let Some(b) = self.block.take() else {
            return Ok(());
        };
        let raw = RawSpan {
            byte_start: b.start,
            byte_len: u32::try_from(b.bytes.len())
                .map_err(|_| Error::ResourceLimit("progress block too large".into()))?,
            segment: 0,
        };
        let quality = if b.ended {
            ParseQuality::Full
        } else {
            ParseQuality::Partial
        };
        let mut event = ParsedEvent::text(raw, b.lines, &b.bytes, quality);
        let mut attributes: Vec<(&str, AttrValue<'_>)> = Vec::new();
        let mut q_seen = false;
        let mut summary = Vec::new();
        for line in b.bytes.split(|c| *c == b'\n') {
            let line = line.strip_suffix(b"\r").unwrap_or(line);
            let Some((key, value)) = key_value(line) else {
                continue;
            };
            if value == "N/A" {
                continue;
            }
            let attr = match key {
                "frame" => value.parse().ok().map(|v| ("frame", AttrValue::Int(v))),
                "fps" => num(value).map(|v| ("fps", AttrValue::Float(v))),
                k if k.starts_with("stream_") && k.ends_with("_q") && !q_seen => {
                    q_seen = true;
                    num(value).map(|v| ("q", AttrValue::Float(v)))
                }
                "bitrate" => value
                    .strip_suffix("kbits/s")
                    .and_then(num)
                    .map(|v| ("bitrate_kbits", AttrValue::Float(v))),
                "total_size" => value
                    .parse::<i64>()
                    .ok()
                    .map(|v| ("size_kib", AttrValue::Float(v as f64 / 1024.0))),
                "out_time_us" => value
                    .parse::<i64>()
                    .ok()
                    .map(|v| ("time_s", AttrValue::Float(v as f64 / 1e6))),
                // Same value as `out_time_us` (the name is historical); `out_time` is a clock.
                "out_time_ms" | "out_time" => None,
                "dup_frames" => value.parse().ok().map(|v| ("dup", AttrValue::Int(v))),
                "drop_frames" => value.parse().ok().map(|v| ("drop", AttrValue::Int(v))),
                "speed" => value
                    .strip_suffix('x')
                    .and_then(num)
                    .map(|v| ("speed", AttrValue::Float(v))),
                k => Some((k, AttrValue::Str(value))),
            };
            if matches!(
                key,
                "frame" | "out_time" | "speed" | "drop_frames" | "progress"
            ) {
                summary.push(format!("{key}={value}"));
            }
            attributes.extend(attr);
        }
        let message = summary.join(" ");
        event.severity = Some(Severity::Info);
        event.component = Some("progress");
        event.decoded_message = Some(&message);
        event.attributes = &attributes;
        out.accept(&event)
    }
}

impl EventParser for FfmpegProgressParser {
    fn push(&mut self, record: &InputRecord<'_>, out: &mut dyn EventSink) -> Result<()> {
        let line = record.bytes;
        let pair = record.span.segment == 0 && key_value(line).is_some();
        if !pair {
            self.flush(out)?;
            let quality = if record.span.segment > 0 {
                ParseQuality::Partial
            } else {
                ParseQuality::Unparsed
            };
            return out.accept(&ParsedEvent::text(
                record.span,
                LineRange::single(record.line),
                line,
                quality,
            ));
        }
        if let Some(b) = self.block.as_mut()
            && !b.ended
            && b.bytes.len() + line.len() + 2 <= MAX_BLOCK_LEN
        {
            match b.last_terminator {
                2 => b.bytes.extend_from_slice(b"\r\n"),
                1 => b.bytes.push(b'\n'),
                _ => {}
            }
            b.bytes.extend_from_slice(line);
            b.lines.end = record.line;
            b.last_terminator = record.terminator_len;
            b.ended = is_end(line);
            return Ok(());
        }
        self.flush(out)?;
        self.block = Some(Block {
            start: record.span.byte_start,
            bytes: line.to_vec(),
            lines: LineRange::single(record.line),
            last_terminator: record.terminator_len,
            ended: is_end(line),
        });
        Ok(())
    }

    fn finish(&mut self, out: &mut dyn EventSink) -> Result<()> {
        self.flush(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn key_values() {
        assert_eq!(
            key_value(b"stream_0_0_q=28.0"),
            Some(("stream_0_0_q", "28.0"))
        );
        assert_eq!(
            key_value(b"bitrate=  83.1kbits/s"),
            Some(("bitrate", "83.1kbits/s"))
        );
        assert_eq!(key_value(b"speed=   2x"), Some(("speed", "2x")));
        assert_eq!(key_value(b"Stream #0:0: Video"), None);
        assert_eq!(key_value(b"=x"), None);
        assert!(is_end(b"progress=end"));
        let probe = FfmpegProgressBackend.probe(b"frame=1\nfps=0.00\nspeed=N/A\n");
        assert_eq!(probe.score, 0.0);
    }
}
