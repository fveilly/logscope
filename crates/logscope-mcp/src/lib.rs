//! LogScope MCP adapter (stdio transport).
//!
//! M0: minimal server used to check the rmcp / Claude Code integration (spike of spec
//! section 16, M0). It only exposes a `ping` tool, with no access to logs. Investigation
//! tools arrive in M3.5, then M6.
//!
//! Permanent rule: stdout is reserved for the MCP protocol; every diagnostic goes to stderr.

use rmcp::{
    Json, ServerHandler, ServiceExt,
    handler::server::router::tool::ToolRouter,
    model::{Implementation, ServerCapabilities, ServerConfig},
    tool, tool_handler, tool_router,
};
use serde::{Deserialize, Serialize};

/// Name announced by the server during MCP initialisation.
pub const SERVER_NAME: &str = "logscope";

/// Schema version of LogScope MCP responses (common envelope, spec section 10.2).
pub const SCHEMA_VERSION: u32 = 1;

/// Response of the `ping` tool.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct PingResult {
    /// Response schema version.
    pub schema_version: u32,
    /// LogScope binary version.
    pub version: String,
    /// Always `"ok"` when the server answers.
    pub status: String,
    /// Available capabilities; empty in M0.
    pub capabilities: Vec<String>,
}

/// LogScope MCP server.
#[derive(Debug, Clone)]
pub struct LogScopeServer {
    tool_router: ToolRouter<Self>,
    version: String,
}

impl LogScopeServer {
    /// Creates a server announcing version `version`.
    pub fn new(version: impl Into<String>) -> Self {
        Self {
            tool_router: Self::tool_router(),
            version: version.into(),
        }
    }
}

#[tool_router]
impl LogScopeServer {
    /// Integration check tool; reads no data.
    #[tool(description = "Check that the LogScope MCP server is reachable. Reads no data.")]
    fn ping(&self) -> Json<PingResult> {
        Json(PingResult {
            schema_version: SCHEMA_VERSION,
            version: self.version.clone(),
            status: "ok".to_owned(),
            capabilities: Vec::new(),
        })
    }
}

#[tool_handler(router = self.tool_router)]
impl ServerHandler for LogScopeServer {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
            .with_server_info(Implementation::new(SERVER_NAME, self.version.clone()))
            .with_instructions(
                "LogScope local log investigation server (M0 smoke build: only `ping` is available).",
            )
    }
}

/// Serves the MCP protocol on stdin/stdout until the client closes stdin.
pub async fn serve_stdio(version: impl Into<String>) -> anyhow::Result<()> {
    let server = LogScopeServer::new(version)
        .serve(rmcp::transport::stdio())
        .await?;
    // M0 spike (H11): record what the host passes to the server, without logging its value.
    tracing::info!(
        claude_project_dir_set = std::env::var_os("CLAUDE_PROJECT_DIR").is_some(),
        "logscope MCP server started on stdio"
    );
    let reason = server.waiting().await?;
    tracing::info!(?reason, "logscope MCP server stopped");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ping_reports_version_and_schema() {
        let server = LogScopeServer::new("9.9.9");
        let Json(result) = server.ping();
        assert_eq!(result.version, "9.9.9");
        assert_eq!(result.schema_version, SCHEMA_VERSION);
        assert_eq!(result.status, "ok");
        assert!(result.capabilities.is_empty());
    }

    #[test]
    fn server_info_uses_logscope_name() {
        let info = LogScopeServer::new("1.2.3").get_info();
        assert_eq!(info.server_info.name, SERVER_NAME);
        assert_eq!(info.server_info.version, "1.2.3");
    }
}
