use std::{
    collections::HashMap,
    fmt,
    pin::pin,
    sync::{Arc, Mutex, PoisonError},
    time::Duration,
};

use futures_util::StreamExt;
use tokio::sync::Semaphore;
use url::{Host, Url};

use crate::{Problem, ProblemCode};

pub const BROWSER_PROFILE: wreq_util::Profile = wreq_util::Profile::Chrome149;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UrlUse {
    /// A layer address: no query and no fragment.
    Endpoint,
    /// A page for a person to open.
    Page,
}

/// Accepts only HTTPS addresses on public host names. The message never repeats the text.
pub fn public_https_url(text: &str, usage: UrlUse) -> Result<Url, Problem> {
    let refuse = |message: &str| Problem::new(ProblemCode::InvalidValue, "", message);
    let url = Url::parse(text).map_err(|_| refuse("not a web address"))?;
    if url.scheme() != "https" {
        return Err(refuse("the address must use https"));
    }
    let Some(Host::Domain(host)) = url.host() else {
        return Err(refuse(
            "the address must use a host name, not an IP address",
        ));
    };
    let host = host.trim_end_matches('.');
    let private = host == "localhost"
        || [".localhost", ".local", ".internal"]
            .iter()
            .any(|suffix| host.ends_with(suffix));
    if private || !host.contains('.') {
        return Err(refuse("the address must be on a public host"));
    }
    if !url.username().is_empty() || url.password().is_some() || url.port().is_some() {
        return Err(refuse("the address must not name a user, password or port"));
    }
    if usage == UrlUse::Endpoint && (url.query().is_some() || url.fragment().is_some()) {
        return Err(refuse("a layer address must not have a query or fragment"));
    }
    Ok(url)
}

/// A proxy address. Printing it never shows the password.
#[derive(Clone)]
pub struct ProxySetting(Url);

impl ProxySetting {
    pub fn parse(text: &str) -> Result<ProxySetting, Problem> {
        Url::parse(text)
            .ok()
            .filter(|url| matches!(url.scheme(), "http" | "https" | "socks5" | "socks5h"))
            .filter(|url| url.host_str().is_some_and(|host| !host.is_empty()))
            .map(ProxySetting)
            .ok_or_else(|| {
                Problem::new(
                    ProblemCode::InvalidValue,
                    "proxy",
                    "the proxy must be an http, https, socks5 or socks5h address with a host",
                )
            })
    }

    /// From `OPENASSESSOR_PROXY`, if it is set. An error never repeats the address.
    pub fn from_env() -> Result<Option<ProxySetting>, Problem> {
        match std::env::var_os("OPENASSESSOR_PROXY") {
            // An address that is not text cannot be valid either.
            Some(text) => ProxySetting::parse(text.to_str().unwrap_or_default()).map(Some),
            None => Ok(None),
        }
    }
}

impl fmt::Display for ProxySetting {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let url = &self.0;
        write!(formatter, "{}://", url.scheme())?;
        if !url.username().is_empty() || url.password().is_some() {
            write!(formatter, "{}:***@", url.username())?;
        }
        formatter.write_str(url.host_str().unwrap_or_default())?;
        match url.port() {
            Some(port) => write!(formatter, ":{port}"),
            None => Ok(()),
        }
    }
}

impl fmt::Debug for ProxySetting {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(self, formatter)
    }
}

#[derive(Debug, Clone)]
pub struct HttpOptions {
    pub request_timeout: Duration,
    pub max_response_bytes: usize,
    /// Only tests against a local mock server turn this off.
    pub check_urls: bool,
    pub proxy: Option<ProxySetting>,
}

impl Default for HttpOptions {
    fn default() -> Self {
        Self {
            request_timeout: Duration::from_secs(8),
            max_response_bytes: 8 * 1024 * 1024,
            check_urls: true,
            proxy: None,
        }
    }
}

#[derive(Debug)]
pub struct HttpResponse {
    pub status: u16,
    pub body: Vec<u8>,
}

/// Carries no text from the request, the proxy or the server.
#[derive(Debug, thiserror::Error)]
pub enum HttpError {
    #[error("timed out")]
    Timeout,
    #[error("unreachable")]
    Unreachable,
    #[error("address not allowed")]
    UrlNotAllowed,
    #[error("response too large")]
    TooLarge,
}

impl From<wreq::Error> for HttpError {
    fn from(error: wreq::Error) -> Self {
        if error.is_timeout() {
            HttpError::Timeout
        } else {
            HttpError::Unreachable
        }
    }
}

