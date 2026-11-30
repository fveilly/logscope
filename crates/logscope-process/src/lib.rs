//! Explicit command execution and stdout/stderr capture (`logscope run`, spec section 11.4,
//! ADR-0014).
//!
//! The program is started from its native argument list (no shell), with the inherited
//! working directory and environment and a closed stdin. Both pipes are drained concurrently
//! in bounded chunks into append-only spool files, so a chatty stream never blocks the other
//! and memory stays flat. Every chunk gets a global receive sequence. Beyond the per-stream
//! quota, bytes are still drained (the process is never blocked) but discarded, and the
//! stream is marked partial with the missing range.
//!
//! On Unix the child leads its own process group: a timeout or a cancellation signals the
//! whole group (SIGTERM, then SIGKILL after a grace period), and descendants that keep the
//! pipes open after the child exits are terminated too. On Windows (M6.2) only the child
//! itself is killed; a descendant holding a pipe makes the capture partial instead of
//! blocking.

use std::ffi::OsString;
use std::fs::File;
use std::io::{ErrorKind, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use logscope_model::process::{ByteRange, ProcessOutcome, StreamKind};
use logscope_model::{CancelToken, Error, Result};

/// Schema version of the data serialised by this component.
pub const SCHEMA_VERSION: u32 = 1;
/// Read size of the pipe readers.
pub const CHUNK_SIZE: usize = 64 * 1024;
/// Exit code of a timed-out command (as `timeout(1)`).
pub const EXIT_TIMEOUT: i32 = 124;
/// The wrapper failed before or during the launch (spool, registry, configuration).
pub const EXIT_WRAPPER: i32 = 125;
/// The program exists but cannot be executed.
pub const EXIT_NOT_EXECUTABLE: i32 = 126;
/// The program was not found.
pub const EXIT_NOT_FOUND: i32 = 127;
/// Exit code of a cancelled command (128 + SIGINT, as a shell).
pub const EXIT_CANCELLED: i32 = 130;

/// What to run and how.
#[derive(Debug, Clone)]
pub struct RunOptions {
    pub program: OsString,
    pub args: Vec<OsString>,
    /// Directory receiving `stdout.log` and `stderr.log` (created by the caller, private).
    pub spool_dir: PathBuf,
    pub timeout: Option<Duration>,
    /// Bytes kept per stream; beyond, bytes are drained and discarded.
    pub max_stream_bytes: u64,
    /// Time given to the process group between SIGTERM and SIGKILL, and to descendants
    /// holding the pipes after the child exits.
    pub grace: Duration,
}

/// What happened to one stream.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StreamResult {
    pub stream: StreamKind,
    pub path: PathBuf,
    /// Bytes written to the spool.
    pub captured: u64,
    /// Bytes read from the pipe (captured + discarded).
    pub emitted: u64,
    pub chunks: u64,
    pub first_receive_seq: Option<u64>,
    pub last_receive_seq: Option<u64>,
    /// Reasons the stream is incomplete (quota, disk error, read error, descendants).
    pub problems: Vec<String>,
    pub missing: Vec<ByteRange>,
}

impl StreamResult {
    pub fn complete(&self) -> bool {
        self.problems.is_empty()
    }
}

/// A finished run.
#[derive(Debug, Clone)]
pub struct RunResult {
    pub outcome: ProcessOutcome,
    pub started_at_unix_ms: i64,
    pub finished_at_unix_ms: i64,
    pub stdout: StreamResult,
    pub stderr: StreamResult,
}

impl RunResult {
    /// Exit code of the wrapper: the command's own code, `128 + N` for signal N, 124 on
    /// timeout, 130 when cancelled, 125/126/127 when the launch failed.
    pub fn exit_code(&self) -> i32 {
        exit_code(&self.outcome)
    }
}

