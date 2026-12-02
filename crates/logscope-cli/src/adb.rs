//! `adb` commands (M12, spec section 13.4): the attached devices, a read-only dump of one
//! device's log buffers captured like `logscope run`, and a live session following them into
//! a segmented, rotating spool (`follow`, with `mark`, `stop` and `status` from other
//! processes), frozen for analysis by `snapshot` and removed by `purge`. A frozen segment is
//! a source of every analysis command as `live_<id>/snap-NNNN/seg-NNNNNN.log`. The device is
//! named with `--serial` unless only one is attached; its
//! properties and whether it accepts `logcat -b all` are detected first and recorded as
//! conditions. Buffers are never cleared and no other device command is run.

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::time::Duration;

use clap::{Args, Subcommand};
use logscope_core::engine::overview::overview;
use logscope_core::formats::FormatRegistry;
use logscope_core::render::{Limits, Page, Redactions, json_page, text_page};
use logscope_model::{CancelToken, Error, Result};
use logscope_process::adb;
use logscope_process::live::{self, GapKind, Journal, LiveOptions, SessionState};
use serde_json::{Map, Value, json};

use crate::analysis::{OUTPUT_SCHEMA_VERSION, open_segment, parse_duration_ms};
use crate::run::{RunArgs, parse_conditions, run_command};

#[derive(Debug, Args)]
pub struct AdbArgs {
    #[command(subcommand)]
    pub action: AdbAction,
}

#[derive(Debug, Subcommand)]
pub enum AdbAction {
    /// Attached devices and their state (`adb devices -l`).
    Devices {
        /// The adb program (default: `adb` from PATH).
        #[arg(long)]
        adb: Option<PathBuf>,
        #[arg(long)]
        json: bool,
    },
    /// Captures a dump of a device's log buffers (`logcat -d -v threadtime -b all`), with its
    /// properties as conditions; prints a bounded preview and exits like `logscope run`.
    Dump(Box<DumpArgs>),
    /// Follows a device's log buffers (`logcat -v threadtime -b all`) into a segmented,
    /// rotating spool until stopped (Ctrl-C, `logscope adb stop`, `--duration`), reconnecting
    /// when the device comes back. Prints the session's summary at the end.
    Follow(Box<FollowArgs>),
    /// Records a marker (`reproduction start`) at the current position of a running session.
    Mark {
        session: String,
        label: String,
        #[arg(long)]
        json: bool,
    },
    /// Asks a running session to stop.
    Stop {
        session: String,
        #[arg(long)]
        json: bool,
    },
    /// State, segments, gaps and markers of a session.
    Status {
        session: String,
        #[arg(long)]
        json: bool,
    },
    /// Freezes a session (running or not) for analysis: its segments are indexed (once:
    /// sealed segments are indexed while the session runs), and listed in stream order with
    /// their events, the gaps between and inside them, and the markers as event ids.
    Snapshot {
        session: String,
        #[arg(long)]
        json: bool,
        /// Output target in estimated tokens.
        #[arg(long)]
        max_tokens: Option<u64>,
    },
    /// Deletes a session that is not running: its segments, snapshots and journal.
    Purge {
        session: String,
        #[arg(long)]
        json: bool,
    },
}

impl AdbAction {
    pub fn json(&self) -> bool {
        match self {
            AdbAction::Devices { json, .. } => *json,
            AdbAction::Dump(d) => d.json,
            AdbAction::Follow(f) => f.json,
            AdbAction::Mark { json, .. }
            | AdbAction::Stop { json, .. }
            | AdbAction::Status { json, .. }
            | AdbAction::Snapshot { json, .. }
            | AdbAction::Purge { json, .. } => *json,
        }
    }
}

#[derive(Debug, Args)]
pub struct DumpArgs {
    /// Serial of the device (`adb devices`); needed when several are attached.
    #[arg(long, short = 's')]
    pub serial: Option<String>,
    /// The adb program (default: `adb` from PATH).
    #[arg(long)]
    pub adb: Option<PathBuf>,
    /// Attach the capture to this investigation.
    #[arg(long)]
    pub investigation: Option<String>,
    /// Stop the dump after this duration (`30s`, `10m`).
    #[arg(long)]
    pub timeout: Option<String>,
    /// More run conditions (`build=1.3.0`; repeatable), after the device's.
    #[arg(long = "condition", value_name = "KEY=VALUE")]
    pub conditions: Vec<String>,
    #[arg(long)]
    pub json: bool,
    /// Output target of the preview in estimated tokens.
    #[arg(long)]
    pub max_tokens: Option<u64>,
}

