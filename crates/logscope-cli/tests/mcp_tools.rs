//! M3.5 MCP tools end to end over stdio: open, search, evidence, roots, seen history,
//! pagination, budget, redaction and resumption by a new server process.

mod common;

use std::path::Path;

use common::McpChild;
use serde_json::{Value, json};

const SECRETS: &[&str] = &["SECRETBEARER456", "SECRETPASS000"];

/// 200 events: INFO noise, a WARN every 5 lines, two ERRORs, two secrets.
fn write_project(project: &Path) {
    let mut log = String::new();
    for i in 0..200u32 {
        let time = format!("11-20 10:00:{:02}.{:03}", i / 10, (i % 10) * 100);
        let line = match i {
            120 => format!(
                "{time}  1000  1002 E Payment : Authorization: Bearer SECRETBEARER456 rejected"
            ),
            121 => format!("{time}  1000  1002 W Auth    : login password=SECRETPASS000 user=bob"),
            150 => format!("{time}  1000  1003 E Pool    : exhausted 20/20 waiters=7"),
            i if i % 5 == 0 => format!("{time}  1000  1003 W Pool    : slow acquire {i}"),
            i => format!("{time}  1000  1001 I Noise   : tick {i}"),
        };
        log.push_str(&line);
        log.push('\n');
    }
    std::fs::create_dir_all(project.join("logs")).unwrap();
    std::fs::write(project.join("logs/app.log"), log).unwrap();
}

fn assert_no_secret(text: &str) {
    for s in SECRETS {
        assert!(!text.contains(s), "secret {s} leaked: {text}");
    }
}

fn ids(envelope: &Value) -> Vec<String> {
    envelope["data"]
        .as_array()
        .unwrap()
        .iter()
        .map(|i| i["id"].as_str().unwrap().to_owned())
        .collect()
}

