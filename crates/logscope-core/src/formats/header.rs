//! Generic line headers for the text backend (ADR-0013).
//!
//! Many plain-text logs start each line with a timestamp, then some of: a process id, a
//! level, a component (`sshd[24200]:`, `org.apache.Foo:`, `CBS`), before the message.
//! This module recognises the common timestamp layouts and the fields that follow, from the
//! loghub formats (Hadoop, HDFS, Spark, Zookeeper, OpenStack, Windows CBS, syslog on Linux,
//! macOS and OpenSSH, Apache, HealthApp, Proxifier, BGL and Thunderbird epochs). It is
//! deliberately conservative: an unrecognised line keeps no field, the message is always a
//! suffix of the line (nothing is rewritten), and a year or a zone is never invented.

use std::sync::LazyLock;

use logscope_model::time::{ClockId, PartialTime, RolloverTracker};
use logscope_model::{EventTime, Severity};
use regex::Regex;

/// Time read from a header.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HeaderTime {
    /// UTC instant (explicit zone or Unix epoch).
    Absolute { unix_nanos: i64 },
    /// Local date and time; `year` when the line carries one.
    Local {
        year: Option<i16>,
        month: u8,
        day: u8,
        hour: u8,
        minute: u8,
        second: u8,
        nanos: u32,
    },
}

/// Fields of a recognised header.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Header<'a> {
    pub time: HeaderTime,
    pub severity: Option<Severity>,
    pub native_severity: Option<&'a str>,
    pub component: Option<&'a str>,
    pub pid: Option<u32>,
    /// Byte offset of the message in the line.
    pub message_start: usize,
}

const MONTHS: [&str; 12] = [
    "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
];

#[derive(Clone, Copy, PartialEq, Eq)]
enum Layout {
    Iso,
    Hdfs,
    Spark,
    Syslog,
    Apache,
    HealthApp,
    Proxifier,
    Epoch,
}

struct Pattern {
    layout: Layout,
    regex: Regex,
}

static PATTERNS: LazyLock<Vec<Pattern>> = LazyLock::new(|| {
    let p = |layout, re: &str| Pattern {
        layout,
        regex: Regex::new(re).expect("built-in header pattern"),
    };
    vec![
        // 2015-10-18 18:01:47,978 / 2017-05-16T00:00:00.008Z / 2016-09-28 04:30:30
        p(
            Layout::Iso,
            r"^(?P<y>\d{4})-(?P<mo>\d{2})-(?P<d>\d{2})[ T](?P<h>\d{2}):(?P<mi>\d{2}):(?P<s>\d{2})(?:[.,](?P<f>\d{1,9}))?(?P<z>Z|[+-]\d{2}:?\d{2})?\b",
        ),
        // 081109 203615 (HDFS: yyMMdd HHmmss)
        p(
            Layout::Hdfs,
            r"^(?P<y>\d{2})(?P<mo>\d{2})(?P<d>\d{2}) (?P<h>\d{2})(?P<mi>\d{2})(?P<s>\d{2})\b",
        ),
        // 17/06/09 20:10:40 (Spark: yy/MM/dd)
        p(
            Layout::Spark,
            r"^(?P<y>\d{2})/(?P<mo>\d{2})/(?P<d>\d{2}) (?P<h>\d{2}):(?P<mi>\d{2}):(?P<s>\d{2})\b",
        ),
        // Jun 14 15:16:01 / Jul  1 09:00:55 (syslog)
        p(
            Layout::Syslog,
            r"^(?P<mon>Jan|Feb|Mar|Apr|May|Jun|Jul|Aug|Sep|Oct|Nov|Dec) {1,2}(?P<d>\d{1,2}) (?P<h>\d{2}):(?P<mi>\d{2}):(?P<s>\d{2})\b",
        ),
        // [Sun Dec 04 04:47:44 2005] (Apache)
        p(
            Layout::Apache,
            r"^\[(?:Mon|Tue|Wed|Thu|Fri|Sat|Sun) (?P<mon>Jan|Feb|Mar|Apr|May|Jun|Jul|Aug|Sep|Oct|Nov|Dec) (?P<d>\d{2}) (?P<h>\d{2}):(?P<mi>\d{2}):(?P<s>\d{2}) (?P<y>\d{4})\]",
        ),
        // 20171223-22:15:29:606 (HealthApp)
        p(
            Layout::HealthApp,
            r"^(?P<y>\d{4})(?P<mo>\d{2})(?P<d>\d{2})-(?P<h>\d{1,2}):(?P<mi>\d{1,2}):(?P<s>\d{1,2}):(?P<f>\d{1,3})\b",
        ),
        // [10.30 16:49:06] (Proxifier: MM.dd)
        p(
            Layout::Proxifier,
            r"^\[(?P<mo>\d{2})\.(?P<d>\d{2}) (?P<h>\d{2}):(?P<mi>\d{2}):(?P<s>\d{2})\]",
        ),
        // - 1117838570 ... (BGL, Thunderbird: alert label, then Unix seconds)
        p(Layout::Epoch, r"^(?:-|[A-Z][A-Z_]*) (?P<e>\d{10}) "),
    ]
});

