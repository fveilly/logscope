//! FFmpeg backend (M10b, ADR-0028): what `ffmpeg` and `ffprobe` write on stderr.
//!
//! Line layout of `libavutil/log.c` (`format_line`): an optional time (`-loglevel +time` or
//! `+datetime`, local time), the parent and the context as `[name @ 0x...] `, an optional
//! level (`-loglevel +level`: `[error] `), then the message. The context's class name is the
//! component; the level, when printed, the severity. Without it no severity is guessed.
//!
//! Progress reports (`fftools/ffmpeg.c`, `print_report`) are rewritten in place: each one ends
//! with `\r`, the last with `\n`, so a whole encode is often one line. Every report becomes
//! its own event (byte offsets inside the line), component `progress`, with its fields as
//! attributes: `frame`, `fps`, `q`, `size_kib`, `time_s`, `bitrate_kbits`, `speed`, `dup`,
//! `drop`, `elapsed_s`. A line too long for one record (more than the framing limit) is kept
//! as its segments, unsplit.
//!
//! Banner, stream descriptions and every other line are kept as text events.

use logscope_model::{
    AttrValue, ClockId, EventTime, LineRange, ParseQuality, ParsedEvent, PartialTime, RawSpan,
    Result, RolloverTracker, Severity,
};

use super::{DetectionResult, EventParser, EventSink, FormatBackend, ParserConfig};
use crate::ingest::InputRecord;

pub const FFMPEG_FORMAT_ID: &str = "ffmpeg";
/// Lines starting like this are FFmpeg's own structure (banner, inputs, outputs, streams).
const STRUCTURAL: &[&[u8]] = &[
    b"ffmpeg version ",
    b"ffprobe version ",
    b"Input #",
    b"Output #",
    b"Stream mapping:",
    b"Press [q] to stop",
    b"  Duration: ",
    b"  Stream #",
    b"    Stream #",
    b"  built with ",
    b"  configuration: ",
];
/// Records at most this long are split on `\r` even without a terminator (end of stream).
const SPLIT_UNTERMINATED_MAX: usize = 4096;

fn level_of(name: &[u8]) -> Option<Severity> {
    match name {
        b"panic" | b"fatal" => Some(Severity::Fatal),
        b"error" => Some(Severity::Error),
        b"warning" => Some(Severity::Warn),
        b"info" => Some(Severity::Info),
        b"verbose" | b"debug" => Some(Severity::Debug),
        b"trace" => Some(Severity::Trace),
        _ => None,
    }
}

/// `[name @ 0x...] ` at `i`: the name range and the position after.
fn context(s: &[u8], i: usize) -> Option<(std::ops::Range<usize>, usize)> {
    if s.get(i) != Some(&b'[') {
        return None;
    }
    let close = s[i..].iter().take(256).position(|b| *b == b']')? + i;
    let inner = &s[i + 1..close];
    let at = memchr::memmem::rfind(inner, b" @ ")?;
    let ptr = &inner[at + 3..];
    let hex = ptr.strip_prefix(b"0x").unwrap_or(ptr);
    if at == 0 || hex.is_empty() || !hex.iter().all(u8::is_ascii_hexdigit) {
        return None;
    }
    (s.get(close + 1) == Some(&b' ')).then_some((i + 1..i + 1 + at, close + 2))
}

/// `[level] ` at `i`.
fn level(s: &[u8], i: usize) -> Option<(Severity, std::ops::Range<usize>, usize)> {
    if s.get(i) != Some(&b'[') {
        return None;
    }
    let close = s[i..].iter().take(12).position(|b| *b == b']')? + i;
    let sev = level_of(&s[i + 1..close])?;
    (s.get(close + 1) == Some(&b' ')).then_some((sev, i + 1..close, close + 2))
}