#[test]
fn investigation_round_trip_over_stdio() {
    let dir = tempfile::tempdir().unwrap();
    let project = dir.path().join("project");
    let home = dir.path().join("home");
    write_project(&project);
    std::fs::write(dir.path().join("outside.log"), "secret outside\n").unwrap();

    let mut server = McpChild::spawn(Some(&project), Some(&home));
    server.initialize();

    // Paths outside the project are refused without revealing whether they exist.
    for path in ["../outside.log", "../missing.log"] {
        let code = server.err("open_investigation", json!({"sources": [{"path": path}]}));
        assert_eq!(code, "PERMISSION_DENIED", "{path}");
    }
    assert_eq!(
        server.err(
            "open_investigation",
            json!({"sources": [{"path": "logs/app.log", "format": "nope"}]})
        ),
        "UNSUPPORTED_FORMAT"
    );

    let (open, open_len) = server.ok(
        "open_investigation",
        json!({"sources": [{"path": "logs/app.log"}], "goal": "pool errors", "budget_tokens": 20000}),
    );
    assert!(open_len <= 6_000, "{open_len}");
    let inv = open["investigation_id"].as_str().unwrap().to_owned();
    assert!(inv.starts_with("inv_"));
    let source = &open["data"][0];
    assert_eq!(source["source"], "s1");
    assert_eq!(source["file"], "logs/app.log");
    assert_eq!(source["format"], "logcat");
    assert_eq!(source["events"], 200);
    assert_eq!(source["most_warnings_errors"][0]["name"], "Pool", "{open}");
    assert!(open["budget"]["used_estimated_tokens"].as_u64().unwrap() > 0);
    assert_eq!(open["budget"]["soft_limit_estimated_tokens"], 20000);
    assert!(!open.to_string().contains(&*project.to_string_lossy()));

    // Errors only.
    let (errors, _) = server.ok(
        "search_events",
        json!({"investigation_id": inv, "severity_min": "error"}),
    );
    assert_eq!(errors["stats"]["matched"], 2, "{errors}");
    assert_eq!(errors["complete"], true);
    assert_eq!(errors["data"][1]["component"], "Pool");
    assert_eq!(errors["data"][1]["lines"], json!([151, 151]));
    let pool_error = errors["data"][1]["id"].as_str().unwrap().to_owned();

    // The same query again: events already sent come back as short references.
    let (again, _) = server.ok(
        "search_events",
        json!({"investigation_id": inv, "severity_min": "error"}),
    );
    assert_eq!(again["stats"]["already_seen"], 2);
    assert_eq!(
        again["data"][1],
        json!({"id": pool_error, "seen_in": errors["query_id"]})
    );
    let (full, _) = server.ok(
        "search_events",
        json!({"investigation_id": inv, "severity_min": "error", "include_seen": true}),
    );
    assert_eq!(full["stats"]["already_seen"], 0);
    assert!(
        full["data"][1]["message"]
            .as_str()
            .unwrap()
            .contains("exhausted")
    );

    // Complete, stable pagination through cursors.
    let mut seen = Vec::new();
    let mut cursor: Option<String> = None;
    loop {
        let mut args = json!({"investigation_id": inv, "components": ["Pool"], "limit": 7, "include_seen": true});
        if let Some(c) = &cursor {
            args["cursor"] = json!(c);
        }
        let (page, len) = server.ok("search_events", args);
        assert!(len <= 6_000);
        seen.extend(ids(&page));
        match page["next_cursor"].as_str() {
            Some(c) => cursor = Some(c.to_owned()),
            None => break,
        }
    }
    // Multiples of 5 except 120 (Payment): 38 slow acquires + the exhausted pool at 150.
    assert_eq!(seen.len(), 39);
    let mut dedup = seen.clone();
    dedup.dedup();
    assert_eq!(dedup.len(), seen.len());

    // A changed query invalidates the cursor.
    let pool_cursor = cursor_of(&mut server, &inv);
    assert_eq!(
        server.err(
            "search_events",
            json!({"investigation_id": inv, "components": ["Noise"], "cursor": pool_cursor})
        ),
        "STALE_CURSOR"
    );

    // Time window around the pool error, other components included.
    let (window, _) = server.ok(
        "search_events",
        json!({"investigation_id": inv, "around": pool_error, "before_ms": 300, "after_ms": 0, "include_seen": true}),
    );
    assert_eq!(window["stats"]["matched"], 4, "{window}");

    // Exact evidence with context; a bad id fails alone.
    let (evidence, _) = server.ok(
        "read_evidence",
        json!({"investigation_id": inv, "events": [pool_error, "000000000000:0"], "context_lines": 2}),
    );
    let item = &evidence["data"][0];
    assert!(item["raw"].as_str().unwrap().contains("exhausted 20/20"));
    assert_eq!(item["before"].as_array().unwrap().len(), 2);
    assert_eq!(item["source"], "s1");
    assert_eq!(evidence["data"][1]["error"]["code"], "EVENT_NOT_FOUND");

    // Redaction everywhere, including evidence context and raw-target search.
    let (secret_search, _) = server.ok(
        "search_events",
        json!({"investigation_id": inv, "terms": ["Bearer", "password"], "raw": true, "include_seen": true}),
    );
    assert_eq!(secret_search["stats"]["matched"], 2);
    assert!(secret_search["redactions"].as_u64().unwrap() >= 2);
    let secret_ids = ids(&secret_search);
    let (secret_evidence, _) = server.ok(
        "read_evidence",
        json!({"investigation_id": inv, "events": secret_ids, "context_lines": 3}),
    );
    for text in [secret_search.to_string(), secret_evidence.to_string()] {
        assert_no_secret(&text);
    }

    // Typed errors for bad input.
    assert_eq!(
        server.err(
            "search_events",
            json!({"investigation_id": "inv_0000000000000000"})
        ),
        "NOT_FOUND"
    );
    assert_eq!(
        server.err(
            "search_events",
            json!({"investigation_id": inv, "terms": ["("], "regex": true})
        ),
        "INVALID_QUERY"
    );
    assert_eq!(
        server.err(
            "search_events",
            json!({"investigation_id": inv, "before_ms": 10})
        ),
        "INVALID_QUERY"
    );
    assert!(server.close().success());

    // A new server process resumes the investigation from the registry: same labels, same
    // seen history, same budget ledger.
    let mut server = McpChild::spawn(Some(&project), Some(&home));
    server.initialize();
    let (resumed, _) = server.ok(
        "search_events",
        json!({"investigation_id": inv, "severity_min": "error"}),
    );
    assert_eq!(resumed["stats"]["already_seen"], 2);
    assert!(
        resumed["budget"]["used_estimated_tokens"].as_u64().unwrap()
            > open["budget"]["used_estimated_tokens"].as_u64().unwrap()
    );
    let (reopened, _) = server.ok("open_investigation", json!({"investigation_id": inv}));
    assert_eq!(reopened["resumed"], true);
    assert_eq!(reopened["data"][0]["source"], "s1");
    assert_eq!(reopened["data"][0]["index"], "cached");
    assert!(server.close().success());

    // Another project cannot use this investigation.
    let other = dir.path().join("other");
    std::fs::create_dir_all(&other).unwrap();
    let mut server = McpChild::spawn(Some(&other), Some(&home));
    server.initialize();
    assert_eq!(
        server.err("search_events", json!({"investigation_id": inv})),
        "PERMISSION_DENIED"
    );
    assert!(server.close().success());
}

