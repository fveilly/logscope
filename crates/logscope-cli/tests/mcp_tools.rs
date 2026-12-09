//! MCP tools end to end over stdio: open, rank, search (compact rows, relevance and file
//! order), evidence, roots, seen history, pagination, budget, redaction and resumption by a
//! new server process.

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

/// Event ids of a search page: `<snapshot>:<offset>` for every compact row.
fn ids(envelope: &Value) -> Vec<String> {
    let snapshot = envelope["snapshot"].as_str().unwrap();
    envelope["data"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| {
            let offset = match &row[0] {
                Value::String(s) => s.clone(),
                other => other.to_string(),
            };
            format!("{snapshot}:{offset}")
        })
        .collect()
}

fn unique(mut ids: Vec<String>) -> usize {
    ids.sort();
    ids.dedup();
    ids.len()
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
    assert!(source["profiles"].is_array());
    assert!(open["budget"]["used_estimated_tokens"].as_u64().unwrap() > 0);
    assert_eq!(open["budget"]["soft_limit_estimated_tokens"], 20000);
    assert_eq!(open["schema_version"], 2);
    assert!(!open.to_string().contains(&*project.to_string_lossy()));

    // Errors only, in file order: compact rows [offset, line, time, sev, component, ...].
    let (errors, _) = server.ok(
        "search_events",
        json!({"investigation_id": inv, "severity_min": "error", "order": "file"}),
    );
    assert_eq!(errors["stats"]["matched"], 2, "{errors}");
    assert_eq!(errors["complete"], true);
    assert_eq!(errors["order"], "file");
    assert_eq!(errors["columns"][4], "component");
    let row = &errors["data"][1];
    assert_eq!(row[4], "Pool");
    assert_eq!(row[1], 151);
    assert_eq!(row[3], "E");
    assert_eq!(row[5], 1000);
    assert!(row[7].as_str().unwrap().contains("exhausted"));
    let pool_error = ids(&errors)[1].clone();

    // The same query again: events already sent come back as two-element rows.
    let (again, _) = server.ok(
        "search_events",
        json!({"investigation_id": inv, "severity_min": "error", "order": "file"}),
    );
    assert_eq!(again["stats"]["already_seen"], 2);
    let query = errors["query_id"].as_str().unwrap();
    assert_eq!(again["data"][1], json!([row[0], format!("={query}")]));
    let (full, _) = server.ok(
        "search_events",
        json!({"investigation_id": inv, "severity_min": "error", "include_seen": true, "order": "file"}),
    );
    assert_eq!(full["stats"]["already_seen"], 0);
    assert!(full["data"][1][7].as_str().unwrap().contains("exhausted"));

    // Relevance order (default): the single severe exhaustion before 38 repeated slow
    // acquires, although it comes later in the file.
    let (ranked, _) = server.ok(
        "search_events",
        json!({"investigation_id": inv, "terms": ["acquire", "exhausted"], "include_seen": true, "limit": 3}),
    );
    assert_eq!(ranked["order"], "relevance");
    assert!(
        ranked["data"][0][7].as_str().unwrap().contains("exhausted"),
        "{ranked}"
    );

    // Terms also match component names.
    let (by_name, _) = server.ok(
        "search_events",
        json!({"investigation_id": inv, "terms": ["payment"], "include_seen": true}),
    );
    assert_eq!(by_name["stats"]["matched"], 1);
    let (message_only, _) = server.ok(
        "search_events",
        json!({"investigation_id": inv, "terms": ["payment"], "target": "message"}),
    );
    assert_eq!(message_only["stats"]["matched"], 0);

    // Component ranking: the pool is where the symptom is.
    let (ranking, len) = server.ok(
        "rank_components",
        json!({"investigation_id": inv, "terms": ["exhausted", "pool"], "top_k": 3}),
    );
    assert!(len <= 6_000);
    assert_eq!(ranking["data"][0]["key"], "Pool", "{ranking}");
    let first_ref = ranking["data"][0]["refs"][0].as_str().unwrap();
    assert!(first_ref.starts_with(&pool_error[..12]));
    assert!(!ranking["data"][0]["reasons"].as_array().unwrap().is_empty());
    assert_eq!(
        server.err(
            "rank_components",
            json!({"investigation_id": inv, "profiles": ["nope"]})
        ),
        "INVALID_QUERY"
    );

    // Complete, stable pagination through cursors.
    let mut seen = Vec::new();
    let mut error_shown = false;
    let mut cursor: Option<String> = None;
    loop {
        let mut args = json!({"investigation_id": inv, "components": ["Pool"], "limit": 7, "include_seen": true});
        if let Some(c) = &cursor {
            args["cursor"] = json!(c);
        }
        let (page, len) = server.ok("search_events", args);
        assert!(len <= 6_000);
        seen.extend(ids(&page));
        error_shown |= page["data"].as_array().unwrap().iter().any(|r| r[3] == "E");
        // What the cursor would still return: exact counts per severity and component.
        let left = 39 - seen.len();
        if left == 0 {
            assert!(page.get("remaining").is_none(), "{page}");
        } else {
            let remaining = &page["remaining"];
            assert_eq!(remaining["events"], left, "{page}");
            assert_eq!(remaining["components"], json!([["Pool", left]]));
            assert_eq!(remaining["distinct_components"], 1);
            let errors = u64::from(!error_shown);
            assert_eq!(remaining["sev"]["E"].as_u64().unwrap_or(0), errors);
            assert_eq!(remaining["sev"]["W"], left as u64 - errors, "{remaining}");
            assert!(remaining["first"][1].is_string() && remaining["last"][0].is_number());
        }
        match page["next_cursor"].as_str() {
            Some(c) => cursor = Some(c.to_owned()),
            None => break,
        }
    }
    // Multiples of 5 except 120 (Payment): 38 slow acquires + the exhausted pool at 150.
    assert_eq!(seen.len(), 39);
    assert_eq!(unique(seen), 39);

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

    // A source label in place of the snapshot prefix designates the same event, and a
    // single term may be a string.
    let by_label = format!("s1:{}", pool_error.split_once(':').unwrap().1);
    let (labelled, _) = server.ok(
        "read_evidence",
        json!({"investigation_id": inv, "events": [by_label]}),
    );
    assert!(
        labelled["data"][0]["raw"]
            .as_str()
            .unwrap()
            .contains("exhausted 20/20"),
        "{labelled}"
    );
    let (labelled_window, _) = server.ok(
        "search_events",
        json!({"investigation_id": inv, "around": by_label, "before_ms": 300, "after_ms": 0, "include_seen": true}),
    );
    assert_eq!(labelled_window["stats"]["matched"], 4, "{labelled_window}");
    let (one_term, _) = server.ok(
        "search_events",
        json!({"investigation_id": inv, "terms": "exhausted", "include_seen": true}),
    );
    assert_eq!(one_term["stats"]["matched"], 1, "{one_term}");
    let (labelled_timeline, _) = server.ok(
        "timeline",
        json!({"investigation_id": inv, "anchors": [by_label], "before_ms": 300, "after_ms": 0}),
    );
    assert!(
        labelled_timeline.to_string().contains("exhausted 20/20"),
        "{labelled_timeline}"
    );

    // Redaction everywhere, including evidence context and raw-target search.
    let (secret_search, _) = server.ok(
        "search_events",
        json!({"investigation_id": inv, "terms": ["Bearer", "password"], "target": "raw", "include_seen": true}),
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
fn timeline_tool_compacts_summarises_and_paginates() {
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
    let (errors, _) = server.ok(
        "search_events",
        json!({"investigation_id": inv, "terms": ["exhausted"]}),
    );
    let anchor = ids(&errors)[0].clone();

    let (compact, len) = server.ok(
        "timeline",
        json!({"investigation_id": inv, "anchors": [anchor], "before_ms": 60000, "after_ms": 60000}),
    );
    assert!(len <= 6_000);
    assert_eq!(compact["mode"], "compact");
    assert_eq!(compact["window"]["events"], 200);
    let rows = compact["data"].as_array().unwrap();
    // 200 events in a handful of entries: noise ticks, slow acquires, the anchor...
    assert!(
        compact["stats"]["entries_total"].as_u64().unwrap() < 12,
        "{compact}"
    );
    assert!(rows.iter().any(|r| r[8]["anchor"] == true));
    let noise = rows
        .iter()
        .find(|r| r.as_array().unwrap().len() > 2 && r[4] == "Noise")
        .unwrap();
    assert!(noise[8]["n"].as_u64().unwrap() > 100);
    // The anchor was sent by the search: not shortened (anchors stay whole).
    assert!(compact.to_string().contains("exhausted 20/20"));

    let (summary, _) = server.ok(
        "timeline",
        json!({"investigation_id": inv, "anchors": [ids(&errors)[0]], "before_ms": 60000, "after_ms": 60000, "mode": "summary"}),
    );
    assert_eq!(summary["data"][0]["kind"], "severity");
    assert!(summary["trend_method"].is_string());
    assert!(summary.to_string().contains("first_error"), "{summary}");

    // Tight budget, raw mode: every page under the cap, every event exactly once. The first
    // page starts near the anchor; `earlier_cursor` pages through the events before it.
    let mut events = 0;
    let mut earlier: Option<String> = None;
    for start in [None, Some("earlier")] {
        let mut cursor = start.and(earlier.clone());
        for _ in 0..200 {
            let mut args = json!({"investigation_id": inv, "anchors": [ids(&errors)[0]], "before_ms": 60000, "after_ms": 60000, "mode": "raw", "max_tokens": 500, "limit": 100});
            if let Some(c) = &cursor {
                args["cursor"] = json!(c);
            }
            let (page, len) = server.ok("timeline", args);
            assert!(len <= 1_500, "{len}");
            events += page["data"].as_array().unwrap().len();
            if cursor.is_none() {
                // The byte cap keeps the anchor: the entries cut before it become earlier ones.
                let rows = page["data"].as_array().unwrap();
                assert!(rows.iter().any(|r| r[8]["anchor"] == true), "{page}");
                assert_eq!(page["complete"], false);
                earlier = page["earlier_cursor"].as_str().map(str::to_owned);
            }
            match page["next_cursor"].as_str() {
                Some(c) => cursor = Some(c.to_owned()),
                None => break,
            }
        }
    }
    assert!(earlier.is_some());
    assert_eq!(events, 200);
    assert_eq!(
        server.err("timeline", json!({"investigation_id": inv, "anchors": []})),
        "INVALID_QUERY"
    );
    assert!(server.close().success());
}

#[test]
fn timeline_tool_takes_a_record_order_window() {
    let dir = tempfile::tempdir().unwrap();
    let project = dir.path().join("project");
    let home = dir.path().join("home");
    std::fs::create_dir_all(project.join("logs")).unwrap();
    let build: String = (0..40).map(|i| format!("step {i} done\n")).collect();
    std::fs::write(project.join("logs/build.txt"), build).unwrap();
    let mut server = McpChild::spawn(Some(&project), Some(&home));
    server.initialize();
    let (open, _) = server.ok(
        "open_investigation",
        json!({"sources": [{"path": "logs/build.txt"}]}),
    );
    let inv = open["investigation_id"].as_str().unwrap().to_owned();
    let (found, _) = server.ok(
        "search_events",
        json!({"investigation_id": inv, "terms": ["step 20 done"]}),
    );
    let anchor = ids(&found)[0].clone();
    assert_eq!(
        server.err(
            "timeline",
            json!({"investigation_id": inv, "anchors": [anchor]})
        ),
        "CLOCK_UNALIGNED"
    );
    let (page, _) = server.ok(
        "timeline",
        json!({"investigation_id": inv, "anchors": [anchor], "before_events": 3, "after_events": 2, "mode": "raw"}),
    );
    let window = &page["window"];
    assert_eq!(window["axis"], "records", "{page}");
    assert_eq!(window["events"], 6);
    assert_eq!(
        (&window["from"][1], &window["to"][1]),
        (&json!(18), &json!(23))
    );
    assert_eq!(
        (&window["before_events"], &window["after_events"]),
        (&json!(3), &json!(2))
    );
    let rows = page["data"].as_array().unwrap();
    assert_eq!(rows.len(), 6);
    assert!(rows.iter().any(|r| r[8]["anchor"] == true), "{page}");
    for time_option in ["before_ms", "after_ms", "max_gap_ms"] {
        let mut args = json!({"investigation_id": inv, "anchors": [anchor], "before_events": 3});
        args[time_option] = json!(1000);
        assert_eq!(server.err("timeline", args), "INVALID_QUERY");
    }
    assert_eq!(
        server.err(
            "timeline",
            json!({"investigation_id": inv, "sources": ["s1", "s1"], "after_events": 3})
        ),
        "INVALID_QUERY"
    );
    assert!(server.close().success());
}

#[test]
fn inspect_views_and_close() {
    let dir = tempfile::tempdir().unwrap();
    let project = dir.path().join("project");
    let home = dir.path().join("home");
    write_project(&project);
    let mut server = McpChild::spawn(Some(&project), Some(&home));
    server.initialize();
    let (open, _) = server.ok(
        "open_investigation",
        json!({"sources": [{"path": "logs/app.log"}], "goal": "pool"}),
    );
    let inv = open["investigation_id"].as_str().unwrap().to_owned();
    assert_eq!(open["capabilities"]["tools"].as_array().unwrap().len(), 8);
    assert_eq!(
        open["capabilities"]["inspect_views"]
            .as_array()
            .unwrap()
            .len(),
        9
    );

    let (overview, _) = server.ok(
        "inspect",
        json!({"investigation_id": inv, "view": "overview"}),
    );
    assert_eq!(overview["data"][0]["events"], 200);
    // Time coverage references its first and last events: `[offset, line, time]`.
    let time = &overview["data"][0]["time"][0];
    assert_eq!(time["events"], 200, "{overview}");
    assert_eq!(time["first_event"][0], 0, "{overview}");
    assert_eq!(time["first_event"][1], 1, "{overview}");
    assert_eq!(time["first_event"][2], time["first"], "{overview}");
    assert_eq!(time["last_event"][1], 200, "{overview}");

    let (by_errors, _) = server.ok(
        "inspect",
        json!({"investigation_id": inv, "view": "components", "sort": "errors"}),
    );
    assert_eq!(by_errors["columns"][0], "component");
    let first = &by_errors["data"][0];
    assert!(
        ["Pool", "Payment"].contains(&first[0].as_str().unwrap()),
        "{by_errors}"
    );
    // Paged components, then a stale cursor for another sort.
    let (page, _) = server.ok(
        "inspect",
        json!({"investigation_id": inv, "view": "components", "limit": 2}),
    );
    let cursor = page["next_cursor"].as_str().unwrap().to_owned();
    let (rest, _) = server.ok(
        "inspect",
        json!({"investigation_id": inv, "view": "components", "limit": 2, "cursor": cursor}),
    );
    assert_eq!(rest["data"].as_array().unwrap().len(), 2);
    assert_eq!(
        server.err(
            "inspect",
            json!({"investigation_id": inv, "view": "components", "sort": "errors", "cursor": cursor})
        ),
        "STALE_CURSOR"
    );

    // Patterns: 4 templates (tick, slow acquire, exhausted, and the two secret lines).
    let (frequent, _) = server.ok(
        "inspect",
        json!({"investigation_id": inv, "view": "patterns"}),
    );
    let rows = frequent["data"].as_array().unwrap();
    assert_eq!(rows[0][4], "Noise", "{frequent}");
    // 200 lines minus 40 multiples of 5 (Pool, Payment) minus line 121 (Auth).
    assert_eq!(rows[0][8]["n"], 159);
    let counted: u64 = rows.iter().map(|r| r[8]["n"].as_u64().unwrap_or(1)).sum();
    assert_eq!(counted, frequent["stats"]["events"].as_u64().unwrap());
    let (rare, _) = server.ok(
        "inspect",
        json!({"investigation_id": inv, "view": "patterns", "sort": "rare", "limit": 2}),
    );
    assert!(rare["data"][0].as_array().unwrap().len() <= 9);
    assert!(rare.to_string().contains("Payment") || rare.to_string().contains("Auth"));
    assert!(!rare.to_string().contains("SECRET"), "redacted");
    assert_eq!(
        server.err(
            "inspect",
            json!({"investigation_id": inv, "view": "patterns", "sort": "errors"})
        ),
        "INVALID_QUERY"
    );

    // Activity: 20 s of logs in 500 ms buckets, every event counted, an ASCII chart.
    let (act, act_len) = server.ok(
        "inspect",
        json!({"investigation_id": inv, "view": "activity"}),
    );
    assert!(act_len <= 6_000, "{act_len}");
    assert_eq!(act["width_ms"], 500.0, "{act}");
    let rows = act["data"].as_array().unwrap();
    assert_eq!(rows.len(), act["buckets"].as_u64().unwrap() as usize);
    let counted: u64 = rows.iter().map(|r| r[1].as_u64().unwrap()).sum();
    assert_eq!(counted, 200);
    assert_eq!(act["chart"].as_str().unwrap().len(), rows.len());
    let (pool, _) = server.ok(
        "inspect",
        json!({"investigation_id": inv, "view": "activity", "components": ["Pool"], "buckets": 10}),
    );
    // Multiples of 5 except line 120 (Payment).
    assert_eq!(pool["events"], 39, "{pool}");
    assert_eq!(
        server.err(
            "inspect",
            json!({"investigation_id": inv, "view": "activity", "sort": "rare"})
        ),
        "INVALID_QUERY"
    );
    // Anomalies: the late errors are new patterns, with evidence ids and redacted messages.
    let (anom, _) = server.ok(
        "inspect",
        json!({"investigation_id": inv, "view": "anomalies"}),
    );
    assert_no_secret(&anom.to_string());
    let items = anom["data"].as_array().unwrap();
    let pool_new = items
        .iter()
        .find(|a| {
            a["kind"] == "new_pattern"
                && a["component"] == "Pool"
                && a["message"].as_str().unwrap_or("").contains("exhausted")
        })
        .unwrap_or_else(|| panic!("{anom}"));
    assert_eq!(pool_new["evidence"].as_array().unwrap().len(), 1);
    assert!(anom["note"].as_str().unwrap().contains("not causes"));

    let (session, _) = server.ok(
        "inspect",
        json!({"investigation_id": inv, "view": "session"}),
    );
    let s = &session["data"][0];
    assert_eq!(s["goal"], "pool");
    assert_eq!(s["status"], "open");
    assert!(s["calls"].as_u64().unwrap() >= 7);
    assert_eq!(s["sources"][0]["file"], "logs/app.log");

    let (closed, _) = server.ok("close_investigation", json!({"investigation_id": inv}));
    assert_eq!(closed["status"], "closed");
    let (after, _) = server.ok(
        "inspect",
        json!({"investigation_id": inv, "view": "session"}),
    );
    assert_eq!(after["data"][0]["status"], "closed");
    let (reopened, _) = server.ok("open_investigation", json!({"investigation_id": inv}));
    assert_eq!(reopened["resumed"], true);
    let (again, _) = server.ok(
        "inspect",
        json!({"investigation_id": inv, "view": "session"}),
    );
    assert_eq!(again["data"][0]["status"], "open");
    assert!(server.close().success());
}

#[test]
fn configured_hard_cap_stops_the_investigation() {
    let dir = tempfile::tempdir().unwrap();
    let project = dir.path().join("project");
    let home = dir.path().join("home");
    write_project(&project);
    let config = dir.path().join("config.toml");
    std::fs::write(
        &config,
        "[budget]\ninvestigation_soft_tokens = 1000\ninvestigation_hard_tokens = 3000\n",
    )
    .unwrap();
    let mut server = McpChild::spawn_with(Some(&project), Some(&home), Some(&config));
    server.initialize();
    // A client cannot raise the hard cap through its own budget.
    let (open, _) = server.ok(
        "open_investigation",
        json!({"sources": [{"path": "logs/app.log"}], "budget_tokens": 1000000}),
    );
    let inv = open["investigation_id"].as_str().unwrap().to_owned();
    let mut exhausted = false;
    for _ in 0..10 {
        let (is_error, text, _) = server.call(
            "search_events",
            json!({"investigation_id": inv, "include_seen": true, "limit": 100, "max_tokens": 4000}),
        );
        if is_error {
            assert!(text.contains("BUDGET_EXHAUSTED"), "{text}");
            exhausted = true;
            break;
        }
    }
    assert!(exhausted);
    assert!(server.close().success());
}

#[test]
fn configured_allowed_roots_extend_the_project() {
    let dir = tempfile::tempdir().unwrap();
    let project = dir.path().join("project");
    let home = dir.path().join("home");
    write_project(&project);
    let shared = dir.path().join("shared");
    std::fs::create_dir_all(&shared).unwrap();
    std::fs::write(shared.join("svc.log"), "service started\n").unwrap();
    std::fs::write(dir.path().join("other.log"), "not allowed\n").unwrap();
    let config = dir.path().join("config.toml");
    std::fs::write(
        &config,
        format!("[access]\nallowed_roots = ['{}']\n", shared.display()),
    )
    .unwrap();
    let mut server = McpChild::spawn_with(Some(&project), Some(&home), Some(&config));
    server.initialize();
    let path = shared.join("svc.log").display().to_string();
    let (open, _) = server.ok("open_investigation", json!({"sources": [{"path": path}]}));
    assert_eq!(open["data"][0]["events"], 1, "{open}");
    let other = dir.path().join("other.log").display().to_string();
    assert_eq!(
        server.err("open_investigation", json!({"sources": [{"path": other}]})),
        "PERMISSION_DENIED"
    );
    assert!(server.close().success());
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
        // Pages are cut by the budget, not the limit: the cut rows count as remaining.
        let left = 200 - all.len();
        assert_eq!(
            page["remaining"]["events"].as_u64().unwrap_or(0),
            left as u64
        );
        match page["next_cursor"].as_str() {
            Some(c) => cursor = Some(c.to_owned()),
            None => break,
        }
    }
    assert_eq!(all.len(), 200);
    assert_eq!(unique(all), 200);
    // Already sent: five short references.
    let (again, _) = server.ok(
        "search_events",
        json!({"investigation_id": inv, "limit": 5}),
    );
    assert_eq!(again["stats"]["already_seen"], 5);
    assert!(server.close().success());

    // M13.3: the ledger tells first pages from follow-ups and new evidence from repeats.
    let out = std::process::Command::new(env!("CARGO_BIN_EXE_logscope"))
        .args(["stats", "--json"])
        .current_dir(&project)
        .env("CLAUDE_PROJECT_DIR", &project)
        .env("LOGSCOPE_HOME", &home)
        .env(
            "LOGSCOPE_CONFIG",
            std::env::temp_dir().join("logscope-test-no-config.toml"),
        )
        .output()
        .unwrap();
    assert!(out.status.success());
    let stats: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(stats["actual_model_usage"], Value::Null);
    let search = stats["tools"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["tool"] == "search_events")
        .unwrap();
    let calls = search["calls"].as_u64().unwrap();
    assert!(calls > 3, "{search}");
    assert_eq!(search["follow_up_calls"].as_u64().unwrap(), calls - 2);
    assert_eq!(search["items"], 205, "{search}");
    assert_eq!(search["new_refs"], 200, "{search}");
    assert_eq!(search["repeated_refs"], 5, "{search}");
    assert!(search["cut"].as_u64().unwrap() > 0, "{search}");
    assert!(search["follow_up_bytes"].as_u64().unwrap() < search["bytes"].as_u64().unwrap());
    let investigation = &stats["investigations"][0];
    assert_eq!(investigation["investigation_id"], inv.as_str());
    assert_eq!(investigation["calls"].as_u64().unwrap(), calls + 1);
}

#[test]
fn related_view_follows_shared_identifiers() {
    let dir = tempfile::tempdir().unwrap();
    let project = dir.path().join("project");
    let home = dir.path().join("home");
    let mut log = String::new();
    for i in 0..300u32 {
        let time = format!("11-20 10:{:02}:{:02}.000", i / 60, i % 60);
        let line = match i {
            100 => format!("{time}  1  1 I Drm     : session opened sessionId=3f9a0c12"),
            200 => format!(
                "{time}  1  1 E Drm     : key expired sessionId=3f9a0c12 token=SECRETTOKEN9"
            ),
            250 => format!("{time}  1  1 W Player  : stalled on sessionId=3f9a0c12"),
            i => format!("{time}  1  1 I Noise   : tick {}", i % 7),
        };
        log.push_str(&line);
        log.push('\n');
    }
    std::fs::create_dir_all(project.join("logs")).unwrap();
    std::fs::write(project.join("logs/drm.log"), log).unwrap();
    let mut server = McpChild::spawn(Some(&project), Some(&home));
    server.initialize();
    let (open, _) = server.ok(
        "open_investigation",
        json!({"sources": [{"path": "logs/drm.log"}]}),
    );
    let inv = open["investigation_id"].as_str().unwrap().to_owned();
    let (hit, _) = server.ok(
        "search_events",
        json!({"investigation_id": inv, "terms": ["stalled"]}),
    );
    let anchor = ids(&hit)[0].clone();
    let (rel, len) = server.ok(
        "inspect",
        json!({"investigation_id": inv, "view": "related", "anchors": [anchor]}),
    );
    assert!(len <= 6_000, "{len}");
    assert_eq!(rel["identifiers"]["rows"][0][0], "3f9a0c12", "{rel}");
    assert_eq!(rel["stats"]["related_events"], 2);
    let rows = rel["data"].as_array().unwrap();
    assert_eq!(rows.len(), 2);
    assert!(rows.iter().all(|r| r[4] == "Drm"));
    assert_no_secret(&rel.to_string());
    assert!(!rel.to_string().contains("SECRETTOKEN9"));
    assert_eq!(
        server.err(
            "inspect",
            json!({"investigation_id": inv, "view": "related"})
        ),
        "INVALID_QUERY"
    );
    // The ranking now explains the shared identifier.
    let (ranked, _) = server.ok(
        "rank_components",
        json!({"investigation_id": inv, "anchors": [anchor]}),
    );
    let drm = ranked["data"]
        .as_array()
        .unwrap()
        .iter()
        .find(|g| g["key"] == "Drm")
        .unwrap();
    assert!(
        drm["features"]["correlation"].as_f64().unwrap() > 0.5,
        "{drm}"
    );
    assert!(server.close().success());
}

#[test]
fn inspect_compare_between_two_sources() {
    let dir = tempfile::tempdir().unwrap();
    let project = dir.path().join("project");
    let home = dir.path().join("home");
    write_project(&project);
    // The failing run: the same log plus a new error and without the slow acquires.
    let good = std::fs::read_to_string(project.join("logs/app.log")).unwrap();
    let mut bad: String = good
        .lines()
        .filter(|l| !l.contains("slow acquire"))
        .map(|l| format!("{l}\n"))
        .collect();
    bad.push_str("11-20 10:00:20.000  1000  1004 E Disk    : write failed: no space left\n");
    std::fs::write(project.join("logs/bad.log"), bad).unwrap();

    let mut server = McpChild::spawn(Some(&project), Some(&home));
    server.initialize();
    let (open, _) = server.ok(
        "open_investigation",
        json!({"sources": [{"path": "logs/app.log"}, {"path": "logs/bad.log"}]}),
    );
    let inv = open["investigation_id"].as_str().unwrap().to_owned();
    assert!(
        open["capabilities"]["inspect_views"]
            .as_array()
            .unwrap()
            .contains(&json!("compare")),
        "{open}"
    );
    let (c, _) = server.ok(
        "inspect",
        json!({"investigation_id": inv, "view": "compare", "baseline": "s1", "source": "s2"}),
    );
    assert_no_secret(&c.to_string());
    assert_eq!(c["baseline"]["source"], "s1");
    assert_eq!(c["target"]["source"], "s2");
    let kinds: Vec<(&str, &str)> = c["data"]
        .as_array()
        .unwrap()
        .iter()
        .map(|i| {
            (
                i["kind"].as_str().unwrap(),
                i["component"].as_str().unwrap(),
            )
        })
        .collect();
    assert_eq!(kinds[0], ("new", "Disk"), "{c}");
    assert!(kinds.contains(&("missing", "Pool")), "{c}");
    let missing = c["data"]
        .as_array()
        .unwrap()
        .iter()
        .find(|i| i["kind"] == "missing")
        .unwrap();
    assert!(missing["covered"].is_boolean(), "{c}");
    let first = &c["first_divergence"];
    assert!(first["target_at"].as_str().is_some(), "{c}");
    assert!(first["rank"].as_u64().is_some(), "{c}");
    assert!(c["landmarks"].is_u64(), "{c}");
    let id = c["data"][0]["target"]["first"].as_str().unwrap().to_owned();
    let (ev, _) = server.ok(
        "read_evidence",
        json!({"investigation_id": inv, "events": [id]}),
    );
    assert!(ev.to_string().contains("no space left"), "{ev}");
    // Both sides are required.
    assert_eq!(
        server.err(
            "inspect",
            json!({"investigation_id": inv, "view": "compare", "source": "s2"})
        ),
        "INVALID_QUERY"
    );
    assert!(server.close().success());
}

#[test]
fn merged_timeline_over_mcp() {
    let dir = tempfile::tempdir().unwrap();
    let project = dir.path().join("project");
    let home = dir.path().join("home");
    std::fs::create_dir_all(project.join("logs")).unwrap();
    let t = |ms: i64| {
        format!(
            "11-20 10:{:02}:{:02}.{:03}",
            ms / 60_000,
            (ms / 1000) % 60,
            ms % 1000
        )
    };
    let mut device = String::new();
    let mut server = String::new();
    for i in 0..10i64 {
        let x = 1_000 + i * 2_000;
        device.push_str(&format!("{}  100  200 I Http: send req-7f3a{i:04}\n", t(x)));
        server.push_str(&format!(
            "{}  900  901 I Api: handled req-7f3a{i:04}\n",
            t(x + 3_240)
        ));
    }
    std::fs::write(project.join("logs/device.log"), device).unwrap();
    std::fs::write(project.join("logs/server.log"), server).unwrap();
    let mut server_mcp = McpChild::spawn(Some(&project), Some(&home));
    server_mcp.initialize();
    let (open, _) = server_mcp.ok(
        "open_investigation",
        json!({"sources": [{"path": "logs/device.log"}, {"path": "logs/server.log"}]}),
    );
    let inv = open["investigation_id"].as_str().unwrap().to_owned();
    let (m, _) = server_mcp.ok(
        "timeline",
        json!({"investigation_id": inv, "sources": ["s1", "s2"], "limit": 5}),
    );
    assert_eq!(m["mode"], "merged");
    assert_eq!(m["sources"][1]["alignment"]["method"], "ids", "{m}");
    assert_eq!(m["rows_total"], 20);
    assert_eq!(m["data"].as_array().unwrap().len(), 5);
    let cursor = m["next_cursor"].as_str().unwrap().to_owned();
    let (next, _) = server_mcp.ok(
        "timeline",
        json!({"investigation_id": inv, "sources": ["s1", "s2"], "limit": 5, "cursor": cursor}),
    );
    assert_ne!(next["data"][0]["id"], m["data"][0]["id"]);
    let (apart, _) = server_mcp.ok(
        "timeline",
        json!({"investigation_id": inv, "sources": ["s1", "s2"], "align_by_ids": false}),
    );
    assert_eq!(apart["sources"][1]["alignment"]["method"], "unaligned");
    let (shifted, _) = server_mcp.ok(
        "timeline",
        json!({"investigation_id": inv, "sources": ["s1", "s2"], "align_by_ids": false, "offsets_ms": {"s2": -3240.0}}),
    );
    assert_eq!(shifted["sources"][1]["alignment"]["method"], "explicit");
    assert_eq!(shifted["rows_total"], 20);
    let (filtered, _) = server_mcp.ok(
        "timeline",
        json!({"investigation_id": inv, "sources": ["s1", "s2"], "source_filters": {"s2": {"terms": ["req-7f3a0001"]}}}),
    );
    assert_eq!(filtered["rows_total"], 11, "{filtered}");
    assert!(server_mcp.close().success());
}

/// A project with a Kotlin logging statement and the log it wrote.
fn write_code_project(project: &Path) {
    let src = project.join("app/src/main/kotlin");
    std::fs::create_dir_all(&src).unwrap();
    std::fs::write(
        src.join("PlayerNet.kt"),
        r#"package com.example.player

import android.util.Log

class PlayerNet {
    companion object {
        private const val TAG = "Cronet"
    }

    fun onFailure(url: String, error: String, ms: Long, attempt: Int) {
        Log.w(TAG, "Request failed url=$url $error after ${ms}ms retry=$attempt/3")
    }

    fun onAuth(user: String) {
        Log.e(TAG, "Auth refused password=SECRETPASS000 for $user")
    }
}
"#,
    )
    .unwrap();
    std::fs::create_dir_all(project.join("logs")).unwrap();
    std::fs::write(
        project.join("logs/player.log"),
        "11-20 10:00:00.000  1000  1001 I Noise   : tick 1\n\
         11-20 10:00:01.000  1000  1002 W Cronet  : Request failed url=https://cdn.example.net/seg_15.m4s net::ERR_TIMED_OUT after 8000ms retry=1/3\n",
    )
    .unwrap();
}

#[test]
fn source_view_locates_the_logging_statement() {
    let dir = tempfile::tempdir().unwrap();
    let project = dir.path().join("project");
    let home = dir.path().join("home");
    write_code_project(&project);
    std::fs::create_dir_all(dir.path().join("outside")).unwrap();
    let mut server = McpChild::spawn(Some(&project), Some(&home));
    server.initialize();
    let (open, _) = server.ok(
        "open_investigation",
        json!({"sources": [{"path": "logs/player.log"}]}),
    );
    let inv = open["investigation_id"].as_str().unwrap().to_owned();
    let (hit, _) = server.ok(
        "search_events",
        json!({"investigation_id": inv, "terms": ["Request failed"]}),
    );
    let anchor = ids(&hit)[0].clone();

    // From an event: its message, tag and level.
    let (found, len) = server.ok(
        "inspect",
        json!({"investigation_id": inv, "view": "source", "anchors": [anchor], "revision": "721aad4"}),
    );
    assert!(len <= 6_000, "{len}");
    assert_eq!(
        (&found["mode"], &found["resolution"], &found["source"]),
        (&json!("locate"), &json!("unique"), &json!("s1")),
        "{found}"
    );
    let first = &found["data"][0];
    assert_eq!(first["path"], "app/src/main/kotlin/PlayerNet.kt");
    assert_eq!(
        (&first["line"], &first["confidence"]),
        (&json!(11), &json!("high"))
    );
    assert_eq!(
        (&first["tag"], &first["level"]),
        (&json!("Cronet"), &json!("warn"))
    );
    assert!(first["excerpt"].as_str().unwrap().contains("Log.w(TAG"));
    // Not a Git working tree: the binary's revision cannot be checked.
    assert_eq!(found["roots"][0]["root"], ".");
    assert_eq!(found["roots"][0]["revision"], "unknown");
    assert!(
        found["warnings"][0]
            .as_str()
            .unwrap()
            .contains("no Git revision")
    );
    // No full path, no whole file.
    let text = found.to_string();
    let temp = dir
        .path()
        .file_name()
        .unwrap()
        .to_string_lossy()
        .into_owned();
    assert!(!text.contains(&temp), "{text}");
    assert!(!text.contains("companion object"));

    // From a message given by the client.
    let (found, _) = server.ok(
        "inspect",
        json!({"investigation_id": inv, "view": "source", "message": "Request failed url=x y after 5ms retry=2/3", "tag": "ExoPlayer"}),
    );
    assert_eq!(found["resolution"], "weak");
    assert!(
        found["data"][0]["reasons"]
            .as_array()
            .unwrap()
            .contains(&json!("tag_differs"))
    );

    // A literal: the excerpt is redacted.
    let (found, _) = server.ok(
        "inspect",
        json!({"investigation_id": inv, "view": "source", "literal": "Auth refused", "paths": ["app"]}),
    );
    assert_eq!(found["mode"], "literal");
    assert_eq!(found["data"][0]["path"], "src/main/kotlin/PlayerNet.kt");
    assert_eq!(found["data"][0]["lines"][0][0], 15);
    assert_no_secret(&found.to_string());
    assert!(found["redactions"].as_u64().unwrap() >= 1);

    // Roots stay inside the allowed ones; one question per call.
    assert_eq!(
        server.err(
            "inspect",
            json!({"investigation_id": inv, "view": "source", "literal": "x", "paths": ["../outside"]})
        ),
        "PERMISSION_DENIED"
    );
    for bad in [
        json!({"investigation_id": inv, "view": "source"}),
        json!({"investigation_id": inv, "view": "source", "literal": "x", "message": "y"}),
        json!({"investigation_id": inv, "view": "source", "literal": "x", "revision": "main"}),
        json!({"investigation_id": inv, "view": "source", "literal": "x", "paths": ["logs/player.log"]}),
    ] {
        assert_eq!(server.err("inspect", bad.clone()), "INVALID_QUERY", "{bad}");
    }
    assert!(server.close().success());
}

#[test]
fn fewer_calls_batches_open_search_and_empty_hints() {
    let dir = tempfile::tempdir().unwrap();
    let project = dir.path().join("project");
    let home = dir.path().join("home");
    write_project(&project);
    let good = std::fs::read_to_string(project.join("logs/app.log")).unwrap();
    let mut bad = good.clone();
    bad.push_str("11-20 10:00:20.000  1000  1004 E Disk    : write failed: no space left\n");
    std::fs::write(project.join("logs/bad.log"), bad).unwrap();

    let mut server = McpChild::spawn(Some(&project), Some(&home));
    server.initialize();

    // With a healthy run as baseline, the comparison comes back with the open, and a
    // search that names no source looks only at the other run.
    let (compared, compared_len) = server.ok(
        "open_investigation",
        json!({"sources": [{"path": "logs/app.log"}, {"path": "logs/bad.log"}],
               "search": {"severity_min": "error"}, "baseline": "logs/app.log"}),
    );
    assert!(compared_len <= 16 * 1024, "{compared_len}");
    let compare = &compared["compare"];
    assert_eq!(compare["view"], "compare", "{compared}");
    assert_eq!(compare["baseline"]["source"], "s1");
    assert_eq!(compare["target"]["source"], "s2");
    assert!(compare.to_string().contains("no space left"), "{compare}");
    assert_eq!(compared["search"]["source"], "s2", "{compared}");
    assert_eq!(compared["search"]["stats"]["matched"], 3, "{compared}");

    // Without a baseline, the first search runs on every source.
    let (open, open_len) = server.ok(
        "open_investigation",
        json!({"sources": [{"path": "logs/app.log"}, {"path": "logs/bad.log"}],
               "search": {"severity_min": "error"}}),
    );
    assert!(open_len <= 16 * 1024, "{open_len}");
    let inv = open["investigation_id"].as_str().unwrap().to_owned();
    let batch = open["search"]["batch"].as_array().unwrap();
    assert_eq!(batch.len(), 2, "{open}");
    // Shared fields are given once, not in every item.
    assert!(open["search"]["budget"].is_object(), "{open}");
    assert!(open["search"]["columns"].is_array(), "{open}");
    for item in batch {
        for key in [
            "budget",
            "columns",
            "tool",
            "schema_version",
            "investigation_id",
        ] {
            assert!(item.get(key).is_none(), "{key} in {item}");
        }
    }
    assert_eq!(batch[0]["source"], "s1");
    assert_eq!(batch[0]["stats"]["matched"], 2);
    assert_eq!(batch[1]["source"], "s2");
    assert_eq!(batch[1]["stats"]["matched"], 3);

    // Several searches in one call, each on the source it names; a bad one fails alone.
    let (many, many_len) = server.ok(
        "search_events",
        json!({"investigation_id": inv, "include_seen": true, "queries": [
            {"source": "s2", "terms": "no space"},
            {"source": "s1", "components": ["Pool"], "severity_min": "error"},
            {"source": "s9", "terms": "x"},
        ]}),
    );
    assert!(many_len <= 16 * 1024, "{many_len}");
    let batch = many["batch"].as_array().unwrap();
    assert_eq!(batch.len(), 3, "{many}");
    assert_eq!(batch[0]["stats"]["matched"], 1);
    assert_eq!(batch[1]["stats"]["matched"], 1);
    assert_eq!(batch[2]["error"]["code"], "INVALID_QUERY");

    // At most 6 searches per call, queries x sources.
    let queries: Vec<Value> = (0..4).map(|i| json!({"terms": format!("t{i}")})).collect();
    assert_eq!(
        server.err(
            "search_events",
            json!({"investigation_id": inv, "queries": queries})
        ),
        "INVALID_QUERY"
    );

    // Nothing matched: how many events each filter dropped alone would let through.
    let (none, _) = server.ok(
        "search_events",
        json!({"investigation_id": inv, "source": "s2", "terms": "no space", "components": ["Pool"]}),
    );
    assert_eq!(none["stats"]["matched"], 0);
    assert_eq!(none["matched_without"]["components"], 1, "{none}");
    assert_eq!(none["matched_without"]["terms"], 39, "{none}");
    assert!(server.close().success());

    // With one source, a bare offset designates its event.
    let mut server = McpChild::spawn(Some(&project), Some(&home));
    server.initialize();
    let (one, _) = server.ok(
        "open_investigation",
        json!({"sources": [{"path": "logs/app.log"}], "search": [{"severity_min": "error", "order": "file"}]}),
    );
    let inv = one["investigation_id"].as_str().unwrap().to_owned();
    let rows = one["search"]["data"].as_array().unwrap();
    assert_eq!(rows.len(), 2, "{one}");
    let offset = rows[1][0].to_string();
    let (evidence, _) = server.ok(
        "read_evidence",
        json!({"investigation_id": inv, "events": [offset]}),
    );
    assert!(
        evidence["data"][0]["raw"]
            .as_str()
            .unwrap()
            .contains("exhausted 20/20"),
        "{evidence}"
    );
    // A timeline cursor without the call's anchors says what to repeat.
    let (is_error, text, _) = server.call(
        "timeline",
        json!({"investigation_id": inv, "cursor": "t1.0.30"}),
    );
    assert!(is_error && text.contains("repeat its anchors"), "{text}");
    // `offset:line`, as read from a row, designates the same event.
    let line = rows[1][1].to_string();
    let (evidence, _) = server.ok(
        "read_evidence",
        json!({"investigation_id": inv, "events": [format!("{offset}:{line}")]}),
    );
    assert!(
        evidence["data"][0]["raw"]
            .as_str()
            .unwrap()
            .contains("exhausted 20/20"),
        "{evidence}"
    );
    assert!(server.close().success());
}
