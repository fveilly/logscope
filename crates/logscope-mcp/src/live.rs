//! Live sessions (M12, ADR-0049 to ADR-0052), shared by `logscope adb`, `logscope live` and
//! the `adb_live` MCP tool: where sessions live, device selection and probing, the names of
//! frozen segments as sources, and the snapshot summary. Only the fixed commands of
//! [`logscope_process::adb`] and [`logscope_process::live`] are run.

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::path::{Path, PathBuf};

use logscope_core::engine::OpenedIndex;
use logscope_core::engine::merge::HostClock;
use logscope_core::engine::overview::overview;
use logscope_core::render::Redactions;
use logscope_model::{Error, Result};
use logscope_process::adb;
use logscope_process::live::{self, Frozen, GapKind, Journal, SessionState, SourceKind};
use serde_json::{Value, json};

/// Directory of the live sessions in a state directory (private).
pub fn live_dir(state_dir: &Path) -> Result<PathBuf> {
    let dir = state_dir.join("live");
    logscope_registry::ensure_private_dir(&dir)?;
    Ok(dir)
}

/// Creates the directory of a new session, after deleting the sessions that ended more than
/// `[capture] retention_days` ago, as captures are (best effort).
pub fn new_session_dir(state_dir: &Path) -> Result<(String, PathBuf)> {
    let retention = logscope_core::config::current().capture.retention_days;
    if retention > 0 {
        let cutoff = logscope_process::now_unix_ms() - (retention as i64) * 86_400_000;
        purge_ended(state_dir, cutoff);
    }
    let id = live::new_session_id()?;
    let dir = live_dir(state_dir)?.join(&id);
    logscope_registry::ensure_private_dir(&dir)?;
    Ok((id, dir))
}

/// Deletes the sessions that are no longer running and were last updated before
/// `cutoff_ms`: their segments, snapshots and journal. Returns how many were deleted.
pub fn purge_ended(state_dir: &Path, cutoff_ms: i64) -> usize {
    let Ok(entries) =
        live_dir(state_dir).and_then(|d| std::fs::read_dir(&d).map_err(|e| Error::io(&d, e)))
    else {
        return 0;
    };
    let mut purged = 0;
    for entry in entries.flatten() {
        if !entry.file_name().to_str().is_some_and(live::is_session_id) {
            continue;
        }
        let path = entry.path();
        let Ok((journal, interrupted)) = live::read_journal(&path) else {
            continue;
        };
        if is_running(&journal, interrupted) || journal.updated_at_ms >= cutoff_ms {
            continue;
        }
        if std::fs::remove_dir_all(&path).is_ok() {
            purged += 1;
        }
    }
    purged
}

/// Directory of an existing session; the id is checked before it becomes a path.
pub fn session_dir(state_dir: &Path, session: &str) -> Result<PathBuf> {
    if !live::is_session_id(session) {
        return Err(Error::InvalidQuery(format!(
            "`{session}` is not a session id (live_ and 16 hex characters)"
        )));
    }
    let dir = live_dir(state_dir)?.join(session);
    if !dir.join(live::JOURNAL_FILE).exists() {
        return Err(Error::NotFound(format!("session {session}")));
    }
    Ok(dir)
}

pub fn state_name(state: SessionState, interrupted: bool) -> &'static str {
    if interrupted {
        return "interrupted";
    }
    match state {
        SessionState::Running => "running",
        SessionState::Reconnecting => "reconnecting",
        SessionState::Stopped => "stopped",
        SessionState::DeviceLost => "device_lost",
        SessionState::Failed => "failed",
        SessionState::Exited => "exited",
    }
}

/// Whether a session's collector is still at work.
pub fn is_running(journal: &Journal, interrupted: bool) -> bool {
    !interrupted
        && matches!(
            journal.state,
            SessionState::Running | SessionState::Reconnecting
        )
}

