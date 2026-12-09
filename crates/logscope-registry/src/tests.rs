use super::*;
use logscope_model::process::{
    CaptureCompleteness, MANIFEST_SCHEMA_VERSION, ProcessOutcome, RedactedInvocation,
};

fn open() -> (tempfile::TempDir, Registry) {
    let dir = tempfile::tempdir().unwrap();
    let registry = Registry::open_in(dir.path()).unwrap();
    (dir, registry)
}

fn investigation(registry: &mut Registry, project: &str, hard: Option<u64>) -> Investigation {
    registry
        .create_investigation(NewInvestigation {
            project_root: project.into(),
            goal: Some("video freezes".into()),
            soft_budget_tokens: 1000,
            hard_budget_tokens: hard,
        })
        .unwrap()
}

fn manifest(id: CaptureId) -> CaptureManifest {
    CaptureManifest {
        schema_version: MANIFEST_SCHEMA_VERSION,
        capture_id: id,
        investigation_id: None,
        invocation: RedactedInvocation {
            program: "adb".into(),
            args: vec!["logcat".into(), "-d".into()],
            cwd: "<project>".into(),
        },
        started_at_unix_ms: 10,
        finished_at_unix_ms: Some(20),
        outcome: ProcessOutcome::Exited { code: 0 },
        streams: vec![],
        completeness: CaptureCompleteness::Complete,
        format_hint: None,
        printed: None,
        conditions: Default::default(),
    }
}

#[test]
fn captures_are_listed_aged_and_deleted_per_project() {
    let (_dir, mut registry) = open();
    let a = registry.new_capture_id().unwrap();
    let b = registry.new_capture_id().unwrap();
    let other = registry.new_capture_id().unwrap();
    registry.record_capture(&manifest(a.clone()), "/p").unwrap();
    std::thread::sleep(std::time::Duration::from_millis(5));
    registry.record_capture(&manifest(b.clone()), "/p").unwrap();
    registry
        .record_capture(&manifest(other.clone()), "/q")
        .unwrap();
    assert_eq!(
        registry.recent_captures("/p", 10).unwrap(),
        [b.clone(), a.clone()]
    );
    assert!(
        registry
            .captures_created_before("/p", 0)
            .unwrap()
            .is_empty()
    );
    let all = registry.captures_created_before("/p", i64::MAX).unwrap();
    assert_eq!(all, [a.clone(), b.clone()]);
    assert!(registry.delete_capture(&a).unwrap());
    assert!(!registry.delete_capture(&a).unwrap());
    assert_eq!(registry.recent_captures("/p", 10).unwrap(), [b]);
    assert_eq!(registry.recent_captures("/q", 10).unwrap(), [other]);
}

#[test]
fn investigation_status_captures_and_seen_count() {
    let (_dir, mut registry) = open();
    let inv = investigation(&mut registry, "/p", None);
    registry
        .set_investigation_status(&inv.id, "closed")
        .unwrap();
    assert_eq!(registry.investigation(&inv.id).unwrap().status, "closed");
    let cap = registry.new_capture_id().unwrap();
    registry
        .record_capture(&manifest(cap.clone()), "/p")
        .unwrap();
    assert!(registry.investigation_captures(&inv.id).unwrap().is_empty());
    registry.attach_capture(&cap, &inv.id).unwrap();
    assert_eq!(registry.investigation_captures(&inv.id).unwrap(), [cap]);
    assert_eq!(registry.seen_count(&inv.id).unwrap(), 0);
    registry
        .mark_seen(&inv.id, &["a:1".into(), "a:2".into()], "q1")
        .unwrap();
    assert_eq!(registry.seen_count(&inv.id).unwrap(), 2);
    let missing = InvestigationId::from_random([1; 8]);
    assert!(
        registry
            .set_investigation_status(&missing, "closed")
            .is_err()
    );
}

#[test]
fn salt_is_created_once_and_kept() {
    let dir = tempfile::tempdir().unwrap();
    let a = load_or_create_salt(dir.path()).unwrap();
    let b = load_or_create_salt(dir.path()).unwrap();
    assert_eq!(a, b);
    assert_ne!(a, [0; 32]);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(dir.path().join(SALT_FILE))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600);
    }
    std::fs::write(dir.path().join(SALT_FILE), b"short").unwrap();
    assert!(load_or_create_salt(dir.path()).is_err());
}