fn num<T: std::str::FromStr>(caps: &regex::Captures<'_>, name: &str) -> Option<T> {
    caps.name(name)?.as_str().parse().ok()
}

fn fraction_nanos(caps: &regex::Captures<'_>, name: &str) -> u32 {
    caps.name(name).map_or(0, |f| {
        let digits = f.as_str();
        let value: u32 = digits.parse().unwrap_or(0);
        value * 10u32.pow(9 - digits.len() as u32)
    })
}

fn month_of(name: &str) -> Option<u8> {
    MONTHS.iter().position(|m| *m == name).map(|i| i as u8 + 1)
}

/// Parses the time at the start of `text`; returns it with the end offset.
fn leading_time(text: &str) -> Option<(HeaderTime, usize, Layout)> {
    for p in PATTERNS.iter() {
        let Some(caps) = p.regex.captures(text) else {
            continue;
        };
        let end = caps.get(0)?.end();
        let time = match p.layout {
            Layout::Epoch => {
                let secs: i64 = num(&caps, "e")?;
                HeaderTime::Absolute {
                    unix_nanos: secs.checked_mul(1_000_000_000)?,
                }
            }
            Layout::Iso if caps.name("z").is_some() => {
                let ts: jiff::Timestamp = caps.get(0)?.as_str().replace(',', ".").parse().ok()?;
                HeaderTime::Absolute {
                    unix_nanos: i64::try_from(ts.as_nanosecond()).ok()?,
                }
            }
            layout => {
                let month = match layout {
                    Layout::Syslog | Layout::Apache => month_of(caps.name("mon")?.as_str())?,
                    _ => num(&caps, "mo")?,
                };
                let year = match layout {
                    Layout::Hdfs | Layout::Spark => num::<i16>(&caps, "y").map(|y| 2000 + y),
                    Layout::Syslog | Layout::Proxifier => None,
                    _ => num(&caps, "y"),
                };
                let nanos = match layout {
                    Layout::HealthApp => num::<u32>(&caps, "f").unwrap_or(0) * 1_000_000,
                    _ => fraction_nanos(&caps, "f"),
                };
                let (hour, minute, second): (u8, u8, u8) =
                    (num(&caps, "h")?, num(&caps, "mi")?, num(&caps, "s")?);
                let day: u8 = num(&caps, "d")?;
                if !(1..=12).contains(&month)
                    || day == 0
                    || day > 31
                    || hour > 23
                    || minute > 59
                    || second > 60
                {
                    return None;
                }
                HeaderTime::Local {
                    year,
                    month,
                    day,
                    hour,
                    minute,
                    second,
                    nanos,
                }
            }
        };
        return Some((time, end, p.layout));
    }
    None
}

pub(super) fn severity_word(word: &str) -> Option<Severity> {
    let w = word.trim_matches(|c: char| matches!(c, '[' | ']' | '(' | ')' | ',' | ':' | '<' | '>'));
    match w.to_ascii_lowercase().as_str() {
        "trace" | "finest" | "finer" | "verbose" => Some(Severity::Trace),
        "debug" | "fine" => Some(Severity::Debug),
        "info" | "information" | "notice" => Some(Severity::Info),
        "warn" | "warning" => Some(Severity::Warn),
        "error" | "err" | "severe" | "crit" | "critical" => Some(Severity::Error),
        "fatal" | "alert" | "emerg" | "panic" => Some(Severity::Fatal),
        _ => None,
    }
}

/// `sshd[24200]:` → ("sshd", 24200); `org.Foo:` → ("org.Foo", None).
fn colon_component(token: &str) -> Option<(&str, Option<u32>)> {
    let name = token.strip_suffix(':')?;
    if name.is_empty() || name.ends_with(':') {
        return None;
    }
    if let Some(open) = name.rfind('[')
        && name.ends_with(']')
    {
        let pid = name[open + 1..name.len() - 1].parse().ok();
        let base = &name[..open];
        return (!base.is_empty()).then_some((base, pid));
    }
    Some((name, None))
}

