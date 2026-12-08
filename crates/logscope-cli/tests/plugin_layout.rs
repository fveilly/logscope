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
    // The release tag must match both; checking here catches a mismatch before tagging.
    assert_eq!(manifest["version"], env!("CARGO_PKG_VERSION"));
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

/// The repository is a Claude Code marketplace holding the plugin (M13, ADR-0058).
#[test]
fn the_repository_is_a_marketplace_of_the_plugin() {
    let root = plugin_dir().join("..");
    let text = std::fs::read_to_string(root.join(".claude-plugin/marketplace.json")).unwrap();
    let market: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(market["name"], "logscope");
    assert!(market["owner"]["name"].is_string());
    let plugins = market["plugins"].as_array().unwrap();
    assert_eq!(plugins.len(), 1);
    let entry = &plugins[0];
    assert_eq!(entry["name"], json(".claude-plugin/plugin.json")["name"]);
    assert_eq!(entry["source"], "./plugin");
    // plugin.json alone carries the version, which a release tag must match.
    assert!(entry.get("version").is_none());
}