/// Wrapper exit code of an outcome (spec section 11.4).
pub fn exit_code(outcome: &ProcessOutcome) -> i32 {
    match outcome {
        ProcessOutcome::Exited { code } => *code,
        ProcessOutcome::Signaled { signal, .. } => 128 + signal,
        ProcessOutcome::TimedOut { .. } => EXIT_TIMEOUT,
        ProcessOutcome::Cancelled => EXIT_CANCELLED,
        ProcessOutcome::FailedToStart { reason } if reason.starts_with("not found") => {
            EXIT_NOT_FOUND
        }
        ProcessOutcome::FailedToStart { reason } if reason.starts_with("not executable") => {
            EXIT_NOT_EXECUTABLE
        }
        ProcessOutcome::FailedToStart { .. } | ProcessOutcome::Unknown => EXIT_WRAPPER,
    }
}

pub fn now_unix_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

/// Spool file of a stream.
pub fn spool_path(spool_dir: &Path, stream: StreamKind) -> PathBuf {
    spool_dir.join(match stream {
        StreamKind::Stdout => "stdout.log",
        StreamKind::Stderr => "stderr.log",
    })
}

fn signal_name(signal: i32) -> String {
    match signal {
        1 => "SIGHUP".into(),
        2 => "SIGINT".into(),
        3 => "SIGQUIT".into(),
        4 => "SIGILL".into(),
        6 => "SIGABRT".into(),
        7 => "SIGBUS".into(),
        8 => "SIGFPE".into(),
        9 => "SIGKILL".into(),
        11 => "SIGSEGV".into(),
        13 => "SIGPIPE".into(),
        14 => "SIGALRM".into(),
        15 => "SIGTERM".into(),
        n => format!("signal {n}"),
    }
}

fn outcome_of(status: ExitStatus) -> ProcessOutcome {
    if let Some(code) = status.code() {
        return ProcessOutcome::Exited { code };
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::ExitStatusExt;
        if let Some(signal) = status.signal() {
            return ProcessOutcome::Signaled {
                signal,
                description: signal_name(signal),
            };
        }
    }
    let _ = signal_name;
    ProcessOutcome::Unknown
}

/// Sends `signal` to the process group led by `pid` (Unix).
#[cfg(unix)]
fn signal_group(pid: u32, signal: i32) {
    let Ok(pgid) = libc::pid_t::try_from(pid) else {
        return;
    };
    // SAFETY: `killpg` only sends a signal and touches no memory. The group is the one the
    // child created at spawn (`process_group(0)`), so its id is the child's pid; an already
    // exited group yields ESRCH, which is ignored. ADR-0008 allows this local exception.
    #[allow(unsafe_code)]
    unsafe {
        libc::killpg(pgid, signal);
    }
}

