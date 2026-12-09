//! Local inter-process registry (ADR-0006, spec sections 9.3 and 11.6).
//!
//! The MCP server, `logscope run`, the hooks and the CLI are independent processes: they
//! share investigations, snapshots, captures, associations and the budget ledger through
//! an SQLite database in WAL mode. Captured bytes and indexes stay in files; the database
//! only holds metadata.

mod paths;
mod schema;

use std::path::{Path, PathBuf};
use std::time::Duration;

use logscope_model::process::CaptureManifest;
use logscope_model::{CaptureId, Error, InvestigationId, Result, SnapshotId};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde::{Deserialize, Serialize};

pub use paths::{default_state_dir, ensure_private_dir};
pub use schema::SCHEMA_VERSION;

/// Name of the database file in the state directory.
pub const REGISTRY_FILE: &str = "registry.sqlite3";

const BUSY_TIMEOUT: Duration = Duration::from_secs(10);

fn db_err(e: rusqlite::Error) -> Error {
    Error::Registry(e.to_string())
}

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

fn random_bytes() -> Result<[u8; 8]> {
    let mut bytes = [0u8; 8];
    getrandom::fill(&mut bytes)
        .map_err(|e| Error::Internal(format!("OS randomness unavailable: {e}")))?;
    Ok(bytes)
}

fn to_i64(value: u64, what: &str) -> Result<i64> {
    i64::try_from(value).map_err(|_| Error::InvalidQuery(format!("{what} is too large")))
}

/// Name of the salt file of stable redaction markers in the state directory.
pub const SALT_FILE: &str = "redaction.salt";

/// Private per-installation salt of stable redaction markers (ADR-0012): 32 random bytes in
/// the private state directory, created on first use (mode 0600 on Unix).
pub fn load_or_create_salt(state_dir: &Path) -> Result<[u8; 32]> {
    ensure_private_dir(state_dir)?;
    let path = state_dir.join(SALT_FILE);
    let corrupt = || {
        Error::Registry(format!(
            "{} is corrupt (expected 32 bytes); delete it to create a new salt",
            path.display()
        ))
    };
    // Another process may have created the file and not written it yet: a short file is read
    // again for up to 500 ms before it is called corrupt.
    let mut attempts = 0;
    loop {
        match std::fs::read(&path) {
            Ok(bytes) if bytes.len() == 32 => {
                let mut salt = [0u8; 32];
                salt.copy_from_slice(&bytes);
                return Ok(salt);
            }
            Ok(bytes) if bytes.len() < 32 && attempts < 50 => {
                attempts += 1;
                std::thread::sleep(Duration::from_millis(10));
            }
            Ok(_) => return Err(corrupt()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => break,
            Err(e) => return Err(Error::io(&path, e)),
        }
    }
    let mut salt = [0u8; 32];
    getrandom::fill(&mut salt)
        .map_err(|e| Error::Internal(format!("OS randomness unavailable: {e}")))?;
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    match options.open(&path) {
        Ok(mut file) => {
            use std::io::Write;
            file.write_all(&salt).map_err(|e| Error::io(&path, e))?;
            Ok(salt)
        }
        // Another process created it first: use theirs.
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => load_or_create_salt(state_dir),
        Err(e) => Err(Error::io(&path, e)),
    }
}

/// Parameters for creating an investigation.
#[derive(Debug, Clone)]
pub struct NewInvestigation {
    /// Project root, already canonicalised by the caller.
    pub project_root: String,
    pub goal: Option<String>,
    pub soft_budget_tokens: u64,
    /// Hard cap, only when configured locally (ADR-0004).
    pub hard_budget_tokens: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Investigation {
    pub id: InvestigationId,
    pub project_root: String,
    pub goal: Option<String>,
    pub created_at_ms: i64,
    pub status: String,
    pub soft_budget_tokens: u64,
    pub hard_budget_tokens: Option<u64>,
}

/// Alert level of the soft budget (warnings at 50, 80 and 100 %).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BudgetLevel {
    Normal,
    Half,
    High,
    Exceeded,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BudgetState {
    pub used_estimated_tokens: u64,
    pub used_bytes: u64,
    pub debits: u64,
    pub soft_limit_estimated_tokens: u64,
    pub hard_limit_estimated_tokens: Option<u64>,
    pub level: BudgetLevel,
}

impl BudgetState {
    fn compute(used: u64, bytes: u64, debits: u64, soft: u64, hard: Option<u64>) -> Self {
        let level = if soft == 0 || used >= soft {
            BudgetLevel::Exceeded
        } else if used * 10 >= soft * 8 {
            BudgetLevel::High
        } else if used * 2 >= soft {
            BudgetLevel::Half
        } else {
            BudgetLevel::Normal
        };
        Self {
            used_estimated_tokens: used,
            used_bytes: bytes,
            debits,
            soft_limit_estimated_tokens: soft,
            hard_limit_estimated_tokens: hard,
            level,
        }
    }
}

/// Snapshot known to the registry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SnapshotRecord {
    pub id: SnapshotId,
    pub path: PathBuf,
    pub byte_len: u64,
    /// Quick key serialised by the core (opaque JSON for the registry).
    pub quick_key: String,
    pub source_kind: String,
}

/// Recorded capture.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CaptureRecord {
    pub manifest: CaptureManifest,
    pub project_root: String,
    pub investigation_id: Option<InvestigationId>,
    pub created_at_ms: i64,
}

