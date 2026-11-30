//! Adaptateur MCP (transport stdio) de LogScope.
//!
//! M0 : serveur minimal servant à vérifier l'intégration rmcp / Claude Code (spike de la
//! spec section 16, M0). Il n'expose qu'un outil `ping`, sans accès aux logs. Les outils
//! d'investigation arrivent en M3.5 puis M6.
//!
//! Règle permanente : stdout est réservé au protocole MCP ; tout diagnostic va sur stderr.

use rmcp::{
    Json, ServerHandler, ServiceExt,
    handler::server::router::tool::ToolRouter,
    model::{Implementation, ServerCapabilities, ServerConfig},
    tool, tool_handler, tool_router,
};
use serde::{Deserialize, Serialize};

/// Nom annoncé par le serveur lors de l'initialisation MCP.
pub const SERVER_NAME: &str = "logscope";

/// Version du schéma des réponses MCP de LogScope (enveloppe commune, spec section 10.2).
pub const SCHEMA_VERSION: u32 = 1;

/// Réponse de l'outil `ping`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct PingResult {
    /// Version du schéma de réponse.
    pub schema_version: u32,
    /// Version du binaire LogScope.
    pub version: String,
    /// Toujours `"ok"` si le serveur répond.
    pub status: String,
    /// Capacités disponibles ; vide en M0.
    pub capabilities: Vec<String>,
}

/// Serveur MCP LogScope.
#[derive(Debug, Clone)]
pub struct LogScopeServer {
    tool_router: ToolRouter<Self>,
    version: String,
}

impl LogScopeServer {
    /// Crée un serveur annonçant la version `version`.
    pub fn new(version: impl Into<String>) -> Self {
        Self {
            tool_router: Self::tool_router(),
            version: version.into(),
        }
    }
}

#[tool_router]
impl LogScopeServer {
    /// Outil de vérification de l'intégration ; ne lit aucune donnée.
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

/// Sert le protocole MCP sur stdin/stdout jusqu'à la fermeture de stdin par le client.
pub async fn serve_stdio(version: impl Into<String>) -> anyhow::Result<()> {
    let server = LogScopeServer::new(version)
        .serve(rmcp::transport::stdio())
        .await?;
    // Spike M0 (H11) : relever ce que l'hôte transmet au serveur, sans en journaliser la valeur.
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