/// `YYYY-MM-DD hh:mm:ss.mmm ` or `hh:mm:ss.mmm ` at the start: the time and its end.
fn time_prefix(s: &[u8]) -> Option<(PartialTime, Option<i64>, usize)> {
    let digits = |r: std::ops::Range<usize>| -> Option<u32> {
        let d = s.get(r)?;
        d.iter()
            .all(u8::is_ascii_digit)
            .then(|| std::str::from_utf8(d).ok()?.parse().ok())
            .flatten()
    };
    let clock = |at: usize| -> Option<(u8, u8, u8, u32)> {
        let ok = s.get(at + 2) == Some(&b':')
            && s.get(at + 5) == Some(&b':')
            && s.get(at + 8) == Some(&b'.')
            && s.get(at + 12) == Some(&b' ');
        ok.then_some(())?;
        Some((
            digits(at..at + 2)? as u8,
            digits(at + 3..at + 5)? as u8,
            digits(at + 6..at + 8)? as u8,
            digits(at + 9..at + 12)? * 1_000_000,
        ))
    };
    if s.get(4) == Some(&b'-') && s.get(7) == Some(&b'-') && s.get(10) == Some(&b' ') {
        let year = digits(0..4)?;
        let (h, m, sec, nanos) = clock(11)?;
        let t = PartialTime::from_date_time(
            ClockId::SOURCE_WALL,
            digits(5..7)? as u8,
            digits(8..10)? as u8,
            h,
            m,
            sec,
            nanos,
        )
        .ok()?;
        return Some((t, Some(i64::from(year)), 24));
    }
    let (h, m, sec, nanos) = clock(0)?;
    let t = PartialTime::from_time(ClockId::SOURCE_WALL, h, m, sec, nanos).ok()?;
    Some((t, None, 13))
}

/// `hh:mm:ss.cc` (optionally negative) as seconds.
fn clock_seconds(v: &str) -> Option<f64> {
    let (sign, v) = match v.strip_prefix('-') {
        Some(rest) => (-1.0, rest),
        None => (1.0, v),
    };
    let mut parts = v.split(':');
    let (h, m, s) = (parts.next()?, parts.next()?, parts.next()?);
    if parts.next().is_some() {
        return None;
    }
    Some(
        sign * (h.parse::<f64>().ok()? * 3600.0
            + m.parse::<f64>().ok()? * 60.0
            + s.parse::<f64>().ok()?),
    )
}

/// Fields of a progress report, or `None` if `s` is not one. Values `N/A` are left out.
pub fn progress(s: &[u8]) -> Option<Vec<(&'static str, AttrValue<'static>)>> {
    let text = std::str::from_utf8(s).ok()?.trim();
    if !(text.starts_with("frame=") || text.starts_with("size=")) || !text.contains("time=") {
        return None;
    }
    // `frame=  250` has spaces after `=`: join each key with its value.
    let mut fields = Vec::new();
    let mut rest = text;
    while let Some(eq) = rest.find('=') {
        // The key is the last word before `=`; the final report writes `L` before `size`.
        let key = rest[..eq].split_whitespace().last().unwrap_or("");
        let after = rest[eq + 1..].trim_start();
        let end = after.find(' ').unwrap_or(after.len());
        let value = &after[..end];
        rest = &after[end..];
        let num = |v: &str| v.parse::<f64>().ok();
        let field = match key {
            "frame" => value
                .parse::<i64>()
                .ok()
                .map(|v| ("frame", AttrValue::Int(v))),
            "fps" => num(value).map(|v| ("fps", AttrValue::Float(v))),
            "q" => num(value).map(|v| ("q", AttrValue::Float(v))),
            "size" | "Lsize" => value
                .strip_suffix("KiB")
                .or_else(|| value.strip_suffix("kB"))
                .and_then(num)
                .map(|v| ("size_kib", AttrValue::Float(v))),
            "time" => clock_seconds(value).map(|v| ("time_s", AttrValue::Float(v))),
            "bitrate" => value
                .strip_suffix("kbits/s")
                .and_then(num)
                .map(|v| ("bitrate_kbits", AttrValue::Float(v))),
            "speed" => value
                .strip_suffix('x')
                .and_then(num)
                .map(|v| ("speed", AttrValue::Float(v))),
            "dup" => value
                .parse::<i64>()
                .ok()
                .map(|v| ("dup", AttrValue::Int(v))),
            "drop" => value
                .parse::<i64>()
                .ok()
                .map(|v| ("drop", AttrValue::Int(v))),
            "elapsed" => clock_seconds(value).map(|v| ("elapsed_s", AttrValue::Float(v))),
            _ => None,
        };
        if let Some(f) = field
            && !fields.iter().any(|(k, _)| *k == f.0)
        {
            fields.push(f);
        }
    }
    Some(fields)
}