fn is_identifier(token: &str) -> bool {
    !token.is_empty()
        && token
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'$' | b'_' | b'-' | b'/'))
}

fn all_caps(token: &str) -> bool {
    token.len() >= 2 && token.bytes().all(|b| b.is_ascii_uppercase() || b == b'_')
}

/// Tokens of `text` with their byte ranges.
fn tokens(text: &str, offset: usize, limit: usize) -> Vec<(usize, usize, &str)> {
    let mut out = Vec::new();
    let mut i = 0;
    let bytes = text.as_bytes();
    while i < bytes.len() && out.len() < limit {
        while i < bytes.len() && bytes[i] == b' ' {
            i += 1;
        }
        let start = i;
        while i < bytes.len() && bytes[i] != b' ' {
            i += 1;
        }
        if start < i {
            out.push((offset + start, offset + i, &text[start..i]));
        }
    }
    out
}

/// Event time of a header time. A local time goes through `tracker` (rollover of the
/// month, no year invented); the year it carries, if any, is returned for the `time.year`
/// attribute.
pub(super) fn event_time(
    time: HeaderTime,
    tracker: &mut RolloverTracker,
) -> (EventTime, Option<i16>) {
    match time {
        HeaderTime::Absolute { unix_nanos } => (EventTime::Absolute { unix_nanos }, None),
        HeaderTime::Local {
            year,
            month,
            day,
            hour,
            minute,
            second,
            nanos,
        } => {
            let time = match PartialTime::from_date_time(
                ClockId::SOURCE_WALL,
                month,
                day,
                hour,
                minute,
                second,
                nanos,
            ) {
                Ok(p) => EventTime::Partial(tracker.apply(p)),
                Err(_) => EventTime::Unknown,
            };
            (time, year)
        }
    }
}

/// Recognises the header of one line. `None` when no timestamp layout matches.
pub fn parse_header(line: &[u8]) -> Option<Header<'_>> {
    // Only the beginning of the line is examined, and it must be UTF-8.
    let head_len = line.len().min(512);
    let head = match std::str::from_utf8(&line[..head_len]) {
        Ok(s) => s,
        Err(e) => std::str::from_utf8(&line[..e.valid_up_to()]).ok()?,
    };
    // The timestamp opens the line, or follows one leading token (a file name...).
    let (time, mut pos, layout) = match leading_time(head) {
        Some(found) => found,
        None => {
            let first_end = head.find(' ')?;
            let (time, end, layout) = leading_time(&head[first_end + 1..])?;
            (time, first_end + 1 + end, layout)
        }
    };
    let rest = &head[pos..];
    let mut header = Header {
        time,
        severity: None,
        native_severity: None,
        component: None,
        pid: None,
        message_start: pos,
    };

    // HealthApp: `|component|pid|message`.
    if let Some(fields) = rest.strip_prefix('|') {
        let mut parts = fields.splitn(3, '|');
        if let (Some(comp), Some(pid), Some(_)) = (parts.next(), parts.next(), parts.next()) {
            header.component = (!comp.is_empty()).then_some(comp);
            header.pid = pid.parse().ok();
            header.message_start = pos + 1 + comp.len() + 1 + pid.len() + 1;
            return Some(header);
        }
    }

    // Header fields: separators, pid, level, brackets, component. Tokens that are none of
    // these may precede a level or a `component:` (a host name in syslog, BGL locations),
    // up to a bound; once a level is found, the first unknown token starts the message.
    let max_unknown = if layout == Layout::Epoch { 6 } else { 2 };
    let toks = tokens(rest, pos, 10);
    let mut unknown = 0;
    let mut i = 0;
    let mut consumed_end = pos;
    while i < toks.len() {
        let (start, end, tok) = toks[i];
        let next = toks.get(i + 1).map(|t| t.2);
        if matches!(tok, "-" | "," | "|" | "--") {
            if header.severity.is_some() || unknown == 0 {
                consumed_end = end;
            }
            i += 1;
            continue;
        }
        if header.severity.is_none()
            && let Some(sev) = severity_word(tok)
        {
            header.severity = Some(sev);
            header.native_severity = Some(tok.trim_matches(|c: char| !c.is_ascii_alphabetic()));
            // BGL: `RAS KERNEL INFO`: the upper-case word before the level is the component.
            if i > 0 && unknown > 0 && all_caps(toks[i - 1].2) {
                header.component = Some(toks[i - 1].2);
            }
            consumed_end = end;
            unknown = 0;
            i += 1;
            continue;
        }
        if header.pid.is_none()
            && tok.bytes().all(|b| b.is_ascii_digit())
            && next.is_some_and(|n| severity_word(n).is_some())
        {
            header.pid = tok.parse().ok();
            consumed_end = end;
            i += 1;
            continue;
        }
        if header.component.is_none()
            && let Some((name, pid)) = colon_component(tok)
            && is_identifier_like(name)
        {
            header.component = Some(name);
            if pid.is_some() {
                header.pid = pid;
            }
            consumed_end = end;
            break;
        }
        if header.severity.is_some() {
            // After a level: a bracketed context (`[main]`) is skipped; an identifier that
            // is dotted or followed by a column gap (`CBS    Loaded`) is the component.
            if tok.starts_with('[') {
                // A bracketed context may hold spaces (`[RMCommunicator Allocator]`).
                let close = toks[i..].iter().position(|t| t.2.ends_with(']'));
                if let Some(k) = close {
                    consumed_end = toks[i + k].1;
                    i += k + 1;
                    continue;
                }
            }
            let gap = toks.get(i + 1).is_some_and(|n| n.0 >= end + 2);
            if header.component.is_none()
                && is_identifier(tok)
                && (tok.contains('.') || tok.contains('$') || gap)
                && !tok.ends_with('.')
            {
                header.component = Some(tok);
                consumed_end = end;
            }
            break;
        }
        if unknown >= max_unknown {
            break;
        }
        unknown += 1;
        i += 1;
        let _ = start;
    }
    pos = consumed_end;
    // The message starts after the header and its separating spaces.
    let bytes = line;
    while pos < bytes.len() && bytes[pos] == b' ' {
        pos += 1;
    }
    header.message_start = pos;
    Some(header)
}

