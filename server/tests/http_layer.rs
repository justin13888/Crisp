//! The HTTP layer over a real socket: the listener's timeouts and connection
//! cap, the body cap, the bound on uploads held open, the trusted-proxy model
//! the per-address rate limits key by, and the security headers every response
//! carries.
//!
//! Each test serves the real router over mock storage through the configured
//! server: on an ephemeral loopback port, speaking raw HTTP/1.1 so a slow
//! client can be played exactly, or through kynos's `TestClient` where it
//! can play the client itself.

mod common;

use std::net::SocketAddr;
use std::num::{NonZeroU32, NonZeroUsize};
use std::sync::Arc;
use std::time::{Duration, Instant};

use common::listener::{BOUND, limited, read_to_close, serve, serve_over, server, status};
use common::{Harness, MockStorage, test_config};
use crisp_core::sign::SecretKeySet;
use crisp_server::config::{Config, ConnectionLimits, ProxyTrust};
use crisp_server::limits::{Budget, UploadLimits};
use crisp_server::moderation::reports::MAX_DETAIL_CHARS;
use crisp_server::routes::MAX_BODY_BYTES;
use crisp_server::state::App;
use kynos::http::StatusCode;
use kynos::server::Running;
use kynos::test::TestClient;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::time::timeout;

/// Sends `request` on a fresh connection and reads until the server closes it.
async fn exchange(address: SocketAddr, request: &str) -> String {
    let mut stream = TcpStream::connect(address).await.expect("connects");
    stream.write_all(request.as_bytes()).await.expect("sends");
    read_to_close(&mut stream).await
}

/// A `GET` that closes its connection, sent as from `forwarded_for` when given.
fn get(path: &str, forwarded_for: Option<&str>) -> String {
    let forwarded = forwarded_for.map_or_else(String::new, |client| {
        format!("X-Forwarded-For: {client}\r\n")
    });
    format!("GET {path} HTTP/1.1\r\nHost: crisp.test\r\n{forwarded}Connection: close\r\n\r\n")
}

#[tokio::test]
async fn a_request_head_that_never_finishes_is_closed_at_the_header_timeout() {
    let (address, _server) = serve(limited(ConnectionLimits {
        header_timeout: Duration::from_secs(1),
        ..ConnectionLimits::default()
    }))
    .await;
    let started = Instant::now();
    let response = exchange(
        address,
        "GET /api/v1/health HTTP/1.1\r\nHost: crisp.test\r\n",
    )
    .await;
    let elapsed = started.elapsed();
    assert!(
        elapsed >= Duration::from_millis(900),
        "closed after {elapsed:?}, before the timeout"
    );
    assert!(
        !response.contains(" 200 "),
        "an unfinished head was served: {response:?}"
    );
}

#[tokio::test]
async fn an_upload_that_stalls_is_answered_408_at_the_body_idle_timeout() {
    let client = TestClient::through_server(server(limited(ConnectionLimits {
        body_idle_timeout: Duration::from_secs(1),
        ..ConnectionLimits::default()
    })));
    // Declares a body, then never sends it.
    let started = Instant::now();
    let response = timeout(
        BOUND,
        client
            .post("/api/v1/auth/challenge")
            .stalled_body("application/json")
            .send(),
    )
    .await
    .expect("the server answers within the bound");
    response.assert_status(StatusCode::REQUEST_TIMEOUT);
    assert!(started.elapsed() >= Duration::from_millis(900));
}

#[tokio::test]
async fn connections_past_the_cap_wait_until_one_closes() {
    let (address, _server) = serve(limited(ConnectionLimits {
        max_connections: NonZeroUsize::MIN,
        ..ConnectionLimits::default()
    }))
    .await;

    // The first connection is served and kept alive, holding the one permit.
    let mut first = TcpStream::connect(address).await.expect("connects");
    let keep_alive = "GET /api/v1/health HTTP/1.1\r\nHost: crisp.test\r\n\r\n";
    first.write_all(keep_alive.as_bytes()).await.expect("sends");
    let mut buffer = [0u8; 1024];
    let read = timeout(BOUND, first.read(&mut buffer))
        .await
        .expect("the first connection is served")
        .expect("reads");
    assert_eq!(status(&String::from_utf8_lossy(&buffer[..read])), 200);

    // A second connection is not served while the first is open...
    let mut second = TcpStream::connect(address).await.expect("connects");
    let request = get("/api/v1/health", None);
    second.write_all(request.as_bytes()).await.expect("sends");
    let waiting = timeout(Duration::from_millis(500), second.read(&mut buffer)).await;
    assert!(waiting.is_err(), "a connection past the cap was served");

    // ...and is once the first closes.
    drop(first);
    assert_eq!(status(&read_to_close(&mut second).await), 200);
}

/// Every operation that reads a body before it knows who is asking.
const ANONYMOUS: [(&str, &str); 8] = [
    ("auth/register", "application/json"),
    ("auth/challenge", "application/json"),
    ("auth/login", "application/json"),
    ("auth/devices/login", "application/json"),
    ("auth/oidc/start", "application/json"),
    ("auth/oidc/register", "application/json"),
    ("auth/oidc/login", "application/json"),
    (
        "auth/oidc/backchannel-logout",
        "application/x-www-form-urlencoded",
    ),
];

