//! Live collection (M12, spec section 13.4) into a segmented, rotating spool, until a stop
//! request, a duration, a cancellation or the loss of the source. Five sources:
//!
//! - **ADB:** `adb -s SERIAL logcat -v threadtime [-b all]`, reconnected when the device
//!   comes back.
//! - **A followed file:** read from its end as it grows. When it is replaced (rotated by
//!   rename), the old file is read to its end before the new one is read from its start;
//!   when it is truncated in place, a `truncated` gap is recorded.
//! - **The local journal:** `journalctl --follow --output=json --since=now --quiet`.
//! - **A command run as a job** (`logscope live run`): started like `logscope run`, in its own
//!   process group or Job Object, its stdout and stderr merged line by line; a stop reaches
//!   its descendants, and those still alive when it ends are terminated.
//! - **A remote file or journal over SSH** (`logscope live ssh`, ADR-0055): the system `ssh`
//!   with fixed options runs a fixed `sh` script on the host, `tail -F` or `journalctl`
//!   under a watchdog that ends it when the session closes `ssh`'s stdin.
//!
//! - **Segments:** `seg-000001.log`, ... in the session directory. A segment is sealed once it
//!   holds `segment_bytes`, always at a line end.
//! - **Quota:** beyond `max_bytes` kept, the oldest sealed segments are deleted; each one is
//!   recorded as a `rotated` gap with its byte range.
//! - **Backpressure:** the pipe reader never waits for the disk. It hands what it reads to
//!   the writer through a queue bounded in bytes, where small reads are gathered into chunks
//!   of up to `CHUNK_SIZE` bytes; a read that does not fit is dropped. The count of dropped
//!   bytes travels with the next chunk, so the writer records a `backpressure` gap at the
//!   place of the loss and resumes at the next line.
//! - **Reconnection:** when `logcat` ends (device unplugged, rebooted, adb server restarted),
//!   a `disconnected` gap is opened and the device list is polled until the device is back in
//!   the `device` state. The new `logcat` replays the device's buffer first: lines up to the
//!   last time already captured are skipped, so the spool holds each line once.
//! - **Requests:** another process appends JSON lines to `requests.jsonl`: `{"mark": label}`
//!   records a marker at the current position, `{"stop": true}` ends the session.
//! - **Journal:** `session.json` (replaced atomically, at least every second) holds the state,
//!   segments, gaps and markers. `stderr.log` keeps the first MiB of `logcat`'s stderr.
//!
//! The only commands are the fixed `logcat` and `journalctl` above, `adb devices -l` to
//! reconnect, the fixed `ssh` command with checked arguments, and a job's own command as the
//! user gave it: no `logcat -c`, no local shell.

