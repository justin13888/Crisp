//! The client certificate's files, and what a refused handshake is reported
//! as. `tests/client_cert.rs` presents one to a real TLS server.

use std::collections::HashMap;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

use super::*;
use crate::config::{Config, ServerConfig};
use crate::gateway::{Gateway as _, HttpGateway, Limits, SearchQuery};
use crate::signer::Signer;

/// A self-signed certificate and its key, in PEM.
fn pair() -> (String, String) {
    let key = rcgen::KeyPair::generate().expect("a key");
    let cert = rcgen::CertificateParams::new(vec!["crisp-mcp".to_owned()])
        .expect("parameters")
        .self_signed(&key)
        .expect("a certificate");
    (cert.pem(), key.serialize_pem())
}

/// Writes the two files as a careful user would keep them.
fn files(dir: &Path, cert: &str, key: &str) -> ClientCertFiles {
    let files = ClientCertFiles {
        cert: dir.join("client.pem"),
        key: dir.join("client.key"),
    };
    std::fs::write(&files.cert, cert).expect("writes");
    std::fs::write(&files.key, key).expect("writes");
    set_mode(&files.key, 0o600);
    files
}

/// Sets a file's mode where files have one.
fn set_mode(path: &Path, mode: u32) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).expect("chmod");
    }
    #[cfg(not(unix))]
    let _ = (path, mode);
}

/// A gateway presenting `files`, as `main` builds it.
fn gateway(files: ClientCertFiles) -> Result<HttpGateway, GatewayError> {
    let config = ServerConfig {
        url: "https://crisp.example".into(),
        username: "me".into(),
    };
    HttpGateway::new(config, Arc::new(Signer::new(None)))
        .expect("gateway")
        .with_client_cert(files)
}

/// Why a gateway refuses to start with these file contents.
fn refused_files(cert: &str, key: &str) -> String {
    let dir = tempfile::tempdir().expect("tempdir");
    gateway(files(dir.path(), cert, key))
        .expect_err("refused")
        .0
}

fn config(vars: &[(&str, &str)]) -> Result<Config, ConfigError> {
    let vars: HashMap<&str, &str> = vars.iter().copied().collect();
    Config::from_lookup(|name| vars.get(name).map(|value| (*value).to_owned()))
}

#[test]
fn the_two_variables_are_set_together_or_not_at_all() {
    let library = ("CRISP_LIBRARY_DIR", "/lib");
    assert_eq!(config(&[library]).expect("config").client_cert, None);
    let both = config(&[library, (CERT_PATH, "/c.pem"), (KEY_PATH, "/c.key")]).expect("config");
    let expected = ClientCertFiles {
        cert: "/c.pem".into(),
        key: "/c.key".into(),
    };
    assert_eq!(both.client_cert, Some(expected));
    for (set, missing) in [(CERT_PATH, KEY_PATH), (KEY_PATH, CERT_PATH)] {
        let ConfigError(message) = config(&[library, (set, "/c")]).expect_err(set);
        assert_eq!(message, format!("{set} is set: also set {missing}"));
    }
}

#[test]
fn a_certificate_and_its_key_are_accepted() {
    let dir = tempfile::tempdir().expect("tempdir");
    let (cert, key) = pair();
    gateway(files(dir.path(), &cert, &key)).expect("accepted");
    // A file may lack its last newline, and the certificate may be public.
    let files = files(dir.path(), cert.trim_end(), key.trim_end());
    set_mode(&files.cert, 0o644);
    gateway(files).expect("accepted");
}

#[test]
fn a_missing_file_is_named() {
    let (cert, key) = pair();
    for variable in [CERT_PATH, KEY_PATH] {
        let dir = tempfile::tempdir().expect("tempdir");
        let files = files(dir.path(), &cert, &key);
        let missing = if variable == CERT_PATH {
            &files.cert
        } else {
            &files.key
        };
        std::fs::remove_file(missing).expect("removes");
        let start = format!("could not read {variable} {}", missing.display());
        let error = gateway(files).expect_err(variable);
        assert!(error.0.starts_with(&start), "{error}");
    }
}

#[test]
fn a_file_that_is_not_the_pem_it_should_be_is_named() {
    let (cert, key) = pair();
    let cut = "-----BEGIN CERTIFICATE-----\nMIIB\n";
    for (bad_cert, bad_key, variable, reason) in [
        ("junk", &*key, CERT_PATH, "holds no certificate in PEM form"),
        (&*key, &*key, CERT_PATH, "holds no certificate in PEM form"),
        (cut, &*key, CERT_PATH, "is not valid PEM"),
        (&*cert, "junk", KEY_PATH, "holds no unencrypted private key"),
        (&*cert, &*cert, KEY_PATH, "holds no unencrypted private key"),
    ] {
        let message = refused_files(bad_cert, bad_key);
        assert!(message.starts_with(variable), "{message}");
        assert!(message.contains(reason), "{message}");
    }
}

#[test]
fn files_that_do_not_belong_together_are_refused() {
    let message = refused_files(&pair().0, &pair().1);
    assert!(message.contains("do not belong together"), "{message}");
    assert!(message.contains(CERT_PATH), "{message}");
    assert!(message.contains(KEY_PATH), "{message}");
}

#[test]
fn pem_that_holds_no_real_certificate_is_refused() {
    let cert = "-----BEGIN CERTIFICATE-----\nAAAA\n-----END CERTIFICATE-----\n";
    let message = refused_files(cert, &pair().1);
    assert!(message.contains("cannot be used: "), "{message}");
    assert!(message.contains(CERT_PATH), "{message}");
}