/// What one call delivered, recorded with its debit (spec section 9.4). Estimates of what
/// LogScope rendered, never the model's actual usage.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CallMetrics {
    pub tool: String,
    pub elapsed_ms: u64,
    /// The call continued a previous one (a cursor).
    pub follow_up: bool,
    /// Items shown.
    pub items: u64,
    /// Items of the requested page left out to fit the output budget.
    pub cut: u64,
}

/// Sums of ledger rows. `new_refs` counts evidence references sent for the first time in
/// the investigation, `repeated_refs` those sent before (short references or read again).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct LedgerCounts {
    pub calls: u64,
    pub follow_up_calls: u64,
    pub estimated_tokens: u64,
    pub bytes: u64,
    pub follow_up_bytes: u64,
    pub elapsed_ms: u64,
    pub items: u64,
    pub cut: u64,
    pub new_refs: u64,
    pub repeated_refs: u64,
}

/// Budget debits of one investigation over a period.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct LedgerTotal {
    pub investigation_id: InvestigationId,
    #[serde(flatten)]
    pub counts: LedgerCounts,
}

/// Budget debits of one tool over a period, all investigations of a project together.
/// Calls recorded before schema 2 have an empty tool.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ToolTotal {
    pub tool: String,
    #[serde(flatten)]
    pub counts: LedgerCounts,
}

/// Connection to the registry. One instance per process; opening several instances on the
/// same file is safe (WAL + transactions).
#[derive(Debug)]
pub struct Registry {
    conn: Connection,
    path: PathBuf,
}

impl Registry {
    /// Opens (and creates if needed) the registry in `state_dir`.
    pub fn open_in(state_dir: &Path) -> Result<Self> {
        ensure_private_dir(state_dir)?;
        Self::open(&state_dir.join(REGISTRY_FILE))
    }

