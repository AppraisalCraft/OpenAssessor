//! The tools through MCP, REST and a direct call. Adapted from CompLocker (same owner).
#![cfg(all(feature = "mcp", feature = "rest"))]

mod support;

use std::sync::Arc;

use axum::{
    Router,
    body::{Body, to_bytes},
    http::{Request, Response},
};
use openassessor::{
    Lookup,
    server::{ServerOptions, router, serve},
    tools::{Route, TOOLS, call},
};
use serde_json::{Value, json};
use tower::ServiceExt;
use wiremock::{Mock, MockServer, ResponseTemplate, matchers::any};

const HOST: &str = "localhost:7979";

/// The example county, whose server always answers with this.
async fn lookup(answer: ResponseTemplate) -> (Arc<Lookup>, MockServer) {
    let server = MockServer::start().await;
    Mock::given(any()).respond_with(answer).mount(&server).await;
    let sources = support::example_sources(&server.uri());
    let lookup = Lookup::new(sources, support::test_options()).unwrap();
    (Arc::new(lookup), server)
}

fn parcel() -> ResponseTemplate {
    let square = (-97.001..=-97.0, 30.0..=30.001);
    let feature = support::feature("1-2-3", "12 MAIN ST", None, square);
    ResponseTemplate::new(200).set_body_json(support::answer(vec![feature]))
}

fn app(lookup: Arc<Lookup>) -> Router {
    let options = ServerOptions {
        address: "127.0.0.1:7979".parse().unwrap(),
        token: "secret".into(),
    };
    router(lookup, &options)
}

fn request(method: &str, path: &str, body: String) -> Request<Body> {
    Request::builder()
        .method(method)
        .uri(path)
        .header("host", HOST)
        .header("authorization", "Bearer secret")
        .header("content-type", "application/json")
        .header("accept", "application/json, text/event-stream")
        .body(body.into())
        .unwrap()
}

async fn body(response: Response<Body>) -> Value {
    let bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    let text = std::str::from_utf8(&bytes).unwrap();
    // MCP may answer with an event stream.
    let mut data = text.lines().filter_map(|line| line.strip_prefix("data:"));
    let message = data.find(|data| !data.trim().is_empty()).unwrap_or(text);
    serde_json::from_str(message).unwrap_or_else(|_| panic!("{text}"))
}

async fn rest(app: &Router, tool: &str, arguments: &Value) -> (u16, Value) {
    let spec = TOOLS.iter().find(|spec| spec.name == tool).unwrap();
    let path = format!("/v1/{tool}");
    let request = match spec.route {
        Route::Post => request("POST", &path, arguments.to_string()),
        Route::Get => {
            let given = arguments.as_object().unwrap().iter();
            let given = given.map(|(name, value)| (name, value.as_str().unwrap()));
            let query = url::form_urlencoded::Serializer::new(String::new())
                .extend_pairs(given)
                .finish();
            request("GET", &format!("{path}?{query}"), String::new())
        }
    };
    let response = app.clone().oneshot(request).await.unwrap();
    (response.status().as_u16(), body(response).await)
}

async fn mcp(app: &Router, session: Option<&str>, message: Value) -> Response<Body> {
    let mut request = request("POST", "/mcp", message.to_string());
    if let Some(session) = session {
        let headers = request.headers_mut();
        headers.insert("mcp-session-id", session.parse().unwrap());
        headers.insert("mcp-protocol-version", "2025-11-25".parse().unwrap());
    }
    app.clone().oneshot(request).await.unwrap()
}

async fn connect(app: &Router) -> String {
    let hello = json!({ "jsonrpc": "2.0", "method": "initialize", "id": 1, "params": {
        "protocolVersion": "2025-11-25", "capabilities": {},
        "clientInfo": { "name": "tester", "version": "1" } } });
    let response = mcp(app, None, hello).await;
    let session = response.headers()["mcp-session-id"].to_str().unwrap();
    let session = session.to_owned();
    let ready = json!({ "jsonrpc": "2.0", "method": "notifications/initialized" });
    assert_eq!(mcp(app, Some(&session), ready).await.status(), 202);
    session
}

async fn mcp_result(app: &Router, session: &str, method: &str, params: Value) -> Value {
    let message = json!({ "jsonrpc": "2.0", "id": 2, "method": method, "params": params });
    body(mcp(app, Some(session), message).await).await["result"].take()
}

/// The time of the request differs between calls.
fn without_time(mut reply: Value) -> Value {
    if let Some(source) = reply["source"].as_object_mut() {
        assert!(source.remove("retrieved_at").is_some());
    }
    reply
}