/// Stops the child (and its group on Unix): SIGTERM, grace, then SIGKILL.
fn terminate(child: &mut Child, grace: Duration) -> Option<ExitStatus> {
    #[cfg(unix)]
    {
        signal_group(child.id(), libc::SIGTERM);
        let deadline = Instant::now() + grace;
        while Instant::now() < deadline {
            if let Ok(Some(status)) = child.try_wait() {
                signal_group(child.id(), libc::SIGKILL);
                return Some(status);
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        signal_group(child.id(), libc::SIGKILL);
    }
    #[cfg(not(unix))]
    {
        let _ = grace;
        let _ = child.kill();
    }
    child.wait().ok()
}

/// Drains one pipe into its spool file.
fn drain(
    mut pipe: impl Read,
    mut file: File,
    stream: StreamKind,
    path: PathBuf,
    seq: Arc<AtomicU64>,
    max: u64,
) -> StreamResult {
    let mut result = StreamResult {
        stream,
        path,
        captured: 0,
        emitted: 0,
        chunks: 0,
        first_receive_seq: None,
        last_receive_seq: None,
        problems: Vec::new(),
        missing: Vec::new(),
    };
    let mut buffer = vec![0u8; CHUNK_SIZE];
    let mut write_failed = false;
    loop {
        let n = match pipe.read(&mut buffer) {
            Ok(0) => break,
            Ok(n) => n,
            Err(e) if e.kind() == ErrorKind::Interrupted => continue,
            Err(e) => {
                result.problems.push(format!("read error: {e}"));
                break;
            }
        };
        let s = seq.fetch_add(1, Ordering::SeqCst);
        result.first_receive_seq.get_or_insert(s);
        result.last_receive_seq = Some(s);
        result.chunks += 1;
        let start = result.emitted;
        result.emitted += n as u64;
        // Kept part of this chunk: within the quota and while the disk accepts it.
        let room = max.saturating_sub(result.captured);
        let keep = if write_failed {
            0
        } else {
            (n as u64).min(room) as usize
        };
        let mut written = 0;
        if keep > 0 {
            match file.write_all(&buffer[..keep]) {
                Ok(()) => {
                    result.captured += keep as u64;
                    written = keep;
                }
                Err(e) => {
                    write_failed = true;
                    result.problems.push(format!("spool write failed: {e}"));
                }
            }
        }
        if written < n {
            let from = start + written as u64;
            match result.missing.last_mut() {
                Some(last) if last.end == from => last.end = result.emitted,
                _ => result.missing.push(ByteRange {
                    start: from,
                    end: result.emitted,
                }),
            }
        }
    }
    if result.emitted > result.captured && !write_failed {
        result.problems.push(format!(
            "quota of {max} bytes reached; the rest was drained and discarded"
        ));
    }
    if let Err(e) = file.sync_all() {
        result.problems.push(format!("spool sync failed: {e}"));
    }
    result
}

/// Starts the program and captures both streams until it ends, times out or is cancelled.
///
/// Errors are wrapper failures before the launch (spool files): the program is then not
/// started. A program that cannot start is not an error: its outcome is `FailedToStart`.
pub fn run(options: &RunOptions, cancel: &CancelToken) -> Result<RunResult> {
    let started_at = now_unix_ms();
    let open = |stream| -> Result<(File, PathBuf)> {
        let path = spool_path(&options.spool_dir, stream);
        let file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
            .map_err(|e| Error::io(&path, e))?;
        Ok((file, path))
    };
    // The spool must exist before the launch: a command is never run without its capture.
    let (out_file, out_path) = open(StreamKind::Stdout)?;
    let (err_file, err_path) = open(StreamKind::Stderr)?;

    let mut command = Command::new(&options.program);
    command
        .args(&options.args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        command.process_group(0);
    }
    let empty = |stream, path| StreamResult {
        stream,
        path,
        captured: 0,
        emitted: 0,
        chunks: 0,
        first_receive_seq: None,
        last_receive_seq: None,
        problems: Vec::new(),
        missing: Vec::new(),
    };
    let mut child = match command.spawn() {
        Ok(child) => child,
        Err(e) => {
            let reason = match e.kind() {
                ErrorKind::NotFound => format!("not found: {e}"),
                ErrorKind::PermissionDenied => format!("not executable: {e}"),
                _ => format!("launch failed: {e}"),
            };
            return Ok(RunResult {
                outcome: ProcessOutcome::FailedToStart { reason },
                started_at_unix_ms: started_at,
                finished_at_unix_ms: now_unix_ms(),
                stdout: empty(StreamKind::Stdout, out_path),
                stderr: empty(StreamKind::Stderr, err_path),
            });
        }
    };

    let seq = Arc::new(AtomicU64::new(0));
    let (tx, rx) = mpsc::channel();
    let spawn_reader = |pipe: Option<Box<dyn Read + Send>>, file, stream, path| {
        let tx = tx.clone();
        let seq = seq.clone();
        let max = options.max_stream_bytes;
        std::thread::spawn(move || {
            let pipe = pipe.unwrap_or_else(|| Box::new(std::io::empty()));
            let _ = tx.send(drain(pipe, file, stream, path, seq, max));
        });
    };
    spawn_reader(
        child
            .stdout
            .take()
            .map(|p| Box::new(p) as Box<dyn Read + Send>),
        out_file,
        StreamKind::Stdout,
        out_path.clone(),
    );
    spawn_reader(
        child
            .stderr
            .take()
            .map(|p| Box::new(p) as Box<dyn Read + Send>),
        err_file,
        StreamKind::Stderr,
        err_path.clone(),
    );
    drop(tx);

    let launched = Instant::now();
    let outcome = loop {
        match child.try_wait() {
            Ok(Some(status)) => break outcome_of(status),
            Ok(None) => {}
            Err(_) => {
                terminate(&mut child, options.grace);
                break ProcessOutcome::Unknown;
            }
        }
        if cancel.is_cancelled() {
            terminate(&mut child, options.grace);
            break ProcessOutcome::Cancelled;
        }
        if let Some(timeout) = options.timeout
            && launched.elapsed() >= timeout
        {
            terminate(&mut child, options.grace);
            break ProcessOutcome::TimedOut {
                after_ms: timeout.as_millis() as u64,
            };
        }
        std::thread::sleep(Duration::from_millis(10));
    };

    // Readers end when every writer of the pipes is gone. A descendant may keep them open:
    // after the grace period, its group is terminated (Unix) and the readers get a last
    // chance; otherwise they are left behind and the streams marked partial.
    let mut results = Vec::with_capacity(2);
    let mut deadline = Instant::now() + options.grace.max(Duration::from_millis(500));
    let mut group_killed = false;
    while results.len() < 2 {
        let wait = deadline.saturating_duration_since(Instant::now());
        match rx.recv_timeout(wait) {
            Ok(result) => results.push(result),
            Err(mpsc::RecvTimeoutError::Timeout) if !group_killed => {
                group_killed = true;
                #[cfg(unix)]
                signal_group(child.id(), libc::SIGKILL);
                deadline = Instant::now() + Duration::from_secs(2);
            }
            Err(_) => break,
        }
    }
    let take = |stream: StreamKind, path: PathBuf, results: &mut Vec<StreamResult>| match results
        .iter()
        .position(|r| r.stream == stream)
    {
        Some(i) => {
            let mut r = results.remove(i);
            if group_killed {
                r.problems
                    .push("descendant processes kept the output open; they were terminated".into());
            }
            r
        }
        None => {
            let mut r = empty(stream, path);
            r.problems.push(
                "descendant processes kept the output open; the stream could not be finished"
                    .into(),
            );
            r
        }
    };
    let stdout = take(StreamKind::Stdout, out_path, &mut results);
    let stderr = take(StreamKind::Stderr, err_path, &mut results);
    Ok(RunResult {
        outcome,
        started_at_unix_ms: started_at,
        finished_at_unix_ms: now_unix_ms(),
        stdout,
        stderr,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exit_codes_follow_the_contract() {
        assert_eq!(exit_code(&ProcessOutcome::Exited { code: 101 }), 101);
        assert_eq!(
            exit_code(&ProcessOutcome::Signaled {
                signal: 9,
                description: "SIGKILL".into()
            }),
            137
        );
        assert_eq!(exit_code(&ProcessOutcome::TimedOut { after_ms: 5 }), 124);
        assert_eq!(exit_code(&ProcessOutcome::Cancelled), 130);
        let failed = |r: &str| exit_code(&ProcessOutcome::FailedToStart { reason: r.into() });
        assert_eq!(failed("not found: x"), 127);
        assert_eq!(failed("not executable: x"), 126);
        assert_eq!(failed("launch failed: x"), 125);
    }

    #[test]
    fn drain_keeps_the_quota_and_reports_the_rest() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("out.log");
        let file = File::create(&path).unwrap();
        let data = vec![b'x'; 300_000];
        let r = drain(
            &data[..],
            file,
            StreamKind::Stdout,
            path.clone(),
            Arc::new(AtomicU64::new(0)),
            100_000,
        );
        assert_eq!(r.emitted, 300_000);
        assert_eq!(r.captured, 100_000);
        assert_eq!(std::fs::metadata(&path).unwrap().len(), 100_000);
        assert_eq!(
            r.missing,
            [ByteRange {
                start: 100_000,
                end: 300_000
            }]
        );
        assert!(!r.complete());
    }
}