    /// Opens the registry at the given path and applies migrations.
    pub fn open(path: &Path) -> Result<Self> {
        let mut conn = Connection::open(path).map_err(db_err)?;
        conn.busy_timeout(BUSY_TIMEOUT).map_err(db_err)?;
        let mode: String = conn
            .query_row("PRAGMA journal_mode = WAL", [], |row| row.get(0))
            .map_err(db_err)?;
        if !mode.eq_ignore_ascii_case("wal") {
            return Err(Error::Registry(format!(
                "cannot enable WAL mode (got {mode})"
            )));
        }
        conn.execute_batch("PRAGMA foreign_keys = ON; PRAGMA synchronous = NORMAL;")
            .map_err(db_err)?;
        schema::migrate(&mut conn)?;
        Ok(Self {
            conn,
            path: path.to_path_buf(),
        })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn schema_version(&self) -> Result<u32> {
        schema::current_version(&self.conn)
    }

    // --- Investigations -------------------------------------------------------------

    pub fn create_investigation(&mut self, new: NewInvestigation) -> Result<Investigation> {
        let investigation = Investigation {
            id: InvestigationId::from_random(random_bytes()?),
            project_root: new.project_root,
            goal: new.goal,
            created_at_ms: now_ms(),
            status: "open".into(),
            soft_budget_tokens: new.soft_budget_tokens,
            hard_budget_tokens: new.hard_budget_tokens,
        };
        self.conn
            .execute(
                "INSERT INTO investigations (id, project_root, goal, created_at_ms, status, soft_budget_tokens, hard_budget_tokens)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                params![
                    investigation.id.as_str(),
                    investigation.project_root,
                    investigation.goal,
                    investigation.created_at_ms,
                    investigation.status,
                    to_i64(investigation.soft_budget_tokens, "soft budget")?,
                    investigation.hard_budget_tokens.map(|h| to_i64(h, "hard budget")).transpose()?,
                ],
            )
            .map_err(db_err)?;
        Ok(investigation)
    }

