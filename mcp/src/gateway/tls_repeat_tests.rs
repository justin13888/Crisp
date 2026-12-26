//! Which failed requests are sent again, with what, and in how much time.

use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

use super::tests::{Refusing, files, gone, pair};
use super::*;
use crate::gateway::{SearchQuery, search_params};

/// A server that hangs up on each connection without answering, and how many
/// it has accepted.
fn hanging_up() -> (std::net::SocketAddr, Arc<AtomicUsize>) {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("binds");
    let address = listener.local_addr().expect("address");
    let accepted = Arc::new(AtomicUsize::new(0));
    let counter = Arc::clone(&accepted);
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            counter.fetch_add(1, Ordering::SeqCst);
            drop(stream);
        }
    });
    (address, accepted)
}

/// How many connections one request makes to a server that hangs up on each
/// without answering.
async fn connections(method: http::Method, files: Option<ClientCertFiles>) -> usize {
    let (address, accepted) = hanging_up();
    let backend = CertifiedBackend {
        files,
        current: RwLock::new(transport(None).expect("a transport")),
    };
    let request = http::Request::builder()
        .method(method)
        .uri(format!("http://{address}/"))
        .body(HttpBody::empty())
        .expect("a request");
    backend.execute(request).await.expect_err("no answer");
    accepted.load(Ordering::SeqCst)
}

#[tokio::test]
async fn a_lost_connection_is_tried_again_only_when_that_changes_nothing() {
    // Files that cannot be read again leave the certificate as it was.
    for files in [None, Some(gone())] {
        assert_eq!(connections(http::Method::GET, files.clone()).await, 2);
        assert_eq!(connections(http::Method::POST, files).await, 1);
    }
}

/// A real transport that counts the requests it was given, and notes the
/// total timeout of each.
#[derive(Debug)]
struct Counting {
    transport: api::ReqwestBackend,
    requests: AtomicUsize,
    timeouts: Mutex<Vec<Option<Duration>>>,
}

impl Counting {
    fn new(http: reqwest::Client) -> Self {
        Self {
            transport: api::ReqwestBackend::new(http),
            requests: AtomicUsize::new(0),
            timeouts: Mutex::new(Vec::new()),
        }
    }
}

impl HttpBackend for Counting {
    fn execute(&self, request: http::Request<HttpBody>) -> ExecuteFuture<'_> {
        self.requests.fetch_add(1, Ordering::SeqCst);
        // Only `reqwest`'s own request type can read the timeout.
        let mut carrier = http::Request::new(reqwest::Body::default());
        *carrier.uri_mut() = request.uri().clone();
        *carrier.extensions_mut() = request.extensions().clone();
        let timed = reqwest::Request::try_from(carrier).expect("a request");
        let timeout = timed.timeout().copied();
        self.timeouts.lock().expect("lock").push(timeout);
        self.transport.execute(request)
    }
}

#[tokio::test]
async fn a_publish_whose_connection_was_lost_renews_the_certificate_for_the_next() {
    let dir = tempfile::tempdir().expect("tempdir");
    let (cert, key) = pair();
    let (address, accepted) = hanging_up();
    let before = Arc::new(Counting::new(reqwest::Client::new()));
    let backend = CertifiedBackend {
        files: Some(files(dir.path(), &cert, &key)),
        current: RwLock::new(before.clone()),
    };
    for sent in 1..=2 {
        let request = http::Request::post(format!("http://{address}/"))
            .body(HttpBody::from("a signed recipe"))
            .expect("a request");
        backend.execute(request).await.expect_err("no answer");
        assert_eq!(accepted.load(Ordering::SeqCst), sent, "sent once each");
        // The second goes through the transport built when the first was lost.
        assert_eq!(before.requests.load(Ordering::SeqCst), 1);
    }
}

/// How a GET of `url` through `http` fails, and how many times it was sent.
async fn failed_get(http: reqwest::Client, url: String) -> (TransportError, usize) {
    let server = Arc::new(Counting::new(http));
    let backend = CertifiedBackend {
        files: None,
        current: RwLock::new(server.clone()),
    };
    let request = http::Request::get(url)
        .body(HttpBody::empty())
        .expect("a request");
    let error = backend.execute(request).await.expect_err("no answer");
    (error, server.requests.load(Ordering::SeqCst))
}