#[cfg(unix)]
#[test]
fn a_key_others_can_read_is_refused() {
    let dir = tempfile::tempdir().expect("tempdir");
    let (cert, key) = pair();
    for mode in [0o640, 0o604] {
        let files = files(dir.path(), &cert, &key);
        set_mode(&files.key, mode);
        let error = gateway(files).expect_err("refused");
        assert!(error.0.starts_with(KEY_PATH), "{error}");
        assert!(error.0.contains("chmod 600"), "{error}");
    }
}

/// A transport that fails as a server refusing the handshake with `alert`
/// does, counting the requests it was given.
#[derive(Debug)]
struct Refusing {
    alert: AlertDescription,
    requests: Mutex<u32>,
}

impl HttpBackend for Refusing {
    fn execute(&self, _request: http::Request<HttpBody>) -> ExecuteFuture<'_> {
        *self.requests.lock().expect("lock") += 1;
        // `reqwest` reports the TLS error in an I/O error.
        let error = std::io::Error::other(rustls::Error::AlertReceived(self.alert));
        Box::pin(async { Err(TransportError::connection(error)) })
    }
}

/// What a call through a server that answers with `alert` is reported as,
/// and how many requests it was sent.
async fn call(files: Option<ClientCertFiles>, alert: AlertDescription) -> (Option<String>, u32) {
    let server = Arc::new(Refusing {
        alert,
        requests: Mutex::new(0),
    });
    let backend = CertifiedBackend {
        files,
        current: RwLock::new(server.clone()),
    };
    let error = backend
        .execute(http::Request::new(HttpBody::empty()))
        .await
        .expect_err("refused");
    let error: api::Error<String> = api::Error::Transport(error);
    let requests = *server.requests.lock().expect("lock");
    (refused("searching", &error).map(|e| e.0), requests)
}

/// Files that are not there.
fn gone() -> ClientCertFiles {
    ClientCertFiles {
        cert: "/nonexistent/client.pem".into(),
        key: "/nonexistent/client.key".into(),
    }
}

#[tokio::test]
async fn without_a_certificate_a_refusal_names_both_variables() {
    for alert in [
        AlertDescription::CertificateRequired,
        AlertDescription::BadCertificate,
        AlertDescription::UnsupportedCertificate,
        AlertDescription::CertificateRevoked,
        AlertDescription::CertificateExpired,
        AlertDescription::CertificateUnknown,
        AlertDescription::UnknownCA,
        AlertDescription::AccessDenied,
    ] {
        let (message, requests) = call(None, alert).await;
        let message = message.expect("a refusal");
        assert!(message.starts_with("searching: "), "{message}");
        assert!(message.contains("asks for a client"), "{message}");
        assert!(message.contains(CERT_PATH), "{message}");
        assert!(message.contains(KEY_PATH), "{message}");
        assert_eq!(requests, 1);
    }
}

#[tokio::test]
async fn another_failure_is_not_blamed_on_the_certificate() {
    let dir = tempfile::tempdir().expect("tempdir");
    let (cert, key) = pair();
    let files = files(dir.path(), &cert, &key);
    for files in [None, Some(files)] {
        for alert in [
            AlertDescription::HandshakeFailure,
            AlertDescription::ProtocolVersion,
        ] {
            assert_eq!(call(files.clone(), alert).await, (None, 1));
        }
    }
}

#[tokio::test]
async fn a_certificate_that_cannot_be_read_again_says_why() {
    let (message, _) = call(Some(gone()), AlertDescription::CertificateExpired).await;
    let message = message.expect("a refusal");
    assert!(message.contains("CertificateExpired"), "{message}");
    assert!(message.contains("could not read CRISP_CLIENT_CERT_PATH"));
}

/// How many connections one request makes to a server that hangs up on each
/// without answering.
async fn connections(method: http::Method, files: Option<ClientCertFiles>) -> usize {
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

#[tokio::test]
async fn a_repeated_request_has_only_the_time_the_first_one_left() {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("binds");
    let address = listener.local_addr().expect("address");
    let accepted = Arc::new(AtomicUsize::new(0));
    let counter = Arc::clone(&accepted);
    // The first connection is lost late; the ones after it never answer.
    std::thread::spawn(move || {
        let mut held = Vec::new();
        for stream in listener.incoming() {
            if counter.fetch_add(1, Ordering::SeqCst) == 0 {
                std::thread::sleep(Duration::from_secs(1));
            } else {
                held.push(stream);
            }
        }
    });
    let config = ServerConfig {
        url: format!("http://{address}"),
        username: "me".into(),
    };
    let limits = Limits {
        timeout: Duration::from_millis(1500),
        ..Limits::default()
    };
    let gateway =
        HttpGateway::with_limits(config, Arc::new(Signer::new(None)), limits).expect("gateway");
    let started = Instant::now();
    let error = gateway.search(SearchQuery::default()).await;
    let elapsed = started.elapsed();
    let error = error.expect_err("no answer").0;
    assert!(error.contains("within the 1.5s request timeout"), "{error}");
    assert_eq!(accepted.load(Ordering::SeqCst), 2);
    // A clock started again would end at 2.5 seconds.
    assert!(elapsed < Duration::from_millis(2200), "{elapsed:?}");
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

#[test]
fn a_refused_certificate_is_not_blamed_on_the_account() {
    let dir = tempfile::tempdir().expect("tempdir");
    let (cert, key) = pair();
    let gateway = gateway(files(dir.path(), &cert, &key)).expect("gateway");
    let alert = AlertDescription::CertificateExpired;
    let refused = TransportError::connection(Refused::Presented(alert));
    let error: api::Error<String> = api::Error::Transport(refused);
    let started = std::time::Instant::now();
    let message = gateway.sign_in_failure("signing in", started, &error, "").0;
    assert!(message.contains(CERT_PATH), "{message}");
    assert!(!message.contains("registered"), "{message}");
}