fn is_ffmpeg_line(line: &[u8]) -> bool {
    let start = time_prefix(line).map_or(0, |(_, _, end)| end);
    let s = &line[start..];
    STRUCTURAL.iter().any(|p| s.starts_with(p))
        || context(s, 0).is_some()
        || level(s, 0).is_some()
        || s.split(|b| *b == b'\r')
            .any(|piece| progress(piece).is_some())
}

#[derive(Debug, Clone, Copy, Default)]
pub struct FfmpegBackend;

impl FormatBackend for FfmpegBackend {
    fn id(&self) -> &'static str {
        FFMPEG_FORMAT_ID
    }

    fn version(&self) -> &'static str {
        "2"
    }

    fn probe(&self, sample: &[u8]) -> DetectionResult {
        let mut total = 0u32;
        let mut matched = 0u32;
        let mut strong = false;
        for line in sample.split(|b| *b == b'\n') {
            let line = line.strip_suffix(b"\r").unwrap_or(line);
            if line.trim_ascii().is_empty() {
                continue;
            }
            total += 1;
            if is_ffmpeg_line(line) {
                matched += 1;
            }
            strong |= line.starts_with(b"ffmpeg version ")
                || line.starts_with(b"ffprobe version ")
                || line.split(|b| *b == b'\r').any(|p| progress(p).is_some());
        }
        if total == 0 {
            return DetectionResult::new(0.0, "empty sample");
        }
        // The banner and stream details have free-form lines: the share is boosted, but only
        // with the banner or a progress report present.
        let share = matched as f32 / total as f32;
        let score = if strong {
            (share * 1.5).min(1.0)
        } else {
            share * 0.5
        };
        DetectionResult::new(
            0.9 * score,
            format!(
                "{matched}/{total} lines look like FFmpeg output{}",
                if strong {
                    " (banner or progress report)"
                } else {
                    ""
                }
            ),
        )
    }

    fn create_parser(&self, config: &ParserConfig) -> Result<Box<dyn EventParser>> {
        config.reject_unknown(FFMPEG_FORMAT_ID, &[])?;
        Ok(Box::new(FfmpegParser {
            tracker: RolloverTracker::default(),
        }))
    }
}

struct FfmpegParser {
    tracker: RolloverTracker,
}

impl FfmpegParser {
    /// One event for `piece` (a line, or one `\r`-separated report of it).
    fn emit(
        &mut self,
        span: RawSpan,
        lines: LineRange,
        piece: &[u8],
        out: &mut dyn EventSink,
    ) -> Result<()> {
        let mut event = ParsedEvent::text(span, lines, piece, ParseQuality::Full);
        let mut attributes: Vec<(&str, AttrValue<'_>)> = Vec::new();
        if let Some(fields) = progress(piece) {
            event.component = Some("progress");
            event.severity = Some(Severity::Info);
            attributes = fields;
            event.attributes = &attributes;
            return out.accept(&event);
        }
        let mut i = 0;
        if let Some((t, year, end)) = time_prefix(piece) {
            event.time = EventTime::Partial(self.tracker.apply(t));
            if let Some(y) = year {
                attributes.push(("time.year", AttrValue::Int(y)));
            }
            i = end;
        }
        let mut names = Vec::new();
        while let Some((name, next)) = context(piece, i) {
            names.push(name);
            i = next;
        }
        if let Some((sev, name, next)) = level(piece, i) {
            event.severity = Some(sev);
            event.native_severity = std::str::from_utf8(&piece[name]).ok();
            i = next;
        }
        let text = |r: &std::ops::Range<usize>| std::str::from_utf8(&piece[r.clone()]).ok();
        // The innermost context names the component; its parent is an attribute.
        if let Some(last) = names.last() {
            event.component = text(last);
        }
        if names.len() > 1
            && let Some(parent) = text(&names[names.len() - 2])
        {
            attributes.push(("ffmpeg.parent", AttrValue::Str(parent)));
        }
        // A piece cut at `\r` keeps it in its raw bytes, not in its message.
        let end = if piece.last() == Some(&b'\r') {
            piece.len()
                - piece
                    .iter()
                    .rev()
                    .take_while(|b| matches!(b, b'\r' | b' '))
                    .count()
        } else {
            piece.len()
        };
        event.message = i.min(end) as u32..end as u32;
        event.attributes = &attributes;
        out.accept(&event)
    }
}

impl EventParser for FfmpegParser {
    fn push(&mut self, record: &InputRecord<'_>, out: &mut dyn EventSink) -> Result<()> {
        let line = record.bytes;
        let lines = LineRange::single(record.line);
        // Split only a whole line: the segments of an over-long line share its start offset.
        let whole = record.span.segment == 0
            && (record.terminator_len > 0 || line.len() <= SPLIT_UNTERMINATED_MAX);
        if !whole || !line.contains(&b'\r') {
            return self.emit(record.span, lines, line, out);
        }
        // Pieces end with their `\r`; blank pieces join the previous one, so the events tile
        // the line exactly.
        let mut pieces: Vec<(usize, usize)> = Vec::new();
        let mut start = 0;
        for (i, b) in line.iter().enumerate() {
            if *b == b'\r' {
                pieces.push((start, i + 1));
                start = i + 1;
            }
        }
        if start < line.len() {
            pieces.push((start, line.len()));
        }
        let mut merged: Vec<(usize, usize)> = Vec::with_capacity(pieces.len());
        for (a, b) in pieces {
            let blank = line[a..b].iter().all(|c| matches!(c, b' ' | b'\r'));
            match merged.last_mut() {
                Some(last) if blank => last.1 = b,
                _ => merged.push((a, b)),
            }
        }
        for (a, b) in merged {
            let span = RawSpan {
                byte_start: record.span.byte_start + a as u64,
                byte_len: (b - a) as u32,
                segment: 0,
            };
            self.emit(span, lines, &line[a..b], out)?;
        }
        Ok(())
    }

