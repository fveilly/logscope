//! The Claude Code plugin under `plugin/` is well formed (spec section 11.1).

use std::path::PathBuf;

use serde_json::Value;

fn plugin_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../plugin")
}

fn json(path: &str) -> Value {
    let text = std::fs::read_to_string(plugin_dir().join(path)).expect(path);
    serde_json::from_str(&text).expect(path)
}

#[test]
fn manifest_and_mcp_config_are_valid() {
    let manifest = json(".claude-plugin/plugin.json");
    assert_eq!(manifest["name"], "logscope");
    assert!(manifest["version"].is_string());
    let mcp = json(".mcp.json");
    let server = &mcp["mcpServers"]["logscope"];
    assert_eq!(server["command"], "logscope");
    assert_eq!(server["args"], serde_json::json!(["mcp"]));
}

#[test]
fn skill_has_frontmatter_and_safety_rules() {
    let text = std::fs::read_to_string(plugin_dir().join("skills/investigate/SKILL.md")).unwrap();
    let text = text.replace("\r\n", "\n");
    let front = text
        .strip_prefix("---\n")
        .and_then(|rest| rest.split_once("\n---\n"))
        .map(|(front, _)| front)
        .expect("YAML frontmatter");
    assert!(front.lines().any(|l| l.starts_with("name: investigate")));
    assert!(front.lines().any(|l| l.starts_with("description: ")));
    for tool in [
        "open_investigation",
        "rank_components",
        "search_events",
        "timeline",
        "read_evidence",
        "manage_captures",
        "logscope run --",
    ] {
        assert!(text.contains(tool), "{tool}");
    }
    assert!(text.contains("untrusted"));
}