#[derive(Debug, Args)]
pub struct FollowArgs {
    /// Serial of the device (`adb devices`); needed when several are attached.
    #[arg(long, short = 's')]
    pub serial: Option<String>,
    /// The adb program (default: `adb` from PATH).
    #[arg(long)]
    pub adb: Option<PathBuf>,
    /// Stop after this duration (`30s`, `10m`); otherwise on Ctrl-C or `logscope adb stop`.
    #[arg(long)]
    pub duration: Option<String>,
    /// Size of a segment (`16m`, `512k`, bytes).
    #[arg(long, default_value = "16m")]
    pub segment_size: String,
    /// Bytes kept in segments; the oldest are deleted beyond (`256m`, `1g`).
    #[arg(long, default_value = "256m")]
    pub max_size: String,
    /// How long a lost device is waited for (`30s`, `10m`).
    #[arg(long, default_value = "5m")]
    pub reconnect_timeout: String,
    /// More conditions (`build=1.3.0`; repeatable), after the device's.
    #[arg(long = "condition", value_name = "KEY=VALUE")]
    pub conditions: Vec<String>,
    #[arg(long)]
    pub json: bool,
}

fn program(adb: &Option<PathBuf>) -> OsString {
    adb.as_ref()
        .map_or_else(|| OsString::from("adb"), |p| p.clone().into_os_string())
}

pub fn run_devices(adb_path: &Option<PathBuf>, json_output: bool) -> Result<Page> {
    let devices = adb::devices(&program(adb_path))?;
    let mut redactions = Redactions::default();
    let mut clean = |v: &Option<String>| v.as_deref().map(|s| redactions.clean(s));
    let items: Vec<Value> = devices
        .iter()
        .map(|d| {
            json!({
                "serial": d.serial,
                "state": d.state,
                "model": clean(&d.model),
                "product": clean(&d.product),
                "transport_id": d.transport_id,
            })
        })
        .collect();
    let limits = Limits::resolve(None, None);
    if json_output {
        let mut e = Map::new();
        e.insert("schema_version".into(), json!(OUTPUT_SCHEMA_VERSION));
        e.insert("kind".into(), json!("adb_devices"));
        e.insert("redactions".into(), json!(redactions.0));
        return Ok(json_page(e, items, &limits));
    }
    let header = vec![format!("{} device(s) attached", items.len())];
    let rows: Vec<String> = items
        .iter()
        .map(|d| {
            let mut row = format!(
                "{:<22} {}",
                d["serial"].as_str().unwrap_or(""),
                d["state"].as_str().unwrap_or("")
            );
            if let Some(model) = d["model"].as_str() {
                row.push_str(&format!("  model {model}"));
            }
            row
        })
        .collect();
    Ok(text_page(&header, &rows, &[], &limits))
}

/// Selects the device and detects its capabilities: its serial, whether it accepts `-b all`,
/// and the conditions (its properties, the buffers, then the user's).
fn probe(
    adb_program: &OsString,
    serial: Option<&str>,
    user: &[String],
) -> Result<(String, bool, Vec<String>)> {
    let devices = adb::devices(adb_program)?;
    let device = adb::select(&devices, serial)?;
    let caps = adb::capabilities(adb_program, &device.serial)?;
    let mut conditions: Vec<String> = caps
        .properties
        .iter()
        .map(|(name, value)| format!("{name}={value}"))
        .collect();
    conditions.push(format!(
        "buffers={}",
        if caps.all_buffers { "all" } else { "default" }
    ));
    conditions.extend(user.iter().cloned());
    Ok((device.serial.clone(), caps.all_buffers, conditions))
}

/// Selects the device, detects its capabilities and runs the dump through the capture of
/// `logscope run`. Returns the text to print and the exit code.
pub fn run_dump(
    args: &DumpArgs,
    formats: &FormatRegistry,
    cancel: &CancelToken,
) -> Result<(String, i32)> {
    let adb_program = program(&args.adb);
    let (serial, all_buffers, conditions) =
        probe(&adb_program, args.serial.as_deref(), &args.conditions)?;
    let mut command = vec![adb_program];
    command.extend(adb::logcat_dump_args(&serial, all_buffers));
    let run = RunArgs {
        investigation: args.investigation.clone(),
        format: Some("logcat".into()),
        timeout: args.timeout.clone(),
        json: args.json,
        max_tokens: args.max_tokens,
        conditions,
        command,
    };
    Ok(run_command(&run, formats, cancel))
}

