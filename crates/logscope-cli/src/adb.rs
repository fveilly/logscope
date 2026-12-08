//! `adb` and `live` commands (M12, spec section 13.4): the attached devices, a read-only dump
//! of one device's log buffers captured like `logscope run`, and live sessions following a
//! device (`adb follow`), a file (`live file`), the local journal (`live journal`) or a
//! long-running command started for the session (`live run`) into a segmented, rotating spool, with `mark`, `stop` and `status` from other processes, frozen
//! for analysis by `snapshot` and removed by `purge` (under both `adb` and `live`). A frozen
//! segment is a source of every analysis command as `live_<id>/snap-NNNN/seg-NNNNNN.log`. The
//! device is named with `--serial` unless only one is attached; its properties and whether it
//! accepts `logcat -b all` are detected first and recorded as conditions. Buffers are never
//! cleared and no other device command is run.

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::time::Duration;

use clap::{Args, Subcommand};
use logscope_core::formats::FormatRegistry;
use logscope_core::render::{Limits, Page, Redactions, json_page, text_page};
use logscope_mcp::captures::{parse_conditions, redacted_conditions};
use logscope_mcp::live::{
    SnapshotSummary, is_running, new_session_dir, probe, session_dir, state_name, summarise,
};
use logscope_model::{CancelToken, Error, Result};
use logscope_process::adb;
use logscope_process::live::{self, Journal, LiveOptions, LiveSource, RemoteTarget, SessionState};
use logscope_registry::default_state_dir;
use serde_json::{Map, Value, json};

use crate::analysis::{OUTPUT_SCHEMA_VERSION, open_segment, parse_duration_ms};
use crate::run::{RunArgs, run_command};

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
    #[command(flatten)]
    Session(SessionAction),
}

impl AdbAction {
    pub fn json(&self) -> bool {
        match self {
            AdbAction::Devices { json, .. } => *json,
            AdbAction::Dump(d) => d.json,
            AdbAction::Follow(f) => f.spool.json,
            AdbAction::Session(s) => s.json(),
        }
    }
}

