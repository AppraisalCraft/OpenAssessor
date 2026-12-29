//! The tools over MCP.
// Adapted from CompLocker crates/complocker/src/mcp.rs (same owner).
use std::sync::Arc;

use rmcp::{
    ErrorData, RoleServer, ServerHandler, ServiceExt,
    model::{
        CallToolRequestParams, CallToolResponse, CallToolResult, Implementation, JsonObject,
        ListToolsResult, PaginatedRequestParams, ServerCapabilities, ServerConfig, Tool,
    },
    service::RequestContext,
    transport::{
        stdio,
        streamable_http_server::{StreamableHttpService, session::local::LocalSessionManager},
    },
};
use serde_json::Value;

use crate::{
    Lookup,
    tools::{TOOLS, call},
};

struct Session {
    lookup: Arc<Lookup>,
}

fn schema(generate: fn() -> Value) -> Result<JsonObject, ErrorData> {
    match generate() {
        Value::Object(schema) => Ok(schema),
        _ => Err(ErrorData::internal_error("Invalid tool schema", None)),
    }
}

impl ServerHandler for Session {
    fn get_info(&self) -> ServerConfig {
        let capabilities = ServerCapabilities::builder().enable_tools().build();
        ServerConfig::new(capabilities).with_server_info(Implementation::new(
            env!("CARGO_PKG_NAME"),
            env!("CARGO_PKG_VERSION"),
        ))
    }

    async fn list_tools(
        &self,
        _: Option<PaginatedRequestParams>,
        _: RequestContext<RoleServer>,
    ) -> Result<ListToolsResult, ErrorData> {
        let mut tools = Vec::with_capacity(TOOLS.len());
        for spec in TOOLS {
            let mut tool = Tool::new(spec.name, spec.description, schema(spec.input_schema)?);
            tool.output_schema = Some(Arc::new(schema(spec.reply_schema)?));
            tools.push(tool);
        }
        Ok(ListToolsResult::with_all_items(tools))
    }

    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        _: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, ErrorData> {
        let arguments = Value::Object(request.arguments.unwrap_or_default());
        let reply = call(&self.lookup, &request.name, &arguments).await;
        let result = if reply.is_error {
            CallToolResult::structured_error(reply.body)
        } else {
            CallToolResult::structured(reply.body)
        };
        Ok(result.into())
    }
}

/// Serve one agent over standard input and output.
pub async fn serve_stdio(lookup: Lookup) -> anyhow::Result<()> {
    let session = Session {
        lookup: Arc::new(lookup),
    };
    session.serve(stdio()).await?.waiting().await?;
    Ok(())
}

/// To be mounted behind [`crate::server::guard`].
pub fn service(
    lookup: Arc<Lookup>,
) -> StreamableHttpService<impl ServerHandler, LocalSessionManager> {
    StreamableHttpService::new(
        move || {
            Ok(Session {
                lookup: lookup.clone(),
            })
        },
        Arc::new(LocalSessionManager::default()),
        Default::default(),
    )
}
