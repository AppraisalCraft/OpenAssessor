//! The tools over MCP.
// Adapted from CompLocker crates/complocker/src/mcp.rs (same owner).
use std::sync::Arc;

use rmcp::{
    ErrorData, RoleServer, ServerHandler, ServiceExt,
    model::{
        CallToolRequestParams, CallToolResponse, CallToolResult, Implementation, JsonObject,
        ListToolsResult, PaginatedRequestParams, ServerCapabilities, ServerConfig, Tool,
        ToolAnnotations,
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

/// How the tools work together. Each tool's own description says when to call it.
const INSTRUCTIONS: &str = "\
Official US property records, read live from county and state map servers.

1. Start with lookup_property.
2. If the record lacks a detail the user asked for, such as owner, assessed value, sales, year built, \
building size or zoning, do not stop there. Many counties publish it in another layer of the same server:
   a. list_layers with the county, to see the server's services and which one is parcel_service.
   b. list_layers with the county and parcel_service, to see its layers and fields. Always check this \
one first: it often holds the assessor's tables too. Then try services with likely names.
   c. query_layer with the parcel number from step 1.
3. If those layers lack it too, tell the user that the county's map server does not seem to publish it.

Skip step 2 when the record already answers the question. Values are the county's own, unchanged. Large \
numbers in date fields are milliseconds since 1970. Cite source_page.";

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
        ServerConfig::new(capabilities)
            .with_server_info(Implementation::new(
                env!("CARGO_PKG_NAME"),
                env!("CARGO_PKG_VERSION"),
            ))
            .with_instructions(INSTRUCTIONS)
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
            tools.push(tool.with_annotations(ToolAnnotations::new().read_only(true)));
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