    fn finish(&mut self, _out: &mut dyn EventSink) -> Result<()> {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn progress_reports() {
        let f = progress(b"frame=  250 fps= 25 q=28.0 size=    3000KiB time=00:00:10.00 bitrate=2457.6kbits/s dup=1 drop=2 speed=1.02x elapsed=0:00:09.80    ").unwrap();
        let get = |k: &str| f.iter().find(|(n, _)| *n == k).map(|(_, v)| *v);
        assert_eq!(get("frame"), Some(AttrValue::Int(250)));
        assert_eq!(get("fps"), Some(AttrValue::Float(25.0)));
        assert_eq!(get("size_kib"), Some(AttrValue::Float(3000.0)));
        assert_eq!(get("time_s"), Some(AttrValue::Float(10.0)));
        assert_eq!(get("bitrate_kbits"), Some(AttrValue::Float(2457.6)));
        assert_eq!(get("speed"), Some(AttrValue::Float(1.02)));
        assert_eq!(get("drop"), Some(AttrValue::Int(2)));
        assert_eq!(get("elapsed_s"), Some(AttrValue::Float(9.8)));
        // The last report, as `print_report` writes it (`fftools/ffmpeg.c`, 7.1).
        let last = progress(b"frame=  250 fps= 25 q=-1.0 Lsize=    3100KiB time=00:00:10.00 bitrate=2539.5kbits/s speed=1.01x    ").unwrap();
        assert!(last.contains(&("size_kib", AttrValue::Float(3100.0))));
        assert!(last.contains(&("q", AttrValue::Float(-1.0))));
        let unknown =
            progress(b"frame=  250 fps= 25 q=-1.0 Lsize=N/A time=N/A bitrate=N/A speed=N/A")
                .unwrap();
        assert!(
            unknown
                .iter()
                .all(|(k, _)| *k != "size_kib" && *k != "time_s")
        );
        assert!(progress(b"frame rate is 25").is_none());
    }

    #[test]
    fn prefixes() {
        let s = b"[mov,mp4,m4a,3gp,3g2,mj2 @ 0x55d5c0a1b2c0] [error] moov atom not found";
        let (name, next) = context(s, 0).unwrap();
        assert_eq!(&s[name], b"mov,mp4,m4a,3gp,3g2,mj2");
        let (sev, _, after) = level(s, next).unwrap();
        assert_eq!(sev, Severity::Error);
        assert_eq!(&s[after..], b"moov atom not found");
        assert!(context(b"[h264 @ nothex] x", 0).is_none());
        assert!(context(b"[INFO] x", 0).is_none());
        let (_, year, end) = time_prefix(b"2026-11-20 10:00:01.123 [info] x").unwrap();
        assert_eq!((year, end), (Some(2026), 24));
        let (t, year, end) = time_prefix(b"10:00:01.123 x").unwrap();
        assert_eq!((year, end, t.has_date), (None, 13, false));
    }
}