#[tokio::test]
async fn a_read_that_timed_out_is_not_repeated() {
    // Connections wait in the backlog, and nothing ever answers them.
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("binds");
    let address = listener.local_addr().expect("address");
    let http = reqwest::Client::builder()
        .timeout(Duration::from_millis(200))
        .build()
        .expect("a client");
    let (error, requests) = failed_get(http, format!("http://{address}/")).await;
    let error = cause::<reqwest::Error>(&error).expect("reqwest's error");
    assert!(error.is_timeout() && !error.is_connect(), "{error:?}");
    assert_eq!(requests, 1);
}

#[tokio::test]
async fn a_read_that_never_connected_is_not_repeated() {
    // Nothing can listen on port 0.
    let http = reqwest::Client::new();
    let (error, requests) = failed_get(http, "http://127.0.0.1:0/".to_owned()).await;
    let error = cause::<reqwest::Error>(&error).expect("reqwest's error");
    assert!(error.is_connect() && !error.is_timeout(), "{error:?}");
    assert_eq!(requests, 1);
}

#[tokio::test]
async fn a_repeated_request_has_only_the_time_the_first_one_left() {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("binds");
    let address = listener.local_addr().expect("address");
    let delay = Duration::from_millis(100);
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            std::thread::sleep(delay);
            drop(stream);
        }
    });
    let server = Arc::new(Counting::new(reqwest::Client::new()));
    let backend = CertifiedBackend {
        files: None,
        current: RwLock::new(server.clone()),
    };
    // The timeouts are read off the requests, so a slow machine changes nothing.
    let limit = Duration::from_secs(600);
    api::Client::with_backend(Arc::new(backend), &format!("http://{address}"))
        .expect("a client")
        .with_timeout(Some(limit))
        .search(search_params(SearchQuery::default()))
        .await
        .expect_err("no answer");
    let timeouts = server.timeouts.lock().expect("lock").clone();
    let [Some(first), Some(repeat)] = timeouts[..] else {
        panic!("two requests with a timeout: {timeouts:?}");
    };
    assert_eq!(first, limit);
    assert!(repeat <= limit - delay, "{repeat:?}");
    assert!(repeat > limit / 2, "{repeat:?}");
}

/// Answers one request on a loopback port with 204; returns the port's
/// address, and what will hold the request's method and body.
fn receive() -> (
    std::net::SocketAddr,
    std::thread::JoinHandle<(String, Vec<u8>)>,
) {
    use std::io::{BufRead as _, Write as _};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("binds");
    let address = listener.local_addr().expect("address");
    let received = std::thread::spawn(move || {
        let (stream, _) = listener.accept().expect("accepts");
        let mut stream = std::io::BufReader::new(stream);
        let mut head = String::new();
        while stream.read_line(&mut head).expect("reads") > 2 {}
        let head = head.to_ascii_lowercase();
        let length = head
            .lines()
            .find_map(|line| line.strip_prefix("content-length: "))
            .map_or(0, |length| length.parse().expect("a length"));
        let mut body = vec![0; length];
        stream.read_exact(&mut body).expect("reads the body");
        stream
            .get_mut()
            .write_all(b"HTTP/1.1 204 No Content\r\nconnection: close\r\n\r\n")
            .expect("answers");
        let method = head.split(' ').next().expect("a method").to_owned();
        (method, body)
    });
    (address, received)
}

#[tokio::test]
async fn a_refused_publish_is_sent_again_with_its_body() {
    let dir = tempfile::tempdir().expect("tempdir");
    let (cert, key) = pair();
    let refusing = Arc::new(Refusing {
        alert: AlertDescription::CertificateExpired,
        requests: Mutex::new(0),
    });
    // The certificate read again brings a real transport, to this server.
    let backend = CertifiedBackend {
        files: Some(files(dir.path(), &cert, &key)),
        current: RwLock::new(refusing.clone()),
    };
    let (address, received) = receive();
    let request = http::Request::post(format!("http://{address}/"))
        .body(HttpBody::from("a signed recipe"))
        .expect("a request");
    let answer = backend.execute(request).await.expect("sent again");
    assert_eq!(answer.status(), http::StatusCode::NO_CONTENT);
    assert_eq!(*refusing.requests.lock().expect("lock"), 1);
    let (method, body) = received.join().expect("a request");
    assert_eq!((&*method, &*body), ("post", &b"a signed recipe"[..]));
}