/// Selects the device and detects its capabilities: its serial, whether it accepts `-b all`,
/// and the conditions (its properties, the buffers, then the user's).
pub fn probe(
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

/// `snap-NNNN` or `seg-NNNNNN.log`: a prefix, exactly `digits` digits, a suffix.
fn numbered(text: &str, prefix: &str, digits: usize, suffix: &str) -> bool {
    text.strip_prefix(prefix)
        .and_then(|t| t.strip_suffix(suffix))
        .is_some_and(|n| n.len() == digits && n.bytes().all(|b| b.is_ascii_digit()))
}

/// The file of a frozen live segment named `live_<id>/snap-NNNN/seg-NNNNNN.log`, and the
/// format its session is read as; `None` for any other source.
pub fn live_source(state_dir: &Path, source: &Path) -> Result<Option<(PathBuf, Option<String>)>> {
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
    let snap_dir = live_dir(state_dir)?
        .join(session)
        .join(live::SNAPSHOTS_DIR)
        .join(snapshot);
    let path = snap_dir.join(segment);
    if !path.is_file() {
        return Err(Error::NotFound(format!("frozen segment {text}")));
    }
    let record = snap_dir.join(live::SNAPSHOT_FILE);
    let frozen: Frozen = std::fs::read_to_string(&record)
        .map_err(|e| Error::io(&record, e))
        .and_then(|t| {
            serde_json::from_str(&t)
                .map_err(|e| Error::Internal(format!("{}: {e}", record.display())))
        })?;
    Ok(Some((path, frozen.segment_format())))
}

/// The host clock of a frozen live segment (`<session>/snapshots/snap-NNNN/seg-NNNNNN.log`),
/// for merged timelines: probed over SSH (`clock_offset_ms` and `clock_uncertainty_ms` in
/// the session's conditions), or this machine for a followed file, the local journal or a
/// job. `None` for any other source, a device (ADB) or a failed probe.
pub fn host_clock(segment: &Path) -> Option<HostClock> {
    let name = segment.file_name()?.to_str()?;
    let snap_dir = segment.parent()?;
    let snap_name = snap_dir.file_name()?.to_str()?;
    if !numbered(name, "seg-", 6, ".log")
        || !numbered(snap_name, "snap-", 4, "")
        || snap_dir.parent()?.file_name()? != live::SNAPSHOTS_DIR
    {
        return None;
    }
    let text = std::fs::read_to_string(snap_dir.join(live::SNAPSHOT_FILE)).ok()?;
    let frozen: Frozen = serde_json::from_str(&text).ok()?;
    let number = |key: &str| -> Option<i128> { frozen.conditions.get(key)?.parse().ok() };
    match frozen.source {
        SourceKind::Ssh => Some(HostClock {
            offset_ns: number("clock_offset_ms")? * 1_000_000,
            uncertainty_ns: number("clock_uncertainty_ms")? * 1_000_000,
            utc_offset_secs: frozen
                .conditions
                .get("clock_utc_offset")
                .and_then(|z| utc_offset_secs(z)),
            remote: true,
        }),
        SourceKind::File | SourceKind::Journal | SourceKind::Command => Some(HostClock {
            offset_ns: 0,
            uncertainty_ns: 0,
            utc_offset_secs: None,
            remote: false,
        }),
        SourceKind::Adb => None,
    }
}

/// `+0100` or `-0530` in seconds.
fn utc_offset_secs(text: &str) -> Option<i32> {
    let (sign, digits) = match text.as_bytes().first()? {
        b'+' => (1, &text[1..]),
        b'-' => (-1, &text[1..]),
        _ => return None,
    };
    if digits.len() != 4 || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    Some(sign * (digits[..2].parse::<i32>().ok()? * 3600 + digits[2..].parse::<i32>().ok()? * 60))
}

/// A frozen session described for analysis.
pub struct SnapshotSummary {
    pub frozen: Frozen,
    /// Gaps, segments and markers in stream order.
    pub items: Vec<Value>,
    /// Bytes kept in the frozen segments.
    pub kept: u64,
    /// Bytes missing per gap kind.
    pub missing: BTreeMap<&'static str, u64>,
    pub disconnections: u64,
}

/// Summarises a snapshot: each segment opened with `open` (through the index cache), the gaps
/// between and inside them, and the markers as the event ids that follow them.
pub fn summarise(
    frozen: Frozen,
    snap_dir: &Path,
    redactions: &mut Redactions,
    mut open: impl FnMut(&Path) -> Result<OpenedIndex>,
) -> Result<SnapshotSummary> {
    let mut placed = vec![false; frozen.markers.len()];
    // (stream position, order at that position, item)
    let mut entries: Vec<(u64, u8, Value)> = Vec::new();
    for segment in &frozen.segments {
        let opened = open(&snap_dir.join(&segment.file))?;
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
    let mut missing: BTreeMap<&'static str, u64> = BTreeMap::new();
    let mut disconnections = 0;
    for gap in &frozen.gaps {
        let kind = match gap.kind {
            GapKind::Rotated => "rotated",
            GapKind::Backpressure => "backpressure",
            GapKind::Disconnected => {
                disconnections += 1;
                "disconnected"
            }
            GapKind::Truncated => "truncated",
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
                "detail": redactions.clean(&gap.detail),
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
    let items = entries.into_iter().map(|(_, _, item)| item).collect();
    let kept = frozen.segments.iter().map(|s| s.bytes).sum();
    Ok(SnapshotSummary {
        frozen,
        items,
        kept,
        missing,
        disconnections,
    })
}