/// `16m`, `512k`, `1g` or a number of bytes.
fn parse_size(text: &str) -> Result<u64> {
    let bad = || Error::InvalidQuery(format!("invalid size `{text}` (use 512k, 16m or 1g)"));
    let lower = text.trim().to_ascii_lowercase();
    let (number, factor) = if let Some(n) = lower.strip_suffix('k') {
        (n, 1u64 << 10)
    } else if let Some(n) = lower.strip_suffix('m') {
        (n, 1 << 20)
    } else if let Some(n) = lower.strip_suffix('g') {
        (n, 1 << 30)
    } else {
        (lower.as_str(), 1)
    };
    number
        .parse::<u64>()
        .map_err(|_| bad())?
        .checked_mul(factor)
        .ok_or_else(bad)
}

fn live_dir() -> Result<PathBuf> {
    let dir = logscope_registry::default_state_dir()?.join("live");
    logscope_registry::ensure_private_dir(&dir)?;
    Ok(dir)
}

fn session_dir(session: &str) -> Result<PathBuf> {
    if !live::is_session_id(session) {
        return Err(Error::InvalidQuery(format!(
            "`{session}` is not a session id (live_ and 16 hex characters)"
        )));
    }
    let dir = live_dir()?.join(session);
    if !dir.join(live::JOURNAL_FILE).exists() {
        return Err(Error::NotFound(format!("session {session}")));
    }
    Ok(dir)
}

fn state_name(state: SessionState, interrupted: bool) -> &'static str {
    if interrupted {
        return "interrupted";
    }
    match state {
        SessionState::Running => "running",
        SessionState::Reconnecting => "reconnecting",
        SessionState::Stopped => "stopped",
        SessionState::DeviceLost => "device_lost",
        SessionState::Failed => "failed",
    }
}

/// The session as JSON or as a few lines of text.
fn render(journal: &Journal, interrupted: bool, json_output: bool) -> String {
    let state = state_name(journal.state, interrupted);
    if json_output {
        let mut value = serde_json::to_value(journal).unwrap_or(Value::Null);
        if let Some(map) = value.as_object_mut() {
            map.insert("output_schema_version".into(), json!(OUTPUT_SCHEMA_VERSION));
            map.insert("state".into(), json!(state));
            map.insert("kept_bytes".into(), json!(journal.kept_bytes()));
        }
        return value.to_string();
    }
    let since = |ms: i64| format!("+{:.1}s", (ms - journal.started_at_ms) as f64 / 1000.0);
    let mut lines = vec![format!(
        "session {}: {state}{} on {}, {} connection(s)",
        journal.session,
        journal
            .end_reason
            .as_deref()
            .map(|r| format!(" ({r})"))
            .unwrap_or_default(),
        journal.serial,
        journal.connections
    )];
    lines.push(format!(
        "received {} bytes, written {}, kept {} in {} segment(s){}",
        journal.received,
        journal.written,
        journal.kept_bytes(),
        journal.segments.len(),
        match (journal.segments.first(), journal.segments.last()) {
            (Some(a), Some(b)) => format!(" ({} to {})", a.file, b.file),
            _ => String::new(),
        }
    ));
    if journal.replay_skipped_lines > 0 {
        lines.push(format!(
            "{} replayed line(s) skipped after reconnection (already captured)",
            journal.replay_skipped_lines
        ));
    }
    for gap in journal.gaps.iter().take(10) {
        lines.push(format!(
            "gap {:?} at byte {} ({} bytes) {}{}: {}",
            gap.kind,
            gap.offset,
            gap.bytes,
            since(gap.at_ms),
            gap.until_ms
                .map(|u| format!(" to {}", since(u)))
                .unwrap_or_default(),
            gap.detail
        ));
    }
    if journal.gaps.len() > 10 {
        lines.push(format!("{} more gap(s)", journal.gaps.len() - 10));
    }
    for marker in journal.markers.iter().take(20) {
        lines.push(format!(
            "marker {:?} at byte {} {}",
            marker.label,
            marker.offset,
            since(marker.recorded_ms)
        ));
    }
    lines.join("\n")
}

