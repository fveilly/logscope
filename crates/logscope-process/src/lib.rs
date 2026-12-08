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
//! pipes open after the child exits are terminated too. On Windows the child runs in a Job
//! Object (see `windows.rs`): there is no graceful stop, the whole job is terminated, and
//! descendants still alive when the run ends are terminated when the job is closed. The
//! program is resolved through `PATH` and `PATHEXT`; only `.exe`, `.com`, `.bat` and `.cmd`
//! are started (batch files through the standard library's `cmd.exe` escaping, which refuses
//! unescapable arguments).

pub mod adb;
pub mod live;
#[cfg(windows)]
mod windows;

use std::ffi::{OsStr, OsString};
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

/// Description of a Windows exit code that is an NTSTATUS failure (high bits `0xC`), as a
/// crashed or killed process reports it; `None` for ordinary codes.
pub fn windows_status_name(code: i32) -> Option<&'static str> {
    Some(match code as u32 {
        0xC000_0005 => "STATUS_ACCESS_VIOLATION",
        0xC000_001D => "STATUS_ILLEGAL_INSTRUCTION",
        0xC000_0094 => "STATUS_INTEGER_DIVIDE_BY_ZERO",
        0xC000_00FD => "STATUS_STACK_OVERFLOW",
        0xC000_0135 => "STATUS_DLL_NOT_FOUND",
        0xC000_0142 => "STATUS_DLL_INIT_FAILED",
        0xC000_013A => "STATUS_CONTROL_C_EXIT",
        0xC000_0409 => "STATUS_STACK_BUFFER_OVERRUN (fail fast, abort)",
        c if c >= 0xC000_0000 => "NTSTATUS error",
        _ => return None,
    })
}

/// Programs `logscope run` starts on Windows, by extension.
const WINDOWS_RUNNABLE: &[&str] = &["exe", "com", "bat", "cmd"];

/// How a Windows program name resolves.
#[derive(Debug, PartialEq, Eq)]
pub enum Resolved {
    Program(PathBuf),
    /// Found but not started (reason starts with `not executable`).
    Refused(String),
}

