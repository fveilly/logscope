//! Live ADB collection (M12, spec section 13.4): `adb -s SERIAL logcat -v threadtime
//! [-b all]` followed into a segmented, rotating spool, until a stop request, a duration, a
//! cancellation or the loss of the device.
//!
//! - **Segments:** `seg-000001.log`, ... in the session directory. A segment is sealed once it
//!   holds `segment_bytes`, always at a line end.
//! - **Quota:** beyond `max_bytes` kept, the oldest sealed segments are deleted; each one is
//!   recorded as a `rotated` gap with its byte range.
//! - **Backpressure:** the pipe reader never waits for the disk. It hands chunks to the writer
//!   through a bounded queue; a chunk that does not fit is dropped and counted, and the
//!   writer records a `backpressure` gap and resumes at the next line.
//! - **Reconnection:** when `logcat` ends (device unplugged, rebooted, adb server restarted),
//!   a `disconnected` gap is opened and the device list is polled until the device is back in
//!   the `device` state. The new `logcat` replays the device's buffer first: lines up to the
//!   last time already captured are skipped, so the spool holds each line once.
//! - **Requests:** another process appends JSON lines to `requests.jsonl`: `{"mark": label}`
//!   records a marker at the current position, `{"stop": true}` ends the session.
//! - **Journal:** `session.json` (replaced atomically, at least every second) holds the state,
//!   segments, gaps and markers. `stderr.log` keeps the first MiB of `logcat`'s stderr.
//!
//! The only device command is the fixed `logcat` above, plus `adb devices -l` to reconnect:
//! no `logcat -c`, no shell.

use std::collections::BTreeMap;
use std::ffi::{OsStr, OsString};
use std::fs::File;
use std::io::{ErrorKind, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender, SyncSender, TrySendError};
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

#[derive(Debug, Clone)]
pub struct LiveOptions {
    pub adb: OsString,
    pub serial: String,
    pub all_buffers: bool,
    /// Session directory, created (private) by the caller.
    pub dir: PathBuf,
    pub session: String,
    pub segment_bytes: u64,
    /// Bytes kept in segments; at least two segments.
    pub max_bytes: u64,
    pub duration: Option<Duration>,
    /// How long a lost device is waited for.
    pub reconnect_timeout: Duration,
    /// Chunks of 64 KiB the queue between the reader and the writer holds.
    pub queue_chunks: usize,
    pub conditions: BTreeMap<String, String>,
    /// Receives the path of each segment once sealed (incremental indexing).
    pub sealed: Option<Sender<PathBuf>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionState {
    Running,
    Reconnecting,
    Stopped,
    DeviceLost,
    Failed,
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
    pub serial: String,
    /// The `adb` arguments of the followed command.
    pub command: Vec<String>,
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
    pub connections: u32,
    pub stderr_bytes: u64,
    pub segments: Vec<Segment>,
    pub gaps: Vec<Gap>,
    pub markers: Vec<Marker>,
}

impl Journal {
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
    let live = matches!(
        journal.state,
        SessionState::Running | SessionState::Reconnecting
    );
    let interrupted = live && now_unix_ms() - journal.updated_at_ms > STALE_AFTER_MS;
    Ok((journal, interrupted))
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
    Chunk(Vec<u8>),
    End,
}

/// Reads the pipe into the queue; a chunk the queue cannot take is dropped and counted.
fn pump(mut pipe: impl Read, tx: SyncSender<Message>, dropped: Arc<AtomicU64>) {
    let mut buffer = vec![0u8; CHUNK_SIZE];
    loop {
        let n = match pipe.read(&mut buffer) {
            Ok(0) => break,
            Ok(n) => n,
            Err(e) if e.kind() == ErrorKind::Interrupted => continue,
            Err(_) => break,
        };
        match tx.try_send(Message::Chunk(buffer[..n].to_vec())) {
            Ok(()) => {}
            Err(TrySendError::Full(_)) => {
                dropped.fetch_add(n as u64, Ordering::SeqCst);
            }
            Err(TrySendError::Disconnected(_)) => return,
        }
    }
    let _ = tx.send(Message::End);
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
    rx: Receiver<Message>,
    dropped: Arc<AtomicU64>,
    dropped_seen: u64,
    received: u64,
}

fn connect(options: &LiveOptions, program: &OsStr, stderr: &Arc<AtomicU64>) -> Result<Connection> {
    let shown = program.to_string_lossy().into_owned();
    let mut child = Command::new(program)
        .args(logcat_follow_args(&options.serial, options.all_buffers))
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| match e.kind() {
            ErrorKind::NotFound => Error::NotFound(format!(
                "`{shown}` not found: install the Android platform tools or give the adb path"
            )),
            _ => Error::io(&shown, e),
        })?;
    let (Some(out), Some(err)) = (child.stdout.take(), child.stderr.take()) else {
        let _ = child.kill();
        return Err(Error::Internal("child pipes missing".into()));
    };
    let (tx, rx) = mpsc::sync_channel(options.queue_chunks.max(1));
    let dropped = Arc::new(AtomicU64::new(0));
    let reader_dropped = dropped.clone();
    std::thread::spawn(move || pump(out, tx, reader_dropped));
    let path = options.dir.join(STDERR_FILE);
    let total = stderr.clone();
    std::thread::spawn(move || keep_stderr(err, path, total));
    Ok(Connection {
        child,
        rx,
        dropped,
        dropped_seen: 0,
        received: 0,
    })
}

