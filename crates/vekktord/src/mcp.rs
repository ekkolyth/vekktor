use std::sync::{Arc, OnceLock};

use laravel::axum::http;
use laravel::str::Ulid;
use rmcp::handler::server::router::tool::ToolRouter;
use rmcp::handler::server::tool::Extension;
use rmcp::handler::server::wrapper::Parameters;
use rmcp::model::{CallToolResult, ContentBlock, ServerCapabilities, ServerConfig};
use rmcp::transport::streamable_http_server::session::local::LocalSessionManager;
use rmcp::transport::streamable_http_server::{StreamableHttpServerConfig, StreamableHttpService};
use rmcp::{ServerHandler, tool, tool_handler, tool_router};

#[derive(Debug, serde::Deserialize, rmcp::schemars::JsonSchema)]
#[schemars(crate = "rmcp::schemars")]
#[serde(deny_unknown_fields)]
pub struct RequestSecretArgs {
    pub label: String,
    pub reason: String,
    pub url: Option<String>,
    pub fields: Vec<RequestSecretField>,
}

#[derive(Debug, serde::Deserialize, rmcp::schemars::JsonSchema)]
#[schemars(crate = "rmcp::schemars")]
#[serde(deny_unknown_fields)]
pub struct RequestSecretField {
    pub name: String,
    pub label: String,
    pub placeholder: Option<String>,
}

#[derive(Debug, serde::Deserialize, rmcp::schemars::JsonSchema)]
#[schemars(crate = "rmcp::schemars")]
#[serde(deny_unknown_fields)]
pub struct SecretFileArgs {
    pub reference: String,
}

/// Who called: resolved from the bearer before rmcp sees the request.
#[derive(Clone)]
pub struct McpCaller {
    pub thread_id: Ulid,
    pub context: laravel::context::Context,
}

#[derive(Clone)]
pub struct SecretTools {
    tool_router: ToolRouter<Self>,
}

impl SecretTools {
    pub fn new() -> Self {
        Self {
            tool_router: Self::tool_router(),
        }
    }
}

impl Default for SecretTools {
    fn default() -> Self {
        Self::new()
    }
}

#[tool_router]
impl SecretTools {
    #[tool(
        name = "publish_canvas",
        description = "Show a self-contained HTML screen up to 8 MiB. Scripts and remote resources are blocked. For choices set waiting and add data-choice attributes."
    )]
    async fn publish_canvas(
        &self,
        Parameters(screen): Parameters<crate::canvas::Screen>,
        Extension(parts): Extension<http::request::Parts>,
    ) -> Result<CallToolResult, rmcp::ErrorData> {
        let caller = parts
            .extensions
            .get::<McpCaller>()
            .cloned()
            .ok_or_else(|| rmcp::ErrorData::invalid_request("missing caller", None))?;
        caller
            .context
            .scope(crate::canvas::publish(caller.thread_id, screen))
            .await
            .map_err(|_| rmcp::ErrorData::invalid_request("Cannot publish this screen", None))?;
        Ok(CallToolResult::success(vec![ContentBlock::text(
            "Canvas published.",
        )]))
    }

    #[tool(
        name = "request_secret",
        description = "Ask the user for a credential (token, key, password) in a private card in this thread. Never ask for one in chat. Returns at once with status pending: end your turn and wait. A follow-up message gives a reference per field; call secret_file to get a file; read the value from that file inside the command that needs it, and never print it."
    )]
    async fn request_secret(
        &self,
        Parameters(args): Parameters<RequestSecretArgs>,
        Extension(parts): Extension<http::request::Parts>,
    ) -> Result<CallToolResult, rmcp::ErrorData> {
        let caller = parts
            .extensions
            .get::<McpCaller>()
            .cloned()
            .ok_or_else(|| rmcp::ErrorData::invalid_request("missing caller", None))?;
        // rmcp runs tools on its own tasks; re-enter the request's application context for the database
        let outcome = caller
            .context
            .scope(crate::secrets::try_request(caller.thread_id, args))
            .await
            .map_err(|error| {
                tracing::error!(thread_id = %caller.thread_id, error = %error, "failed to request secret");
                rmcp::ErrorData::internal_error("internal error", None)
            })?;
        Ok(match outcome {
            Ok(secret_id) => CallToolResult::success(vec![ContentBlock::text(
                serde_json::json!({ "status": "pending", "secretId": secret_id.to_string() })
                    .to_string(),
            )]),
            Err(message) => CallToolResult::error(vec![ContentBlock::text(message)]),
        })
    }

    #[tool(
        name = "secret_file",
        description = "Write a secret to a file only you can read, from a reference a request_secret follow-up gave. Returns {\"path\": ...}. Read the file inside the command that needs it and never print it; the file is deleted when your turn ends."
    )]
    async fn secret_file(
        &self,
        Parameters(args): Parameters<SecretFileArgs>,
        Extension(parts): Extension<http::request::Parts>,
    ) -> Result<CallToolResult, rmcp::ErrorData> {
        let caller = parts
            .extensions
            .get::<McpCaller>()
            .cloned()
            .ok_or_else(|| rmcp::ErrorData::invalid_request("missing caller", None))?;
        let outcome = caller
            .context
            .scope(crate::secrets::try_secret_file(
                caller.thread_id,
                &args.reference,
                async || {},
            ))
            .await
            .map_err(|error| {
                tracing::error!(thread_id = %caller.thread_id, error = %error, "failed to read secret value");
                rmcp::ErrorData::internal_error("internal error", None)
            })?;
        Ok(match outcome {
            Ok(path) => CallToolResult::success(vec![ContentBlock::text(
                serde_json::json!({ "path": path }).to_string(),
            )]),
            Err(message) => CallToolResult::error(vec![ContentBlock::text(message)]),
        })
    }
}

#[tool_handler(router = self.tool_router)]
impl ServerHandler for SecretTools {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
    }
}

pub type Service = StreamableHttpService<SecretTools, LocalSessionManager>;

static SERVICE: OnceLock<Service> = OnceLock::new();

/// One service for the process, so sessions opened by `initialize` outlive the request.
pub fn service() -> &'static Service {
    SERVICE.get_or_init(|| {
        StreamableHttpService::new(
            || Ok(SecretTools::new()),
            Arc::default(),
            StreamableHttpServerConfig::default(),
        )
    })
}
