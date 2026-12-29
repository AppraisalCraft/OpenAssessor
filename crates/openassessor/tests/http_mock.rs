mod support;

use std::{
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

use openassessor::http::{HttpClient, HttpError, HttpOptions, ProxySetting};
use support::test_options;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpListener,
};
use url::Url;
use wiremock::{
    Mock, MockServer, ResponseTemplate,
    matchers::{any, path},
};

async fn server(response: ResponseTemplate) -> (MockServer, Url) {
    let server = MockServer::start().await;
    Mock::given(any())
        .respond_with(response)
        .mount(&server)
        .await;
    let url = Url::parse(&format!("{}/x", server.uri())).unwrap();
    (server, url)
}

async fn request_count(server: &MockServer) -> usize {
    server.received_requests().await.unwrap().len()
}

fn with_proxy(proxy: &str, options: HttpOptions) -> HttpClient {
    HttpClient::new(HttpOptions {
        proxy: Some(ProxySetting::parse(proxy).unwrap()),
        ..options
    })
    .unwrap()
}

#[tokio::test]
async fn sends_the_browser_profile() {
    let (server, url) = server(ResponseTemplate::new(200)).await;
    let client = HttpClient::new(test_options()).unwrap();
    client.get(&url, &[]).await.unwrap();
    let requests = server.received_requests().await.unwrap();
    let agent = requests[0].headers["user-agent"].to_str().unwrap();
    assert!(agent.contains("Chrome/149"), "{agent}");
}

#[tokio::test]
async fn url_check_applies_with_and_without_a_proxy() {
    let (server, url) = server(ResponseTemplate::new(200)).await;
    for client in [
        HttpClient::new(HttpOptions::default()).unwrap(),
        with_proxy(&server.uri(), HttpOptions::default()),
    ] {
        let error = client.get(&url, &[]).await.unwrap_err();
        assert!(matches!(error, HttpError::UrlNotAllowed));
    }
    assert_eq!(request_count(&server).await, 0);
}

#[tokio::test]
async fn dead_proxy_means_no_direct_attempt() {
    let (server, url) = server(ResponseTemplate::new(200)).await;
    let client = with_proxy("http://someone:s3cr3t-pw@127.0.0.1:1", test_options());
    let error = client.get(&url, &[]).await.unwrap_err();
    assert!(matches!(error, HttpError::Unreachable | HttpError::Timeout));
    assert!(!format!("{error:?}").contains("s3cr3t-pw"));
    assert_eq!(request_count(&server).await, 0);
}

#[tokio::test]
async fn proxy_credentials_are_decoded() {
    let (proxy, _) = server(ResponseTemplate::new(200)).await;
    let address = proxy.uri().replace("http://", "http://user:p%40ss@");
    let client = with_proxy(&address, test_options());
    let target = Url::parse("http://gis.example.gov/x").unwrap();
    client.get(&target, &[]).await.unwrap();
    let requests = proxy.received_requests().await.unwrap();
    // base64 of `user:p@ss`
    assert_eq!(
        requests[0].headers["proxy-authorization"],
        "Basic dXNlcjpwQHNz"
    );
}

#[tokio::test]
async fn redirect_is_not_followed() {
    let server = MockServer::start().await;
    Mock::given(path("/x"))
        .respond_with(ResponseTemplate::new(307).insert_header("location", "/elsewhere"))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(path("/elsewhere"))
        .respond_with(ResponseTemplate::new(200))
        .expect(0)
        .mount(&server)
        .await;
    let url = Url::parse(&format!("{}/x", server.uri())).unwrap();
    let client = HttpClient::new(test_options()).unwrap();
    assert_eq!(client.get(&url, &[]).await.unwrap().status, 307);
}

#[tokio::test]
async fn nothing_is_retried() {
    let (server, url) = server(ResponseTemplate::new(503)).await;
    let client = HttpClient::new(test_options()).unwrap();
    assert_eq!(client.get(&url, &[]).await.unwrap().status, 503);
    assert_eq!(request_count(&server).await, 1);
}

#[tokio::test]
async fn slow_and_oversized_responses() {
    let (_slow, url) = server(ResponseTemplate::new(200).set_delay(Duration::from_secs(2))).await;
    let client = HttpClient::new(HttpOptions {
        request_timeout: Duration::from_millis(200),
        ..test_options()
    })
    .unwrap();
    let error = client.get(&url, &[]).await.unwrap_err();
    assert!(matches!(error, HttpError::Timeout), "{error:?}");

    let (_large, url) = server(ResponseTemplate::new(200).set_body_bytes([b'a'; 4096])).await;
    let client = HttpClient::new(HttpOptions {
        max_response_bytes: 1024,
        ..test_options()
    })
    .unwrap();
    let error = client.get(&url, &[]).await.unwrap_err();
    assert!(matches!(error, HttpError::TooLarge), "{error:?}");
}

#[tokio::test]
async fn two_at_once_per_host() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = Url::parse(&format!("http://{}/x", listener.local_addr().unwrap())).unwrap();
    let open = Arc::new(AtomicUsize::new(0));
    let highest = Arc::new(AtomicUsize::new(0));
    let (server_open, server_highest) = (open.clone(), highest.clone());
    tokio::spawn(async move {
        loop {
            let (mut stream, _) = listener.accept().await.unwrap();
            let (open, highest) = (server_open.clone(), server_highest.clone());
            tokio::spawn(async move {
                let mut request = [0; 4096];
                assert!(stream.read(&mut request).await.unwrap() > 0);
                highest.fetch_max(open.fetch_add(1, Ordering::SeqCst) + 1, Ordering::SeqCst);
                tokio::time::sleep(Duration::from_millis(150)).await;
                open.fetch_sub(1, Ordering::SeqCst);
                stream
                    .write_all(b"HTTP/1.1 200 OK\r\ncontent-length: 0\r\nconnection: close\r\n\r\n")
                    .await
                    .unwrap();
            });
        }
    });

    let client = HttpClient::new(test_options()).unwrap();
    let get = || client.get(&url, &[]);
    let (a, b, c, d, e) = tokio::join!(get(), get(), get(), get(), get());
    for response in [a, b, c, d, e] {
        assert_eq!(response.unwrap().status, 200);
    }
    assert_eq!(highest.load(Ordering::SeqCst), 2);
}