/// Why the session ends.
enum End {
    Stop(String),
    Lost(String),
    Failed(String),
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
        let dropped = c.dropped.load(Ordering::SeqCst);
        if dropped > c.dropped_seen {
            let bytes = dropped - c.dropped_seen;
            c.dropped_seen = dropped;
            self.journal.received += bytes;
            let gap = Gap {
                kind: GapKind::Backpressure,
                offset: self.journal.written,
                bytes,
                at_ms: now,
                until_ms: None,
                detail: "the writer was behind: chunks were dropped".into(),
            };
            self.spool.break_line(&mut self.journal, gap, true);
        }
        match message {
            Message::Chunk(bytes) => {
                c.received += bytes.len() as u64;
                self.journal.received += bytes.len() as u64;
                self.spool.push(&mut self.journal, &bytes, now)?;
                Ok(true)
            }
            Message::End => Ok(false),
        }
    }

    /// Follows one connection until it ends or the session is asked to end.
    fn follow(&mut self, mut c: Connection) -> Result<(Option<End>, u64, Option<i32>)> {
        loop {
            match c.rx.recv_timeout(TICK) {
                Ok(message) => {
                    if !self.take(&mut c, message)? {
                        let code = c.child.wait().ok().and_then(|s| s.code());
                        return Ok((None, c.received, code));
                    }
                }
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => {
                    let code = c.child.wait().ok().and_then(|s| s.code());
                    return Ok((None, c.received, code));
                }
            }
            // A busy stream is not slowed down by a look at the requests per chunk.
            if self.last_check.elapsed() < TICK {
                continue;
            }
            if let Some(end) = self.housekeeping()? {
                let _ = c.child.kill();
                let _ = c.child.wait();
                // What was read before the stop.
                let deadline = Instant::now() + Duration::from_millis(500);
                while let Ok(message) =
                    c.rx.recv_timeout(deadline.saturating_duration_since(Instant::now()))
                {
                    if !self.take(&mut c, message)? {
                        break;
                    }
                }
                return Ok((Some(end), c.received, None));
            }
        }
    }

    /// Polls the device list until the device is usable again.
    fn wait_for_device(&mut self, program: &OsStr) -> Result<Option<End>> {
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
                        .any(|d| d.serial == self.options.serial && d.state == "device")
                {
                    return Ok(None);
                }
            }
            if since.elapsed() >= self.options.reconnect_timeout {
                return Ok(Some(End::Lost(format!(
                    "device `{}` not back after {} s",
                    self.options.serial,
                    self.options.reconnect_timeout.as_secs()
                ))));
            }
            std::thread::sleep(TICK);
        }
    }
}