/// A process that finds the salt file created but not yet written by another one waits for
/// its content instead of calling it corrupt.
#[test]
fn salt_being_written_by_another_process_is_awaited() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(SALT_FILE);
    std::fs::write(&path, b"").unwrap();
    let writer = std::thread::spawn({
        let path = path.clone();
        move || {
            std::thread::sleep(Duration::from_millis(100));
            std::fs::write(path, [7u8; 32]).unwrap();
        }
    });
    assert_eq!(load_or_create_salt(dir.path()).unwrap(), [7u8; 32]);
    writer.join().unwrap();
}

/// Processes starting together on a new state directory all get the same salt.
#[test]
fn concurrent_salt_creation_agrees() {
    let dir = tempfile::tempdir().unwrap();
    let threads: Vec<_> = (0..8)
        .map(|_| {
            let state = dir.path().to_path_buf();
            std::thread::spawn(move || load_or_create_salt(&state).unwrap())
        })
        .collect();
    let salts: Vec<_> = threads.into_iter().map(|t| t.join().unwrap()).collect();
    assert!(salts.iter().all(|s| s == &salts[0]));
}

#[test]
fn creates_schema_and_reopens_idempotently() {
    let (dir, registry) = open();
    assert_eq!(registry.schema_version().unwrap(), SCHEMA_VERSION);
    drop(registry);
    let again = Registry::open_in(dir.path()).unwrap();
    assert_eq!(again.schema_version().unwrap(), SCHEMA_VERSION);
}

#[test]
fn refuses_newer_schema() {
    let (dir, registry) = open();
    registry
        .conn
        .pragma_update(None, "user_version", SCHEMA_VERSION + 1)
        .unwrap();
    drop(registry);
    let err = Registry::open_in(dir.path()).unwrap_err();
    assert_eq!(err.code(), "REGISTRY_ERROR");
}

#[test]
fn investigation_roundtrip_and_unpredictable_ids() {
    let (_dir, mut registry) = open();
    let a = investigation(&mut registry, "/p", None);
    let b = investigation(&mut registry, "/p", None);
    assert_ne!(a.id, b.id);
    assert_eq!(registry.investigation(&a.id).unwrap(), a);
    let missing: InvestigationId = "inv_0000000000000000".parse().unwrap();
    assert_eq!(
        registry.investigation(&missing).unwrap_err().code(),
        "NOT_FOUND"
    );
}

#[test]
fn snapshots_attach_and_resolve_by_prefix() {
    let (_dir, mut registry) = open();
    let inv = investigation(&mut registry, "/p", None);
    let id = SnapshotId::from_digest([0xab; 32]);
    let record = SnapshotRecord {
        id,
        path: "/logs/a.log".into(),
        byte_len: 42,
        quick_key: "{}".into(),
        source_kind: "file".into(),
    };
    assert_eq!(
        registry.attach_snapshot(&inv.id, &id).unwrap_err().code(),
        "NOT_FOUND"
    );
    registry.register_snapshot(&record).unwrap();
    registry.register_snapshot(&record).unwrap();
    registry.attach_snapshot(&inv.id, &id).unwrap();
    registry.attach_snapshot(&inv.id, &id).unwrap();
    assert_eq!(registry.investigation_snapshots(&inv.id).unwrap(), vec![id]);
    assert_eq!(registry.resolve_snapshot_prefix(&id.short()).unwrap(), id);
    assert_eq!(registry.snapshot(&id).unwrap(), record);

    let mut close = [0xab; 32];
    close[31] = 0;
    registry
        .register_snapshot(&SnapshotRecord {
            id: SnapshotId::from_digest(close),
            ..record.clone()
        })
        .unwrap();
    assert_eq!(
        registry
            .resolve_snapshot_prefix(&id.short())
            .unwrap_err()
            .code(),
        "CONFLICT"
    );
    assert_eq!(registry.resolve_snapshot_prefix(&id.to_hex()).unwrap(), id);
    assert_eq!(
        registry.resolve_snapshot_prefix("abc").unwrap_err().code(),
        "INVALID_ID"
    );
}

#[test]
fn snapshots_keep_their_attachment_order() {
    let (_dir, mut registry) = open();
    let inv = investigation(&mut registry, "/p", None);
    // Digests in descending order, attached within the same millisecond.
    let ids: Vec<_> = [0xf0u8, 0x80, 0x10]
        .into_iter()
        .map(|b| SnapshotId::from_digest([b; 32]))
        .collect();
    for (i, id) in ids.iter().enumerate() {
        registry
            .register_snapshot(&SnapshotRecord {
                id: *id,
                path: format!("/logs/{i}.log").into(),
                byte_len: 1,
                quick_key: "{}".into(),
                source_kind: "file".into(),
            })
            .unwrap();
    }
    for id in &ids {
        registry.attach_snapshot(&inv.id, id).unwrap();
    }
    assert_eq!(registry.investigation_snapshots(&inv.id).unwrap(), ids);
}