/// Commands on an existing session, whatever it follows.
#[derive(Debug, Subcommand)]
pub enum SessionAction {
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

impl SessionAction {
    pub fn json(&self) -> bool {
        match self {
            SessionAction::Mark { json, .. }
            | SessionAction::Stop { json, .. }
            | SessionAction::Status { json, .. }
            | SessionAction::Snapshot { json, .. }
            | SessionAction::Purge { json, .. } => *json,
        }
    }
}

#[derive(Debug, Args)]
pub struct LiveArgs {
    #[command(subcommand)]
    pub action: LiveAction,
}

#[derive(Debug, Subcommand)]
pub enum LiveAction {
    /// Follows a file from its end into a segmented, rotating spool until stopped (Ctrl-C,
    /// `logscope live stop`, `--duration`). A file replaced by rotation is read to its end,
    /// then the new one from its start; a truncation is recorded as a gap.
    File(Box<FileArgs>),
    /// Follows the local systemd journal (`journalctl --follow --output=json --since=now
    /// --quiet`) into a segmented, rotating spool until stopped.
    Journal(Box<JournalArgs>),
    /// Runs a long-running command (a server, a daemon in the foreground) as a job: its stdout
    /// and stderr, line by line, into a segmented, rotating spool until it exits or is stopped
    /// (Ctrl-C, `logscope live stop`, `--duration`), which stops its descendants too. The
    /// session id is the job id. Exits with the command's code when it exits on its own.
    Run(Box<JobArgs>),
    /// Follows a file or the journal of a remote host through the system `ssh` (key or agent
    /// authentication, `BatchMode=yes`, fixed remote commands) into a segmented, rotating
    /// spool until stopped; a stop ends the remote command too, and a lost connection is
    /// retried.
    Ssh(Box<SshArgs>),
    /// Starts a remote source declared once in the user configuration (`[[live.sources]]`:
    /// name, SSH host, file or journal, unit, format), as `logscope live ssh` would. Sources are
    /// never read from the project.
    Source(Box<NamedSourceArgs>),
    #[command(flatten)]
    Session(SessionAction),
}

impl LiveAction {
    pub fn json(&self) -> bool {
        match self {
            LiveAction::File(f) => f.spool.json,
            LiveAction::Journal(j) => j.spool.json,
            LiveAction::Run(r) => r.spool.json,
            LiveAction::Ssh(s) => s.spool.json,
            LiveAction::Source(s) => s.spool.json,
            LiveAction::Session(s) => s.json(),
        }
    }
}

/// Spool options of every live session.
#[derive(Debug, Args)]
pub struct SpoolArgs {
    /// Stop after this duration (`30s`, `10m`); otherwise on Ctrl-C or `logscope live stop`.
    #[arg(long)]
    pub duration: Option<String>,
    /// Size of a segment (`16m`, `512k`, bytes).
    #[arg(long, default_value = "16m")]
    pub segment_size: String,
    /// Bytes kept in segments; the oldest are deleted beyond (`256m`, `1g`).
    #[arg(long, default_value = "256m")]
    pub max_size: String,
    /// More conditions (`build=1.3.0`; repeatable).
    #[arg(long = "condition", value_name = "KEY=VALUE")]
    pub conditions: Vec<String>,
    #[arg(long)]
    pub json: bool,
}

#[derive(Debug, Args)]
pub struct FileArgs {
    /// The file to follow.
    pub path: PathBuf,
    /// Format id the segments are read as; detected from the content when omitted.
    #[arg(long)]
    pub format: Option<String>,
    #[command(flatten)]
    pub spool: SpoolArgs,
}

#[derive(Debug, Args)]
pub struct JournalArgs {
    /// The journalctl program (default: `journalctl` from PATH).
    #[arg(long)]
    pub journalctl: Option<PathBuf>,
    #[command(flatten)]
    pub spool: SpoolArgs,
}

#[derive(Debug, Args)]
pub struct JobArgs {
    /// Format id the segments are read as; detected from the content when omitted.
    #[arg(long)]
    pub format: Option<String>,
    #[command(flatten)]
    pub spool: SpoolArgs,
    /// The program and its arguments, after `--` (no shell, closed stdin, no terminal).
    #[arg(last = true, required = true, value_parser = clap::value_parser!(OsString))]
    pub command: Vec<OsString>,
}

#[derive(Debug, Args)]
pub struct SshArgs {
    /// An alias of `~/.ssh/config` or `[user@]host`; ports, keys and jump hosts belong in
    /// `~/.ssh/config`.
    pub host: String,
    /// An absolute path on the host, followed from its end with `tail -F`.
    #[arg(long, required_unless_present = "journal", conflicts_with = "journal")]
    pub file: Option<String>,
    /// The host's systemd journal, read as `journald`.
    #[arg(long)]
    pub journal: bool,
    /// Only this unit of the journal.
    #[arg(long, requires = "journal")]
    pub unit: Option<String>,
    /// Format id a followed file's segments are read as; detected when omitted.
    #[arg(long, conflicts_with = "journal")]
    pub format: Option<String>,
    /// The ssh program (default: `[ssh] program` of the user configuration, otherwise `ssh`
    /// from PATH).
    #[arg(long)]
    pub ssh: Option<PathBuf>,
    /// How long a lost connection is retried (`30s`, `10m`); a file is then followed again
    /// from its end, the journal after the last entry received.
    #[arg(long, default_value = "5m")]
    pub reconnect_timeout: String,
    #[command(flatten)]
    pub spool: SpoolArgs,
}

#[derive(Debug, Args)]
pub struct NamedSourceArgs {
    /// The name of a `[[live.sources]]` entry of the user configuration.
    pub name: String,
    /// The ssh program (default: `[ssh] program` of the user configuration, otherwise `ssh`
    /// from PATH).
    #[arg(long)]
    pub ssh: Option<PathBuf>,
    /// How long a lost connection is retried (`30s`, `10m`).
    #[arg(long, default_value = "5m")]
    pub reconnect_timeout: String,
    #[command(flatten)]
    pub spool: SpoolArgs,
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
    /// How long a lost device is waited for (`30s`, `10m`).
    #[arg(long, default_value = "5m")]
    pub reconnect_timeout: String,
    #[command(flatten)]
    pub spool: SpoolArgs,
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

/// The session as JSON or as a few lines of text.
fn render(journal: &Journal, interrupted: bool, json_output: bool) -> String {
    let state = state_name(journal.state, interrupted);
    // A command's arguments, the conditions and the markers' labels may hold secrets.
    let mut redactions = Redactions::default();
    let mut journal = journal.clone();
    for arg in &mut journal.command {
        *arg = redactions.clean(arg);
    }
    // The host is also named in the end reason and in the gaps of a lost connection.
    journal.host = journal.host.as_deref().map(|h| redactions.clean(h));
    journal.end_reason = journal.end_reason.as_deref().map(|r| redactions.clean(r));
    for gap in &mut journal.gaps {
        gap.detail = redactions.clean(&gap.detail);
    }
    journal.conditions = redacted_conditions(&journal.conditions, &mut redactions);
    for marker in &mut journal.markers {
        marker.label = redactions.clean(&marker.label);
    }
    let journal = &journal;
    if json_output {
        let mut value = serde_json::to_value(journal).unwrap_or(Value::Null);
        if let Some(map) = value.as_object_mut() {
            map.insert("schema_version".into(), json!(OUTPUT_SCHEMA_VERSION));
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
        journal.target(),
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

/// Follows a source until the session ends, indexing each sealed segment meanwhile. Returns
/// the summary to print and the exit code: 0 when stopped, the command's code when it exited
/// on its own, 1 when the source was lost or the session failed.
fn run_session_follow(
    source: LiveSource,
    format: Option<String>,
    spool: &SpoolArgs,
    conditions: BTreeMap<String, String>,
    cancel: &CancelToken,
) -> Result<(String, i32)> {
    let (segment_bytes, max_bytes, duration) = spool_limits(spool)?;
    let (session, dir) = new_session_dir(&default_state_dir()?)?;
    let target = match &source {
        LiveSource::Adb { serial, .. } => serial.clone(),
        LiveSource::File { path } => path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default(),
        LiveSource::Journal { .. } => "the journal".into(),
        LiveSource::Command { program, .. } => Path::new(program)
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default(),
        // A named source's host and path come from the user configuration: redacted like
        // the status.
        LiveSource::Ssh { host, target, .. } => logscope_core::render::redact(&match target {
            RemoteTarget::File(path) => format!("{host}:{path}"),
            RemoteTarget::Journal { .. } => format!("the journal of {host}"),
        })
        .0
        .to_string(),
    };
    // The id is printed once the journal exists, so that `status` and `stop` find it; a
    // session that fails before (no source) prints nothing.
    let (started, on_start) = std::sync::mpsc::channel::<()>();
    let announced = session.clone();
    let announcer = std::thread::spawn(move || {
        if on_start.recv().is_ok() {
            eprintln!(
                "logscope: session {announced} following {target}; stop with Ctrl-C or `logscope live stop {announced}`"
            );
        }
    });
    // Incremental indexing: each sealed segment is indexed into the cache while the session
    // goes on, so that a snapshot only indexes the open segment's tail.
    let (sealed, to_index) = std::sync::mpsc::channel::<PathBuf>();
    let segment_format = format.clone();
    let indexer = std::thread::spawn(move || {
        let registry = crate::formats::format_registry();
        let cancel = CancelToken::new();
        for path in to_index {
            if let Err(e) = open_segment(&path, segment_format.clone(), &registry, &cancel) {
                let name = path.file_name().unwrap_or_default().to_string_lossy();
                eprintln!("logscope: {name} not indexed: {e}");
            }
        }
    });
    let journal = {
        let options = LiveOptions {
            source,
            dir: dir.clone(),
            session,
            segment_bytes,
            max_bytes,
            duration,
            format,
            queue_chunks: 256,
            conditions,
            sealed: Some(sealed),
            started: Some(started),
        };
        live::follow(&options, cancel)
    };
    // The senders are gone with the options: the indexer ends after the last segment.
    let _ = indexer.join();
    let _ = announcer.join();
    let journal = match journal {
        Ok(journal) => journal,
        Err(e) => {
            // Nothing was followed (a file or program that cannot be opened): no session.
            if !dir.join(live::JOURNAL_FILE).exists() {
                let _ = std::fs::remove_dir_all(&dir);
            }
            return Err(e);
        }
    };
    let code = match journal.state {
        SessionState::Stopped => 0,
        SessionState::Exited => journal.exit_code.unwrap_or(logscope_process::EXIT_WRAPPER),
        _ => 1,
    };
    Ok((render(&journal, false, spool.json), code))
}

/// Segment size, quota and duration of a session.
fn spool_limits(spool: &SpoolArgs) -> Result<(u64, u64, Option<Duration>)> {
    let segment_bytes = parse_size(&spool.segment_size)?;
    let max_bytes = parse_size(&spool.max_size)?;
    if segment_bytes < 4096 || max_bytes < 2 * segment_bytes {
        return Err(Error::InvalidQuery(
            "--segment-size must be at least 4k and --max-size at least two segments".into(),
        ));
    }
    let duration = match &spool.duration {
        Some(d) => Some(Duration::from_millis(parse_duration_ms(d)?)),
        None => None,
    };
    Ok((segment_bytes, max_bytes, duration))
}

/// Selects and probes the device, then follows it until the session ends.
pub fn run_follow(args: &FollowArgs, cancel: &CancelToken) -> Result<(String, i32)> {
    spool_limits(&args.spool)?;
    let reconnect_timeout = Duration::from_millis(parse_duration_ms(&args.reconnect_timeout)?);
    // The user's conditions are checked before the device is touched.
    parse_conditions(&args.spool.conditions)?;
    let adb_program = program(&args.adb);
    let (serial, all_buffers, items) =
        probe(&adb_program, args.serial.as_deref(), &args.spool.conditions)?;
    let conditions = parse_conditions(&items)?;
    let source = LiveSource::Adb {
        adb: adb_program,
        serial,
        all_buffers,
        reconnect_timeout,
    };
    run_session_follow(
        source,
        Some("logcat".into()),
        &args.spool,
        conditions,
        cancel,
    )
}

/// `live file`, `live journal`, `live run` and `live ssh`.
pub fn run_live_follow(action: &LiveAction, cancel: &CancelToken) -> Result<(String, i32)> {
    match action {
        LiveAction::File(args) => {
            let conditions = parse_conditions(&args.spool.conditions)?;
            let source = LiveSource::File {
                path: args.path.clone(),
            };
            run_session_follow(source, args.format.clone(), &args.spool, conditions, cancel)
        }
        LiveAction::Journal(args) => {
            let conditions = parse_conditions(&args.spool.conditions)?;
            let journalctl = args.journalctl.as_ref().map_or_else(
                || OsString::from("journalctl"),
                |p| p.clone().into_os_string(),
            );
            let source = LiveSource::Journal { journalctl };
            run_session_follow(
                source,
                Some("journald".into()),
                &args.spool,
                conditions,
                cancel,
            )
        }
        LiveAction::Run(args) => {
            let conditions = parse_conditions(&args.spool.conditions)?;
            let grace = logscope_core::config::current().capture.grace_ms;
            let source = LiveSource::Command {
                program: args.command[0].clone(),
                args: args.command[1..].to_vec(),
                grace: Duration::from_millis(grace),
            };
            run_session_follow(source, args.format.clone(), &args.spool, conditions, cancel)
        }
        LiveAction::Ssh(args) => {
            let conditions = parse_conditions(&args.spool.conditions)?;
            let target = match &args.file {
                Some(path) => RemoteTarget::File(path.clone()),
                None => RemoteTarget::Journal {
                    unit: args.unit.clone(),
                },
            };
            let remote = Remote {
                host: &args.host,
                target,
                format: args.format.clone(),
                ssh: args.ssh.as_ref(),
                reconnect_timeout: &args.reconnect_timeout,
            };
            follow_remote(remote, &args.spool, conditions, cancel)
        }
        LiveAction::Source(args) => {
            let config = logscope_core::config::current();
            let Some(named) = config.live.sources.iter().find(|s| s.name == args.name) else {
                let names: Vec<&str> = config
                    .live
                    .sources
                    .iter()
                    .map(|s| s.name.as_str())
                    .collect();
                return Err(Error::InvalidQuery(format!(
                    "no live source `{}` in the user configuration ({})",
                    args.name,
                    if names.is_empty() {
                        "none is declared: add [[live.sources]] entries".to_owned()
                    } else {
                        format!("declared: {}", names.join(", "))
                    }
                )));
            };
            let mut conditions = parse_conditions(&args.spool.conditions)?;
            conditions
                .entry("live_source".into())
                .or_insert_with(|| named.name.clone());
            let target = match &named.file {
                Some(path) => RemoteTarget::File(path.clone()),
                None => RemoteTarget::Journal {
                    unit: named.unit.clone(),
                },
            };
            let remote = Remote {
                host: &named.ssh,
                target,
                format: named.format.clone(),
                ssh: args.ssh.as_ref(),
                reconnect_timeout: &args.reconnect_timeout,
            };
            follow_remote(remote, &args.spool, conditions, cancel)
        }
        LiveAction::Session(_) => Err(Error::Internal("not a follow command".into())),
    }
}

/// What `live ssh` and `live source` follow.
struct Remote<'a> {
    host: &'a str,
    target: RemoteTarget,
    format: Option<String>,
    ssh: Option<&'a PathBuf>,
    reconnect_timeout: &'a str,
}

/// Follows a remote file or journal through ssh until the session ends.
fn follow_remote(
    remote: Remote<'_>,
    spool: &SpoolArgs,
    conditions: BTreeMap<String, String>,
    cancel: &CancelToken,
) -> Result<(String, i32)> {
    let config = logscope_core::config::current();
    // Refused before a session or a connection exists.
    live::ssh_follow_args(remote.host, &remote.target, None)?;
    let reconnect_timeout = Duration::from_millis(parse_duration_ms(remote.reconnect_timeout)?);
    let format = match remote.target {
        RemoteTarget::File(_) => remote.format,
        RemoteTarget::Journal { .. } => Some("journald".into()),
    };
    let ssh = remote
        .ssh
        .cloned()
        .or_else(|| config.ssh.program.clone())
        .map_or_else(|| OsString::from("ssh"), PathBuf::into_os_string);
    let source = LiveSource::Ssh {
        ssh,
        host: remote.host.to_owned(),
        target: remote.target,
        grace: Duration::from_millis(config.capture.grace_ms),
        reconnect_timeout,
    };
    run_session_follow(source, format, spool, conditions, cancel)
}

/// `mark`, `stop`, `status` and `purge`.
pub fn run_session(action: &SessionAction) -> Result<String> {
    let (session, json_output) = match action {
        SessionAction::Mark { session, json, .. }
        | SessionAction::Stop { session, json }
        | SessionAction::Status { session, json }
        | SessionAction::Purge { session, json } => (session, *json),
        SessionAction::Snapshot { .. } => {
            return Err(Error::Internal("not a session command".into()));
        }
    };
    let dir = session_dir(&default_state_dir()?, session)?;
    let (journal, interrupted) = live::read_journal(&dir)?;
    let running = is_running(&journal, interrupted);
    if let SessionAction::Purge { .. } = action {
        if running {
            return Err(Error::Conflict(format!(
                "session {session} is running: stop it first"
            )));
        }
        std::fs::remove_dir_all(&dir).map_err(|e| Error::io(&dir, e))?;
        return Ok(if json_output {
            json!({"schema_version": OUTPUT_SCHEMA_VERSION, "session": session, "result": "purged"})
                .to_string()
        } else {
            format!("session {session}: purged")
        });
    }
    let request = match action {
        SessionAction::Mark { label, .. } => {
            json!({"mark": label, "time_ms": logscope_process::now_unix_ms()})
        }
        SessionAction::Stop { .. } => json!({"stop": true}),
        _ => return Ok(render(&journal, interrupted, json_output)),
    };
    if !running {
        return Err(Error::Conflict(format!(
            "session {session} is {}",
            state_name(journal.state, interrupted)
        )));
    }
    live::request(&dir, &request)?;
    let what = if matches!(action, SessionAction::Stop { .. }) {
        "stop requested"
    } else {
        "marker requested"
    };
    Ok(if json_output {
        json!({"schema_version": OUTPUT_SCHEMA_VERSION, "session": session, "request": request, "result": what}).to_string()
    } else {
        format!("session {session}: {what}")
    })
}

/// The file of a frozen live segment named `live_<id>/snap-NNNN/seg-NNNNNN.log`, and the
/// format of its session; `None` for any other source.
pub fn live_source(source: &Path) -> Result<Option<(PathBuf, Option<String>)>> {
    let first = source.to_str().and_then(|t| t.split('/').next());
    if !first.is_some_and(live::is_session_id) {
        return Ok(None);
    }
    logscope_mcp::live::live_source(&default_state_dir()?, source)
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
    let dir = session_dir(&default_state_dir()?, session)?;
    let (frozen, snap_dir) = live::freeze(&dir)?;
    let format = frozen.segment_format();
    let mut redactions = Redactions::default();
    let SnapshotSummary {
        frozen,
        items,
        kept,
        missing,
        disconnections,
    } = summarise(frozen, &snap_dir, &mut redactions, |path| {
        open_segment(path, format.clone(), registry, cancel)
    })?;
    let limits = Limits::resolve(None, max_tokens);
    let state = state_name(frozen.state, frozen.interrupted);
    if json_output {
        let mut e = Map::new();
        e.insert("schema_version".into(), json!(OUTPUT_SCHEMA_VERSION));
        e.insert("kind".into(), json!("adb_snapshot"));
        e.insert("session".into(), json!(frozen.session));
        e.insert("snapshot".into(), json!(frozen.name));
        e.insert("state".into(), json!(state));
        e.insert("serial".into(), json!(frozen.serial));
        e.insert(
            "conditions".into(),
            json!(redacted_conditions(&frozen.conditions, &mut redactions)),
        );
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