use std::collections::{BTreeMap, VecDeque};
use std::ffi::{OsStr, OsString};
use std::fs::File;
use std::io::{ErrorKind, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::time::{Duration, Instant};

use logscope_model::{CancelToken, Error, Result};
use serde::{Deserialize, Serialize};

use crate::{CHUNK_SIZE, now_unix_ms};

pub const JOURNAL_FILE: &str = "session.json";
pub const REQUESTS_FILE: &str = "requests.jsonl";
pub const STDERR_FILE: &str = "stderr.log";
/// Journal schema version.
pub const JOURNAL_SCHEMA_VERSION: u32 = 1;
/// A running session whose journal is older than this is reported as interrupted.
pub const STALE_AFTER_MS: i64 = 5_000;
const STDERR_MAX: u64 = 1024 * 1024;
/// A line longer than this is written without waiting for its end.
const MAX_LINE: usize = 64 * 1024;
/// Lines kept at the last captured time, to recognise them in a replayed buffer.
const MAX_LAST_LINES: usize = 1024;
/// Connections in a row that end without output before the session fails.
const MAX_EMPTY_CONNECTIONS: u32 = 3;
const TICK: Duration = Duration::from_millis(100);
const POLL_DEVICE: Duration = Duration::from_secs(1);
/// Bytes of a followed file's start that tell it from its replacement.
const HEAD_BYTES: usize = 256;
/// Chunks read from a followed file between two looks at the requests.
const FILE_CHUNKS_PER_TICK: usize = 16;
/// Time given to descendants that keep a command's output open after it exited, at least.
const MIN_DESCENDANT_WAIT: Duration = Duration::from_millis(500);
/// An `ssh` that ran this long, or delivered output, was connected: past `ConnectTimeout`
/// (10 s), which covers the connection and the key exchange.
const CONNECTED_AFTER: Duration = Duration::from_secs(15);
/// Pauses between attempts to reconnect `ssh`: doubled from the first, up to the last.
const FIRST_RETRY_DELAY: Duration = Duration::from_secs(1);
const MAX_RETRY_DELAY: Duration = Duration::from_secs(15);

/// `live_` and 16 random hex characters.
pub fn new_session_id() -> Result<String> {
    let mut bytes = [0u8; 8];
    getrandom::fill(&mut bytes)
        .map_err(|e| Error::Internal(format!("OS randomness unavailable: {e}")))?;
    Ok(format!(
        "live_{}",
        bytes.iter().map(|b| format!("{b:02x}")).collect::<String>()
    ))
}

/// Whether `id` is a session identifier (and so a safe directory name).
pub fn is_session_id(id: &str) -> bool {
    id.strip_prefix("live_")
        .is_some_and(|h| h.len() == 16 && h.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')))
}

/// What a session follows.
#[derive(Debug, Clone)]
pub enum LiveSource {
    Adb {
        adb: OsString,
        serial: String,
        all_buffers: bool,
        /// How long a lost device is waited for.
        reconnect_timeout: Duration,
    },
    /// A regular file, read from its end.
    File { path: PathBuf },
    /// The local journal through `journalctl`.
    Journal { journalctl: OsString },
    /// A command started for the session (`logscope live run`), with its stdout and stderr
    /// merged line by line. A stop gives it `grace` between SIGTERM and SIGKILL (Unix).
    Command {
        program: OsString,
        args: Vec<OsString>,
        grace: Duration,
    },
    /// A remote file or journal through the system `ssh` (ADR-0055). A stop closes `ssh`'s
    /// stdin, which ends the remote command, and gives `ssh` `grace` to exit. A lost
    /// connection is retried for `reconnect_timeout`.
    Ssh {
        ssh: OsString,
        host: String,
        target: RemoteTarget,
        grace: Duration,
        reconnect_timeout: Duration,
    },
}

/// What an SSH session follows on the host.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RemoteTarget {
    /// An absolute path, followed from its end with `tail -F`.
    File(String),
    /// The journal, or one unit of it, with `journalctl`.
    Journal { unit: Option<String> },
}

#[derive(Debug, Clone)]
pub struct LiveOptions {
    pub source: LiveSource,
    /// Session directory, created (private) by the caller.
    pub dir: PathBuf,
    pub session: String,
    pub segment_bytes: u64,
    /// Bytes kept in segments; at least two segments.
    pub max_bytes: u64,
    pub duration: Option<Duration>,
    /// Format the segments are read as (`None`: detected).
    pub format: Option<String>,
    /// Chunks of 64 KiB the queue between the reader and the writer holds, in bytes.
    pub queue_chunks: usize,
    pub conditions: BTreeMap<String, String>,
    /// Receives the path of each segment once sealed (incremental indexing).
    pub sealed: Option<Sender<PathBuf>>,
    /// Signalled once the journal exists, when `status` and `stop` can find the session.
    pub started: Option<Sender<()>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionState {
    Running,
    Reconnecting,
    Stopped,
    DeviceLost,
    Failed,
    /// The command of the session ended on its own.
    Exited,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Segment {
    pub file: String,
    /// Position of its first byte in the session's stream.
    pub start: u64,
    pub bytes: u64,
    pub first_received_ms: i64,
    pub last_received_ms: i64,
    pub sealed: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GapKind {
    /// Segments deleted by the quota: `offset..offset + bytes` of the stream.
    Rotated,
    /// Bytes dropped because the writer was behind.
    Backpressure,
    /// `logcat` ended; lines logged meanwhile come back only if the buffer still holds them.
    Disconnected,
    /// The followed file was truncated in place: lines written after the last read and
    /// before the truncation may be missing (their size is unknown).
    Truncated,
}

/// The kind of source a session follows.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SourceKind {
    #[default]
    Adb,
    File,
    Journal,
    Command,
    Ssh,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Gap {
    pub kind: GapKind,
    /// Stream position of the gap.
    pub offset: u64,
    /// Bytes known to be missing (0 when unknown).
    pub bytes: u64,
    /// When it happened; for `rotated`, the receive time of the deleted segment's first byte.
    pub at_ms: i64,
    /// End of the gap: the reconnection, or the receive time of the deleted segment's last
    /// byte.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub until_ms: Option<i64>,
    pub detail: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Marker {
    pub label: String,
    /// Stream position when the collector saw the request: lines still queued then come
    /// after it.
    pub offset: u64,
    pub requested_ms: i64,
    pub recorded_ms: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Journal {
    pub schema_version: u32,
    pub session: String,
    #[serde(default)]
    pub source: SourceKind,
    /// The device's serial (ADB sessions only).
    #[serde(default)]
    pub serial: String,
    /// The followed file's name, or the command's program name, without its directory.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file: Option<String>,
    /// The host as the user named it (SSH sessions only).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host: Option<String>,
    /// The followed command (`adb ...`, `journalctl ...`, the session's command); empty for a
    /// file.
    pub command: Vec<String>,
    /// The session's command ended with this code (`128 + N` for signal N on Unix), on its
    /// own or once stopped: a job's command, or `ssh` (the remote command's code, 255 for a
    /// connection error).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exit_code: Option<i32>,
    /// Format the segments are read as: `logcat` for ADB, `journald` for the journal, the
    /// user's choice or none (detected) for a file.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub format: Option<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub conditions: BTreeMap<String, String>,
    pub state: SessionState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub end_reason: Option<String>,
    pub collector_pid: u32,
    pub started_at_ms: i64,
    pub updated_at_ms: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub finished_at_ms: Option<i64>,
    pub segment_bytes: u64,
    pub max_bytes: u64,
    /// Bytes read from `logcat` (dropped ones included).
    pub received: u64,
    /// Bytes written to the stream (rotated ones included): the next position.
    pub written: u64,
    /// Replayed lines skipped after reconnections, as already captured.
    pub replay_skipped_lines: u64,
    /// Commands started, or files opened (the first and each replacement).
    pub connections: u32,
    pub stderr_bytes: u64,
    pub segments: Vec<Segment>,
    pub gaps: Vec<Gap>,
    pub markers: Vec<Marker>,
}

impl Journal {
    /// What the session follows, for people: the serial, the file or program name,
    /// `journal`, or `host:file` and `host:journal`.
    pub fn target(&self) -> String {
        match self.source {
            SourceKind::Adb => self.serial.clone(),
            SourceKind::File | SourceKind::Command => self.file.clone().unwrap_or_default(),
            SourceKind::Journal => "journal".into(),
            SourceKind::Ssh => format!(
                "{}:{}",
                self.host.as_deref().unwrap_or_default(),
                self.file.as_deref().unwrap_or("journal")
            ),
        }
    }

    pub fn kept_bytes(&self) -> u64 {
        self.segments.iter().map(|s| s.bytes).sum()
    }
}

/// Reads a session's journal; a `running` or `reconnecting` journal that is no longer
/// updated is returned with `interrupted` set.
pub fn read_journal(dir: &Path) -> Result<(Journal, bool)> {
    let path = dir.join(JOURNAL_FILE);
    let text = std::fs::read_to_string(&path).map_err(|e| Error::io(&path, e))?;
    let journal: Journal = serde_json::from_str(&text)
        .map_err(|e| Error::Internal(format!("{}: {e}", path.display())))?;
    // Segment names are joined to the session directory (status, snapshots): a journal that
    // names anything else, such as `../x` or an absolute path, is refused.
    if let Some(s) = journal.segments.iter().find(|s| !is_segment_name(&s.file)) {
        return Err(Error::Internal(format!(
            "{}: segment name `{}` refused",
            path.display(),
            s.file
        )));
    }
    let live = matches!(
        journal.state,
        SessionState::Running | SessionState::Reconnecting
    );
    let interrupted = live && now_unix_ms() - journal.updated_at_ms > STALE_AFTER_MS;
    Ok((journal, interrupted))
}

/// `seg-` and at least 6 digits, then `.log`, as the collector names segments.
fn is_segment_name(name: &str) -> bool {
    name.strip_prefix("seg-")
        .and_then(|n| n.strip_suffix(".log"))
        .is_some_and(|n| n.len() >= 6 && n.bytes().all(|b| b.is_ascii_digit()))
}

/// Appends a request to a running session.
pub fn request(dir: &Path, request: &serde_json::Value) -> Result<()> {
    let path = dir.join(REQUESTS_FILE);
    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
        .map_err(|e| Error::io(&path, e))?;
    let mut line = request.to_string();
    line.push('\n');
    file.write_all(line.as_bytes())
        .map_err(|e| Error::io(&path, e))
}

/// `-s <serial> logcat -v threadtime [-b all]`: follows the device's buffers.
pub fn logcat_follow_args(serial: &str, all_buffers: bool) -> Vec<OsString> {
    let mut args: Vec<&str> = vec!["-s", serial, "logcat", "-v", "threadtime"];
    if all_buffers {
        args.extend(["-b", "all"]);
    }
    args.into_iter().map(OsString::from).collect()
}

/// `--follow --output=json --since=now --quiet`: the journal's entries from now on, one JSON
/// object per line, without informational messages.
pub fn journal_follow_args() -> Vec<OsString> {
    ["--follow", "--output=json", "--since=now", "--quiet"]
        .into_iter()
        .map(OsString::from)
        .collect()
}

/// The options LogScope gives `ssh` (ADR-0055): no terminal, no prompt, a lost connection
/// noticed within about 45 s. Host key checking is left as the user configured it.
pub const SSH_OPTIONS: [&str; 9] = [
    "-T",
    "-o",
    "BatchMode=yes",
    "-o",
    "ConnectTimeout=10",
    "-o",
    "ServerAliveInterval=15",
    "-o",
    "ServerAliveCountMax=3",
];

/// The remote script around the followed command: a watchdog kills the command when the
/// session's stdin ends, and the script exits with the command's code.
pub const REMOTE_SCRIPT_HEAD: &str = "sh -c 'exec 3<&0; ";
pub const REMOTE_SCRIPT_TAIL: &str = " & p=$!; { cat <&3 >/dev/null 2>&1; kill $p 2>/dev/null; } 2>/dev/null & w=$!; exec 3<&-; wait $p; s=$?; kill $w 2>/dev/null; exit $s'";

/// Whether `text` is not empty and made of ASCII letters, digits and `extra`.
fn plain(text: &str, extra: &str) -> bool {
    !text.is_empty()
        && text
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || extra.contains(c))
}

/// The remote command of the clock probe: the time, then, once a line is read, the time again
/// and the UTC offset. `%N` (nanoseconds) is not in every `date`: without it, the time is read
/// to the second.
pub const CLOCK_PROBE_SCRIPT: &str = "sh -c 'date -u +%s.%N; read x; date -u +%s.%N; date +%z'";
/// The longest a clock probe may take, connection included.
const CLOCK_PROBE_TIMEOUT: Duration = Duration::from_secs(20);

/// The `ssh` arguments of the clock probe on `host` (checked as for the follow).
pub fn ssh_clock_args(host: &str) -> Result<Vec<OsString>> {
    let mut args = ssh_follow_args(host, &RemoteTarget::Journal { unit: None }, None)?;
    args.pop();
    args.push(CLOCK_PROBE_SCRIPT.into());
    Ok(args)
}

/// A `date -u +%s.%N` line in nanoseconds, and its resolution: 1 ns, or 1 s when `%N` was not
/// replaced by digits.
fn parse_remote_time(line: &str) -> Option<(i128, i128)> {
    let line = line.trim();
    let (secs, frac) = line.split_once('.').unwrap_or((line, ""));
    if secs.is_empty() || !secs.bytes().all(|b| b.is_ascii_digit()) || secs.len() > 12 {
        return None;
    }
    let secs: i128 = secs.parse().ok()?;
    if frac.len() == 9 && frac.bytes().all(|b| b.is_ascii_digit()) {
        return Some((secs * 1_000_000_000 + frac.parse::<i128>().ok()?, 1));
    }
    // `%N` not replaced: the time is somewhere in this second.
    matches!(frac, "" | "N" | "%N").then_some((secs * 1_000_000_000 + 500_000_000, 1_000_000_000))
}

/// A `date +%z` line (`+0100`, `-0530`) in seconds.
fn parse_utc_offset(line: &str) -> Option<i32> {
    let line = line.trim();
    let (sign, digits) = match line.as_bytes().first()? {
        b'+' => (1, &line[1..]),
        b'-' => (-1, &line[1..]),
        _ => return None,
    };
    if digits.len() != 4 || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let hours: i32 = digits[..2].parse().ok()?;
    let minutes: i32 = digits[2..].parse().ok()?;
    (hours < 24 && minutes < 60).then_some(sign * (hours * 3600 + minutes * 60))
}

fn local_ns() -> i128 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos() as i128)
}

/// The host's clock against this machine's, measured like one NTP exchange: the host's time
/// `r` is read between this machine's `t2` (a line sent) and `t3` (the answer received), so
/// the offset is `r - (t2 + t3) / 2` within half the round trip (plus the resolution of the
/// host's `date`). Returns the offset and its uncertainty in nanoseconds, and the host's UTC
/// offset in seconds.
fn probe_clock(
    program: &OsStr,
    host: &str,
) -> std::result::Result<(i128, i128, Option<i32>), String> {
    let args = ssh_clock_args(host).map_err(|e| e.to_string())?;
    let mut child = Command::new(program)
        .args(&args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| format!("ssh: {e}"))?;
    let (Some(mut stdin), Some(stdout)) = (child.stdin.take(), child.stdout.take()) else {
        let _ = child.kill();
        let _ = child.wait();
        return Err("ssh pipes missing".into());
    };
    let (tx, rx) = std::sync::mpsc::channel::<(String, i128)>();
    std::thread::spawn(move || {
        use std::io::BufRead;
        for line in std::io::BufReader::new(stdout).lines() {
            let Ok(line) = line else { break };
            if tx.send((line, local_ns())).is_err() {
                break;
            }
        }
    });
    let deadline = Instant::now() + CLOCK_PROBE_TIMEOUT;
    let next = || {
        rx.recv_timeout(deadline.saturating_duration_since(Instant::now()))
            .map_err(|_| "no answer from the host's date".to_owned())
    };
    let result = (|| {
        let (first, _) = next()?;
        parse_remote_time(&first).ok_or_else(|| format!("unexpected date output `{first}`"))?;
        let t2 = local_ns();
        stdin
            .write_all(b"\n")
            .and_then(|()| stdin.flush())
            .map_err(|e| format!("ssh: {e}"))?;
        let (second, t3) = next()?;
        let (r, resolution) = parse_remote_time(&second)
            .ok_or_else(|| format!("unexpected date output `{second}`"))?;
        let zone = next().ok().and_then(|(line, _)| parse_utc_offset(&line));
        let offset = r - (t2 + t3) / 2;
        let uncertainty = (t3 - t2) / 2 + resolution / 2;
        Ok((offset, uncertainty.max(1_000_000), zone))
    })();
    drop(stdin);
    if wait_up_to(&mut child, Duration::from_secs(2)).is_none() {
        let _ = child.kill();
        let _ = child.wait();
    }
    result
}

/// Whether a journal cursor can be passed to the remote shell. The cursor's format is
/// private to systemd: one with other characters is never sent.
fn usable_cursor(cursor: &str) -> bool {
    plain(cursor, "=;")
}

/// The `ssh` arguments that follow `target` on `host`, after checking every remote argument:
/// one outside its character set is refused, never escaped. The journal starts now, or after
/// `cursor` when it reconnects.
pub fn ssh_follow_args(
    host: &str,
    target: &RemoteTarget,
    cursor: Option<&str>,
) -> Result<Vec<OsString>> {
    let refuse = |what: &str, value: &str, rule: &str| {
        Err(Error::InvalidQuery(format!(
            "{what} `{value}` refused: {rule} (ADR-0055)"
        )))
    };
    if !plain(host, "._-@:") || host.starts_with('-') {
        return refuse(
            "host",
            host,
            "use an alias of ~/.ssh/config or [user@]host, made of letters, digits and . _ - @ :",
        );
    }
    let command = match target {
        RemoteTarget::File(path) => {
            if !path.starts_with('/') || !plain(path, " /._-+,=@%:") {
                return refuse(
                    "remote path",
                    path,
                    "it must be absolute and made of letters, digits, spaces and / . _ - + , = @ % :",
                );
            }
            format!("tail -F -n 0 -- \"{path}\"")
        }
        RemoteTarget::Journal { unit } => {
            let start = match cursor {
                None => "--since=now".to_owned(),
                Some(c) if usable_cursor(c) => format!("--after-cursor=\"{c}\""),
                Some(c) => {
                    return refuse("cursor", c, "it must be made of letters, digits and = ;");
                }
            };
            let mut command = format!("journalctl --follow --output=json {start} --quiet");
            if let Some(unit) = unit {
                if !plain(unit, "@._-:") || unit.starts_with('-') {
                    return refuse(
                        "unit",
                        unit,
                        "it must be made of letters, digits and @ . _ - :",
                    );
                }
                command.push_str(&format!(" --unit=\"{unit}\""));
            }
            command
        }
    };
    let mut args: Vec<OsString> = SSH_OPTIONS.iter().map(OsString::from).collect();
    args.push(host.into());
    args.push(format!("{REMOTE_SCRIPT_HEAD}{command}{REMOTE_SCRIPT_TAIL}").into());
    Ok(args)
}

/// `MM-DD hh:mm:ss.mmm` at the start of a threadtime line.
fn line_time(line: &[u8]) -> Option<&[u8]> {
    let t = line.get(..18)?;
    let digits = [0, 1, 3, 4, 6, 7, 9, 10, 12, 13, 15, 16, 17];
    let ok = digits.iter().all(|&i| t[i].is_ascii_digit())
        && t[2] == b'-'
        && t[5] == b' '
        && t[8] == b':'
        && t[11] == b':'
        && t[14] == b'.';
    ok.then_some(t)
}

/// Lines of a replayed buffer still to recognise.
struct Replay {
    time: Vec<u8>,
    lines: Vec<Vec<u8>>,
}

/// The stream written into segments, with the line state across chunks.
struct Spool {
    dir: PathBuf,
    file: Option<File>,
    carry: Vec<u8>,
    /// Bytes to drop until the next line end (after a gap inside a line).
    resync: bool,
    last_time: Option<Vec<u8>>,
    last_lines: Vec<Vec<u8>>,
    replay: Option<Replay>,
    sealed: Option<Sender<PathBuf>>,
    /// Keep the `__CURSOR` of the last journal entry taken (remote journals).
    track_cursor: bool,
    cursor: Option<String>,
}

/// The `__CURSOR` of a `journalctl --output=json` line.
fn journal_cursor(line: &[u8]) -> Option<String> {
    #[derive(Deserialize)]
    struct Entry {
        #[serde(rename = "__CURSOR")]
        cursor: Option<String>,
    }
    if !line.windows(10).any(|w| w == b"\"__CURSOR\"") {
        return None;
    }
    serde_json::from_slice::<Entry>(line).ok()?.cursor
}

impl Spool {
    /// Takes the complete lines of `chunk` (and of the carried partial line).
    fn push(&mut self, journal: &mut Journal, chunk: &[u8], now: i64) -> Result<()> {
        let mut chunk = chunk;
        if self.resync {
            match chunk.iter().position(|&b| b == b'\n') {
                Some(i) => {
                    if let Some(gap) = journal.gaps.last_mut() {
                        gap.bytes += i as u64 + 1;
                    }
                    chunk = &chunk[i + 1..];
                    self.resync = false;
                }
                None => {
                    if let Some(gap) = journal.gaps.last_mut() {
                        gap.bytes += chunk.len() as u64;
                    }
                    return Ok(());
                }
            }
        }
        self.carry.extend_from_slice(chunk);
        let end = match self.carry.iter().rposition(|&b| b == b'\n') {
            Some(i) => i + 1,
            None if self.carry.len() > MAX_LINE => self.carry.len(),
            None => return Ok(()),
        };
        let block: Vec<u8> = self.carry.drain(..end).collect();
        let kept = self.filter(journal, &block);
        self.write(journal, &kept, now)
    }

    /// Drops the lines of a replayed buffer that were already captured; remembers the lines
    /// at the last time.
    fn filter(&mut self, journal: &mut Journal, block: &[u8]) -> Vec<u8> {
        let mut out = Vec::with_capacity(block.len());
        for line in block.split_inclusive(|&b| b == b'\n') {
            let time = line_time(line);
            if let Some(replay) = &mut self.replay {
                let keep = match time {
                    None => false,
                    Some(t) if t < replay.time.as_slice() => false,
                    Some(t) if t == replay.time.as_slice() => {
                        match replay.lines.iter().position(|l| l == line) {
                            Some(i) => {
                                replay.lines.swap_remove(i);
                                false
                            }
                            None => true,
                        }
                    }
                    Some(_) => {
                        self.replay = None;
                        true
                    }
                };
                if !keep {
                    journal.replay_skipped_lines += 1;
                    continue;
                }
            }
            if let Some(t) = time {
                if self.last_time.as_deref() != Some(t) {
                    self.last_time = Some(t.to_vec());
                    self.last_lines.clear();
                }
                if self.last_lines.len() < MAX_LAST_LINES {
                    self.last_lines.push(line.to_vec());
                }
            }
            if self.track_cursor
                && let Some(cursor) = journal_cursor(line)
            {
                self.cursor = Some(cursor);
            }
            out.extend_from_slice(line);
        }
        out
    }

    /// Appends whole lines to the open segment, sealing and rotating segments as needed.
    fn write(&mut self, journal: &mut Journal, bytes: &[u8], now: i64) -> Result<()> {
        if bytes.is_empty() {
            return Ok(());
        }
        if journal
            .segments
            .last()
            .is_some_and(|s| !s.sealed && s.bytes >= journal.segment_bytes)
        {
            self.seal(journal)?;
        }
        if self.file.is_none() {
            let number = journal
                .segments
                .last()
                .and_then(|s| s.file.strip_prefix("seg-"))
                .and_then(|s| s.strip_suffix(".log"))
                .and_then(|n| n.parse::<u32>().ok())
                .map_or(1, |n| n + 1);
            let name = format!("seg-{number:06}.log");
            let path = self.dir.join(&name);
            let file = std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&path)
                .map_err(|e| Error::io(&path, e))?;
            self.file = Some(file);
            journal.segments.push(Segment {
                file: name,
                start: journal.written,
                bytes: 0,
                first_received_ms: now,
                last_received_ms: now,
                sealed: false,
            });
        }
        if let (Some(file), Some(segment)) = (&mut self.file, journal.segments.last_mut()) {
            file.write_all(bytes)
                .map_err(|e| Error::io(self.dir.join(&segment.file), e))?;
            segment.bytes += bytes.len() as u64;
            segment.last_received_ms = now;
        }
        journal.written += bytes.len() as u64;
        // The quota: the oldest sealed segments go first, never the open one.
        while journal.kept_bytes() > journal.max_bytes
            && journal.segments.first().is_some_and(|s| s.sealed)
        {
            let old = journal.segments.remove(0);
            let _ = std::fs::remove_file(self.dir.join(&old.file));
            journal.gaps.push(Gap {
                kind: GapKind::Rotated,
                offset: old.start,
                bytes: old.bytes,
                at_ms: old.first_received_ms,
                until_ms: Some(old.last_received_ms),
                detail: format!(
                    "{} deleted by the quota of {} bytes",
                    old.file, journal.max_bytes
                ),
            });
        }
        Ok(())
    }

    fn seal(&mut self, journal: &mut Journal) -> Result<()> {
        if let Some(file) = self.file.take()
            && let Some(segment) = journal.segments.last_mut()
        {
            file.sync_all()
                .map_err(|e| Error::io(self.dir.join(&segment.file), e))?;
            segment.sealed = true;
            if let Some(tx) = &self.sealed {
                let _ = tx.send(self.dir.join(&segment.file));
            }
        }
        Ok(())
    }

    /// Ends the carried partial line, at the end of a followed file that was replaced: the
    /// next file's first line must not be glued to it.
    fn end_line(&mut self, journal: &mut Journal, now: i64) -> Result<()> {
        if self.carry.is_empty() {
            return Ok(());
        }
        let mut line = std::mem::take(&mut self.carry);
        line.push(b'\n');
        let kept = self.filter(journal, &line);
        self.write(journal, &kept, now)
    }

    /// Opens a gap inside the current line: its carried part is lost, and so are the bytes
    /// up to the next line end.
    fn break_line(&mut self, journal: &mut Journal, gap: Gap, resync: bool) {
        let mut gap = gap;
        gap.bytes += self.carry.len() as u64;
        self.carry.clear();
        self.resync = resync;
        journal.gaps.push(gap);
    }
}

enum Message {
    /// Bytes read, after `lost` bytes the queue could not take.
    Chunk { lost: u64, bytes: Vec<u8> },
    /// The end of the pipe, after `lost` bytes the queue could not take.
    End { lost: u64 },
}

/// The queue between the pipe reader and the writer, bounded in bytes.
struct Queue {
    state: Mutex<Queued>,
    ready: Condvar,
    cap: usize,
}

#[derive(Default)]
struct Queued {
    messages: VecDeque<Message>,
    bytes: usize,
    /// Bytes dropped since the last chunk queued.
    lost: u64,
    /// Streams still open: the end is queued after the last one.
    open: usize,
}

impl Queue {
    fn new(cap: usize, streams: usize) -> Self {
        Queue {
            state: Mutex::new(Queued {
                open: streams,
                ..Queued::default()
            }),
            ready: Condvar::new(),
            cap,
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Queued> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Queues bytes read, gathered into the last chunk while it holds less than
    /// `CHUNK_SIZE`; drops and counts them when the queue is full.
    fn put(&self, bytes: &[u8]) {
        let mut q = self.lock();
        if q.bytes + bytes.len() > self.cap {
            q.lost += bytes.len() as u64;
            return;
        }
        q.bytes += bytes.len();
        let lost = std::mem::take(&mut q.lost);
        match q.messages.back_mut() {
            Some(Message::Chunk { bytes: last, .. })
                if lost == 0 && last.len() + bytes.len() <= CHUNK_SIZE =>
            {
                last.extend_from_slice(bytes);
            }
            _ => q.messages.push_back(Message::Chunk {
                lost,
                bytes: bytes.to_vec(),
            }),
        }
        self.ready.notify_one();
    }

    /// Ends one stream; the last one queues the end.
    fn end(&self) {
        let mut q = self.lock();
        q.open = q.open.saturating_sub(1);
        if q.open > 0 {
            return;
        }
        let lost = std::mem::take(&mut q.lost);
        q.messages.push_back(Message::End { lost });
        self.ready.notify_one();
    }

    /// The next message, waiting at most `timeout` for one.
    fn take(&self, timeout: Duration) -> Option<Message> {
        let (mut q, _) = self
            .ready
            .wait_timeout_while(self.lock(), timeout, |q| q.messages.is_empty())
            .unwrap_or_else(PoisonError::into_inner);
        let message = q.messages.pop_front()?;
        if let Message::Chunk { bytes, .. } = &message {
            q.bytes -= bytes.len();
        }
        Some(message)
    }
}

/// Reads the pipe into the queue, then ends its stream. With `lines` (another stream shares
/// the queue), only whole lines are queued: the rest waits for the next read, up to
/// `MAX_LINE`, and a last line without its end gets one.
fn pump(mut pipe: impl Read, queue: &Queue, lines: bool) {
    let mut buffer = vec![0u8; CHUNK_SIZE];
    let mut carry = Vec::new();
    loop {
        let n = match pipe.read(&mut buffer) {
            Ok(0) => break,
            Ok(n) => n,
            Err(e) if e.kind() == ErrorKind::Interrupted => continue,
            Err(_) => break,
        };
        if !lines {
            queue.put(&buffer[..n]);
            continue;
        }
        carry.extend_from_slice(&buffer[..n]);
        let cut = if carry.len() > MAX_LINE {
            carry.len()
        } else {
            carry.iter().rposition(|&b| b == b'\n').map_or(0, |i| i + 1)
        };
        if cut > 0 {
            queue.put(&carry[..cut]);
            carry.drain(..cut);
        }
    }
    if !carry.is_empty() {
        carry.push(b'\n');
        queue.put(&carry);
    }
    queue.end();
}

/// Copies stderr into `stderr.log`, up to its cap; the rest is read and counted.
fn keep_stderr(mut pipe: impl Read, path: PathBuf, total: Arc<AtomicU64>) {
    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .ok();
    let mut buffer = vec![0u8; 8 * 1024];
    while let Ok(n) = pipe.read(&mut buffer) {
        if n == 0 {
            break;
        }
        let before = total.fetch_add(n as u64, Ordering::SeqCst);
        let room = STDERR_MAX.saturating_sub(before).min(n as u64) as usize;
        if room > 0
            && let Some(f) = &mut file
        {
            let _ = f.write_all(&buffer[..room]);
        }
    }
}

struct Connection {
    child: Child,
    queue: Arc<Queue>,
    received: u64,
    /// The command's process tree, and the time given to it to stop (command sessions).
    tree: Option<(crate::Tree, Duration)>,
    status: Option<ExitStatus>,
    /// Descendants kept the output open after the command exited, and were terminated.
    descendants_terminated: bool,
    /// The stdin a stop closes, and the time then given to the program to exit (SSH).
    stdin: Option<(ChildStdin, Duration)>,
}

impl Drop for Connection {
    /// A session that ends on an error (a segment that cannot be written) still stops what it
    /// started: the command's tree, or `adb` and `ssh`, which would otherwise outlive it.
    fn drop(&mut self) {
        self.stop_now();
    }
}

impl Connection {
    /// Stops the program unless it was already waited for.
    fn stop_now(&mut self) {
        if self.status.is_some() {
            return;
        }
        match &self.tree {
            Some((tree, _)) => {
                self.status = crate::terminate(&mut self.child, Duration::ZERO, tree);
            }
            None => {
                // SSH: closing stdin ends the remote command, then `ssh` itself.
                if let Some((stdin, grace)) = self.stdin.take() {
                    drop(stdin);
                    self.status = wait_up_to(&mut self.child, grace);
                }
                if self.status.is_none() {
                    let _ = self.child.kill();
                    self.status = self.child.wait().ok();
                }
            }
        }
    }
}

/// Waits at most `grace` for the child to exit.
fn wait_up_to(child: &mut Child, grace: Duration) -> Option<ExitStatus> {
    let deadline = Instant::now() + grace;
    loop {
        if let Ok(Some(status)) = child.try_wait() {
            return Some(status);
        }
        if Instant::now() >= deadline {
            return None;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// Starts the followed command; `missing` says what to do when the program is not found.
/// With `stop_by_stdin`, its stdin is a pipe that a stop closes before waiting that long.
fn connect(
    options: &LiveOptions,
    program: &OsStr,
    args: &[OsString],
    missing: &str,
    stderr: &Arc<AtomicU64>,
    stop_by_stdin: Option<Duration>,
) -> Result<Connection> {
    let shown = program.to_string_lossy().into_owned();
    let mut child = Command::new(program)
        .args(args)
        .stdin(if stop_by_stdin.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| match e.kind() {
            ErrorKind::NotFound => Error::NotFound(format!("`{shown}` not found: {missing}")),
            _ => Error::io(&shown, e),
        })?;
    let (Some(out), Some(err)) = (child.stdout.take(), child.stderr.take()) else {
        let _ = child.kill();
        return Err(Error::Internal("child pipes missing".into()));
    };
    let queue = Arc::new(Queue::new(options.queue_chunks.max(1) * CHUNK_SIZE, 1));
    let reader = queue.clone();
    std::thread::spawn(move || pump(out, &reader, false));
    let path = options.dir.join(STDERR_FILE);
    let total = stderr.clone();
    std::thread::spawn(move || keep_stderr(err, path, total));
    let stdin = stop_by_stdin.and_then(|grace| child.stdin.take().map(|s| (s, grace)));
    Ok(Connection {
        child,
        queue,
        received: 0,
        tree: None,
        status: None,
        descendants_terminated: false,
        stdin,
    })
}

/// Starts the session's command in its own process group (Unix) or Job Object (Windows),
/// like `logscope run`, so that a stop reaches its descendants. Its stdout and stderr share
/// the queue, line by line: a command's logs are often on stderr.
fn connect_command(
    options: &LiveOptions,
    program: &OsStr,
    args: &[OsString],
    grace: Duration,
) -> Result<Connection> {
    // The job exists before the launch: the command never runs outside it.
    #[cfg(windows)]
    let tree = crate::Tree::new().map_err(|e| Error::Internal(format!("job object: {e}")))?;
    let mut command = Command::new(program);
    command
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        command.process_group(0);
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(crate::windows::CREATE_SUSPENDED);
    }
    let shown = program.to_string_lossy().into_owned();
    let mut child = command.spawn().map_err(|e| match e.kind() {
        ErrorKind::NotFound => Error::NotFound(format!("`{shown}` not found")),
        _ => Error::io(&shown, e),
    })?;
    #[cfg(unix)]
    let tree = crate::Tree(child.id());
    #[cfg(not(any(unix, windows)))]
    let tree = crate::Tree;
    #[cfg(windows)]
    if let Err(e) = tree.adopt(&child) {
        let _ = child.kill();
        let _ = child.wait();
        return Err(Error::Internal(format!("job object: {e}")));
    }
    let (Some(out), Some(err)) = (child.stdout.take(), child.stderr.take()) else {
        crate::terminate(&mut child, Duration::ZERO, &tree);
        return Err(Error::Internal("child pipes missing".into()));
    };
    let queue = Arc::new(Queue::new(options.queue_chunks.max(1) * CHUNK_SIZE, 2));
    let reader = queue.clone();
    std::thread::spawn(move || pump(out, &reader, true));
    let reader = queue.clone();
    std::thread::spawn(move || pump(err, &reader, true));
    Ok(Connection {
        child,
        queue,
        received: 0,
        tree: Some((tree, grace)),
        status: None,
        descendants_terminated: false,
        stdin: None,
    })
}

/// Why the session ends.
enum End {
    Stop(String),
    Lost(String),
    Failed(String),
    Exited(String),
}

/// The pending requests of `requests.jsonl` from `offset`.
fn read_requests(dir: &Path, offset: &mut u64) -> Vec<serde_json::Value> {
    let path = dir.join(REQUESTS_FILE);
    let Ok(text) = std::fs::read(&path) else {
        return Vec::new();
    };
    let start = (*offset as usize).min(text.len());
    let Some(end) = text[start..].iter().rposition(|&b| b == b'\n') else {
        return Vec::new();
    };
    let lines = &text[start..start + end + 1];
    *offset += lines.len() as u64;
    lines
        .split(|&b| b == b'\n')
        .filter_map(|l| serde_json::from_slice(l).ok())
        .collect()
}

struct Session<'a> {
    options: &'a LiveOptions,
    cancel: &'a CancelToken,
    journal: Journal,
    spool: Spool,
    started: Instant,
    requests_offset: u64,
    last_save: Instant,
    last_check: Instant,
    stderr: Arc<AtomicU64>,
}

impl Session<'_> {
    fn save(&mut self) -> Result<()> {
        self.journal.updated_at_ms = now_unix_ms();
        self.journal.stderr_bytes = self.stderr.load(Ordering::SeqCst);
        let text = serde_json::to_string_pretty(&self.journal)
            .map_err(|e| Error::Internal(format!("journal: {e}")))?;
        let tmp = self.options.dir.join("session.json.tmp");
        std::fs::write(&tmp, text).map_err(|e| Error::io(&tmp, e))?;
        // A reader holding the journal open may delay the replacement until the next save.
        if std::fs::rename(&tmp, self.options.dir.join(JOURNAL_FILE)).is_ok() {
            self.last_save = Instant::now();
        }
        Ok(())
    }

    /// Marks, stops, cancellation and duration; saves the journal every second.
    fn housekeeping(&mut self) -> Result<Option<End>> {
        self.last_check = Instant::now();
        let mut end = None;
        for request in read_requests(&self.options.dir, &mut self.requests_offset) {
            if let Some(label) = request.get("mark").and_then(|v| v.as_str()) {
                let now = now_unix_ms();
                self.journal.markers.push(Marker {
                    label: label.chars().take(200).collect(),
                    offset: self.journal.written,
                    requested_ms: request
                        .get("time_ms")
                        .and_then(|v| v.as_i64())
                        .unwrap_or(now),
                    recorded_ms: now,
                });
            }
            if request.get("stop").and_then(|v| v.as_bool()) == Some(true) {
                end = Some(End::Stop("stop requested".into()));
            }
        }
        if end.is_none() && self.cancel.is_cancelled() {
            end = Some(End::Stop("cancelled".into()));
        }
        if end.is_none()
            && let Some(d) = self.options.duration
            && self.started.elapsed() >= d
        {
            end = Some(End::Stop("duration reached".into()));
        }
        if end.is_some() || self.last_save.elapsed() >= Duration::from_secs(1) {
            self.save()?;
        }
        Ok(end)
    }

    /// Writes a message of the connection; returns false at its end.
    fn take(&mut self, c: &mut Connection, message: Message) -> Result<bool> {
        let now = now_unix_ms();
        let (lost, bytes) = match message {
            Message::Chunk { lost, bytes } => (lost, Some(bytes)),
            Message::End { lost } => (lost, None),
        };
        if lost > 0 {
            c.received += lost;
            self.journal.received += lost;
            let gap = Gap {
                kind: GapKind::Backpressure,
                offset: self.journal.written,
                bytes: lost,
                at_ms: now,
                until_ms: None,
                detail: "the writer was behind: chunks were dropped".into(),
            };
            self.spool.break_line(&mut self.journal, gap, true);
        }
        let Some(bytes) = bytes else { return Ok(false) };
        c.received += bytes.len() as u64;
        self.journal.received += bytes.len() as u64;
        self.spool.push(&mut self.journal, &bytes, now)?;
        Ok(true)
    }

    /// Follows one connection until it ends or the session is asked to end. A command's
    /// process tree is stopped with it; descendants still alive when its output ends, or
    /// that keep the output open after it exited (beyond the grace period), are terminated.
    fn follow(&mut self, c: &mut Connection) -> Result<Option<End>> {
        let mut exited_at: Option<Instant> = None;
        loop {
            if let Some(message) = c.queue.take(TICK)
                && !self.take(c, message)?
            {
                if c.status.is_none() {
                    c.status = c.child.wait().ok();
                }
                if let Some((tree, _)) = &c.tree {
                    tree.kill();
                }
                return Ok(None);
            }
            // A busy stream is not slowed down by a look at the requests per chunk.
            if self.last_check.elapsed() < TICK {
                continue;
            }
            if let Some((tree, grace)) = &c.tree
                && !c.descendants_terminated
            {
                if exited_at.is_none()
                    && let Ok(Some(status)) = c.child.try_wait()
                {
                    c.status = Some(status);
                    exited_at = Some(Instant::now());
                }
                if exited_at.is_some_and(|t| t.elapsed() >= (*grace).max(MIN_DESCENDANT_WAIT)) {
                    tree.kill();
                    c.descendants_terminated = true;
                }
            }
            if let Some(end) = self.housekeeping()? {
                match &c.tree {
                    Some((tree, grace)) if c.status.is_none() => {
                        c.status = crate::terminate(&mut c.child, *grace, tree);
                    }
                    Some((tree, _)) => tree.kill(),
                    None => {
                        // SSH: closing stdin ends the remote command, then `ssh` itself.
                        if let Some((stdin, grace)) = c.stdin.take() {
                            drop(stdin);
                            c.status = wait_up_to(&mut c.child, grace);
                        }
                        if c.status.is_none() {
                            let _ = c.child.kill();
                            c.status = c.child.wait().ok();
                        }
                    }
                }
                // What was read before the stop.
                let deadline = Instant::now() + Duration::from_millis(500);
                while let Some(message) = c
                    .queue
                    .take(deadline.saturating_duration_since(Instant::now()))
                {
                    if !self.take(c, message)? {
                        break;
                    }
                }
                return Ok(Some(end));
            }
        }
    }

    /// Polls the device list until the device is usable again.
    fn wait_for_device(
        &mut self,
        program: &OsStr,
        serial: &str,
        timeout: Duration,
    ) -> Result<Option<End>> {
        let since = Instant::now();
        let mut next_poll = Instant::now();
        loop {
            if let Some(end) = self.housekeeping()? {
                return Ok(Some(end));
            }
            if Instant::now() >= next_poll {
                next_poll = Instant::now() + POLL_DEVICE;
                if let Ok(devices) = crate::adb::devices(program)
                    && devices
                        .iter()
                        .any(|d| d.serial == serial && d.state == "device")
                {
                    return Ok(None);
                }
            }
            if since.elapsed() >= timeout {
                return Ok(Some(End::Lost(format!(
                    "device `{serial}` not back after {} s",
                    timeout.as_secs()
                ))));
            }
            std::thread::sleep(TICK);
        }
    }

    /// Follows a device, reconnecting when it comes back, until the session ends.
    fn follow_adb(
        &mut self,
        program: &OsStr,
        serial: &str,
        all_buffers: bool,
        timeout: Duration,
    ) -> Result<End> {
        let args = logcat_follow_args(serial, all_buffers);
        let missing = "install the Android platform tools or give the adb path";
        let mut empty = 0;
        loop {
            let mut connection =
                connect(self.options, program, &args, missing, &self.stderr, None)?;
            self.journal.connections += 1;
            self.journal.state = SessionState::Running;
            self.save()?;
            if let Some(end) = self.follow(&mut connection)? {
                return Ok(end);
            }
            let code = connection.status.and_then(|s| s.code());
            empty = if connection.received == 0 {
                empty + 1
            } else {
                0
            };
            if empty >= MAX_EMPTY_CONNECTIONS {
                return Ok(End::Failed(format!(
                    "logcat ended {empty} times in a row without output (exit code {code:?}); see {STDERR_FILE}"
                )));
            }
            let gap = Gap {
                kind: GapKind::Disconnected,
                offset: self.journal.written,
                bytes: 0,
                at_ms: now_unix_ms(),
                until_ms: None,
                detail: format!("logcat ended (exit code {code:?})"),
            };
            self.spool.break_line(&mut self.journal, gap, false);
            self.journal.state = SessionState::Reconnecting;
            self.save()?;
            if let Some(end) = self.wait_for_device(program, serial, timeout)? {
                return Ok(end);
            }
            if let Some(gap) = self.journal.gaps.last_mut() {
                gap.until_ms = Some(now_unix_ms());
            }
            self.spool.replay = self.spool.last_time.clone().map(|time| Replay {
                time,
                lines: self.spool.last_lines.clone(),
            });
        }
    }

    /// Follows the journal until the session ends; `journalctl` ending on its own fails it.
    fn follow_journal(&mut self, program: &OsStr) -> Result<End> {
        let args = journal_follow_args();
        let mut connection = connect(
            self.options,
            program,
            &args,
            "journalctl is part of systemd; give its path with --journalctl",
            &self.stderr,
            None,
        )?;
        self.journal.connections += 1;
        self.save()?;
        let end = self.follow(&mut connection)?;
        let code = connection.status.and_then(|s| s.code());
        Ok(end.unwrap_or_else(|| {
            End::Failed(format!(
                "journalctl ended (exit code {code:?}); see {STDERR_FILE}"
            ))
        }))
    }

    /// Runs the session's command until it exits or the session ends; records its exit code.
    fn follow_command(
        &mut self,
        program: &OsStr,
        args: &[OsString],
        grace: Duration,
    ) -> Result<End> {
        let mut connection = match connect_command(self.options, program, args, grace) {
            Ok(connection) => connection,
            Err(e) => {
                // Nothing ran: no session is left behind.
                let _ = std::fs::remove_file(self.options.dir.join(JOURNAL_FILE));
                return Err(e);
            }
        };
        self.journal.connections += 1;
        self.save()?;
        let end = self.follow(&mut connection)?;
        self.journal.exit_code = connection
            .status
            .map(|s| crate::exit_code(&crate::outcome_of(s)));
        let note = if connection.descendants_terminated {
            "; descendant processes kept the output open and were terminated"
        } else {
            ""
        };
        Ok(match end {
            Some(End::Stop(reason)) => End::Stop(format!("{reason}{note}")),
            Some(end) => end,
            None => End::Exited(match self.journal.exit_code {
                Some(code) => format!("the command exited with code {code}{note}"),
                None => format!("the command exited{note}"),
            }),
        })
    }

    /// Waits `delay` while serving requests; the end of the session if one came.
    fn pause(&mut self, delay: Duration) -> Result<Option<End>> {
        let until = Instant::now() + delay;
        loop {
            if let Some(end) = self.housekeeping()? {
                return Ok(Some(end));
            }
            if Instant::now() >= until {
                return Ok(None);
            }
            std::thread::sleep(TICK);
        }
    }

    /// Follows a remote file or journal through `ssh` until the session ends (ADR-0055).
    /// Exit code 255 is `ssh`'s own error. At the first attempt, it fails the session (refused,
    /// unknown host, authentication). Once connected, it opens a `disconnected` gap, and `ssh`
    /// is started again until `reconnect_timeout`: the journal after the last entry taken,
    /// a file from its end.
    fn follow_ssh(
        &mut self,
        program: &OsStr,
        host: &str,
        target: &RemoteTarget,
        grace: Duration,
        reconnect_timeout: Duration,
    ) -> Result<End> {
        // When the connection was lost, and the index of its gap.
        // The host's clock, once, before the first connection (M9 merges use it).
        let conditions = &mut self.journal.conditions;
        match probe_clock(program, host) {
            Ok((offset, uncertainty, zone)) => {
                let ms = |ns: i128| (ns as f64 / 1e6).round() as i64;
                conditions.insert("clock_offset_ms".into(), ms(offset).to_string());
                conditions.insert(
                    "clock_uncertainty_ms".into(),
                    ms(uncertainty).max(1).to_string(),
                );
                if let Some(zone) = zone {
                    let sign = if zone < 0 { '-' } else { '+' };
                    let z = zone.abs();
                    conditions.insert(
                        "clock_utc_offset".into(),
                        format!("{sign}{:02}{:02}", z / 3600, z % 3600 / 60),
                    );
                }
            }
            Err(reason) => {
                conditions.insert("clock_offset_ms".into(), "unknown".into());
                conditions.insert("clock_probe".into(), reason);
            }
        }
        let mut outage: Option<(Instant, usize)> = None;
        let mut delay = FIRST_RETRY_DELAY;
        loop {
            let cursor = self.spool.cursor.clone().filter(|c| usable_cursor(c));
            let args = ssh_follow_args(host, target, cursor.as_deref())?;
            let started = Instant::now();
            let mut connection = match connect(
                self.options,
                program,
                &args,
                "install the OpenSSH client or give its path with --ssh or [ssh] program",
                &self.stderr,
                Some(grace),
            ) {
                Ok(connection) => connection,
                Err(e) => {
                    if self.journal.connections == 0 {
                        let _ = std::fs::remove_file(self.options.dir.join(JOURNAL_FILE));
                    }
                    return Err(e);
                }
            };
            self.journal.connections += 1;
            self.journal.state = SessionState::Running;
            // The gap ends with this attempt, unless it turns out it never connected.
            if let Some((_, i)) = outage {
                self.journal.gaps[i].until_ms = Some(now_unix_ms());
            }
            self.save()?;
            let end = self.follow(&mut connection)?;
            let code = connection.status.and_then(|s| s.code());
            self.journal.exit_code = code;
            let connected = connection.received > 0 || started.elapsed() >= CONNECTED_AFTER;
            if let Some((_, i)) = outage
                && !connected
            {
                self.journal.gaps[i].until_ms = None;
            }
            if let Some(end) = end {
                return Ok(end);
            }
            if code != Some(255) {
                return Ok(End::Exited(match code {
                    Some(code) => {
                        format!("the remote command exited with code {code}; see {STDERR_FILE}")
                    }
                    None => format!("ssh ended without an exit code; see {STDERR_FILE}"),
                }));
            }
            if connected {
                let lost = format!("the connection to `{host}` was lost (exit code 255)");
                let detail = match target {
                    RemoteTarget::File(_) => format!(
                        "{lost}; the file is followed again from its end: lines written meanwhile are missing (their size is unknown)"
                    ),
                    RemoteTarget::Journal { .. }
                        if self.spool.cursor.as_deref().is_some_and(usable_cursor) =>
                    {
                        format!("{lost}; the journal resumes after the last entry received")
                    }
                    RemoteTarget::Journal { .. } => format!(
                        "{lost}; no usable cursor was received: entries logged meanwhile are missing"
                    ),
                };
                let gap = Gap {
                    kind: GapKind::Disconnected,
                    offset: self.journal.written,
                    bytes: 0,
                    at_ms: now_unix_ms(),
                    until_ms: None,
                    detail,
                };
                self.spool.break_line(&mut self.journal, gap, false);
                outage = Some((Instant::now(), self.journal.gaps.len() - 1));
                delay = FIRST_RETRY_DELAY;
            }
            let Some((since, _)) = outage else {
                return Ok(End::Failed(format!(
                    "ssh could not connect to `{host}` or was refused (exit code 255); see {STDERR_FILE}"
                )));
            };
            if since.elapsed() >= reconnect_timeout {
                return Ok(End::Lost(format!(
                    "the connection to `{host}` was lost and is not back after {} s; see {STDERR_FILE}",
                    reconnect_timeout.as_secs()
                )));
            }
            self.journal.state = SessionState::Reconnecting;
            self.save()?;
            if let Some(end) = self.pause(delay)? {
                return Ok(end);
            }
            delay = (delay * 2).min(MAX_RETRY_DELAY);
        }
    }

    /// Follows a file from its end until the session ends, through truncations and
    /// replacements.
    fn follow_file(&mut self, mut f: Followed) -> Result<End> {
        let mut buffer = vec![0u8; CHUNK_SIZE];
        loop {
            let mut at_end = false;
            for _ in 0..FILE_CHUNKS_PER_TICK {
                let n = f.read(&mut buffer)?;
                if n == 0 {
                    at_end = true;
                    break;
                }
                self.journal.received += n as u64;
                self.spool
                    .push(&mut self.journal, &buffer[..n], now_unix_ms())?;
            }
            if at_end {
                let change = f.change()?;
                if change == Change::Truncated {
                    let gap = Gap {
                        kind: GapKind::Truncated,
                        offset: self.journal.written,
                        bytes: 0,
                        at_ms: now_unix_ms(),
                        until_ms: None,
                        detail: format!(
                            "the file was truncated after {} bytes were read; lines written meanwhile may be missing",
                            f.pos
                        ),
                    };
                    self.spool.break_line(&mut self.journal, gap, false);
                    f.rewind()?;
                } else if change == Change::Replaced {
                    // Rotated by rename: the old file is read to its end, then the new one
                    // from its start.
                    loop {
                        let n = f.read(&mut buffer)?;
                        if n == 0 {
                            break;
                        }
                        self.journal.received += n as u64;
                        self.spool
                            .push(&mut self.journal, &buffer[..n], now_unix_ms())?;
                    }
                    self.spool.end_line(&mut self.journal, now_unix_ms())?;
                    if let Ok(next) = Followed::open(&f.path, false) {
                        f = next;
                        self.journal.connections += 1;
                    }
                }
            }
            if (at_end || self.last_check.elapsed() >= TICK)
                && let Some(end) = self.housekeeping()?
            {
                return Ok(end);
            }
            if at_end {
                std::thread::sleep(TICK);
            }
        }
    }
}

/// A followed file: its handle, the position read, and what tells it from a replacement.
struct Followed {
    path: PathBuf,
    file: File,
    pos: u64,
    /// The file's first bytes, up to `HEAD_BYTES`.
    head: Vec<u8>,
    #[cfg(unix)]
    id: (u64, u64),
}

/// Reads until `buffer` is full or the end of the file.
fn read_full(file: &mut File, buffer: &mut [u8]) -> std::io::Result<usize> {
    let mut filled = 0;
    while filled < buffer.len() {
        match file.read(&mut buffer[filled..]) {
            Ok(0) => break,
            Ok(n) => filled += n,
            Err(e) if e.kind() == ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
    Ok(filled)
}

impl Followed {
    /// Opens a regular file, positioned at its end (`at_end`) or start.
    fn open(path: &Path, at_end: bool) -> Result<Self> {
        let mut file = File::open(path).map_err(|e| Error::io(path, e))?;
        let meta = file.metadata().map_err(|e| Error::io(path, e))?;
        if !meta.is_file() {
            return Err(Error::InvalidQuery(format!(
                "{} is not a regular file",
                path.display()
            )));
        }
        let mut head = vec![0u8; HEAD_BYTES];
        let n = read_full(&mut file, &mut head).map_err(|e| Error::io(path, e))?;
        head.truncate(n);
        let pos = if at_end { meta.len() } else { 0 };
        file.seek(SeekFrom::Start(pos))
            .map_err(|e| Error::io(path, e))?;
        #[cfg(unix)]
        let id = {
            use std::os::unix::fs::MetadataExt;
            (meta.dev(), meta.ino())
        };
        Ok(Self {
            path: path.to_path_buf(),
            file,
            pos,
            head,
            #[cfg(unix)]
            id,
        })
    }

    fn read(&mut self, buffer: &mut [u8]) -> Result<usize> {
        let n = loop {
            match self.file.read(buffer) {
                Ok(n) => break n,
                Err(e) if e.kind() == ErrorKind::Interrupted => {}
                Err(e) => return Err(Error::io(&self.path, e)),
            }
        };
        // Bytes read at the file's start complete its head.
        if self.head.len() as u64 == self.pos && self.head.len() < HEAD_BYTES {
            let room = (HEAD_BYTES - self.head.len()).min(n);
            self.head.extend_from_slice(&buffer[..room]);
        }
        self.pos += n as u64;
        Ok(n)
    }

    /// Back to the start of a file truncated in place.
    fn rewind(&mut self) -> Result<()> {
        self.file
            .seek(SeekFrom::Start(0))
            .map_err(|e| Error::io(&self.path, e))?;
        self.pos = 0;
        self.head.clear();
        Ok(())
    }

    /// What happened to the file, checked at its end:
    /// - **truncated:** shorter than what was read, or its own start rewritten (truncated,
    ///   then written again past the position);
    /// - **replaced:** the path names another file (another inode on Unix, or another start).
    ///   A missing path is not a replacement yet: the writer may still append to the renamed
    ///   file.
    fn change(&mut self) -> Result<Change> {
        let len = self.file.metadata().map_or(self.pos, |m| m.len());
        if len < self.pos {
            return Ok(Change::Truncated);
        }
        let mut start = vec![0u8; self.head.len()];
        self.file
            .seek(SeekFrom::Start(0))
            .and_then(|_| read_full(&mut self.file, &mut start))
            .and_then(|_| self.file.seek(SeekFrom::Start(self.pos)))
            .map_err(|e| Error::io(&self.path, e))?;
        if start != self.head {
            return Ok(Change::Truncated);
        }
        let Ok(meta) = std::fs::metadata(&self.path) else {
            return Ok(Change::None);
        };
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            if (meta.dev(), meta.ino()) != self.id {
                return Ok(Change::Replaced);
            }
        }
        if meta.len() < self.head.len() as u64 {
            return Ok(Change::Replaced);
        }
        let Ok(mut file) = File::open(&self.path) else {
            return Ok(Change::None);
        };
        let mut other = vec![0u8; self.head.len()];
        Ok(match read_full(&mut file, &mut other) {
            Ok(n) if other[..n] != self.head[..] => Change::Replaced,
            _ => Change::None,
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Change {
    None,
    Truncated,
    Replaced,
}

/// The program to start: on Windows, resolved like `logscope run` resolves commands.
fn resolve(program: &OsStr) -> Result<OsString> {
    #[cfg(windows)]
    return match crate::resolve_windows(
        program,
        std::env::var_os("PATH").as_deref(),
        std::env::var_os("PATHEXT").as_deref(),
    ) {
        crate::Resolved::Program(p) => Ok(p.into_os_string()),
        crate::Resolved::Refused(reason) => Err(Error::InvalidQuery(reason)),
    };
    #[cfg(not(windows))]
    Ok(program.to_os_string())
}

/// Follows the source until the session ends; returns the final journal. Errors are spool
/// failures, a file that cannot be opened, or a program that cannot be started at all.
pub fn follow(options: &LiveOptions, cancel: &CancelToken) -> Result<Journal> {
    let now = now_unix_ms();
    let args = |program: &str, args: Vec<OsString>| {
        std::iter::once(program.to_owned())
            .chain(args.iter().map(|a| a.to_string_lossy().into_owned()))
            .collect::<Vec<String>>()
    };
    // The file is opened, or the program resolved, before the session exists.
    let mut host = None;
    let (kind, serial, file, command) = match &options.source {
        LiveSource::Adb {
            serial,
            all_buffers,
            ..
        } => (
            SourceKind::Adb,
            serial.clone(),
            None,
            args("adb", logcat_follow_args(serial, *all_buffers)),
        ),
        LiveSource::File { path } => (
            SourceKind::File,
            String::new(),
            path.file_name().map(|n| n.to_string_lossy().into_owned()),
            Vec::new(),
        ),
        LiveSource::Journal { .. } => (
            SourceKind::Journal,
            String::new(),
            None,
            args("journalctl", journal_follow_args()),
        ),
        LiveSource::Command {
            program,
            args: command_args,
            ..
        } => {
            let name = Path::new(program)
                .file_name()
                .map(|n| n.to_string_lossy().into_owned());
            (
                SourceKind::Command,
                String::new(),
                name.clone(),
                args(&name.unwrap_or_default(), command_args.clone()),
            )
        }
        LiveSource::Ssh {
            host: name, target, ..
        } => {
            let ssh_args = ssh_follow_args(name, target, None)?;
            host = Some(name.clone());
            let file = match target {
                RemoteTarget::File(path) => path.rsplit('/').next().map(str::to_owned),
                RemoteTarget::Journal { .. } => None,
            };
            (SourceKind::Ssh, String::new(), file, args("ssh", ssh_args))
        }
    };
    let followed = match &options.source {
        LiveSource::File { path } => Some(Followed::open(path, true)?),
        _ => None,
    };
    let program = match &options.source {
        LiveSource::Adb { adb, .. } => Some(resolve(adb)?),
        LiveSource::Journal { journalctl } => Some(resolve(journalctl)?),
        LiveSource::Command { program, .. } => Some(resolve(program)?),
        LiveSource::Ssh { ssh, .. } => Some(resolve(ssh)?),
        LiveSource::File { .. } => None,
    };
    let mut s = Session {
        options,
        cancel,
        journal: Journal {
            schema_version: JOURNAL_SCHEMA_VERSION,
            session: options.session.clone(),
            source: kind,
            serial,
            file,
            host,
            command,
            exit_code: None,
            format: options.format.clone(),
            conditions: options.conditions.clone(),
            state: SessionState::Running,
            end_reason: None,
            collector_pid: std::process::id(),
            started_at_ms: now,
            updated_at_ms: now,
            finished_at_ms: None,
            segment_bytes: options.segment_bytes,
            max_bytes: options.max_bytes,
            received: 0,
            written: 0,
            replay_skipped_lines: 0,
            connections: 0,
            stderr_bytes: 0,
            segments: Vec::new(),
            gaps: Vec::new(),
            markers: Vec::new(),
        },
        spool: Spool {
            dir: options.dir.clone(),
            file: None,
            carry: Vec::new(),
            resync: false,
            last_time: None,
            last_lines: Vec::new(),
            replay: None,
            sealed: options.sealed.clone(),
            track_cursor: matches!(
                &options.source,
                LiveSource::Ssh {
                    target: RemoteTarget::Journal { .. },
                    ..
                }
            ),
            cursor: None,
        },
        started: Instant::now(),
        requests_offset: 0,
        last_save: Instant::now(),
        last_check: Instant::now(),
        stderr: Arc::new(AtomicU64::new(0)),
    };
    s.save()?;
    if let Some(started) = &options.started {
        let _ = started.send(());
    }
    let result = (|| -> Result<End> {
        let end = match (&options.source, followed, program) {
            (
                LiveSource::Adb {
                    serial,
                    all_buffers,
                    reconnect_timeout,
                    ..
                },
                _,
                Some(program),
            ) => s.follow_adb(&program, serial, *all_buffers, *reconnect_timeout)?,
            (LiveSource::Journal { .. }, _, Some(program)) => s.follow_journal(&program)?,
            (LiveSource::Command { args, grace, .. }, _, Some(program)) => {
                s.follow_command(&program, args, *grace)?
            }
            (
                LiveSource::Ssh {
                    host,
                    target,
                    grace,
                    reconnect_timeout,
                    ..
                },
                _,
                Some(program),
            ) => s.follow_ssh(&program, host, target, *grace, *reconnect_timeout)?,
            (LiveSource::File { .. }, Some(f), _) => {
                s.journal.connections = 1;
                s.follow_file(f)?
            }
            _ => return Err(Error::Internal("live source not prepared".into())),
        };
        // A last line without its end is still evidence.
        let carry = std::mem::take(&mut s.spool.carry);
        let tail = s.spool.filter(&mut s.journal, &carry);
        s.spool.write(&mut s.journal, &tail, now_unix_ms())?;
        s.spool.seal(&mut s.journal)?;
        Ok(end)
    })();
    let end = match result {
        Ok(end) => end,
        // A session that never started removed its journal: nothing is left behind.
        Err(e) if !options.dir.join(JOURNAL_FILE).exists() => return Err(e),
        Err(e) => {
            // The journal says why the session ended, so that it is not left `running`.
            let _ = s.spool.seal(&mut s.journal);
            s.journal.state = SessionState::Failed;
            s.journal.end_reason = Some(e.to_string());
            s.journal.finished_at_ms = Some(now_unix_ms());
            let _ = s.save();
            return Err(e);
        }
    };
    let (state, reason) = match end {
        End::Stop(r) => (SessionState::Stopped, r),
        End::Lost(r) => (SessionState::DeviceLost, r),
        End::Failed(r) => (SessionState::Failed, r),
        End::Exited(r) => (SessionState::Exited, r),
    };
    s.journal.state = state;
    s.journal.end_reason = Some(reason);
    s.journal.finished_at_ms = Some(now_unix_ms());
    s.save()?;
    Ok(s.journal)
}

pub const SNAPSHOTS_DIR: &str = "snapshots";
pub const SNAPSHOT_FILE: &str = "snapshot.json";

/// A segment of a frozen snapshot.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FrozenSegment {
    pub file: String,
    /// Stream position of its first byte.
    pub start: u64,
    pub bytes: u64,
    pub first_received_ms: i64,
    pub last_received_ms: i64,
    /// The open segment, copied up to its last written line.
    pub partial: bool,
}

/// A session frozen at one moment: its segments can no longer change or be rotated away.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Frozen {
    pub schema_version: u32,
    pub session: String,
    /// `snap-0001`, ...
    pub name: String,
    #[serde(default)]
    pub source: SourceKind,
    #[serde(default)]
    pub serial: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub format: Option<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub conditions: BTreeMap<String, String>,
    pub created_ms: i64,
    /// The session's state when frozen.
    pub state: SessionState,
    pub interrupted: bool,
    /// Stream position up to which the snapshot reaches.
    pub written: u64,
    pub segments: Vec<FrozenSegment>,
    /// Gaps before `written`, in stream order.
    pub gaps: Vec<Gap>,
    pub markers: Vec<Marker>,
}

impl Frozen {
    /// Format the frozen segments are read as (sessions recorded before the field were ADB).
    pub fn segment_format(&self) -> Option<String> {
        self.format
            .clone()
            .or_else(|| (self.source == SourceKind::Adb).then(|| "logcat".to_owned()))
    }
}

/// Creates the next `snapshots/snap-NNNN` directory.
fn next_snapshot_dir(session_dir: &Path) -> Result<(String, PathBuf)> {
    let root = session_dir.join(SNAPSHOTS_DIR);
    std::fs::create_dir_all(&root).map_err(|e| Error::io(&root, e))?;
    let mut number = std::fs::read_dir(&root)
        .map_err(|e| Error::io(&root, e))?
        .filter_map(|e| e.ok())
        .filter_map(|e| {
            e.file_name()
                .to_str()?
                .strip_prefix("snap-")?
                .parse::<u32>()
                .ok()
        })
        .max()
        .unwrap_or(0);
    loop {
        number += 1;
        let name = format!("snap-{number:04}");
        let dir = root.join(&name);
        match std::fs::create_dir(&dir) {
            Ok(()) => return Ok((name, dir)),
            Err(e) if e.kind() == ErrorKind::AlreadyExists && number < 9999 => {}
            Err(e) => return Err(Error::io(&dir, e)),
        }
    }
}

/// Freezes a session as it is now, running or not: sealed segments are hard-linked (copied
/// where links are refused) and the open segment is copied up to its last written line, so
/// rotation cannot delete what is being analysed and nothing changes under a reader. A
/// segment deleted by the quota meanwhile is recorded as a `rotated` gap.
pub fn freeze(session_dir: &Path) -> Result<(Frozen, PathBuf)> {
    let (journal, interrupted) = read_journal(session_dir)?;
    let (name, dir) = next_snapshot_dir(session_dir)?;
    let mut gaps = journal.gaps.clone();
    let mut segments = Vec::new();
    for segment in journal.segments.iter().filter(|s| s.bytes > 0) {
        let from = session_dir.join(&segment.file);
        let to = dir.join(&segment.file);
        let done = if segment.sealed {
            std::fs::hard_link(&from, &to).or_else(|_| std::fs::copy(&from, &to).map(|_| ()))
        } else {
            copy_prefix(&from, &to, segment.bytes)
        };
        match done {
            Ok(()) => segments.push(FrozenSegment {
                file: segment.file.clone(),
                start: segment.start,
                bytes: segment.bytes,
                first_received_ms: segment.first_received_ms,
                last_received_ms: segment.last_received_ms,
                partial: !segment.sealed,
            }),
            Err(e) if e.kind() == ErrorKind::NotFound => gaps.push(Gap {
                kind: GapKind::Rotated,
                offset: segment.start,
                bytes: segment.bytes,
                at_ms: segment.first_received_ms,
                until_ms: Some(segment.last_received_ms),
                detail: format!("{} deleted by the quota while it was frozen", segment.file),
            }),
            Err(e) => return Err(Error::io(&from, e)),
        }
    }
    gaps.sort_by_key(|g| g.offset);
    let frozen = Frozen {
        schema_version: JOURNAL_SCHEMA_VERSION,
        session: journal.session.clone(),
        name,
        source: journal.source,
        serial: journal.serial.clone(),
        file: journal.file.clone(),
        format: journal.format.clone(),
        conditions: journal.conditions.clone(),
        created_ms: now_unix_ms(),
        state: journal.state,
        interrupted,
        written: journal.written,
        segments,
        gaps,
        markers: journal.markers.clone(),
    };
    let text = serde_json::to_string_pretty(&frozen)
        .map_err(|e| Error::Internal(format!("snapshot: {e}")))?;
    let path = dir.join(SNAPSHOT_FILE);
    std::fs::write(&path, text).map_err(|e| Error::io(&path, e))?;
    Ok((frozen, dir))
}

/// Copies the first `len` bytes of `from`.
fn copy_prefix(from: &Path, to: &Path, len: u64) -> std::io::Result<()> {
    let mut source = File::open(from)?.take(len);
    let mut target = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(to)?;
    let copied = std::io::copy(&mut source, &mut target)?;
    if copied != len {
        return Err(std::io::Error::other(format!(
            "{} holds {copied} bytes, the journal {len}",
            from.display()
        )));
    }
    target.sync_all()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn journal(segment_bytes: u64, max_bytes: u64) -> Journal {
        Journal {
            schema_version: JOURNAL_SCHEMA_VERSION,
            session: "live_0000000000000000".into(),
            source: SourceKind::Adb,
            serial: "x".into(),
            file: None,
            host: None,
            command: Vec::new(),
            exit_code: None,
            format: None,
            conditions: BTreeMap::new(),
            state: SessionState::Running,
            end_reason: None,
            collector_pid: 0,
            started_at_ms: 0,
            updated_at_ms: 0,
            finished_at_ms: None,
            segment_bytes,
            max_bytes,
            received: 0,
            written: 0,
            replay_skipped_lines: 0,
            connections: 0,
            stderr_bytes: 0,
            segments: Vec::new(),
            gaps: Vec::new(),
            markers: Vec::new(),
        }
    }

    fn spool(dir: &Path) -> Spool {
        Spool {
            dir: dir.to_path_buf(),
            file: None,
            carry: Vec::new(),
            resync: false,
            last_time: None,
            last_lines: Vec::new(),
            replay: None,
            sealed: None,
            track_cursor: true,
            cursor: None,
        }
    }

    fn line(i: u32) -> String {
        format!(
            "11-20 10:{:02}:{:02}.000  1000  1001 I Player  : frame {i}\n",
            i / 60 % 60,
            i % 60
        )
    }

    fn kept(dir: &Path, j: &Journal) -> String {
        j.segments
            .iter()
            .map(|s| std::fs::read_to_string(dir.join(&s.file)).unwrap())
            .collect()
    }

    #[test]
    fn session_ids_are_checked() {
        let id = new_session_id().unwrap();
        assert!(is_session_id(&id), "{id}");
        for bad in [
            "live_",
            "live_../../etc0000",
            "cap_0123456789abcdef",
            "live_0123456789ABCDEF",
        ] {
            assert!(!is_session_id(bad), "{bad}");
        }
    }

    #[test]
    fn lines_are_cut_at_line_ends_and_segments_rotate() {
        let dir = tempfile::tempdir().unwrap();
        let mut j = journal(200, 500);
        let mut sp = spool(dir.path());
        let text: String = (0..40).map(line).collect();
        // Chunks that cut lines anywhere.
        for chunk in text.as_bytes().chunks(37) {
            sp.push(&mut j, chunk, 1).unwrap();
        }
        sp.seal(&mut j).unwrap();
        assert_eq!(j.written, text.len() as u64);
        assert!(j.kept_bytes() <= 500 + 200, "{}", j.kept_bytes());
        for s in &j.segments {
            let content = std::fs::read_to_string(dir.path().join(&s.file)).unwrap();
            assert!(content.ends_with('\n'), "{}", s.file);
            assert_eq!(content.len() as u64, s.bytes);
        }
        // The rotated ranges and the kept segments cover the stream without overlap.
        let rotated: Vec<&Gap> = j
            .gaps
            .iter()
            .filter(|g| g.kind == GapKind::Rotated)
            .collect();
        assert!(!rotated.is_empty());
        let mut position = 0;
        for g in &rotated {
            assert_eq!(g.offset, position);
            position += g.bytes;
        }
        assert_eq!(j.segments[0].start, position);
        assert!(text.ends_with(&kept(dir.path(), &j)));
        assert!(!dir.path().join("seg-000001.log").exists());
    }

    #[test]
    fn a_replayed_buffer_is_not_written_twice() {
        let dir = tempfile::tempdir().unwrap();
        let mut j = journal(1 << 20, 4 << 20);
        let mut sp = spool(dir.path());
        let same_time = "11-20 10:00:05.000  1000  1001 I Player  : twin\n";
        let first: String = (0..5).map(line).collect::<String>() + same_time;
        sp.push(&mut j, first.as_bytes(), 1).unwrap();
        // Reconnected: the device replays its buffer, a header, an identical twin line that
        // is new, then new lines.
        sp.replay = sp.last_time.clone().map(|time| Replay {
            time,
            lines: sp.last_lines.clone(),
        });
        let replayed = String::from("--------- beginning of main\n")
            + &(0..6).map(line).collect::<String>()
            + same_time
            + same_time
            + &(6..8).map(line).collect::<String>();
        sp.push(&mut j, replayed.as_bytes(), 2).unwrap();
        sp.seal(&mut j).unwrap();
        // `line(5)` has the last time but was not captured: it is new.
        let expected = first + &line(5) + same_time + &(6..8).map(line).collect::<String>();
        assert_eq!(kept(dir.path(), &j), expected);
        assert_eq!(j.replay_skipped_lines, 7);
        assert!(sp.replay.is_none());
    }

    #[test]
    fn a_gap_inside_a_line_resumes_at_the_next_line() {
        let dir = tempfile::tempdir().unwrap();
        let mut j = journal(1 << 20, 4 << 20);
        let mut sp = spool(dir.path());
        sp.push(&mut j, format!("{}11-20 10:00", line(0)).as_bytes(), 1)
            .unwrap();
        let gap = Gap {
            kind: GapKind::Backpressure,
            offset: j.written,
            bytes: 100,
            at_ms: 1,
            until_ms: None,
            detail: String::new(),
        };
        sp.break_line(&mut j, gap, true);
        sp.push(&mut j, format!("ss of a line\n{}", line(2)).as_bytes(), 2)
            .unwrap();
        sp.seal(&mut j).unwrap();
        assert_eq!(kept(dir.path(), &j), line(0) + &line(2));
        assert_eq!(j.gaps[0].bytes, 100 + 11 + 13);
    }

    #[test]
    fn a_full_queue_drops_and_counts_in_place() {
        let got = |m: Option<Message>| match m {
            Some(Message::Chunk { lost, bytes }) => (lost, Some(bytes.len())),
            Some(Message::End { lost }) => (lost, None),
            None => panic!("nothing queued"),
        };
        let queue = Queue::new(CHUNK_SIZE, 1);
        // Small reads are gathered into one chunk; a read that does not fit is dropped.
        for _ in 0..1000 {
            queue.put(b"line \n");
        }
        queue.put(&vec![b'x'; CHUNK_SIZE]);
        assert_eq!(got(queue.take(Duration::ZERO)), (0, Some(6000)));
        // The count travels with the next chunk, and with the end.
        queue.put(b"line \n");
        queue.put(&vec![b'x'; CHUNK_SIZE - 6]);
        queue.put(b"line \n");
        queue.end();
        assert_eq!(
            got(queue.take(Duration::ZERO)),
            (CHUNK_SIZE as u64, Some(CHUNK_SIZE))
        );
        assert_eq!(got(queue.take(Duration::ZERO)), (6, None));
        assert!(queue.take(Duration::ZERO).is_none());

        let queue = Queue::new(CHUNK_SIZE, 1);
        pump(&b"line \n"[..], &queue, false);
        assert_eq!(got(queue.take(Duration::ZERO)), (0, Some(6)));
        assert_eq!(got(queue.take(Duration::ZERO)), (0, None));
    }

    #[test]
    fn streams_sharing_the_queue_queue_whole_lines() {
        let queue = Queue::new(CHUNK_SIZE, 2);
        // A line cut across reads waits for its end; a last line without one gets it.
        struct Reads(Vec<&'static [u8]>);
        impl Read for Reads {
            fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
                if self.0.is_empty() {
                    return Ok(0);
                }
                let part = self.0.remove(0);
                buf[..part.len()].copy_from_slice(part);
                Ok(part.len())
            }
        }
        pump(Reads(vec![b"out 0\nou", b"t 1\n", b"out 2"]), &queue, true);
        pump(Reads(vec![b"err 0\n"]), &queue, true);
        let mut text = Vec::new();
        while let Some(Message::Chunk { lost, bytes }) = queue.take(Duration::ZERO) {
            assert_eq!(lost, 0);
            text.extend(bytes);
        }
        assert_eq!(text, b"out 0\nout 1\nout 2\nerr 0\n");

        // The end comes after both streams.
        let queue = Queue::new(CHUNK_SIZE, 2);
        queue.end();
        assert!(queue.take(Duration::ZERO).is_none());
        queue.end();
        assert!(matches!(
            queue.take(Duration::ZERO),
            Some(Message::End { lost: 0 })
        ));
    }

    #[test]
    fn requests_are_read_once_and_only_whole() {
        let dir = tempfile::tempdir().unwrap();
        request(dir.path(), &serde_json::json!({"mark": "start"})).unwrap();
        let mut offset = 0;
        assert_eq!(read_requests(dir.path(), &mut offset).len(), 1);
        assert!(read_requests(dir.path(), &mut offset).is_empty());
        let mut f = std::fs::OpenOptions::new()
            .append(true)
            .open(dir.path().join(REQUESTS_FILE))
            .unwrap();
        f.write_all(b"{\"stop\":").unwrap();
        assert!(read_requests(dir.path(), &mut offset).is_empty());
        f.write_all(b"true}\n").unwrap();
        assert_eq!(read_requests(dir.path(), &mut offset)[0]["stop"], true);
    }

    #[test]
    fn a_frozen_session_survives_rotation() {
        let dir = tempfile::tempdir().unwrap();
        let mut j = journal(200, 1000);
        let mut sp = spool(dir.path());
        // One line per read: segments of four lines, the ninth in the open segment.
        for i in 0..9 {
            sp.push(&mut j, line(i).as_bytes(), 1).unwrap();
        }
        // The journal as the collector saves it: the open segment may grow after it.
        let save = |j: &Journal| {
            std::fs::write(
                dir.path().join(JOURNAL_FILE),
                serde_json::to_string(j).unwrap(),
            )
            .unwrap();
        };
        save(&j);
        let open = j.segments.last().unwrap().clone();
        assert!(!open.sealed);
        sp.push(&mut j, line(9).as_bytes(), 2).unwrap();
        let (frozen, snap) = freeze(dir.path()).unwrap();
        assert_eq!(frozen.segments.len(), 3);
        assert_eq!(frozen.name, "snap-0001");
        let tail = frozen.segments.last().unwrap();
        assert!(tail.partial);
        assert_eq!(
            std::fs::read(snap.join(&tail.file)).unwrap().len() as u64,
            open.bytes,
            "the tail is cut where the journal was saved"
        );
        let kept: Vec<(String, Vec<u8>)> = frozen
            .segments
            .iter()
            .map(|s| (s.file.clone(), std::fs::read(snap.join(&s.file)).unwrap()))
            .collect();
        // Much more data: every frozen segment is rotated away from the session.
        for i in 10..80 {
            sp.push(&mut j, line(i).as_bytes(), 3).unwrap();
        }
        for (file, bytes) in &kept {
            assert!(!dir.path().join(file).exists(), "{file} not rotated");
            assert_eq!(&std::fs::read(snap.join(file)).unwrap(), bytes);
        }
        // A second snapshot after the rotation records the deleted segments as gaps.
        save(&j);
        let (second, _) = freeze(dir.path()).unwrap();
        assert_eq!(second.name, "snap-0002");
        assert!(
            second
                .gaps
                .iter()
                .any(|g| g.kind == GapKind::Rotated && g.offset == 0)
        );
        assert_eq!(
            second.segments[0].start,
            second
                .gaps
                .iter()
                .filter(|g| g.kind == GapKind::Rotated)
                .map(|g| g.bytes)
                .sum::<u64>()
        );
    }

    /// A journal naming a segment outside its session is refused: neither status nor a
    /// snapshot ever reads or copies that path.
    /// A connection given up without a stop (an error in the session) ends its program.
    #[test]
    fn a_connection_given_up_stops_its_program() {
        let dir = tempfile::tempdir().unwrap();
        let options = LiveOptions {
            source: LiveSource::File {
                path: dir.path().join("unused.log"),
            },
            dir: dir.path().to_path_buf(),
            session: "live_0000000000000000".into(),
            segment_bytes: 4096,
            max_bytes: 8192,
            duration: None,
            format: None,
            queue_chunks: 1,
            conditions: BTreeMap::new(),
            sealed: None,
            started: None,
        };
        #[cfg(windows)]
        let (program, args) = ("ping", vec!["-n", "60", "127.0.0.1"]);
        #[cfg(not(windows))]
        let (program, args) = ("sleep", vec!["60"]);
        let args: Vec<OsString> = args.into_iter().map(OsString::from).collect();
        let stderr = Arc::new(AtomicU64::new(0));
        let started = Instant::now();
        let mut c = connect(&options, OsStr::new(program), &args, "", &stderr, None).unwrap();
        assert!(
            c.child.try_wait().unwrap().is_none(),
            "{program} still runs"
        );
        c.stop_now();
        assert!(c.status.is_some());
        assert!(c.child.try_wait().unwrap().is_some());
        assert!(started.elapsed() < Duration::from_secs(20));
    }

    #[test]
    fn forged_segment_names_are_refused() {
        let outside = tempfile::tempdir().unwrap();
        std::fs::write(outside.path().join("secret.txt"), "secret\n").unwrap();
        let dir = tempfile::tempdir().unwrap();
        let mut j = journal(200, 1000);
        let mut sp = spool(dir.path());
        sp.push(&mut j, line(0).as_bytes(), 1).unwrap();
        let absolute = outside
            .path()
            .join("secret.txt")
            .to_string_lossy()
            .into_owned();
        for name in [
            "../secret.txt".to_owned(),
            "seg-000001.log/../../secret.txt".to_owned(),
            "seg-1.log".to_owned(),
            "seg-000001.log.tmp".to_owned(),
            absolute,
        ] {
            let mut forged = j.clone();
            forged.segments[0].file = name.clone();
            std::fs::write(
                dir.path().join(JOURNAL_FILE),
                serde_json::to_string(&forged).unwrap(),
            )
            .unwrap();
            let error = read_journal(dir.path()).unwrap_err().to_string();
            assert!(error.contains("refused"), "{name}: {error}");
            assert!(freeze(dir.path()).is_err(), "{name}");
        }
        assert!(!dir.path().join(SNAPSHOTS_DIR).exists());
        assert!(is_segment_name("seg-000001.log") && is_segment_name("seg-1000000.log"));
    }

    proptest::proptest! {
        #![proptest_config(proptest::prelude::ProptestConfig::with_cases(300))]

        /// A damaged journal (bytes overwritten or cut) is read or refused, never a panic,
        /// and a snapshot of it stays inside the session directory.
        #[test]
        fn a_damaged_journal_is_read_or_refused(
            at in proptest::prelude::any::<usize>(),
            bytes in proptest::collection::vec(proptest::prelude::any::<u8>(), 0..12),
            cut in proptest::prelude::any::<bool>(),
        ) {
            let dir = tempfile::tempdir().unwrap();
            let mut j = journal(200, 1000);
            let mut sp = spool(dir.path());
            for i in 0..12 {
                sp.push(&mut j, line(i).as_bytes(), 1).unwrap();
            }
            j.markers.push(Marker {
                label: "step".into(),
                offset: 10,
                requested_ms: 1,
                recorded_ms: 1,
            });
            let mut text = serde_json::to_vec(&j).unwrap();
            let at = at % text.len();
            if cut {
                text.truncate(at);
            } else {
                let end = (at + bytes.len()).min(text.len());
                text[at..end].copy_from_slice(&bytes[..end - at]);
            }
            std::fs::write(dir.path().join(JOURNAL_FILE), &text).unwrap();
            if read_journal(dir.path()).is_ok()
                && let Ok((_, snap)) = freeze(dir.path())
            {
                proptest::prop_assert!(snap.starts_with(dir.path()));
            }
        }
    }

    #[test]
    fn a_followed_file_tells_truncation_from_replacement() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("app.log");
        let mut buffer = vec![0u8; 1024];
        std::fs::write(&path, "first line\nsecond line\n").unwrap();
        let mut f = Followed::open(&path, false).unwrap();
        while f.read(&mut buffer).unwrap() > 0 {}
        assert_eq!(f.change().unwrap(), Change::None);
        // Truncated, then written again past the position read: still a truncation.
        std::fs::write(&path, "another start, longer than the whole file was\n").unwrap();
        assert_eq!(f.change().unwrap(), Change::Truncated);

        let mut f = Followed::open(&path, false).unwrap();
        while f.read(&mut buffer).unwrap() > 0 {}
        std::fs::rename(&path, dir.path().join("app.log.1")).unwrap();
        // Renamed away, not replaced yet: the writer may still append to it.
        assert_eq!(f.change().unwrap(), Change::None);
        std::fs::write(&path, "new file\n").unwrap();
        assert_eq!(f.change().unwrap(), Change::Replaced);
    }

    #[test]
    fn sealed_segments_are_announced() {
        let dir = tempfile::tempdir().unwrap();
        let mut j = journal(200, 1 << 20);
        let mut sp = spool(dir.path());
        let (tx, rx) = std::sync::mpsc::channel();
        sp.sealed = Some(tx);
        let text: String = (0..20).map(line).collect();
        sp.push(&mut j, text.as_bytes(), 1).unwrap();
        sp.push(&mut j, line(20).as_bytes(), 1).unwrap();
        sp.seal(&mut j).unwrap();
        let announced: Vec<PathBuf> = rx.try_iter().collect();
        assert_eq!(announced.len(), j.segments.len());
        assert!(announced.iter().all(|p| p.exists()));
    }

    #[test]
    fn ssh_runs_a_fixed_script_with_checked_arguments() {
        let args = ssh_follow_args(
            "admin@box-1",
            &RemoteTarget::File("/var/log/app 1.log".into()),
            None,
        )
        .unwrap();
        let args: Vec<String> = args
            .iter()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        assert_eq!(args[..9], SSH_OPTIONS);
        assert_eq!(args[9], "admin@box-1");
        assert_eq!(
            args[10],
            format!(
                "{REMOTE_SCRIPT_HEAD}tail -F -n 0 -- \"/var/log/app 1.log\"{REMOTE_SCRIPT_TAIL}"
            )
        );
        assert_eq!(args.len(), 11);
        // The script holds no character the login shell would read inside single quotes.
        let script = &args[10]["sh -c '".len()..args[10].len() - 1];
        assert!(!script.contains(['\'', '\\', '`']), "{script}");

        let journal = ssh_follow_args(
            "box",
            &RemoteTarget::Journal {
                unit: Some("worker@1.service".into()),
            },
            None,
        )
        .unwrap();
        assert!(journal[10].to_string_lossy().contains(
            "journalctl --follow --output=json --since=now --quiet --unit=\"worker@1.service\" &"
        ));
    }

    #[test]
    fn unsafe_remote_arguments_are_refused() {
        let file = |p: &str| RemoteTarget::File(p.into());
        for (host, target) in [
            ("-oProxyCommand=x", file("/a.log")),
            ("box;reboot", file("/a.log")),
            ("", file("/a.log")),
            ("box", file("a.log")),
            ("box", file("/var/log/it's.log")),
            ("box", file("/var/log/$HOME.log")),
            ("box", file("/var/log/a\"b.log")),
            ("box", file("/var/log/a\\b.log")),
            ("box", file("/var/log/`id`.log")),
            ("box", file("/var/log/caf\u{e9}.log")),
            ("box", file("/var/log/a\nb.log")),
            (
                "box",
                RemoteTarget::Journal {
                    unit: Some("--all".into()),
                },
            ),
            (
                "box",
                RemoteTarget::Journal {
                    unit: Some("a b".into()),
                },
            ),
        ] {
            let result = ssh_follow_args(host, &target, None);
            assert!(
                matches!(result, Err(Error::InvalidQuery(_))),
                "{host} {target:?}: {result:?}"
            );
        }
    }

    #[test]
    fn a_reconnected_journal_resumes_after_the_last_cursor_taken() {
        let dir = tempfile::tempdir().unwrap();
        let mut sp = spool(dir.path());
        let mut j = journal(1 << 20, 4 << 20);
        let entry =
            |i: u32| format!("{{\"MESSAGE\":\"job {i}\",\"__CURSOR\":\"s=1a;i={i:x};b=2b\"}}\n");
        let text = format!("{}{}", entry(1), entry(2));
        // The third entry is cut: its cursor is not taken until its line ends.
        let cut = format!("{text}{}", &entry(3)[..20]);
        sp.push(&mut j, cut.as_bytes(), 1).unwrap();
        assert_eq!(sp.cursor.as_deref(), Some("s=1a;i=2;b=2b"));

        let args = ssh_follow_args(
            "box",
            &RemoteTarget::Journal { unit: None },
            sp.cursor.as_deref(),
        )
        .unwrap();
        assert!(
            args[10].to_string_lossy().contains(
                "journalctl --follow --output=json --after-cursor=\"s=1a;i=2;b=2b\" --quiet &"
            ),
            "{args:?}"
        );
        // A cursor in another format is never sent to the remote shell.
        let odd = ssh_follow_args(
            "box",
            &RemoteTarget::Journal { unit: None },
            Some("s=1a;i=2 $(id)"),
        );
        assert!(matches!(odd, Err(Error::InvalidQuery(_))), "{odd:?}");
        assert_eq!(journal_cursor(b"{\"MESSAGE\":\"no cursor\"}\n"), None);
    }

    #[test]
    fn the_clock_probe_reads_date_and_its_resolution() {
        assert_eq!(
            parse_remote_time("1796645025.123456789\n"),
            Some((1_796_645_025_123_456_789, 1))
        );
        // `%N` left as is, or as `N`: the time is known to the second.
        for line in ["1796645025.%N", "1796645025.N", "1796645025"] {
            assert_eq!(
                parse_remote_time(line),
                Some((1_796_645_025_500_000_000, 1_000_000_000)),
                "{line}"
            );
        }
        for bad in ["", "now", "-5.000000000", "17966.45025.1", "x.123456789"] {
            assert_eq!(parse_remote_time(bad), None, "{bad}");
        }
        assert_eq!(parse_utc_offset("+0100"), Some(3600));
        assert_eq!(parse_utc_offset("-0530\n"), Some(-19_800));
        assert_eq!(parse_utc_offset("+0000"), Some(0));
        for bad in ["0100", "+01:00", "+2500", "CET"] {
            assert_eq!(parse_utc_offset(bad), None, "{bad}");
        }
        let args = ssh_clock_args("box").unwrap();
        assert_eq!(args[..9], SSH_OPTIONS.map(OsString::from));
        assert_eq!(args[9], "box");
        assert_eq!(args[10], CLOCK_PROBE_SCRIPT);
        assert!(ssh_clock_args("-oProxyCommand=x").is_err());
    }

    /// The start signal comes once the journal exists, so that a printed session id is
    /// always found; a source that cannot be opened never signals.
    #[test]
    fn a_session_signals_its_start_after_its_journal() {
        let dir = tempfile::tempdir().unwrap();
        let log = dir.path().join("app.log");
        std::fs::write(
            &log, "one
",
        )
        .unwrap();
        let session = dir.path().join("session");
        std::fs::create_dir(&session).unwrap();
        let options = |path: PathBuf, started| LiveOptions {
            source: LiveSource::File { path },
            dir: session.clone(),
            session: "live_0000000000000000".into(),
            segment_bytes: 4096,
            max_bytes: 8192,
            duration: Some(Duration::from_millis(300)),
            format: None,
            queue_chunks: 1,
            conditions: BTreeMap::new(),
            sealed: None,
            started: Some(started),
        };

        let (started, on_start) = std::sync::mpsc::channel();
        let followed = options(log, started);
        let worker = std::thread::spawn(move || follow(&followed, &CancelToken::new()));
        on_start.recv().unwrap();
        assert!(session.join(JOURNAL_FILE).exists());
        assert!(worker.join().unwrap().is_ok());

        let (started, on_start) = std::sync::mpsc::channel();
        assert!(
            follow(
                &options(dir.path().join("missing.log"), started),
                &CancelToken::new()
            )
            .is_err()
        );
        assert!(on_start.recv().is_err());
    }
}
