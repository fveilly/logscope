//! Versioned registry schema and migrations (version in `PRAGMA user_version`).

use logscope_model::{Error, Result};
use rusqlite::{Connection, TransactionBehavior};

/// Most recent schema version known to this binary.
pub const SCHEMA_VERSION: u32 = 2;

/// Migrations: element `i` moves the schema from version `i` to `i + 1`.
pub(crate) const MIGRATIONS: &[&str] = &[
    // 0 -> 1
    "
    CREATE TABLE investigations (
        id TEXT PRIMARY KEY,
        project_root TEXT NOT NULL,
        goal TEXT,
        created_at_ms INTEGER NOT NULL,
        status TEXT NOT NULL,
        soft_budget_tokens INTEGER NOT NULL CHECK (soft_budget_tokens >= 0),
        hard_budget_tokens INTEGER CHECK (hard_budget_tokens IS NULL OR hard_budget_tokens >= 0)
    );
    CREATE TABLE snapshots (
        id TEXT PRIMARY KEY CHECK (length(id) = 64),
        path TEXT NOT NULL,
        byte_len INTEGER NOT NULL,
        quick_key TEXT NOT NULL,
        source_kind TEXT NOT NULL,
        created_at_ms INTEGER NOT NULL
    );
    CREATE TABLE investigation_snapshots (
        investigation_id TEXT NOT NULL REFERENCES investigations(id) ON DELETE CASCADE,
        snapshot_id TEXT NOT NULL REFERENCES snapshots(id),
        attached_at_ms INTEGER NOT NULL,
        PRIMARY KEY (investigation_id, snapshot_id)
    );
    CREATE TABLE captures (
        id TEXT PRIMARY KEY,
        investigation_id TEXT REFERENCES investigations(id) ON DELETE SET NULL,
        project_root TEXT NOT NULL,
        manifest TEXT NOT NULL,
        created_at_ms INTEGER NOT NULL
    );
    CREATE INDEX captures_by_project ON captures (project_root, investigation_id, created_at_ms);
    CREATE TABLE budget_ledger (
        seq INTEGER PRIMARY KEY AUTOINCREMENT,
        investigation_id TEXT NOT NULL REFERENCES investigations(id) ON DELETE CASCADE,
        call_id TEXT NOT NULL,
        estimated_tokens INTEGER NOT NULL CHECK (estimated_tokens >= 0),
        bytes INTEGER NOT NULL CHECK (bytes >= 0),
        created_at_ms INTEGER NOT NULL,
        UNIQUE (investigation_id, call_id)
    );
    CREATE TABLE seen (
        investigation_id TEXT NOT NULL REFERENCES investigations(id) ON DELETE CASCADE,
        event_ref TEXT NOT NULL,
        query_id TEXT NOT NULL,
        created_at_ms INTEGER NOT NULL,
        PRIMARY KEY (investigation_id, event_ref)
    );
    CREATE TABLE host_associations (
        host_session_id TEXT NOT NULL,
        capture_id TEXT NOT NULL REFERENCES captures(id) ON DELETE CASCADE,
        created_at_ms INTEGER NOT NULL,
        PRIMARY KEY (host_session_id, capture_id)
    );
    ",
    // 1 -> 2: what each call delivered (spec section 9.4). Rows recorded before keep zeros
    // and an empty tool.
    "
    ALTER TABLE budget_ledger ADD COLUMN tool TEXT NOT NULL DEFAULT '';
    ALTER TABLE budget_ledger ADD COLUMN elapsed_ms INTEGER NOT NULL DEFAULT 0 CHECK (elapsed_ms >= 0);
    ALTER TABLE budget_ledger ADD COLUMN follow_up INTEGER NOT NULL DEFAULT 0 CHECK (follow_up IN (0, 1));
    ALTER TABLE budget_ledger ADD COLUMN items INTEGER NOT NULL DEFAULT 0 CHECK (items >= 0);
    ALTER TABLE budget_ledger ADD COLUMN cut INTEGER NOT NULL DEFAULT 0 CHECK (cut >= 0);
    ALTER TABLE budget_ledger ADD COLUMN new_refs INTEGER NOT NULL DEFAULT 0 CHECK (new_refs >= 0);
    ALTER TABLE budget_ledger ADD COLUMN repeated_refs INTEGER NOT NULL DEFAULT 0 CHECK (repeated_refs >= 0);
    ",
];

pub fn current_version(conn: &Connection) -> Result<u32> {
    conn.query_row("PRAGMA user_version", [], |r| r.get::<_, u32>(0))
        .map_err(|e| Error::Registry(e.to_string()))
}

/// Applies missing migrations in an exclusive transaction. Refuses a database created by a
/// newer version.
pub fn migrate(conn: &mut Connection) -> Result<()> {
    let err = |e: rusqlite::Error| Error::Registry(e.to_string());
    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(err)?;
    let version = tx
        .query_row("PRAGMA user_version", [], |r| r.get::<_, u32>(0))
        .map_err(err)?;
    if version > SCHEMA_VERSION {
        return Err(Error::Registry(format!(
            "registry schema version {version} is newer than supported version {SCHEMA_VERSION}; upgrade logscope"
        )));
    }
    for (index, sql) in MIGRATIONS.iter().enumerate().skip(version as usize) {
        tx.execute_batch(sql).map_err(err)?;
        tx.pragma_update(None, "user_version", index as u32 + 1)
            .map_err(err)?;
    }
    tx.commit().map_err(err)
}