/// A component name: identifier characters plus the `(...)` of `sshd(pam_unix)`.
fn is_identifier_like(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 128
        && name.bytes().all(|b| {
            b.is_ascii_alphanumeric()
                || matches!(b, b'.' | b'$' | b'_' | b'-' | b'/' | b'(' | b')' | b'@')
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn h(line: &str) -> Header<'_> {
        parse_header(line.as_bytes()).unwrap_or_else(|| panic!("no header: {line}"))
    }

    fn message<'a>(line: &'a str, header: &Header<'_>) -> &'a str {
        &line[header.message_start..]
    }

    #[test]
    fn loghub_layouts() {
        /// line, severity, component, pid, start of the message.
        type Case<'a> = (
            &'a str,
            Option<Severity>,
            Option<&'a str>,
            Option<u32>,
            &'a str,
        );
        let cases: &[Case<'_>] = &[
            (
                "2015-10-18 18:01:47,978 INFO [main] org.apache.hadoop.mapreduce.v2.app.MRAppMaster: Created MRAppMaster",
                Some(Severity::Info),
                Some("org.apache.hadoop.mapreduce.v2.app.MRAppMaster"),
                None,
                "Created MRAppMaster",
            ),
            (
                "2015-10-18 18:01:50,353 INFO [RMCommunicator Allocator] org.apache.hadoop.mapreduce.v2.app.rm.RMContainerAllocator: Before Scheduling",
                Some(Severity::Info),
                Some("org.apache.hadoop.mapreduce.v2.app.rm.RMContainerAllocator"),
                None,
                "Before Scheduling",
            ),
            (
                "081109 203615 148 INFO dfs.DataNode$PacketResponder: PacketResponder 1 for block blk_38865049064139660 terminating",
                Some(Severity::Info),
                Some("dfs.DataNode$PacketResponder"),
                Some(148),
                "PacketResponder 1 for block",
            ),
            (
                "17/06/09 20:10:40 INFO executor.CoarseGrainedExecutorBackend: Registered signal handlers",
                Some(Severity::Info),
                Some("executor.CoarseGrainedExecutorBackend"),
                None,
                "Registered signal",
            ),
            (
                "2015-07-29 17:41:44,747 - INFO  [QuorumPeer[myid=1]/0:0:0:0:0:0:0:0:2181:FastLeaderElection@774] - Notification time out: 3200",
                Some(Severity::Info),
                None,
                None,
                "Notification time out: 3200",
            ),
            (
                "Jun 14 15:16:01 combo sshd(pam_unix)[19939]: authentication failure; logname= uid=0",
                None,
                Some("sshd(pam_unix)"),
                Some(19939),
                "authentication failure",
            ),
            (
                "Jul  1 09:00:55 calvisitor-10-105-160-95 kernel[0]: IOThunderboltSwitch<0>(0x0)::listenerCallback",
                None,
                Some("kernel"),
                Some(0),
                "IOThunderboltSwitch",
            ),
            (
                "Dec 10 06:55:46 LabSZ sshd[24200]: reverse mapping checking getaddrinfo",
                None,
                Some("sshd"),
                Some(24200),
                "reverse mapping",
            ),
            (
                "nova-api.log.1.2017-05-16_13:53:08 2017-05-16 00:00:00.008 25746 INFO nova.osapi_compute.wsgi.server [req-38101a0b] 10.11.10.1 \"GET /v2\"",
                Some(Severity::Info),
                Some("nova.osapi_compute.wsgi.server"),
                Some(25746),
                "[req-38101a0b] 10.11.10.1",
            ),
            (
                "2016-09-28 04:30:30, Info                  CBS    Loaded Servicing Stack v6.1.7601.23505",
                Some(Severity::Info),
                Some("CBS"),
                None,
                "Loaded Servicing Stack",
            ),
            (
                "[Sun Dec 04 04:47:44 2005] [notice] workerEnv.init() ok /etc/httpd/conf/workers2.properties",
                Some(Severity::Info),
                None,
                None,
                "workerEnv.init() ok",
            ),
            (
                "[Sun Dec 04 04:52:15 2005] [error] mod_jk child workerEnv in error state 6",
                Some(Severity::Error),
                None,
                None,
                "mod_jk child",
            ),
            (
                "20171223-22:15:29:606|Step_LSC|30002312|onStandStepChanged 3579",
                None,
                Some("Step_LSC"),
                Some(30_002_312),
                "onStandStepChanged 3579",
            ),
            (
                "[10.30 16:49:06] chrome.exe - proxy.cse.cuhk.edu.hk:5070 open through proxy proxy.cse.cuhk.edu.hk:5070 HTTPS",
                None,
                None,
                None,
                "chrome.exe - proxy",
            ),
            (
                "- 1117838570 2005.06.03 R02-M1-N0-C:J12-U11 2005-06-03-15.42.50.675872 R02-M1-N0-C:J12-U11 RAS KERNEL INFO instruction cache parity error corrected",
                Some(Severity::Info),
                Some("KERNEL"),
                None,
                "instruction cache parity error corrected",
            ),
            (
                "- 1131566461 2005.11.09 dn228 Nov 9 12:01:01 dn228/dn228 crond(pam_unix)[2915]: session closed for user root",
                None,
                Some("crond(pam_unix)"),
                Some(2915),
                "session closed",
            ),
        ];
        for (line, sev, comp, pid, msg) in cases {
            let header = h(line);
            assert_eq!(header.severity, *sev, "{line}");
            assert_eq!(header.component, *comp, "{line}");
            assert_eq!(header.pid, *pid, "{line}");
            assert!(
                message(line, &header).starts_with(msg),
                "{line} -> {:?}",
                message(line, &header)
            );
        }
    }

    #[test]
    fn times_never_invent_a_year_or_a_zone() {
        let local = |line: &str| match h(line).time {
            HeaderTime::Local {
                year,
                month,
                day,
                hour,
                ..
            } => (year, month, day, hour),
            other => panic!("{other:?}"),
        };
        assert_eq!(local("Jun 14 15:16:01 x y: z"), (None, 6, 14, 15));
        assert_eq!(
            local("081109 203615 148 INFO a: b"),
            (Some(2008), 11, 9, 20)
        );
        assert_eq!(
            local("2015-10-18 18:01:47,978 INFO a: b"),
            (Some(2015), 10, 18, 18)
        );
        assert!(matches!(
            h("2026-11-20T10:00:00Z INFO x: y").time,
            HeaderTime::Absolute { unix_nanos } if unix_nanos == 1_795_168_800_000_000_000
        ));
        assert!(matches!(
            h("- 1117838570 2005.06.03 RAS KERNEL INFO x").time,
            HeaderTime::Absolute { unix_nanos } if unix_nanos == 1_117_838_570_000_000_000
        ));
        match h("2015-10-18 18:01:47,978 INFO a: b").time {
            HeaderTime::Local { nanos, .. } => assert_eq!(nanos, 978_000_000),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn ordinary_text_has_no_header() {
        for line in [
            "error: could not compile `foo`",
            "Exception in thread main",
            "123456 789012 is not a date",
            "",
            "   at foo",
        ] {
            assert!(parse_header(line.as_bytes()).is_none(), "{line}");
        }
    }
}