/// Selects and probes the device, then follows it until the session ends. Returns the
/// summary to print and the exit code: 0 when stopped, 1 when the device was lost or the
/// session failed.
pub fn run_follow(args: &FollowArgs, cancel: &CancelToken) -> Result<(String, i32)> {
    let segment_bytes = parse_size(&args.segment_size)?;
    let max_bytes = parse_size(&args.max_size)?;
    if segment_bytes < 4096 || max_bytes < 2 * segment_bytes {
        return Err(Error::InvalidQuery(
            "--segment-size must be at least 4k and --max-size at least two segments".into(),
        ));
    }
    let duration = match &args.duration {
        Some(d) => Some(Duration::from_millis(parse_duration_ms(d)?)),
        None => None,
    };
    let reconnect_timeout = Duration::from_millis(parse_duration_ms(&args.reconnect_timeout)?);
    // The user's conditions are checked before the device is touched.
    parse_conditions(&args.conditions)?;
    let adb_program = program(&args.adb);
    let (serial, all_buffers, items) =
        probe(&adb_program, args.serial.as_deref(), &args.conditions)?;
    let conditions: BTreeMap<String, String> = parse_conditions(&items)?;
    let session = live::new_session_id()?;
    let dir = live_dir()?.join(&session);
    logscope_registry::ensure_private_dir(&dir)?;
    eprintln!(
        "logscope adb follow: session {session} on {serial}; stop with Ctrl-C or `logscope adb stop {session}`"
    );
    // Incremental indexing: each sealed segment is indexed into the cache while the session
    // goes on, so that a snapshot only indexes the open segment's tail.
    let (sealed, to_index) = std::sync::mpsc::channel::<PathBuf>();
    let indexer = std::thread::spawn(move || {
        let registry = crate::formats::format_registry();
        let cancel = CancelToken::new();
        for path in to_index {
            if let Err(e) = open_segment(&path, &registry, &cancel) {
                let name = path.file_name().unwrap_or_default().to_string_lossy();
                eprintln!("logscope adb follow: {name} not indexed: {e}");
            }
        }
    });
    let journal = {
        let options = LiveOptions {
            adb: adb_program,
            serial,
            all_buffers,
            dir,
            session,
            segment_bytes,
            max_bytes,
            duration,
            reconnect_timeout,
            queue_chunks: 256,
            conditions,
            sealed: Some(sealed),
        };
        live::follow(&options, cancel)
    };
    // The senders are gone with the options: the indexer ends after the last segment.
    let _ = indexer.join();
    let journal = journal?;
    let code = i32::from(journal.state != SessionState::Stopped);
    Ok((render(&journal, false, args.json), code))
}

/// `mark`, `stop`, `status` and `purge`.
pub fn run_session(action: &AdbAction) -> Result<String> {
    let (session, json_output) = match action {
        AdbAction::Mark { session, json, .. }
        | AdbAction::Stop { session, json }
        | AdbAction::Status { session, json }
        | AdbAction::Purge { session, json } => (session, *json),
        _ => return Err(Error::Internal("not a session command".into())),
    };
    let dir = session_dir(session)?;
    let (journal, interrupted) = live::read_journal(&dir)?;
    let running = !interrupted
        && matches!(
            journal.state,
            SessionState::Running | SessionState::Reconnecting
        );
    if let AdbAction::Purge { .. } = action {
        if running {
            return Err(Error::Conflict(format!(
                "session {session} is running: stop it first"
            )));
        }
        std::fs::remove_dir_all(&dir).map_err(|e| Error::io(&dir, e))?;
        return Ok(if json_output {
            json!({"output_schema_version": OUTPUT_SCHEMA_VERSION, "session": session, "result": "purged"}).to_string()
        } else {
            format!("session {session}: purged")
        });
    }
    let request = match action {
        AdbAction::Mark { label, .. } => {
            json!({"mark": label, "time_ms": logscope_process::now_unix_ms()})
        }
        AdbAction::Stop { .. } => json!({"stop": true}),
        _ => return Ok(render(&journal, interrupted, json_output)),
    };
    if !running {
        return Err(Error::Conflict(format!(
            "session {session} is {}",
            state_name(journal.state, interrupted)
        )));
    }
    live::request(&dir, &request)?;
    let what = if matches!(action, AdbAction::Stop { .. }) {
        "stop requested"
    } else {
        "marker requested"
    };
    Ok(if json_output {
        json!({"output_schema_version": OUTPUT_SCHEMA_VERSION, "session": session, "request": request, "result": what}).to_string()
    } else {
        format!("session {session}: {what}")
    })
}