/// Windows resolution: a name without a path or extension is searched in each `PATH`
/// directory with each `PATHEXT` extension (default `.COM;.EXE;.BAT;.CMD`), first match
/// wins; a name with an extension is searched as is. Only `.exe`, `.com`, `.bat` and `.cmd`
/// are started: a `.ps1` or any other script is refused, never run implicitly. Not found:
/// the name is left to the standard library, which reports it as missing.
pub fn resolve_windows(program: &OsStr, path: Option<&OsStr>, pathext: Option<&OsStr>) -> Resolved {
    let name = program.to_string_lossy();
    let refuse = |found: &str| {
        Resolved::Refused(format!(
            "not executable: `{found}`: on Windows, logscope run starts only .exe, .com, .bat and .cmd programs (run a PowerShell script with an explicit `pwsh -File <script>`)"
        ))
    };
    let runnable = |ext: &str| WINDOWS_RUNNABLE.contains(&ext.to_ascii_lowercase().as_str());
    let explicit = name.contains(['/', '\\', ':']);
    let dirs: Vec<PathBuf> = path
        .map(|p| std::env::split_paths(p).collect())
        .unwrap_or_default();
    let as_given = Path::new(program);
    if let Some(ext) = as_given.extension() {
        if !runnable(&ext.to_string_lossy()) {
            return refuse(&name);
        }
        if !explicit
            && let Some(found) = dirs.iter().map(|d| d.join(as_given)).find(|c| c.is_file())
        {
            return Resolved::Program(found);
        }
        return Resolved::Program(as_given.to_path_buf());
    }
    if explicit {
        return Resolved::Program(as_given.to_path_buf());
    }
    let pathext = pathext
        .map(|p| p.to_string_lossy().into_owned())
        .filter(|p| !p.trim().is_empty())
        .unwrap_or_else(|| ".COM;.EXE;.BAT;.CMD".into());
    for dir in &dirs {
        for ext in pathext.split(';').map(str::trim).filter(|e| !e.is_empty()) {
            let file = format!("{name}{ext}");
            if dir.join(&file).is_file() {
                return if runnable(ext.trim_start_matches('.')) {
                    Resolved::Program(dir.join(file))
                } else {
                    refuse(&file)
                };
            }
        }
    }
    Resolved::Program(as_given.to_path_buf())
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

/// The child and its descendants: a process group on Unix, a Job Object on Windows.
#[cfg(unix)]
struct Tree(u32);
#[cfg(windows)]
use windows::Job as Tree;
#[cfg(not(any(unix, windows)))]
struct Tree;

#[cfg(unix)]
impl Tree {
    /// Asks the tree to stop; returns whether it is worth waiting for it.
    fn soft_stop(&self) -> bool {
        signal_group(self.0, libc::SIGTERM);
        true
    }
    fn kill(&self) {
        signal_group(self.0, libc::SIGKILL);
    }
    /// Whether a process of the group is still alive.
    fn active(&self) -> bool {
        let Ok(pgid) = libc::pid_t::try_from(self.0) else {
            return false;
        };
        // SAFETY: signal 0 only checks that the group exists and touches no memory; an
        // exited group yields ESRCH. ADR-0008 allows this local exception.
        #[allow(unsafe_code)]
        let r = unsafe { libc::killpg(pgid, 0) };
        r == 0
    }
}

#[cfg(windows)]
impl Tree {
    /// Windows console programs have no SIGTERM equivalent that works without a console.
    fn soft_stop(&self) -> bool {
        false
    }
}

#[cfg(not(any(unix, windows)))]
impl Tree {
    fn soft_stop(&self) -> bool {
        false
    }
    fn kill(&self) {}
    fn active(&self) -> bool {
        true
    }
}

/// Stops the child and its descendants: a graceful request where the platform has one,
/// the grace period, then a forced stop.
fn terminate(child: &mut Child, grace: Duration, tree: &Tree) -> Option<ExitStatus> {
    if tree.soft_stop() {
        let deadline = Instant::now() + grace;
        while Instant::now() < deadline {
            if let Ok(Some(status)) = child.try_wait() {
                tree.kill();
                return Some(status);
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }
    tree.kill();
    let _ = child.kill();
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
    let failed = |reason: String| RunResult {
        outcome: ProcessOutcome::FailedToStart { reason },
        started_at_unix_ms: started_at,
        finished_at_unix_ms: now_unix_ms(),
        stdout: empty(StreamKind::Stdout, out_path.clone()),
        stderr: empty(StreamKind::Stderr, err_path.clone()),
    };

    #[cfg(windows)]
    let program: OsString = match resolve_windows(
        &options.program,
        std::env::var_os("PATH").as_deref(),
        std::env::var_os("PATHEXT").as_deref(),
    ) {
        Resolved::Program(p) => p.into_os_string(),
        Resolved::Refused(reason) => return Ok(failed(reason)),
    };
    #[cfg(not(windows))]
    let program = options.program.clone();
    // The job exists before the launch: a command never runs outside it.
    #[cfg(windows)]
    let tree = Tree::new().map_err(|e| Error::Internal(format!("job object: {e}")))?;

    let mut command = Command::new(&program);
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
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(windows::CREATE_SUSPENDED);
    }
    let mut child = match command.spawn() {
        Ok(child) => child,
        Err(e) => {
            let reason = match e.kind() {
                ErrorKind::NotFound => format!("not found: {e}"),
                ErrorKind::PermissionDenied => format!("not executable: {e}"),
                // The standard library refuses arguments it cannot escape for cmd.exe.
                ErrorKind::InvalidInput if cfg!(windows) => format!(
                    "launch failed: an argument cannot be passed safely to a batch file through cmd.exe: {e}"
                ),
                _ => format!("launch failed: {e}"),
            };
            return Ok(failed(reason));
        }
    };
    #[cfg(unix)]
    let tree = Tree(child.id());
    #[cfg(not(any(unix, windows)))]
    let tree = Tree;
    #[cfg(windows)]
    if let Err(e) = tree.adopt(&child) {
        let _ = child.kill();
        let _ = child.wait();
        return Ok(failed(format!("launch failed: job object: {e}")));
    }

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
                terminate(&mut child, options.grace, &tree);
                break ProcessOutcome::Unknown;
            }
        }
        if cancel.is_cancelled() {
            terminate(&mut child, options.grace, &tree);
            break ProcessOutcome::Cancelled;
        }
        if let Some(timeout) = options.timeout
            && launched.elapsed() >= timeout
        {
            terminate(&mut child, options.grace, &tree);
            break ProcessOutcome::TimedOut {
                after_ms: timeout.as_millis() as u64,
            };
        }
        std::thread::sleep(Duration::from_millis(10));
    };

    // Readers end when every writer of the pipes is gone. A descendant may keep them open:
    // after the grace period, its group (Unix) or job (Windows) is terminated and the readers
    // get a last chance; otherwise they are left behind and the streams marked partial.
    // When no process of the tree is left, the readers are only slow (a loaded machine) and
    // get more time first, so a slow drain is not reported as descendants.
    let mut results = Vec::with_capacity(2);
    let mut deadline = Instant::now() + options.grace.max(Duration::from_millis(500));
    let mut extended = false;
    let mut group_killed = false;
    while results.len() < 2 {
        let wait = deadline.saturating_duration_since(Instant::now());
        match rx.recv_timeout(wait) {
            Ok(result) => results.push(result),
            Err(mpsc::RecvTimeoutError::Timeout) if !extended && !tree.active() => {
                extended = true;
                deadline = Instant::now() + Duration::from_secs(5);
            }
            Err(mpsc::RecvTimeoutError::Timeout) if !group_killed => {
                group_killed = true;
                tree.kill();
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

    /// A tree is active while its process runs and inactive once it has exited, so a slow
    /// drain after the exit is not taken for descendants holding the output.
    #[cfg(any(unix, windows))]
    #[test]
    fn tree_is_inactive_once_the_child_exited() {
        #[cfg(windows)]
        let (mut command, tree) = {
            use std::os::windows::process::CommandExt;
            let mut c = Command::new("cmd");
            c.args(["/C", "ping -n 2 127.0.0.1 >NUL"])
                .creation_flags(windows::CREATE_SUSPENDED);
            (c, Tree::new().unwrap())
        };
        #[cfg(unix)]
        let mut command = {
            use std::os::unix::process::CommandExt;
            let mut c = Command::new("sh");
            c.args(["-c", "sleep 1"]).process_group(0);
            c
        };
        let mut child = command.stdin(Stdio::null()).spawn().unwrap();
        #[cfg(windows)]
        tree.adopt(&child).unwrap();
        #[cfg(unix)]
        let tree = Tree(child.id());
        assert!(tree.active());
        child.wait().unwrap();
        assert!(!tree.active());
    }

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

    // Windows file names are case-insensitive: a match keeps the PATHEXT case (`npm.CMD`).
    #[cfg(windows)]
    #[test]
    fn windows_resolution_follows_pathext_and_refuses_scripts() {
        let a = tempfile::tempdir().unwrap();
        let b = tempfile::tempdir().unwrap();
        for (dir, file) in [
            (&a, "npm.cmd"),
            (&b, "npm.exe"),
            (&b, "tool.exe"),
            (&a, "deploy.ps1"),
            (&a, "legacy.vbs"),
        ] {
            std::fs::write(dir.path().join(file), "").unwrap();
        }
        let path = std::env::join_paths([a.path(), b.path()]).unwrap();
        let r = |p: &str, ext: Option<&str>| {
            resolve_windows(OsStr::new(p), Some(&path), ext.map(OsStr::new))
        };
        let lower = |r: Resolved| match r {
            Resolved::Program(p) => p.to_string_lossy().to_lowercase(),
            Resolved::Refused(m) => m,
        };
        let at = |d: &tempfile::TempDir, f: &str| d.path().join(f).to_string_lossy().to_lowercase();
        // First PATH directory wins, in PATHEXT order.
        assert_eq!(lower(r("npm", None)), at(&a, "npm.cmd"));
        assert_eq!(lower(r("tool", None)), at(&b, "tool.exe"));
        assert_eq!(lower(r("npm", Some(".EXE;.CMD"))), at(&a, "npm.cmd"));
        assert_eq!(lower(r("npm.exe", None)), at(&b, "npm.exe"));
        // Scripts are refused, whether named or found through PATHEXT.
        for (p, ext) in [
            ("deploy.ps1", None),
            ("deploy", Some(".PS1;.EXE")),
            ("legacy", Some(".COM;.EXE;.BAT;.CMD;.VBS")),
            ("C:\\scripts\\deploy.ps1", None),
        ] {
            assert!(
                matches!(r(p, ext), Resolved::Refused(m) if m.starts_with("not executable")),
                "{p}"
            );
        }
        // Not found, or an explicit path: left to the standard library.
        assert_eq!(r("missing", None), Resolved::Program("missing".into()));
        assert_eq!(
            r("C:\\tools\\x", None),
            Resolved::Program("C:\\tools\\x".into())
        );
    }

    #[test]
    fn windows_status_names() {
        assert_eq!(
            windows_status_name(0xC000_0005_u32 as i32),
            Some("STATUS_ACCESS_VIOLATION")
        );
        assert_eq!(
            windows_status_name(0xC0FF_0000_u32 as i32),
            Some("NTSTATUS error")
        );
        assert_eq!(windows_status_name(1), None);
        assert_eq!(windows_status_name(-1), Some("NTSTATUS error"));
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