fn cursor_of(server: &mut McpChild, inv: &str) -> String {
    let (page, _) = server.ok(
        "search_events",
        json!({"investigation_id": inv, "components": ["Pool"], "limit": 1, "include_seen": true}),
    );
    page["next_cursor"].as_str().unwrap().to_owned()
}

#[test]
fn soft_budget_warns_then_reduces_output() {
    let dir = tempfile::tempdir().unwrap();
    let project = dir.path().join("project");
    let home = dir.path().join("home");
    write_project(&project);
    let mut server = McpChild::spawn(Some(&project), Some(&home));
    server.initialize();
    let (open, _) = server.ok(
        "open_investigation",
        json!({"sources": [{"path": "logs/app.log"}], "budget_tokens": 1000}),
    );
    let inv = open["investigation_id"].as_str().unwrap().to_owned();
    let mut warned = false;
    let mut last_len = usize::MAX;
    for _ in 0..4 {
        let (page, len) = server.ok(
            "search_events",
            json!({"investigation_id": inv, "include_seen": true, "limit": 100, "max_tokens": 4000}),
        );
        let warnings = page["warnings"].to_string();
        warned |= warnings.contains("budget");
        if page["budget"]["level"] == "exceeded" {
            last_len = len;
        }
    }
    assert!(warned);
    // Beyond the soft budget, calls are still served but reduced to about 1000 tokens.
    assert!(last_len <= 3_000, "{last_len}");
    assert!(server.close().success());
}

#[test]
fn tight_call_budget_paginates_without_skipping() {
    let dir = tempfile::tempdir().unwrap();
    let project = dir.path().join("project");
    let home = dir.path().join("home");
    write_project(&project);
    let mut server = McpChild::spawn(Some(&project), Some(&home));
    server.initialize();
    let (open, _) = server.ok(
        "open_investigation",
        json!({"sources": [{"path": "logs/app.log"}]}),
    );
    let inv = open["investigation_id"].as_str().unwrap().to_owned();
    let mut all = Vec::new();
    let mut cursor: Option<String> = None;
    for _ in 0..100 {
        let mut args =
            json!({"investigation_id": inv, "max_tokens": 500, "limit": 100, "include_seen": true});
        if let Some(c) = &cursor {
            args["cursor"] = json!(c);
        }
        let (page, len) = server.ok("search_events", args);
        assert!(len <= 1_500, "{len}");
        all.extend(ids(&page));
        match page["next_cursor"].as_str() {
            Some(c) => cursor = Some(c.to_owned()),
            None => break,
        }
    }
    assert_eq!(all.len(), 200);
    assert!(server.close().success());
}