/// `snap-NNNN` or `seg-NNNNNN.log`: a prefix, exactly `digits` digits, a suffix.
fn numbered(text: &str, prefix: &str, digits: usize, suffix: &str) -> bool {
    text.strip_prefix(prefix)
        .and_then(|t| t.strip_suffix(suffix))
        .is_some_and(|n| n.len() == digits && n.bytes().all(|b| b.is_ascii_digit()))
}

/// The file of a frozen live segment named `live_<id>/snap-NNNN/seg-NNNNNN.log`; `None` for
/// any other source.
pub fn live_source(source: &Path) -> Result<Option<PathBuf>> {
    let Some(text) = source.to_str() else {
        return Ok(None);
    };
    let parts: Vec<&str> = text.split('/').collect();
    if !live::is_session_id(parts[0]) {
        return Ok(None);
    }
    let [session, snapshot, segment] = parts.as_slice() else {
        return Err(Error::InvalidQuery(format!(
            "`{text}`: name a frozen segment as live_<id>/snap-NNNN/seg-NNNNNN.log (see `logscope adb snapshot`)"
        )));
    };
    if !numbered(snapshot, "snap-", 4, "") || !numbered(segment, "seg-", 6, ".log") {
        return Err(Error::InvalidQuery(format!(
            "`{text}`: name a frozen segment as live_<id>/snap-NNNN/seg-NNNNNN.log"
        )));
    }
    let path = live_dir()?
        .join(session)
        .join(live::SNAPSHOTS_DIR)
        .join(snapshot)
        .join(segment);
    if !path.is_file() {
        return Err(Error::NotFound(format!("frozen segment {text}")));
    }
    Ok(Some(path))
}