/// The head of a `POST` whose body is framed by `framing`.
fn post_head(path: &str, media_type: &str, framing: &str) -> String {
    format!(
        "POST /api/v1/{path} HTTP/1.1\r\nHost: crisp.test\r\nContent-Type: {media_type}\r\n\
         {framing}\r\nConnection: close\r\n\r\n"
    )
}

#[tokio::test]
async fn an_anonymous_body_over_the_cap_is_refused_before_it_is_finished() {
    let (address, _server) = serve(test_config()).await;
    let over = MAX_BODY_BYTES + 1;
    for (path, media_type) in ANONYMOUS {
        // A declared length is refused from the head alone.
        let sized = post_head(path, media_type, &format!("Content-Length: {over}"));
        let answer = exchange(address, &sized).await;
        assert_eq!(status(&answer), 413, "{path}: {answer}");

        // Without one, the body is refused at the first byte past the cap,
        // here with the end of the body never sent.
        let mut chunked = post_head(path, media_type, CHUNKED);
        chunked.push_str(&format!("{over:x}\r\n"));
        chunked.push_str(&"x".repeat(usize::try_from(over).expect("fits")));
        let answer = exchange(address, &chunked).await;
        assert_eq!(status(&answer), 413, "{path}: {answer}");
    }
}

#[test]
fn unfinished_bodies_on_every_connection_fit_the_deployed_memory_limit() {
    // `deploy/base` gives the server 1 GiB. An eighth of it leaves room for
    // the uploads and downloads (docs/deployment.md, "Memory"). A body's
    // buffer grows by doubling, so it can be twice the body.
    let connections = ConnectionLimits::default().max_connections.get() as u64;
    assert!(connections * 2 * MAX_BODY_BYTES <= (1 << 30) / 8);
}