#[test]
fn captures_attach_only_within_same_project() {
    let (_dir, mut registry) = open();
    let inv = investigation(&mut registry, "/project-a", None);
    let other_inv = investigation(&mut registry, "/project-a", None);
    let foreign_inv = investigation(&mut registry, "/project-b", None);
    let cap = registry.new_capture_id().unwrap();
    registry
        .record_capture(&manifest(cap.clone()), "/project-a")
        .unwrap();

    assert_eq!(
        registry.unattached_captures("/project-a", 10).unwrap(),
        vec![cap.clone()]
    );
    assert!(
        registry
            .unattached_captures("/project-b", 10)
            .unwrap()
            .is_empty()
    );

    assert_eq!(
        registry
            .attach_capture(&cap, &foreign_inv.id)
            .unwrap_err()
            .code(),
        "PERMISSION_DENIED"
    );
    registry.attach_capture(&cap, &inv.id).unwrap();
    registry.attach_capture(&cap, &inv.id).unwrap();
    assert_eq!(
        registry
            .attach_capture(&cap, &other_inv.id)
            .unwrap_err()
            .code(),
        "CONFLICT"
    );
    assert!(
        registry
            .unattached_captures("/project-a", 10)
            .unwrap()
            .is_empty()
    );

    let record = registry.capture(&cap).unwrap();
    assert_eq!(record.investigation_id, Some(inv.id.clone()));
    assert_eq!(record.manifest.outcome, ProcessOutcome::Exited { code: 0 });

    // Another project cannot overwrite the manifest.
    assert_eq!(
        registry
            .record_capture(&manifest(cap.clone()), "/project-b")
            .unwrap_err()
            .code(),
        "PERMISSION_DENIED"
    );
    registry
        .record_host_session("host-session-1", &cap)
        .unwrap();
}

#[test]
fn soft_budget_levels_and_idempotent_debits() {
    let (_dir, mut registry) = open();
    let inv = investigation(&mut registry, "/p", None);
    assert_eq!(registry.budget(&inv.id).unwrap().level, BudgetLevel::Normal);
    assert_eq!(
        registry
            .debit_budget(&inv.id, "q1", 500, 2000)
            .unwrap()
            .level,
        BudgetLevel::Half
    );
    let again = registry.debit_budget(&inv.id, "q1", 500, 2000).unwrap();
    assert_eq!(
        again.used_estimated_tokens, 500,
        "same call id must not debit twice"
    );
    assert_eq!(
        registry.debit_budget(&inv.id, "q2", 300, 1).unwrap().level,
        BudgetLevel::High
    );
    let over = registry.debit_budget(&inv.id, "q3", 900, 1).unwrap();
    assert_eq!(over.level, BudgetLevel::Exceeded);
    assert_eq!(over.used_estimated_tokens, 1700, "soft budget never blocks");
    assert_eq!(over.debits, 3);
}

#[test]
fn hard_budget_refuses_without_recording() {
    let (_dir, mut registry) = open();
    let inv = investigation(&mut registry, "/p", Some(100));
    registry.debit_budget(&inv.id, "a", 60, 0).unwrap();
    let err = registry.debit_budget(&inv.id, "b", 60, 0).unwrap_err();
    assert!(matches!(
        err,
        Error::BudgetExhausted {
            used: 60,
            limit: 100
        }
    ));
    assert_eq!(registry.budget(&inv.id).unwrap().used_estimated_tokens, 60);
    registry.debit_budget(&inv.id, "c", 40, 0).unwrap();
}

#[test]
fn seen_history_is_deduplicated() {
    let (_dir, mut registry) = open();
    let inv = investigation(&mut registry, "/p", None);
    let refs = vec!["abababababab:1".to_owned(), "abababababab:9".to_owned()];
    assert_eq!(registry.mark_seen(&inv.id, &refs, "q1").unwrap(), 2);
    assert_eq!(registry.mark_seen(&inv.id, &refs, "q2").unwrap(), 0);
    assert_eq!(
        registry
            .seen_in(&inv.id, "abababababab:9")
            .unwrap()
            .as_deref(),
        Some("q1")
    );
    assert_eq!(registry.seen_in(&inv.id, "abababababab:5").unwrap(), None);
}

