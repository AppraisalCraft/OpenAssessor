//! The enabled interfaces on one local address.
// Adapted from CompLocker crates/complocker/src/server.rs (same owner).
use std::{net::SocketAddr, sync::Arc};

use axum::{
    Json, Router,
    body::Body,
    http::{HeaderMap, HeaderValue, Request, StatusCode, header},
    response::{IntoResponse, Response},
};
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;
use tower_http::validate_request::{ValidateRequest, ValidateRequestHeaderLayer};

use crate::{Lookup, Problem, ProblemCode, tools::ToolReply};

pub struct ServerOptions {
    /// Loopback only. Port zero picks a free port.
    pub address: SocketAddr,
    /// Bearer token, without the word "Bearer".
    pub token: String,
}

fn refused(status: StatusCode) -> Response {
    let problem = Problem {
        hint: Some("Send the bearer token from the same machine.".into()),
        ..Problem::new(ProblemCode::Unauthorized, "", "request refused")
    };
    (status, Json(ToolReply::from(problem).body)).into_response()
}

fn single(headers: &HeaderMap, name: header::HeaderName) -> Option<&HeaderValue> {
    let mut values = headers.get_all(name).iter();
    let value = values.next()?;
    values.next().is_none().then_some(value)
}

/// Validate host, token and optional origin before dispatch.
pub fn guard(
    options: &ServerOptions,
) -> ValidateRequestHeaderLayer<
    impl ValidateRequest<Body, ResponseBody = Body> + Clone + Send + Sync + 'static,
> {
    let port = options.address.port();
    let hosts = ["127.0.0.1", "localhost", "[::1]"].map(|host| format!("{host}:{port}"));
    let origins = hosts.each_ref().map(|host| format!("http://{host}"));
    // Compare fixed-size digests even when the submitted token has a different length.
    let expected = Sha256::digest(format!("Bearer {}", options.token));
    let enabled = !options.token.trim().is_empty();
    ValidateRequestHeaderLayer::custom(move |request: &mut Request<Body>| {
        let headers = request.headers();
        if !single(headers, header::HOST)
            .is_some_and(|value| hosts.iter().any(|host| value == host))
        {
            return Err(refused(StatusCode::FORBIDDEN));
        }
        if !enabled
            || !single(headers, header::AUTHORIZATION).is_some_and(|value| {
                bool::from(
                    Sha256::digest(value.as_bytes())
                        .as_slice()
                        .ct_eq(expected.as_slice()),
                )
            })
        {
            return Err(refused(StatusCode::UNAUTHORIZED));
        }
        // Match only serialized origins. Paths, credentials and other URL parts are invalid.
        if headers.contains_key(header::ORIGIN)
            && !single(headers, header::ORIGIN).is_some_and(|value| {
                origins
                    .iter()
                    .any(|origin| value.as_bytes().eq_ignore_ascii_case(origin.as_bytes()))
            })
        {
            return Err(refused(StatusCode::FORBIDDEN));
        }
        Ok(())
    })
}

/// The enabled interfaces behind [`guard`]: REST at `/v1` and MCP at `/mcp`.
pub fn router(lookup: Arc<Lookup>, options: &ServerOptions) -> Router {
    let router = Router::new();
    #[cfg(feature = "rest")]
    let router = router
        .fallback(crate::rest::not_found)
        .nest("/v1", crate::rest::routes(lookup.clone()));
    #[cfg(feature = "mcp")]
    let router = router.route_service("/mcp", crate::mcp::service(lookup));
    router.layer(guard(options))
}

pub async fn serve(lookup: Lookup, mut options: ServerOptions) -> anyhow::Result<()> {
    anyhow::ensure!(
        options.address.ip().is_loopback(),
        "expected a loopback address"
    );
    anyhow::ensure!(!options.token.trim().is_empty(), "expected a bearer token");
    let listener = tokio::net::TcpListener::bind(options.address).await?;
    options.address = listener.local_addr()?;
    eprintln!("Listening on http://{}", options.address);
    axum::serve(listener, router(Arc::new(lookup), &options)).await?;
    Ok(())
}
