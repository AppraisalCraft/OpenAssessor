//! The tools over REST.
// Adapted from CompLocker crates/complocker/src/rest.rs (same owner).
use std::sync::Arc;

use axum::{
    Json, Router,
    body::Bytes,
    extract::{DefaultBodyLimit, FromRequest, Query, Request},
    http::{Method, StatusCode, header},
    response::{IntoResponse, Response},
    routing::any,
};
use schemars::{JsonSchema, Schema, generate::SchemaSettings};
use serde_json::{Map, Value, json};

use crate::{
    Lookup, Problem, ProblemCode,
    tools::{Route, TOOLS, ToolReply, ToolSpec, call, tool_not_found},
};

const LARGEST_BODY: usize = 64 * 1024;

/// To be mounted below `/v1`, behind [`crate::server::guard`].
pub fn routes(lookup: Arc<Lookup>) -> Router {
    let mut router = Router::new();
    for tool in TOOLS {
        let lookup = lookup.clone();
        router = router.route(
            &format!("/{}", tool.name),
            any(move |request| execute(lookup, tool, request)),
        );
    }
    router
        .route("/openapi.json", any(document))
        .fallback(not_found)
        .layer(DefaultBodyLimit::max(LARGEST_BODY))
}

pub(crate) async fn not_found() -> Response {
    refused(StatusCode::NOT_FOUND, tool_not_found())
}

fn refused(status: StatusCode, problem: Problem) -> Response {
    (status, Json(ToolReply::from(problem).body)).into_response()
}

fn invalid(status: StatusCode, path: &str, message: &str) -> Response {
    refused(
        status,
        Problem::new(ProblemCode::InvalidValue, path, message),
    )
}

async fn execute(lookup: Arc<Lookup>, tool: &'static ToolSpec, request: Request) -> Response {
    let method = match tool.route {
        Route::Get => Method::GET,
        Route::Post => Method::POST,
    };
    if request.method() != method {
        return method_not_allowed(&method);
    }
    let arguments = match tool.route {
        Route::Get => query_arguments(&request),
        Route::Post => body_arguments(request).await,
    };
    let reply = match arguments {
        Ok(arguments) => call(&lookup, tool.name, &arguments).await,
        Err(failure) => return failure,
    };
    let status = match reply.body["problems"][0]["code"].as_str() {
        _ if !reply.is_error => StatusCode::OK,
        Some("internal") => StatusCode::INTERNAL_SERVER_ERROR,
        _ => StatusCode::UNPROCESSABLE_ENTITY,
    };
    (status, Json(reply.body)).into_response()
}

fn query_arguments(request: &Request) -> Result<Value, Response> {
    let bad = |path: &str, message| invalid(StatusCode::BAD_REQUEST, path, message);
    let Query(parameters) = Query::<Vec<(String, String)>>::try_from_uri(request.uri())
        .map_err(|_| bad("", "invalid query string"))?;
    let mut arguments = Map::new();
    for (key, value) in parameters {
        if arguments.contains_key(&key) {
            return Err(bad(&key, "send one value"));
        }
        arguments.insert(key, value.into());
    }
    Ok(Value::Object(arguments))
}

async fn body_arguments(request: Request) -> Result<Value, Response> {
    let kind = request.headers().get(header::CONTENT_TYPE);
    let kind = kind.and_then(|value| value.to_str().ok()?.split(';').next());
    if !kind.is_some_and(|kind| kind.trim().eq_ignore_ascii_case("application/json")) {
        let status = StatusCode::UNSUPPORTED_MEDIA_TYPE;
        return Err(invalid(status, "", "expected application/json"));
    }
    let bytes = Bytes::from_request(request, &())
        .await
        .map_err(|error| invalid(error.status(), "", "unable to read the body"))?;
    serde_json::from_slice(&bytes)
        .map(Value::Object)
        .map_err(|_| invalid(StatusCode::BAD_REQUEST, "", "expected a JSON object"))
}

fn method_not_allowed(method: &Method) -> Response {
    let mut failure = invalid(StatusCode::METHOD_NOT_ALLOWED, "", "method not allowed");
    if let Ok(method) = method.as_str().parse() {
        failure.headers_mut().insert(header::ALLOW, method);
    }
    failure
}

async fn document(method: Method) -> Response {
    if method != Method::GET {
        return method_not_allowed(&Method::GET);
    }
    Json(openapi()).into_response()
}

#[derive(JsonSchema, serde::Serialize)]
struct Problems {
    problems: Vec<Problem>,
}

/// The OpenAPI document of every tool.
pub fn openapi() -> Value {
    let settings = SchemaSettings::draft2020_12().for_serialize();
    let settings = settings.with(|settings| {
        settings.definitions_path = "#/components/schemas/".into();
    });
    let mut generator = settings.into_generator();
    let problems = generator.subschema_for::<Problems>();
    let content = |schema: &Schema| json!({ "application/json": { "schema": schema } });
    let mut paths = json!({});
    for tool in TOOLS {
        let (arguments, reply) = (tool.describe)(&mut generator);
        let mut operation = json!({
            "operationId": tool.name,
            "summary": tool.description,
            "security": [{ "bearerAuth": [] }],
            "responses": {
                "200": { "description": "Result", "content": content(&reply) },
                "default": { "description": "Problems", "content": content(&problems) },
            },
        });
        let method = match tool.route {
            Route::Post => {
                operation["requestBody"] =
                    json!({ "required": true, "content": content(&arguments) });
                "post"
            }
            Route::Get => {
                operation["parameters"] = query_parameters(arguments.as_value());
                "get"
            }
        };
        paths[format!("/v1/{}", tool.name)][method] = operation;
    }
    json!({
        "openapi": "3.1.0",
        "info": { "title": "OpenAssessor", "version": env!("CARGO_PKG_VERSION") },
        "paths": paths,
        "components": {
            "schemas": generator.definitions(),
            "securitySchemes": { "bearerAuth": { "type": "http", "scheme": "bearer" } },
        },
    })
}

fn query_parameters(arguments: &Value) -> Value {
    let properties = arguments["properties"].as_object().into_iter().flatten();
    properties
        .map(|(name, schema)| json!({ "name": name, "in": "query", "schema": schema }))
        .collect()
}