#[test]
fn captures_since_and_ledger_totals_stay_in_the_project() {
    let (_dir, mut registry) = open();
    let a = registry.new_capture_id().unwrap();
    let foreign = registry.new_capture_id().unwrap();
    registry.record_capture(&manifest(a.clone()), "/p").unwrap();
    registry
        .record_capture(&manifest(foreign.clone()), "/q")
        .unwrap();
    assert_eq!(registry.captures_since("/p", 0).unwrap(), vec![a]);
    assert!(registry.captures_since("/p", i64::MAX).unwrap().is_empty());

    let inv = investigation(&mut registry, "/p", None);
    let other = investigation(&mut registry, "/q", None);
    registry.debit_budget(&inv.id, "c1", 10, 40).unwrap();
    registry.debit_budget(&inv.id, "c2", 5, 20).unwrap();
    registry.debit_budget(&other.id, "c1", 7, 28).unwrap();
    let totals = registry.ledger_totals("/p", 0).unwrap();
    assert_eq!(
        totals,
        vec![LedgerTotal {
            investigation_id: inv.id,
            counts: LedgerCounts {
                calls: 2,
                estimated_tokens: 15,
                bytes: 60,
                ..LedgerCounts::default()
            },
        }]
    );
    assert!(registry.ledger_totals("/p", i64::MAX).unwrap().is_empty());
}

#[test]
fn ledger_records_what_each_call_delivered() {
    let (_dir, mut registry) = open();
    let inv = investigation(&mut registry, "/p", None);
    let search = |follow_up, items, cut| CallMetrics {
        tool: "search_events".into(),
        elapsed_ms: 12,
        follow_up,
        items,
        cut,
    };
    registry
        .debit_call(&inv.id, "c1", 100, 300, &search(false, 20, 5))
        .unwrap();
    registry.record_refs(&inv.id, "c1", 20, 0).unwrap();
    registry
        .debit_call(&inv.id, "c2", 40, 120, &search(true, 5, 0))
        .unwrap();
    registry.record_refs(&inv.id, "c2", 3, 2).unwrap();
    let read = CallMetrics {
        tool: "read_evidence".into(),
        elapsed_ms: 3,
        items: 2,
        ..CallMetrics::default()
    };
    registry.debit_call(&inv.id, "c3", 30, 90, &read).unwrap();
    registry.record_refs(&inv.id, "c3", 0, 2).unwrap();
    // A replayed call id is neither debited nor recorded twice.
    registry.debit_call(&inv.id, "c3", 30, 90, &read).unwrap();

    let tools = registry.ledger_by_tool("/p", 0).unwrap();
    assert_eq!(tools.len(), 2);
    let search = tools.iter().find(|t| t.tool == "search_events").unwrap();
    assert_eq!(
        search.counts,
        LedgerCounts {
            calls: 2,
            follow_up_calls: 1,
            estimated_tokens: 140,
            bytes: 420,
            follow_up_bytes: 120,
            elapsed_ms: 24,
            items: 25,
            cut: 5,
            new_refs: 23,
            repeated_refs: 2,
        }
    );
    let total = &registry.ledger_totals("/p", 0).unwrap()[0].counts;
    assert_eq!((total.calls, total.bytes, total.repeated_refs), (3, 510, 4));
    assert!(registry.ledger_by_tool("/q", 0).unwrap().is_empty());
}

#[test]
fn version_1_ledger_rows_migrate_with_empty_metrics() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(REGISTRY_FILE);
    {
        let conn = Connection::open(&path).unwrap();
        conn.execute_batch(schema::MIGRATIONS[0]).unwrap();
        conn.pragma_update(None, "user_version", 1).unwrap();
        conn.execute_batch(
            "INSERT INTO investigations (id, project_root, created_at_ms, status, soft_budget_tokens)
             VALUES ('inv_00000000000000000000000000', '/p', 0, 'open', 1000);
             INSERT INTO budget_ledger (investigation_id, call_id, estimated_tokens, bytes, created_at_ms)
             VALUES ('inv_00000000000000000000000000', 'old', 50, 150, 1);",
        )
        .unwrap();
    }
    let registry = Registry::open(&path).unwrap();
    assert_eq!(registry.schema_version().unwrap(), SCHEMA_VERSION);
    let tools = registry.ledger_by_tool("/p", 0).unwrap();
    assert_eq!(
        tools,
        vec![ToolTotal {
            tool: String::new(),
            counts: LedgerCounts {
                calls: 1,
                estimated_tokens: 50,
                bytes: 150,
                ..LedgerCounts::default()
            },
        }]
    );
}
