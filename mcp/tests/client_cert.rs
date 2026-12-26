//! `crisp-mcp` against a server that asks every client for a certificate:
//! `cargo test -p crisp-mcp --test client_cert`.
//!
//! Each test runs the real binary against a TLS server on loopback that
//! requires a certificate from its own authority, and drives it over stdio.
//! Linux only: `SSL_CERT_FILE` is what makes the binary trust that authority,
//! and other systems verify a server through their own trust store.
#![cfg(target_os = "linux")]

use std::io::{BufRead as _, BufReader, Write as _};
use std::net::{TcpListener, TcpStream};
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use rcgen::{BasicConstraints, CertificateParams, CertifiedIssuer, IsCa, KeyPair, date_time_ymd};
use rmcp::ServiceExt as _;
use rmcp::model::CallToolRequestParams;
use rmcp::service::{RoleClient, RunningService};
use rmcp::transport::{ConfigureCommandExt as _, TokioChildProcess};
use rustls::pki_types::PrivateKeyDer;
use rustls::server::WebPkiClientVerifier;
use rustls::{RootCertStore, ServerConfig, ServerConnection, StreamOwned};

/// An authority, a server that trusts only it, and a user's files.
struct Setup {
    dir: tempfile::TempDir,
    authority: CertifiedIssuer<'static, KeyPair>,
    url: String,
}

/// The last year a certificate is valid in.
const EXPIRED: i32 = 2020;
const CURRENT: i32 = 4000;

impl Setup {
    /// Starts the server.
    fn new() -> Self {
        let dir = tempfile::tempdir().expect("tempdir");
        let mut params = CertificateParams::default();
        params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
        let key = KeyPair::generate().expect("a key");
        let authority = CertifiedIssuer::self_signed(params, key).expect("an authority");
        std::fs::write(dir.path().join("ca.pem"), authority.pem()).expect("writes");
        let url = serve(&authority);
        Self {
            dir,
            authority,
            url,
        }
    }

    fn cert(&self) -> PathBuf {
        self.dir.path().join("client.pem")
    }

    fn key(&self) -> PathBuf {
        self.dir.path().join("client.key")
    }

    /// Writes a client certificate valid until `year`, and its key.
    fn issue(&self, year: i32) {
        let key = KeyPair::generate().expect("a key");
        let mut params = CertificateParams::new(vec!["crisp-mcp".to_owned()]).expect("parameters");
        params.not_after = date_time_ymd(year, 12, 31);
        let cert = params.signed_by(&key, &self.authority).expect("signs");
        std::fs::write(self.cert(), cert.pem()).expect("writes");
        write_private(&self.key(), &key.serialize_pem());
    }

    /// The binary's environment, with the certificate's variables or not.
    fn environment(&self, certificate: bool) -> Vec<(&'static str, PathBuf)> {
        let mut vars = vec![
            ("CRISP_LIBRARY_DIR", self.dir.path().join("library")),
            ("CRISP_SERVER_URL", self.url.clone().into()),
            ("CRISP_SERVER_USERNAME", "cook".into()),
            ("CRISP_LOG", "info,crisp_mcp=debug".into()),
            ("SSL_CERT_FILE", self.dir.path().join("ca.pem")),
        ];
        if certificate {
            vars.push(("CRISP_CLIENT_CERT_PATH", self.cert()));
            vars.push(("CRISP_CLIENT_KEY_PATH", self.key()));
        }
        vars
    }

    /// Runs `crisp-mcp` and connects to it.
    async fn start(&self, certificate: bool) -> RunningService<RoleClient, ()> {
        let command = tokio::process::Command::new(env!("CARGO_BIN_EXE_crisp-mcp"));
        let transport = TokioChildProcess::new(command.configure(|cmd| {
            cmd.env_clear().envs(self.environment(certificate));
        }))
        .expect("spawns crisp-mcp");
        ().serve(transport).await.expect("initializes")
    }
}

/// Writes a file only its owner can read.
fn write_private(path: &Path, contents: &str) {
    std::fs::write(path, contents).expect("writes");
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600)).expect("chmod");
}

