//! Smoke test: `logscope mcp` speaks MCP over real stdio pipes.
//!
//! Checks initialisation, the tool list, and that stdout only carries JSON-RPC messages (no
//! diagnostic may leak there).

mod common;

use common::McpChild;
use serde_json::json;

#[test]
fn mcp_stdio_initialize_and_list_tools() {
    let project = tempfile::tempdir().unwrap();
    let home = tempfile::tempdir().unwrap();
    let mut server = McpChild::spawn(Some(project.path()), Some(home.path()));

    let init = server.initialize();
    let result = &init["result"];
    assert_eq!(result["serverInfo"]["name"], "logscope", "{init}");
    assert_eq!(result["serverInfo"]["version"], env!("CARGO_PKG_VERSION"));
    assert!(result["capabilities"]["tools"].is_object(), "{init}");
    assert!(result["protocolVersion"].is_string(), "{init}");
    assert!(
        result["instructions"]
            .as_str()
            .unwrap()
            .contains("untrusted")
    );

    server.send(&json!({"jsonrpc": "2.0", "id": 2, "method": "tools/list", "params": {}}));
    let list = server.response(2);
    let tools = list["result"]["tools"].as_array().expect("tools array");
    let mut names: Vec<&str> = tools.iter().filter_map(|t| t["name"].as_str()).collect();
    names.sort_unstable();
    assert_eq!(
        names,
        [
            "close_investigation",
            "inspect",
            "manage_captures",
            "open_investigation",
            "rank_components",
            "read_evidence",
            "search_events",
            "timeline"
        ],
        "{list}"
    );
    // The tool list is paid for in every session: keep it small. M13.1 record-order
    // timelines (ADR-0071) added two parameters, partly paid for by shorter descriptions.
    // Batched searches and search on open (ADR-0079) added about 1.9 KB, which saves whole
    // turns. Slimmed schemas (ADR-0080) took about 3.8 KB back.
    let listing = serde_json::to_string(&list["result"]).unwrap();
    assert!(
        listing.len() < 17_000,
        "tool list is {} bytes",
        listing.len()
    );

    let status = server.close();
    assert!(status.success(), "logscope mcp exit status: {status}");
}