const REQUESTS_PER_HOST: usize = 2;

pub struct HttpClient {
    client: wreq::Client,
    max_response_bytes: usize,
    check_urls: bool,
    hosts: Mutex<HashMap<String, Arc<Semaphore>>>,
}

impl HttpClient {
    pub fn new(options: HttpOptions) -> Result<HttpClient, Problem> {
        // The cause is dropped because it can contain the proxy address.
        let failed = |_: wreq::Error| {
            Problem::new(
                ProblemCode::Internal,
                "",
                "the HTTP client could not be created",
            )
        };
        let builder = wreq::Client::builder()
            .emulation(BROWSER_PROFILE)
            .timeout(options.request_timeout)
            .redirect(wreq::redirect::Policy::none())
            .retry(wreq::retry::Policy::never());
        let builder = match &options.proxy {
            // wreq reads and percent-decodes the user and password in the address.
            Some(proxy) => builder.proxy(wreq::Proxy::all(proxy.0.as_str()).map_err(failed)?),
            None => builder.no_proxy(),
        };
        Ok(HttpClient {
            client: builder.build().map_err(failed)?,
            max_response_bytes: options.max_response_bytes,
            check_urls: options.check_urls,
            hosts: Mutex::default(),
        })
    }

    pub async fn get(
        &self,
        url: &Url,
        query: &[(&str, String)],
    ) -> Result<HttpResponse, HttpError> {
        if self.check_urls && public_https_url(url.as_str(), UrlUse::Page).is_err() {
            return Err(HttpError::UrlNotAllowed);
        }
        let mut url = url.clone();
        if !query.is_empty() {
            url.query_pairs_mut().extend_pairs(query);
        }

        let limit = self
            .hosts
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .entry(url.host_str().unwrap_or_default().to_owned())
            .or_insert_with(|| Arc::new(Semaphore::new(REQUESTS_PER_HOST)))
            .clone();
        let _permit = limit.acquire().await.map_err(|_| HttpError::Unreachable)?;

        let response = self.client.get(url.as_str()).send().await?;
        let status = response.status().as_u16();
        let mut body = Vec::new();
        let mut chunks = pin!(response.bytes_stream());
        while let Some(chunk) = chunks.next().await {
            let chunk = chunk?;
            if body.len() + chunk.len() > self.max_response_bytes {
                return Err(HttpError::TooLarge);
            }
            body.extend_from_slice(&chunk);
        }
        Ok(HttpResponse { status, body })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn url_rule() {
        for refused in [
            "http://gis.example.gov/a",
            "https://10.0.0.8/a",
            "https://localhost/a",
            "https://gis.internal/a",
            "https://u:pw@gis.example.gov/a",
            "https://gis.example.gov:8443/a",
            "https://gis/a",
            "https://gis.example.gov/x/MapServer/0?token=1",
        ] {
            assert!(
                public_https_url(refused, UrlUse::Endpoint).is_err(),
                "{refused}"
            );
        }
        for (accepted, usage) in [
            ("https://gis.example.gov/x/MapServer/0", UrlUse::Endpoint),
            ("https://data.example.gov/c/?c=1#a", UrlUse::Page),
        ] {
            assert!(public_https_url(accepted, usage).is_ok(), "{accepted}");
        }
    }

    #[test]
    fn proxy_schemes() {
        for accepted in [
            "http://p.example.net:8080",
            "socks5://p.example.net:1080",
            "socks5h://u:pw@p.example.net:1080",
        ] {
            assert!(ProxySetting::parse(accepted).is_ok(), "{accepted}");
        }
        for refused in ["socks4://p.example.net", "p.example.net:1080", ""] {
            let problem = ProxySetting::parse(refused).unwrap_err();
            assert_eq!(problem.code, ProblemCode::InvalidValue, "{refused}");
        }
    }

    #[test]
    fn proxy_password_is_never_printed() {
        let setting =
            ProxySetting::parse("http://someone:s3cr3t-pw@proxy.example.net:8080").unwrap();
        assert_eq!(
            setting.to_string(),
            "http://someone:***@proxy.example.net:8080"
        );
        let options = HttpOptions {
            proxy: Some(setting.clone()),
            ..HttpOptions::default()
        };
        let problem = ProxySetting::parse("socks9://someone:s3cr3t-pw@h").unwrap_err();
        for printed in [
            format!("{setting:?}"),
            format!("{setting}"),
            format!("{options:?}"),
            format!("{problem:?}"),
        ] {
            assert!(!printed.contains("s3cr3t-pw"), "{printed}");
        }
    }
}