/// Serves an empty search over TLS to clients `authority` certified; returns
/// the base URL.
fn serve(authority: &CertifiedIssuer<'static, KeyPair>) -> String {
    let key = KeyPair::generate().expect("a key");
    let cert = CertificateParams::new(vec!["localhost".to_owned()])
        .expect("parameters")
        .signed_by(&key, authority)
        .expect("signs");
    let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
    let mut roots = RootCertStore::empty();
    roots.add(authority.der().clone()).expect("a root");
    let clients = WebPkiClientVerifier::builder_with_provider(roots.into(), provider.clone())
        .build()
        .expect("a verifier");
    let config = ServerConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .expect("versions")
        .with_client_cert_verifier(clients)
        .with_single_cert(
            vec![cert.der().clone()],
            PrivateKeyDer::Pkcs8(key.serialize_der().into()),
        )
        .expect("a server certificate");
    let config = Arc::new(config);
    let listener = TcpListener::bind("127.0.0.1:0").expect("binds");
    let port = listener.local_addr().expect("address").port();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            // A refused client ends its connection, not the server.
            let _ = answer(stream.expect("accepts"), &config);
        }
    });
    format!("https://localhost:{port}")
}

/// Answers one request with a search that found nothing.
fn answer(stream: TcpStream, config: &Arc<ServerConfig>) -> std::io::Result<()> {
    let session = ServerConnection::new(Arc::clone(config)).expect("a session");
    let mut stream = BufReader::new(StreamOwned::new(session, stream));
    let mut line = String::new();
    while stream.read_line(&mut line)? > 2 {
        line.clear();
    }
    let body = r#"{"recipes":[],"limit":20,"offset":0}"#;
    write!(
        stream.get_mut(),
        "HTTP/1.1 200 OK\r\nconnection: close\r\ncontent-type: application/json\r\n\
         content-length: {}\r\n\r\n{body}",
        body.len()
    )?;
    let stream = stream.get_mut();
    stream.conn.send_close_notify();
    stream.flush()
}

/// Searches the server: `Ok` when it answered, else the error the model sees.
async fn search(client: &RunningService<RoleClient, ()>) -> Result<(), String> {
    let request = CallToolRequestParams::new("search_server");
    let result = client.call_tool(request).await.expect("the call completes");
    let text = serde_json::to_string(&result.content).expect("JSON");
    if result.is_error == Some(true) {
        Err(text)
    } else {
        Ok(())
    }
}

#[tokio::test]
async fn a_server_that_requires_a_certificate_accepts_the_one_set() {
    let setup = Setup::new();
    setup.issue(CURRENT);
    let client = setup.start(true).await;
    search(&client).await.expect("the server answers");
}

#[tokio::test]
async fn without_a_certificate_the_error_names_the_variables() {
    let setup = Setup::new();
    let client = setup.start(false).await;
    let error = search(&client).await.expect_err("refused");
    assert!(error.contains("asks for a client certificate"), "{error}");
    assert!(error.contains("CRISP_CLIENT_CERT_PATH"), "{error}");
    assert!(error.contains("CRISP_CLIENT_KEY_PATH"), "{error}");
}

#[tokio::test]
async fn a_renewed_certificate_is_used_without_a_restart() {
    let setup = Setup::new();
    setup.issue(EXPIRED);
    let client = setup.start(true).await;
    let error = search(&client).await.expect_err("refused");
    assert!(error.contains("refused the client certificate"), "{error}");
    assert!(error.contains("CertificateExpired"), "{error}");
    setup.issue(CURRENT);
    // The first call reads it again and succeeds; the next one starts from it.
    search(&client).await.expect("the renewed one is accepted");
    std::fs::remove_file(setup.cert()).expect("removes");
    search(&client).await.expect("no need to read it again");
}

#[test]
fn a_certificate_that_cannot_be_used_stops_the_start() {
    let setup = Setup::new();
    setup.issue(CURRENT);
    let other = KeyPair::generate().expect("a key");
    write_private(&setup.key(), &other.serialize_pem());
    let run = std::process::Command::new(env!("CARGO_BIN_EXE_crisp-mcp"))
        .env_clear()
        .envs(setup.environment(true))
        .stdin(std::process::Stdio::null())
        .output()
        .expect("runs crisp-mcp");
    assert!(!run.status.success(), "{run:?}");
    let stderr = String::from_utf8_lossy(&run.stderr);
    assert!(stderr.contains("do not belong together"), "{stderr}");
}