#[tokio::test]
async fn the_body_cap_admits_the_largest_report_and_leaves_uploads_alone() {
    let h = Harness::new();
    let author = SecretKeySet::from_seed(&[83; 32]);
    let token = h.register_and_login(&author, "dora").await;

    // Every character outside the basic plane, and escaped: 12 bytes each.
    let detail = "\\ud83c\\udf72".repeat(MAX_DETAIL_CHARS);
    let report = format!(r#"{{"doc_id":"doc1none","category":"spam","detail":"{detail}"}}"#);
    let response = h
        .client
        .post("/api/v1/reports")
        .bearer(&token)
        .body("application/json", report)
        .send()
        .await;
    // Read, parsed, and looked up: there is no such document.
    response.assert_status(StatusCode::NOT_FOUND);

    // An upload past the cap is read, and refused only for not being a bundle.
    let upload = vec![0; usize::try_from(MAX_BODY_BYTES).expect("fits") + 1];
    let response = h.publish(&token, upload).await;
    response.assert_status(StatusCode::UNPROCESSABLE_ENTITY);
}

/// A server under `config` that `alice`, `bob`, and `carol` have accounts on,
/// and the session token of each.
async fn serve_accounts(config: Config) -> (SocketAddr, Running<App>, [String; 3]) {
    let storage = Arc::new(MockStorage::default());
    let accounts = Harness::build(test_config(), Arc::clone(&storage));
    let mut tokens = Vec::new();
    for (seed, name) in [(80, "alice"), (81, "bob"), (82, "carol")] {
        let author = SecretKeySet::from_seed(&[seed; 32]);
        tokens.push(accounts.register_and_login(&author, name).await);
    }
    let (address, running) = serve_over(config, storage).await;
    (address, running, tokens.try_into().expect("three tokens"))
}

/// A configuration with room for `server` uploads, `per_account` of them for
/// one account.
fn upload_slots(server: usize, per_account: usize) -> Config {
    let count = |n| NonZeroUsize::new(n).expect("a positive bound");
    let mut config = test_config();
    config.http.uploads = UploadLimits {
        server: count(server),
        per_account: count(per_account),
    };
    config
}

/// How an upload's length is told.
const SIZED: &str = "Content-Length: 4";
const CHUNKED: &str = "Transfer-Encoding: chunked";

/// Sends the head of an upload that waits to be asked for its body, and
/// returns the connection with what the server says to it. The server asks
/// (`100 Continue`) only once it starts to read the body, so a final status
/// here was decided without one.
async fn start_upload(address: SocketAddr, token: &str, framing: &str) -> (TcpStream, String) {
    let mut stream = TcpStream::connect(address).await.expect("connects");
    let head = format!(
        "POST /api/v1/bundles HTTP/1.1\r\nHost: crisp.test\r\nAuthorization: Bearer {token}\r\n\
         Content-Type: application/octet-stream\r\n{framing}\r\nExpect: 100-continue\r\n\
         Connection: close\r\n\r\n"
    );
    stream.write_all(head.as_bytes()).await.expect("sends");
    let mut buffer = [0u8; 4096];
    let read = timeout(BOUND, stream.read(&mut buffer))
        .await
        .expect("the server answers the head alone")
        .expect("reads");
    let answer = String::from_utf8_lossy(&buffer[..read]).into_owned();
    (stream, answer)
}

/// Asserts `answer` refuses with `code` and says when to retry.
fn assert_refused(answer: &str, code: u16) {
    assert_eq!(status(answer), code, "{answer}");
    let lower = answer.to_ascii_lowercase();
    assert!(lower.contains("retry-after: "), "{answer}");
}

#[tokio::test]
async fn uploads_held_open_are_bounded_per_account_and_in_total() {
    let (address, _server, [alice, bob, carol]) = serve_accounts(upload_slots(2, 1)).await;

    let (mut held, answer) = start_upload(address, &alice, SIZED).await;
    assert_eq!(status(&answer), 100);
    // Alice has her share; Bob still has his.
    assert_refused(&start_upload(address, &alice, SIZED).await.1, 429);
    let (_bobs, answer) = start_upload(address, &bob, CHUNKED).await;
    assert_eq!(status(&answer), 100);
    // The server has all it holds, whoever asks.
    assert_refused(&start_upload(address, &carol, CHUNKED).await.1, 503);

    // An upload that ends, here as no bundle, frees its slot.
    held.write_all(b"nope").await.expect("sends");
    assert_eq!(status(&read_to_close(&mut held).await), 422);
    assert_eq!(status(&start_upload(address, &carol, SIZED).await.1), 100);
}

#[tokio::test]
async fn an_upload_whose_client_leaves_frees_its_slot() {
    let (address, _server, [alice, ..]) = serve_accounts(upload_slots(1, 1)).await;
    let (held, answer) = start_upload(address, &alice, SIZED).await;
    assert_eq!(status(&answer), 100);
    drop(held);
    // The server learns of it a moment later.
    let retried = async {
        while status(&start_upload(address, &alice, SIZED).await.1) != 100 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    };
    timeout(BOUND, retried).await.expect("the slot is freed");
}

#[tokio::test]
async fn an_upload_is_refused_without_reading_its_body() {
    let mut config = test_config();
    config.http.limits.publish = Budget::new(NonZeroU32::MIN, Duration::from_secs(3600));
    let (address, _server, tokens) = serve_accounts(config).await;
    for (token, framing) in tokens.iter().zip([SIZED, CHUNKED]) {
        let (_, answer) = start_upload(address, "not-a-token", framing).await;
        assert_eq!(status(&answer), 401, "{framing}");
        let (_held, answer) = start_upload(address, token, framing).await;
        assert_eq!(status(&answer), 100, "{framing}");
        // The first is still in flight and has already spent the budget.
        let (_, answer) = start_upload(address, token, framing).await;
        assert_refused(&answer, 429);
    }
}

/// A configuration allowing one browse or search per client per hour.
fn one_query(proxies: ProxyTrust) -> Config {
    let mut config = test_config();
    config.http.limits.query = Budget::new(NonZeroU32::MIN, Duration::from_secs(3600));
    config.http.proxies = proxies;
    config
}

#[tokio::test]
async fn a_trusted_proxy_names_the_client_rate_limits_count() {
    let trusted = ProxyTrust {
        networks: vec!["127.0.0.1/32".parse().expect("a network")],
        ..ProxyTrust::default()
    };
    let (address, _server) = serve(one_query(trusted)).await;
    let from = |client| get("/api/v1/recipes", Some(client));

    assert_eq!(status(&exchange(address, &from("203.0.113.1")).await), 200);
    assert_eq!(status(&exchange(address, &from("203.0.113.1")).await), 429);
    // Another client behind the same proxy has its own budget.
    assert_eq!(status(&exchange(address, &from("203.0.113.2")).await), 200);
    // Only the hop the proxy wrote counts: a client-supplied element before
    // it does not buy a fresh budget.
    let spoofed = from("198.51.100.9, 203.0.113.2");
    assert_eq!(status(&exchange(address, &spoofed).await), 429);
}

#[tokio::test]
async fn an_untrusted_peer_cannot_choose_its_address() {
    let (address, _server) = serve(one_query(ProxyTrust::default())).await;
    let from = |client| get("/api/v1/recipes", Some(client));

    assert_eq!(status(&exchange(address, &from("203.0.113.1")).await), 200);
    // Nobody is trusted, so the header is ignored and the peer is the client.
    assert_eq!(status(&exchange(address, &from("203.0.113.2")).await), 429);
}

#[tokio::test]
async fn every_response_carries_the_security_headers() {
    let (address, _server) = serve(test_config()).await;
    for path in ["/api/v1/health", "/api/v1/bundles/not-a-doc-id"] {
        let response = exchange(address, &get(path, None))
            .await
            .to_ascii_lowercase();
        for header in [
            "x-content-type-options: nosniff",
            "cache-control: no-store",
            "referrer-policy: no-referrer",
            "x-frame-options: deny",
        ] {
            assert!(
                response.contains(header),
                "{path} lacks {header}: {response}"
            );
        }
        assert!(
            !response.contains("strict-transport-security"),
            "HSTS is the TLS proxy's to send: {response}"
        );
    }
}
