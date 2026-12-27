//! What downloads can make the server hold: a bundle stays in memory while a
//! client leaves its answer unread, so how many are held is bounded, a
//! refused one is never loaded, and a client that stops reading is let go.
//!
//! The clients are played over a real socket. The bundle is far larger than
//! the socket buffers, so what a client does not read the server still holds.

mod common;
mod tour;

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::{Duration, Instant};

use common::listener::{BOUND, serve_over, status};
use common::{Fault, Harness, MockStorage};
use crisp_server::config::{Config, ProxyTrust};
use kynos::http::StatusCode;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpSocket, TcpStream};
use tokio::time::{sleep, timeout};
use tour::{DOWNLOADS, assert_throttled, one_download, store_download};

/// The stored bundle's size.
const BUNDLE: usize = 32 * 1024 * 1024;

/// The receive buffer each client asks for, so that what it leaves unread is
/// left with the server.
const RECEIVE: u32 = 64 * 1024;

/// Mock storage holding one bundle of [`BUNDLE`] octets.
fn stored() -> Arc<MockStorage> {
    let storage = Arc::new(MockStorage::default());
    store_download(&storage, BUNDLE);
    storage
}

/// `config`, believing the client address a request says it is forwarded for.
fn behind_a_proxy(mut config: Config) -> Config {
    config.http.proxies = ProxyTrust {
        networks: vec!["127.0.0.1/32".parse().expect("a network")],
        ..ProxyTrust::default()
    };
    config
}

/// Asks for the bundle as `client`, reads the start of the answer, and leaves
/// the rest unread. Returns the connection and what was read.
async fn start_download(address: SocketAddr, client: &str) -> (TcpStream, String) {
    let socket = TcpSocket::new_v4().expect("a socket");
    socket.set_recv_buffer_size(RECEIVE).expect("a buffer");
    let mut stream = socket.connect(address).await.expect("connects");
    let head = format!(
        "GET {} HTTP/1.1\r\nHost: crisp.test\r\nX-Forwarded-For: {client}\r\n\
         Connection: close\r\n\r\n",
        DOWNLOADS[0]
    );
    stream.write_all(head.as_bytes()).await.expect("sends");
    let mut buffer = [0u8; 1024];
    let read = timeout(BOUND, stream.read(&mut buffer))
        .await
        .expect("the server answers within the bound")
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
async fn downloads_left_unread_are_bounded_per_client_and_in_total() {
    let storage = stored();
    let (address, _server) =
        serve_over(behind_a_proxy(one_download(2)), Arc::clone(&storage)).await;
    let (first, answer) = start_download(address, "203.0.113.1").await;
    assert_eq!(status(&answer), 200);
    let (_second, answer) = start_download(address, "203.0.113.2").await;
    assert_eq!(status(&answer), 200);

    // Loading another would now answer 500, so a refusal loaded nothing.
    storage.inject("bundle_latest", Fault::Db);
    for _ in 0..3 {
        assert_refused(&start_download(address, "203.0.113.1").await.1, 429);
        assert_refused(&start_download(address, "203.0.113.3").await.1, 503);
    }
    storage.heal();

    // A client that leaves frees its slot; the server learns of it shortly.
    drop(first);
    let retried = async { while status(&start_download(address, "203.0.113.3").await.1) != 200 {} };
    timeout(BOUND, retried).await.expect("the slot is freed");
}

/// The kernel would hold a bundle this small whole in a send buffer it may
/// grow, and the memory with it, on every connection the server accepts.
#[tokio::test]
async fn a_download_the_kernel_could_hold_whole_keeps_its_slot() {
    let storage = Arc::new(MockStorage::default());
    store_download(&storage, 1024 * 1024);
    let (address, _server) = serve_over(one_download(1), storage).await;
    let (_unread, answer) = start_download(address, "").await;
    assert_eq!(status(&answer), 200);
    assert_refused(&start_download(address, "").await.1, 429);
}

/// The response idle timeout is the kernel's, which only Linux offers.
#[cfg(target_os = "linux")]
#[tokio::test]
async fn a_client_that_stops_reading_is_let_go() {
    let mut config = one_download(1);
    config.http.downloads.wait = BOUND;
    config.http.connections.response_idle_timeout = Duration::from_secs(1);
    let (address, _server) = serve_over(config, stored()).await;
    let started = Instant::now();
    let (mut stalled, answer) = start_download(address, "").await;
    assert_eq!(status(&answer), 200);

    // The next download waits for the slot, and has it once the first client,
    // still connected, has read nothing for the timeout.
    let (_next, answer) = start_download(address, "").await;
    assert_eq!(status(&answer), 200);
    let elapsed = started.elapsed();
    assert!(
        elapsed >= Duration::from_millis(900),
        "freed after {elapsed:?}"
    );

    let mut rest = Vec::new();
    let ended = timeout(BOUND, stalled.read_to_end(&mut rest)).await;
    let ended = ended.expect("the connection was closed");
    assert!(ended.is_err() || rest.len() < BUNDLE, "all of it was sent");
}

#[tokio::test]
async fn a_client_that_reads_slowly_is_served_to_the_end() {
    let mut config = one_download(1);
    let idle = Duration::from_secs(2);
    config.http.connections.response_idle_timeout = idle;
    let (address, _server) = serve_over(config, stored()).await;
    let started = Instant::now();
    let (mut stream, answer) = start_download(address, "").await;
    assert_eq!(status(&answer), 200);
    let mut read = answer.len();
    let mut chunk = vec![0u8; 4 * 1024 * 1024];
    loop {
        match timeout(BOUND, stream.read(&mut chunk)).await {
            Ok(Ok(0)) => break,
            Ok(Ok(more)) => read += more,
            failed => panic!("cut off after {read} octets: {failed:?}"),
        }
        if started.elapsed() < idle + Duration::from_millis(500) {
            sleep(Duration::from_millis(350)).await;
        }
    }
    assert!(read > BUNDLE, "{read} octets arrived");
    assert!(started.elapsed() > idle, "it did not outlast the timeout");
}

#[tokio::test]
async fn a_download_holds_its_slot_until_its_answer_is_read() {
    let h = Harness::build(one_download(1), stored());
    for path in DOWNLOADS {
        let held = h.client.get(path).send_streaming().await;
        assert_eq!(held.status(), StatusCode::OK);
        for other in DOWNLOADS {
            assert_throttled(&h.client.get(other).send().await);
        }
        held.finish().await;
    }
}

#[tokio::test]
async fn a_download_that_finds_nothing_frees_its_slot() {
    let h = Harness::with_config(one_download(1));
    for _ in 0..2 {
        for path in DOWNLOADS {
            let response = h.client.get(path).send().await;
            response.assert_status(StatusCode::NOT_FOUND);
        }
    }
}