#[tokio::test]
async fn all_three_ways_give_the_same_reply() {
    let (lookup, _server) = lookup(parcel()).await;
    let app = app(lookup.clone());
    let session = connect(&app).await;
    let at_point = json!({ "county": "Example, ZZ", "latitude": 30.0005, "longitude": -97.0005 });
    for (tool, arguments, is_error) in [
        ("lookup_property", at_point, false),
        ("lookup_property", json!({ "county": "Example, ZZ" }), true),
        ("lookup_property", json!({ "county_fips": "99001" }), true),
        (
            "check_coverage",
            json!({ "county": "Example County, ZZ" }),
            false,
        ),
        ("check_coverage", json!({ "state": "ZZ" }), false),
        ("check_coverage", json!({ "county": "Nowhere, ZZ" }), true),
        ("check_coverage", json!({}), true),
        ("list_layers", json!({ "county": "Nowhere, ZZ" }), true),
        ("query_layer", json!({ "county": "Example, ZZ" }), true),
        ("describe_schema", json!({}), false),
        ("describe_schema", json!({ "extra": "1" }), true),
    ] {
        let direct = call(&lookup, tool, &arguments).await;
        assert_eq!(direct.is_error, is_error, "{tool} {arguments}");
        let expected = without_time(direct.body);
        assert_eq!(expected["problems"].is_array(), is_error);

        let (status, reply) = rest(&app, tool, &arguments).await;
        assert_eq!(status, if is_error { 422 } else { 200 });
        assert_eq!(without_time(reply), expected);

        let params = json!({ "name": tool, "arguments": arguments });
        let mut reply = mcp_result(&app, &session, "tools/call", params).await;
        assert_eq!(reply["isError"], is_error);
        assert_eq!(without_time(reply["structuredContent"].take()), expected);
    }
}

#[tokio::test]
async fn a_server_that_is_down_is_an_answer() {
    let (lookup, _server) = lookup(ResponseTemplate::new(503)).await;
    let arguments = json!({ "county": "99001", "parcel_number": "1-2-3" });
    let (status, reply) = rest(&app(lookup), "lookup_property", &arguments).await;
    assert_eq!(
        (status, &reply["status"]),
        (200, &json!("source_unavailable"))
    );
}

#[tokio::test]
async fn agents_are_told_when_to_look_in_other_layers() {
    let (lookup, _server) = lookup(parcel()).await;
    let hello = json!({ "jsonrpc": "2.0", "method": "initialize", "id": 1, "params": {
        "protocolVersion": "2025-11-25", "capabilities": {},
        "clientInfo": { "name": "tester", "version": "1" } } });
    let reply = body(mcp(&app(lookup), None, hello).await).await;
    let instructions = reply["result"]["instructions"].as_str().unwrap();
    let steps =
        ["lookup_property", "list_layers", "query_layer"].map(|tool| instructions.find(tool));
    assert!(
        steps.iter().all(Option::is_some) && steps.is_sorted(),
        "{instructions}"
    );
}

#[tokio::test]
async fn both_interfaces_list_every_tool() {
    let (lookup, _server) = lookup(parcel()).await;
    let app = app(lookup);
    let session = connect(&app).await;
    let listed = mcp_result(&app, &session, "tools/list", json!({})).await;
    let listed = listed["tools"].as_array().unwrap();
    let document = request("GET", "/v1/openapi.json", String::new());
    let document = body(app.clone().oneshot(document).await.unwrap()).await;
    assert_eq!(listed.len(), TOOLS.len());
    for (tool, spec) in listed.iter().zip(TOOLS) {
        assert_eq!(tool["name"], spec.name);
        assert_eq!(tool["annotations"]["readOnlyHint"], true);
        assert_eq!(tool["inputSchema"]["type"], "object");
        assert_eq!(tool["outputSchema"]["type"], "object");
        let method = if spec.route == Route::Get {
            "get"
        } else {
            "post"
        };
        let operation = &document["paths"][format!("/v1/{}", spec.name)][method];
        assert_eq!(operation["operationId"], spec.name);
    }
    assert!(document["components"]["schemas"]["LookupResult"].is_object());
}

#[tokio::test]
async fn only_this_computer_with_the_token() {
    let (lookup, _server) = lookup(parcel()).await;
    let app = app(lookup);
    for path in ["/v1/describe_schema", "/mcp"] {
        for (header, value, status) in [
            ("authorization", "Bearer wrong", 401),
            ("authorization", "", 401),
            ("host", "example.com", 403),
            ("host", "localhost:80", 403),
            ("origin", "https://example.com", 403),
        ] {
            let mut request = request("GET", path, String::new());
            request.headers_mut().insert(header, value.parse().unwrap());
            let response = app.clone().oneshot(request).await.unwrap();
            assert_eq!(response.status(), status, "{path} {header} {value}");
            assert_eq!(body(response).await["problems"][0]["code"], "unauthorized");
        }
    }
    for (address, token) in [("0.0.0.0:0", "secret"), ("127.0.0.1:0", " ")] {
        let options = ServerOptions {
            address: address.parse().unwrap(),
            token: token.into(),
        };
        let lookup = Lookup::with_embedded_sources(None).unwrap();
        assert!(serve(lookup, options).await.is_err(), "{address}");
    }
}

#[tokio::test]
async fn malformed_rest_requests() {
    let (lookup, _server) = lookup(parcel()).await;
    let app = app(lookup);
    let look = "/v1/lookup_property";
    for (method, path, text, status) in [
        ("GET", look, "", 405),
        ("POST", "/v1/describe_schema", "{}", 405),
        ("GET", "/v1/nothing", "", 404),
        ("GET", "/", "", 404),
        ("POST", look, "[]", 400),
        ("GET", "/v1/check_coverage?state=ZZ&state=YY", "", 400),
        ("POST", look, &" ".repeat(70_000), 413),
    ] {
        let request = request(method, path, text.to_owned());
        let response = app.clone().oneshot(request).await.unwrap();
        assert_eq!(response.status(), status, "{method} {path}");
        assert!(body(response).await["problems"][0]["message"].is_string());
    }
    let mut plain = request("POST", look, "{}".to_owned());
    let headers = plain.headers_mut();
    headers.insert("content-type", "text/plain".parse().unwrap());
    assert_eq!(app.oneshot(plain).await.unwrap().status(), 415);
}