/// Follows the device until the session ends; returns the final journal. Errors are spool
/// failures, or an `adb` that cannot be started at all.
pub fn follow(options: &LiveOptions, cancel: &CancelToken) -> Result<Journal> {
    #[cfg(windows)]
    let program: OsString = match crate::resolve_windows(
        &options.adb,
        std::env::var_os("PATH").as_deref(),
        std::env::var_os("PATHEXT").as_deref(),
    ) {
        crate::Resolved::Program(p) => p.into_os_string(),
        crate::Resolved::Refused(reason) => return Err(Error::InvalidQuery(reason)),
    };
    #[cfg(not(windows))]
    let program = options.adb.clone();
    let now = now_unix_ms();
    let mut command = vec!["adb".to_owned()];
    command.extend(
        logcat_follow_args(&options.serial, options.all_buffers)
            .iter()
            .map(|a| a.to_string_lossy().into_owned()),
    );
    let mut s = Session {
        options,
        cancel,
        journal: Journal {
            schema_version: JOURNAL_SCHEMA_VERSION,
            session: options.session.clone(),
            serial: options.serial.clone(),
            command,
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
        },
        started: Instant::now(),
        requests_offset: 0,
        last_save: Instant::now(),
        last_check: Instant::now(),
        stderr: Arc::new(AtomicU64::new(0)),
    };
    s.save()?;
    let mut empty = 0;
    let end = loop {
        let connection = connect(options, &program, &s.stderr)?;
        s.journal.connections += 1;
        s.journal.state = SessionState::Running;
        s.save()?;
        let (end, received, code) = s.follow(connection)?;
        if let Some(end) = end {
            break end;
        }
        empty = if received == 0 { empty + 1 } else { 0 };
        if empty >= MAX_EMPTY_CONNECTIONS {
            break End::Failed(format!(
                "logcat ended {empty} times in a row without output (exit code {code:?}); see {STDERR_FILE}"
            ));
        }
        let now = now_unix_ms();
        let gap = Gap {
            kind: GapKind::Disconnected,
            offset: s.journal.written,
            bytes: 0,
            at_ms: now,
            until_ms: None,
            detail: format!("logcat ended (exit code {code:?})"),
        };
        s.spool.break_line(&mut s.journal, gap, false);
        s.journal.state = SessionState::Reconnecting;
        s.save()?;
        if let Some(end) = s.wait_for_device(&program)? {
            break end;
        }
        if let Some(gap) = s.journal.gaps.last_mut() {
            gap.until_ms = Some(now_unix_ms());
        }
        s.spool.replay = s.spool.last_time.clone().map(|time| Replay {
            time,
            lines: s.spool.last_lines.clone(),
        });
    };
    // A last line without its end is still evidence.
    let carry = std::mem::take(&mut s.spool.carry);
    let tail = s.spool.filter(&mut s.journal, &carry);
    s.spool.write(&mut s.journal, &tail, now_unix_ms())?;
    s.spool.seal(&mut s.journal)?;
    let (state, reason) = match end {
        End::Stop(r) => (SessionState::Stopped, r),
        End::Lost(r) => (SessionState::DeviceLost, r),
        End::Failed(r) => (SessionState::Failed, r),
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
    pub serial: String,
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
        serial: journal.serial.clone(),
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
            serial: "x".into(),
            command: Vec::new(),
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
    fn a_full_queue_drops_and_counts() {
        let (tx, rx) = mpsc::sync_channel(1);
        let dropped = Arc::new(AtomicU64::new(0));
        let counter = dropped.clone();
        // A reader of a slice gets whole chunks: the first is queued, the nine others do not
        // fit while nothing reads the queue.
        let reader =
            std::thread::spawn(move || pump(&vec![b'x'; 10 * CHUNK_SIZE][..], tx, counter));
        let deadline = Instant::now() + Duration::from_secs(10);
        while dropped.load(Ordering::SeqCst) < 9 * CHUNK_SIZE as u64 && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(dropped.load(Ordering::SeqCst), 9 * CHUNK_SIZE as u64);
        assert!(matches!(rx.recv().unwrap(), Message::Chunk(c) if c.len() == CHUNK_SIZE));
        assert!(matches!(rx.recv().unwrap(), Message::End));
        reader.join().unwrap();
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

    #[test]
    fn sealed_segments_are_announced() {
        let dir = tempfile::tempdir().unwrap();
        let mut j = journal(200, 1 << 20);
        let mut sp = spool(dir.path());
        let (tx, rx) = mpsc::channel();
        sp.sealed = Some(tx);
        let text: String = (0..20).map(line).collect();
        sp.push(&mut j, text.as_bytes(), 1).unwrap();
        sp.push(&mut j, line(20).as_bytes(), 1).unwrap();
        sp.seal(&mut j).unwrap();
        let announced: Vec<PathBuf> = rx.try_iter().collect();
        assert_eq!(announced.len(), j.segments.len());
        assert!(announced.iter().all(|p| p.exists()));
    }
}