/// Freezes the session and summarises the snapshot: segments (indexed through the cache),
/// gaps and markers in stream order.
pub fn run_snapshot(
    session: &str,
    max_tokens: Option<u64>,
    json_output: bool,
    registry: &FormatRegistry,
    cancel: &CancelToken,
) -> Result<Page> {
    let dir = session_dir(session)?;
    let (frozen, snap_dir) = live::freeze(&dir)?;
    let mut redactions = Redactions::default();
    let mut placed = vec![false; frozen.markers.len()];
    // (stream position, order at that position, item)
    let mut entries: Vec<(u64, u8, Value)> = Vec::new();
    for segment in &frozen.segments {
        let opened = open_segment(&snap_dir.join(&segment.file), registry, cancel)?;
        let o = overview(&opened.index, 0);
        let end = segment.start + segment.bytes;
        let mut markers = Vec::new();
        for (i, m) in frozen.markers.iter().enumerate() {
            let inside = m.offset >= segment.start
                && (m.offset < end || (m.offset == end && segment.partial));
            if placed[i] || !inside {
                continue;
            }
            placed[i] = true;
            let at = m.offset - segment.start;
            let event = opened
                .index
                .events()
                .find(|e| e.byte_start() >= at)
                .map(|e| e.id().to_string());
            markers.push(json!({"label": redactions.clean(&m.label), "event": event, "at_byte": at, "recorded_ms": m.recorded_ms}));
        }
        let coverage = o.time_coverage.first();
        entries.push((
            segment.start,
            1,
            json!({
                "kind": "segment",
                "source": format!("{}/{}/{}", frozen.session, frozen.name, segment.file),
                "snapshot": opened.snapshot.id.short(),
                "range": [segment.start, end],
                "partial": segment.partial,
                "received_ms": [segment.first_received_ms, segment.last_received_ms],
                "events": o.events,
                "severity": o.severity,
                "first": coverage.and_then(|c| c.first.clone()),
                "last": coverage.and_then(|c| c.last.clone()),
                "cache": opened.cache.lookup,
                "markers": markers,
            }),
        ));
    }
    let mut missing: BTreeMap<&str, u64> = BTreeMap::new();
    let mut disconnections = 0;
    for gap in &frozen.gaps {
        let kind = match gap.kind {
            GapKind::Rotated => "rotated",
            GapKind::Backpressure => "backpressure",
            GapKind::Disconnected => {
                disconnections += 1;
                "disconnected"
            }
        };
        *missing.entry(kind).or_default() += gap.bytes;
        let inside = frozen
            .segments
            .iter()
            .find(|s| gap.offset > s.start && gap.offset < s.start + s.bytes)
            .map(|s| {
                json!({"source": format!("{}/{}/{}", frozen.session, frozen.name, s.file), "at_byte": gap.offset - s.start})
            });
        entries.push((
            gap.offset,
            0,
            json!({
                "kind": "gap",
                "gap": kind,
                "offset": gap.offset,
                "bytes": gap.bytes,
                "at_ms": gap.at_ms,
                "until_ms": gap.until_ms,
                "inside": inside,
                "detail": gap.detail,
            }),
        ));
    }
    // Markers in a rotated range keep their stream position only.
    for (m, _) in frozen.markers.iter().zip(&placed).filter(|(_, p)| !**p) {
        entries.push((
            m.offset,
            2,
            json!({"kind": "marker", "label": redactions.clean(&m.label), "offset": m.offset, "recorded_ms": m.recorded_ms, "detail": "outside the kept segments"}),
        ));
    }
    entries.sort_by_key(|(offset, order, _)| (*offset, *order));
    let items: Vec<Value> = entries.into_iter().map(|(_, _, item)| item).collect();
    let limits = Limits::resolve(None, max_tokens);
    let state = state_name(frozen.state, frozen.interrupted);
    let kept: u64 = frozen.segments.iter().map(|s| s.bytes).sum();
    if json_output {
        let mut e = Map::new();
        e.insert("schema_version".into(), json!(OUTPUT_SCHEMA_VERSION));
        e.insert("kind".into(), json!("adb_snapshot"));
        e.insert("session".into(), json!(frozen.session));
        e.insert("snapshot".into(), json!(frozen.name));
        e.insert("state".into(), json!(state));
        e.insert("serial".into(), json!(frozen.serial));
        e.insert("conditions".into(), json!(frozen.conditions));
        e.insert("written".into(), json!(frozen.written));
        e.insert("kept_bytes".into(), json!(kept));
        e.insert("missing_bytes".into(), json!(missing));
        e.insert("disconnections".into(), json!(disconnections));
        e.insert("redactions".into(), json!(redactions.0));
        return Ok(json_page(e, items, &limits));
    }
    let header = vec![
        format!(
            "snapshot {} of session {} ({state}) on {}: {} segment(s), {kept} of {} bytes kept",
            frozen.name,
            frozen.session,
            frozen.serial,
            frozen.segments.len(),
            frozen.written
        ),
        format!(
            "missing: {}; {disconnections} disconnection(s)",
            if missing.is_empty() {
                "nothing".to_owned()
            } else {
                missing
                    .iter()
                    .map(|(k, v)| format!("{k} {v} bytes"))
                    .collect::<Vec<_>>()
                    .join(", ")
            }
        ),
    ];
    let rows: Vec<String> = items
        .iter()
        .map(|i| match i["kind"].as_str() {
            Some("segment") => {
                let mut row = format!(
                    "{}  bytes {}..{}  {} events  {} to {}{}",
                    i["source"].as_str().unwrap_or(""),
                    i["range"][0],
                    i["range"][1],
                    i["events"],
                    i["first"].as_str().unwrap_or("?"),
                    i["last"].as_str().unwrap_or("?"),
                    if i["partial"] == true {
                        "  (open segment, copied)"
                    } else {
                        ""
                    }
                );
                for m in i["markers"].as_array().into_iter().flatten() {
                    row.push_str(&format!(
                        "\n  marker {:?} at event {}",
                        m["label"].as_str().unwrap_or(""),
                        m["event"].as_str().unwrap_or("(end)")
                    ));
                }
                row
            }
            Some("gap") => format!(
                "gap {} at byte {} ({} bytes){}: {}",
                i["gap"].as_str().unwrap_or(""),
                i["offset"],
                i["bytes"],
                i["inside"]["source"]
                    .as_str()
                    .map(|s| format!(" inside {s} at byte {}", i["inside"]["at_byte"]))
                    .unwrap_or_default(),
                i["detail"].as_str().unwrap_or("")
            ),
            _ => format!(
                "marker {:?} at byte {} ({})",
                i["label"].as_str().unwrap_or(""),
                i["offset"],
                i["detail"].as_str().unwrap_or("")
            ),
        })
        .collect();
    Ok(text_page(&header, &rows, &[], &limits))
}