    pub fn investigation(&self, id: &InvestigationId) -> Result<Investigation> {
        self.conn
            .query_row(
                "SELECT id, project_root, goal, created_at_ms, status, soft_budget_tokens, hard_budget_tokens
                 FROM investigations WHERE id = ?1",
                [id.as_str()],
                |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, Option<String>>(2)?,
                        row.get::<_, i64>(3)?,
                        row.get::<_, String>(4)?,
                        row.get::<_, i64>(5)?,
                        row.get::<_, Option<i64>>(6)?,
                    ))
                },
            )
            .optional()
            .map_err(db_err)?
            .ok_or_else(|| Error::NotFound(format!("investigation {id}")))
            .and_then(|(id, project_root, goal, created_at_ms, status, soft, hard)| {
                Ok(Investigation {
                    id: id.parse()?,
                    project_root,
                    goal,
                    created_at_ms,
                    status,
                    soft_budget_tokens: soft as u64,
                    hard_budget_tokens: hard.map(|h| h as u64),
                })
            })
    }

    // --- Snapshots ------------------------------------------------------------------

    /// Registers a snapshot (idempotent for the same content).
    pub fn register_snapshot(&mut self, record: &SnapshotRecord) -> Result<()> {
        self.conn
            .execute(
                "INSERT INTO snapshots (id, path, byte_len, quick_key, source_kind, created_at_ms)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)
                 ON CONFLICT (id) DO UPDATE SET path = excluded.path, quick_key = excluded.quick_key",
                params![
                    record.id.to_hex(),
                    record.path.to_string_lossy(),
                    to_i64(record.byte_len, "snapshot length")?,
                    record.quick_key,
                    record.source_kind,
                    now_ms(),
                ],
            )
            .map_err(db_err)?;
        Ok(())
    }

    pub fn attach_snapshot(
        &mut self,
        investigation: &InvestigationId,
        snapshot: &SnapshotId,
    ) -> Result<()> {
        self.investigation(investigation)?;
        // Labels (s1, s2...) follow the attachment order: sources attached in the same
        // millisecond must not fall back to the order of their digests.
        let last: Option<i64> = self
            .conn
            .query_row(
                "SELECT MAX(attached_at_ms) FROM investigation_snapshots WHERE investigation_id = ?1",
                [investigation.as_str()],
                |row| row.get(0),
            )
            .map_err(db_err)?;
        let at = last.map_or(now_ms(), |last| now_ms().max(last + 1));
        self.conn
            .execute(
                "INSERT OR IGNORE INTO investigation_snapshots (investigation_id, snapshot_id, attached_at_ms)
                 VALUES (?1, ?2, ?3)",
                params![investigation.as_str(), snapshot.to_hex(), at],
            )
            .map_err(|e| match e {
                rusqlite::Error::SqliteFailure(f, _) if f.code == rusqlite::ErrorCode::ConstraintViolation => {
                    Error::NotFound(format!("snapshot {snapshot} is not registered"))
                }
                other => db_err(other),
            })?;
        Ok(())
    }

    pub fn investigation_snapshots(
        &self,
        investigation: &InvestigationId,
    ) -> Result<Vec<SnapshotId>> {
        let mut stmt = self
            .conn
            .prepare("SELECT snapshot_id FROM investigation_snapshots WHERE investigation_id = ?1 ORDER BY attached_at_ms, snapshot_id")
            .map_err(db_err)?;
        let rows = stmt
            .query_map([investigation.as_str()], |row| row.get::<_, String>(0))
            .map_err(db_err)?;
        rows.map(|r| {
            r.map_err(db_err)
                .and_then(|hex| SnapshotId::parse_hex(&hex))
        })
        .collect()
    }

    /// Resolves a public snapshot prefix. Ambiguous → `CONFLICT` (the client must lengthen it).
    pub fn resolve_snapshot_prefix(&self, prefix: &str) -> Result<SnapshotId> {
        if prefix.len() < logscope_model::ids::SNAPSHOT_PREFIX_LEN
            || !prefix.bytes().all(|b| b.is_ascii_hexdigit())
        {
            return Err(Error::InvalidId("snapshot prefix".into()));
        }
        let pattern = format!("{}%", prefix.to_ascii_lowercase());
        let mut stmt = self
            .conn
            .prepare("SELECT id FROM snapshots WHERE id LIKE ?1 LIMIT 2")
            .map_err(db_err)?;
        let matches: Vec<String> = stmt
            .query_map([pattern], |row| row.get(0))
            .map_err(db_err)?
            .collect::<rusqlite::Result<_>>()
            .map_err(db_err)?;
        match matches.as_slice() {
            [one] => SnapshotId::parse_hex(one),
            [] => Err(Error::NotFound(format!("snapshot {prefix}"))),
            _ => Err(Error::Conflict(format!(
                "snapshot prefix {prefix} is ambiguous"
            ))),
        }
    }

    pub fn snapshot(&self, id: &SnapshotId) -> Result<SnapshotRecord> {
        self.conn
            .query_row(
                "SELECT path, byte_len, quick_key, source_kind FROM snapshots WHERE id = ?1",
                [id.to_hex()],
                |row| {
                    Ok(SnapshotRecord {
                        id: *id,
                        path: PathBuf::from(row.get::<_, String>(0)?),
                        byte_len: row.get::<_, i64>(1)? as u64,
                        quick_key: row.get(2)?,
                        source_kind: row.get(3)?,
                    })
                },
            )
            .optional()
            .map_err(db_err)?
            .ok_or_else(|| Error::NotFound(format!("snapshot {id}")))
    }

    // --- Captures --------------------------------------------------------------------

    /// Generates an unpredictable capture id.
    pub fn new_capture_id(&self) -> Result<CaptureId> {
        Ok(CaptureId::from_random(random_bytes()?))
    }

    /// Records or updates the manifest of a capture.
    pub fn record_capture(&mut self, manifest: &CaptureManifest, project_root: &str) -> Result<()> {
        let json = serde_json::to_string(manifest).map_err(|e| Error::Internal(e.to_string()))?;
        let updated = self
            .conn
            .execute(
                "INSERT INTO captures (id, investigation_id, project_root, manifest, created_at_ms)
                 VALUES (?1, NULL, ?2, ?3, ?4)
                 ON CONFLICT (id) DO UPDATE SET manifest = excluded.manifest
                 WHERE captures.project_root = excluded.project_root",
                params![manifest.capture_id.as_str(), project_root, json, now_ms()],
            )
            .map_err(db_err)?;
        if updated == 0 {
            return Err(Error::PermissionDenied(format!(
                "capture {} belongs to another project",
                manifest.capture_id
            )));
        }
        Ok(())
    }

    pub fn capture(&self, id: &CaptureId) -> Result<CaptureRecord> {
        self.conn
            .query_row(
                "SELECT manifest, project_root, investigation_id, created_at_ms FROM captures WHERE id = ?1",
                [id.as_str()],
                |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, Option<String>>(2)?,
                        row.get::<_, i64>(3)?,
                    ))
                },
            )
            .optional()
            .map_err(db_err)?
            .ok_or_else(|| Error::NotFound(format!("capture {id}")))
            .and_then(|(manifest, project_root, investigation, created_at_ms)| {
                Ok(CaptureRecord {
                    manifest: serde_json::from_str(&manifest)
                        .map_err(|e| Error::Registry(format!("corrupt manifest for {id}: {e}")))?,
                    project_root,
                    investigation_id: investigation.map(|i| i.parse()).transpose()?,
                    created_at_ms,
                })
            })
    }

    /// Unattached captures of a project, most recent first.
    pub fn unattached_captures(&self, project_root: &str, limit: u32) -> Result<Vec<CaptureId>> {
        let mut stmt = self
            .conn
            .prepare(
                "SELECT id FROM captures WHERE project_root = ?1 AND investigation_id IS NULL
                 ORDER BY created_at_ms DESC, id LIMIT ?2",
            )
            .map_err(db_err)?;
        let rows = stmt
            .query_map(params![project_root, limit], |row| row.get::<_, String>(0))
            .map_err(db_err)?;
        rows.map(|r| r.map_err(db_err).and_then(|s| s.parse()))
            .collect()
    }

    /// Sets an investigation's status (`open`, `closed`).
    pub fn set_investigation_status(&mut self, id: &InvestigationId, status: &str) -> Result<()> {
        let n = self
            .conn
            .execute(
                "UPDATE investigations SET status = ?1 WHERE id = ?2",
                params![status, id.as_str()],
            )
            .map_err(db_err)?;
        if n == 0 {
            return Err(Error::NotFound(format!("investigation {id}")));
        }
        Ok(())
    }

    /// Captures attached to an investigation, oldest first.
    pub fn investigation_captures(&self, id: &InvestigationId) -> Result<Vec<CaptureId>> {
        let mut stmt = self
            .conn
            .prepare(
                "SELECT id FROM captures WHERE investigation_id = ?1 ORDER BY created_at_ms, id",
            )
            .map_err(db_err)?;
        let rows = stmt
            .query_map([id.as_str()], |row| row.get::<_, String>(0))
            .map_err(db_err)?;
        rows.map(|r| r.map_err(db_err).and_then(|s| s.parse()))
            .collect()
    }

    /// Number of references already sent to the client in an investigation.
    pub fn seen_count(&self, id: &InvestigationId) -> Result<u64> {
        self.conn
            .query_row(
                "SELECT COUNT(*) FROM seen WHERE investigation_id = ?1",
                [id.as_str()],
                |r| r.get::<_, i64>(0),
            )
            .map(|n| n as u64)
            .map_err(db_err)
    }

    /// Captures of a project, attached or not, most recent first.
    pub fn recent_captures(&self, project_root: &str, limit: u32) -> Result<Vec<CaptureId>> {
        let mut stmt = self
            .conn
            .prepare(
                "SELECT id FROM captures WHERE project_root = ?1
                 ORDER BY created_at_ms DESC, id LIMIT ?2",
            )
            .map_err(db_err)?;
        let rows = stmt
            .query_map(params![project_root, limit], |row| row.get::<_, String>(0))
            .map_err(db_err)?;
        rows.map(|r| r.map_err(db_err).and_then(|s| s.parse()))
            .collect()
    }

    /// Captures of a project created before `cutoff_ms` (Unix milliseconds).
    pub fn captures_created_before(
        &self,
        project_root: &str,
        cutoff_ms: i64,
    ) -> Result<Vec<CaptureId>> {
        let mut stmt = self
            .conn
            .prepare(
                "SELECT id FROM captures WHERE project_root = ?1 AND created_at_ms < ?2
                 ORDER BY created_at_ms, id",
            )
            .map_err(db_err)?;
        let rows = stmt
            .query_map(params![project_root, cutoff_ms], |row| {
                row.get::<_, String>(0)
            })
            .map_err(db_err)?;
        rows.map(|r| r.map_err(db_err).and_then(|s| s.parse()))
            .collect()
    }

    /// Captures of a project created at or after `since_ms` (Unix milliseconds), oldest
    /// first.
    pub fn captures_since(&self, project_root: &str, since_ms: i64) -> Result<Vec<CaptureId>> {
        let mut stmt = self
            .conn
            .prepare(
                "SELECT id FROM captures WHERE project_root = ?1 AND created_at_ms >= ?2
                 ORDER BY created_at_ms, id",
            )
            .map_err(db_err)?;
        let rows = stmt
            .query_map(params![project_root, since_ms], |row| {
                row.get::<_, String>(0)
            })
            .map_err(db_err)?;
        rows.map(|r| r.map_err(db_err).and_then(|s| s.parse()))
            .collect()
    }

    /// Budget debits of the project's investigations recorded at or after `since_ms`, per
    /// investigation (most recent investigation first).
    pub fn ledger_totals(&self, project_root: &str, since_ms: i64) -> Result<Vec<LedgerTotal>> {
        self.ledger_groups("l.investigation_id", project_root, since_ms)?
            .into_iter()
            .map(|(id, counts)| {
                Ok(LedgerTotal {
                    investigation_id: id.parse()?,
                    counts,
                })
            })
            .collect()
    }

    /// The same debits per tool (most recent tool first).
    pub fn ledger_by_tool(&self, project_root: &str, since_ms: i64) -> Result<Vec<ToolTotal>> {
        Ok(self
            .ledger_groups("l.tool", project_root, since_ms)?
            .into_iter()
            .map(|(tool, counts)| ToolTotal { tool, counts })
            .collect())
    }

    /// `column` is one of the two constant group keys above, never user input.
    fn ledger_groups(
        &self,
        column: &str,
        project_root: &str,
        since_ms: i64,
    ) -> Result<Vec<(String, LedgerCounts)>> {
        let mut stmt = self
            .conn
            .prepare(&format!(
                "SELECT {column}, COUNT(*), SUM(l.follow_up), SUM(l.estimated_tokens), SUM(l.bytes),
                        SUM(l.bytes * l.follow_up), SUM(l.elapsed_ms), SUM(l.items), SUM(l.cut),
                        SUM(l.new_refs), SUM(l.repeated_refs)
                 FROM budget_ledger l JOIN investigations i ON i.id = l.investigation_id
                 WHERE i.project_root = ?1 AND l.created_at_ms >= ?2
                 GROUP BY {column} ORDER BY MAX(l.created_at_ms) DESC"
            ))
            .map_err(db_err)?;
        let rows = stmt
            .query_map(params![project_root, since_ms], |row| {
                let n = |i: usize| row.get::<_, i64>(i).map(|v| v as u64);
                Ok((
                    row.get::<_, String>(0)?,
                    LedgerCounts {
                        calls: n(1)?,
                        follow_up_calls: n(2)?,
                        estimated_tokens: n(3)?,
                        bytes: n(4)?,
                        follow_up_bytes: n(5)?,
                        elapsed_ms: n(6)?,
                        items: n(7)?,
                        cut: n(8)?,
                        new_refs: n(9)?,
                        repeated_refs: n(10)?,
                    },
                ))
            })
            .map_err(db_err)?;
        rows.map(|r| r.map_err(db_err)).collect()
    }

    /// Deletes a capture record (its spool files are the caller's). Returns whether it
    /// existed.
    pub fn delete_capture(&mut self, id: &CaptureId) -> Result<bool> {
        let n = self
            .conn
            .execute("DELETE FROM captures WHERE id = ?1", [id.as_str()])
            .map_err(db_err)?;
        Ok(n > 0)
    }

    /// Attaches a capture to an investigation of the same project. Idempotent; a capture
    /// already attached to another investigation yields `CONFLICT`.
    pub fn attach_capture(
        &mut self,
        capture: &CaptureId,
        investigation: &InvestigationId,
    ) -> Result<()> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(db_err)?;
        let inv_project: Option<String> = tx
            .query_row(
                "SELECT project_root FROM investigations WHERE id = ?1",
                [investigation.as_str()],
                |r| r.get(0),
            )
            .optional()
            .map_err(db_err)?;
        let inv_project =
            inv_project.ok_or_else(|| Error::NotFound(format!("investigation {investigation}")))?;
        let cap: Option<(String, Option<String>)> = tx
            .query_row(
                "SELECT project_root, investigation_id FROM captures WHERE id = ?1",
                [capture.as_str()],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()
            .map_err(db_err)?;
        let (cap_project, current) =
            cap.ok_or_else(|| Error::NotFound(format!("capture {capture}")))?;
        if cap_project != inv_project {
            return Err(Error::PermissionDenied(format!(
                "capture {capture} and investigation {investigation} belong to different projects"
            )));
        }
        match current {
            Some(existing) if existing == investigation.as_str() => {}
            Some(other) => {
                return Err(Error::Conflict(format!(
                    "capture {capture} is already attached to {other}"
                )));
            }
            None => {
                tx.execute(
                    "UPDATE captures SET investigation_id = ?1 WHERE id = ?2",
                    params![investigation.as_str(), capture.as_str()],
                )
                .map_err(db_err)?;
            }
        }
        tx.commit().map_err(db_err)
    }

    /// Host session ↔ capture association (audit, cleanup), never used as an authorisation.
    pub fn record_host_session(
        &mut self,
        host_session_id: &str,
        capture: &CaptureId,
    ) -> Result<()> {
        self.conn
            .execute(
                "INSERT OR IGNORE INTO host_associations (host_session_id, capture_id, created_at_ms) VALUES (?1, ?2, ?3)",
                params![host_session_id, capture.as_str(), now_ms()],
            )
            .map_err(db_err)?;
        Ok(())
    }

    // --- Budget ---------------------------------------------------------------------

    /// Debits an investigation's budget atomically across processes.
    ///
    /// `call_id` makes the operation idempotent: a second debit with the same id is not
    /// counted twice. With a hard cap, a debit that would exceed it is refused
    /// (`BUDGET_EXHAUSTED`) and nothing is recorded.
    pub fn debit_budget(
        &mut self,
        investigation: &InvestigationId,
        call_id: &str,
        estimated_tokens: u64,
        bytes: u64,
    ) -> Result<BudgetState> {
        self.debit_call(
            investigation,
            call_id,
            estimated_tokens,
            bytes,
            &CallMetrics::default(),
        )
    }

    /// [`Self::debit_budget`] that also records what the call delivered.
    pub fn debit_call(
        &mut self,
        investigation: &InvestigationId,
        call_id: &str,
        estimated_tokens: u64,
        bytes: u64,
        metrics: &CallMetrics,
    ) -> Result<BudgetState> {
        let tokens = to_i64(estimated_tokens, "estimated tokens")?;
        let bytes = to_i64(bytes, "bytes")?;
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(db_err)?;
        let limits: Option<(i64, Option<i64>)> = tx
            .query_row(
                "SELECT soft_budget_tokens, hard_budget_tokens FROM investigations WHERE id = ?1",
                [investigation.as_str()],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()
            .map_err(db_err)?;
        let (soft, hard) =
            limits.ok_or_else(|| Error::NotFound(format!("investigation {investigation}")))?;
        let already: bool = tx
            .query_row(
                "SELECT EXISTS (SELECT 1 FROM budget_ledger WHERE investigation_id = ?1 AND call_id = ?2)",
                params![investigation.as_str(), call_id],
                |r| r.get(0),
            )
            .map_err(db_err)?;
        if !already {
            let used: i64 = tx
                .query_row(
                    "SELECT COALESCE(SUM(estimated_tokens), 0) FROM budget_ledger WHERE investigation_id = ?1",
                    [investigation.as_str()],
                    |r| r.get(0),
                )
                .map_err(db_err)?;
            if let Some(hard) = hard
                && used + tokens > hard
            {
                return Err(Error::BudgetExhausted {
                    used: used as u64,
                    limit: hard as u64,
                });
            }
            tx.execute(
                "INSERT INTO budget_ledger (investigation_id, call_id, estimated_tokens, bytes, created_at_ms,
                                            tool, elapsed_ms, follow_up, items, cut)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
                params![
                    investigation.as_str(),
                    call_id,
                    tokens,
                    bytes,
                    now_ms(),
                    metrics.tool,
                    to_i64(metrics.elapsed_ms, "elapsed")?,
                    metrics.follow_up,
                    to_i64(metrics.items, "items")?,
                    to_i64(metrics.cut, "cut")?,
                ],
            )
            .map_err(db_err)?;
        }
        let state = budget_state(&tx, investigation, soft, hard)?;
        tx.commit().map_err(db_err)?;
        Ok(state)
    }

    pub fn budget(&self, investigation: &InvestigationId) -> Result<BudgetState> {
        let inv = self.investigation(investigation)?;
        budget_state(
            &self.conn,
            investigation,
            inv.soft_budget_tokens as i64,
            inv.hard_budget_tokens.map(|h| h as i64),
        )
    }

    // --- History of transmitted evidence ---------------------------------------------

    /// Marks references as transmitted (`seen`) by a query. Returns the number of newly
    /// marked references.
    pub fn mark_seen(
        &mut self,
        investigation: &InvestigationId,
        refs: &[String],
        query_id: &str,
    ) -> Result<usize> {
        let tx = self.conn.transaction().map_err(db_err)?;
        let mut added = 0;
        {
            let mut stmt = tx
                .prepare("INSERT OR IGNORE INTO seen (investigation_id, event_ref, query_id, created_at_ms) VALUES (?1, ?2, ?3, ?4)")
                .map_err(db_err)?;
            let now = now_ms();
            for r in refs {
                added += stmt
                    .execute(params![investigation.as_str(), r, query_id, now])
                    .map_err(db_err)?;
            }
        }
        tx.commit().map_err(db_err)?;
        Ok(added)
    }

    /// Records how many evidence references a debited call sent for the first time and how
    /// many it sent again.
    pub fn record_refs(
        &mut self,
        investigation: &InvestigationId,
        call_id: &str,
        new_refs: u64,
        repeated_refs: u64,
    ) -> Result<()> {
        self.conn
            .execute(
                "UPDATE budget_ledger SET new_refs = ?3, repeated_refs = ?4
                 WHERE investigation_id = ?1 AND call_id = ?2",
                params![
                    investigation.as_str(),
                    call_id,
                    to_i64(new_refs, "references")?,
                    to_i64(repeated_refs, "references")?
                ],
            )
            .map_err(db_err)?;
        Ok(())
    }

    /// Query that first transmitted the reference, if any.
    pub fn seen_in(
        &self,
        investigation: &InvestigationId,
        event_ref: &str,
    ) -> Result<Option<String>> {
        self.conn
            .query_row(
                "SELECT query_id FROM seen WHERE investigation_id = ?1 AND event_ref = ?2",
                params![investigation.as_str(), event_ref],
                |r| r.get(0),
            )
            .optional()
            .map_err(db_err)
    }
}

fn budget_state(
    conn: &Connection,
    investigation: &InvestigationId,
    soft: i64,
    hard: Option<i64>,
) -> Result<BudgetState> {
    let (used, bytes, debits): (i64, i64, i64) = conn
        .query_row(
            "SELECT COALESCE(SUM(estimated_tokens), 0), COALESCE(SUM(bytes), 0), COUNT(*)
             FROM budget_ledger WHERE investigation_id = ?1",
            [investigation.as_str()],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .map_err(db_err)?;
    Ok(BudgetState::compute(
        used as u64,
        bytes as u64,
        debits as u64,
        soft as u64,
        hard.map(|h| h as u64),
    ))
}

#[cfg(test)]
mod tests;
