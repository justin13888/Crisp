//! Boot tests of the `crisp-server` binary: a database that cannot be
//! reached at startup fails the boot fast with a non-zero exit, leaving the
//! retry to the supervisor's restart policy rather than serving without one,
//! connecting with a verified certificate gets as far as the TLS handshake,
//! every secret can come from a file, and a provider that does not take the
//! server's client key fails the boot.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

#[test]
fn boot_fails_fast_when_the_database_is_unreachable() {
    let started = Instant::now();
    let output = Command::new(env!("CARGO_BIN_EXE_crisp-server"))
        // Port 1 is reserved and nothing listens on it, so the connect is refused.
        .env("CRISP_DATABASE_URL", "postgresql://crisp@127.0.0.1:1/crisp")
        .env("CRISP_PLATFORM_SEED", "2a".repeat(32))
        .env("CRISP_DB_ACQUIRE_TIMEOUT_SECS", "1")
        .env("CRISP_BIND_ADDR", "127.0.0.1:0")
        .output()
        .expect("the server binary runs");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        !output.status.success(),
        "boot must fail without a database; stderr: {stderr}"
    );
    // The configuration loaded, so the failure is the database connect.
    assert!(
        stderr.contains("Connection Error"),
        "boot must reach the database connect; stderr: {stderr}"
    );
    assert!(
        started.elapsed() < Duration::from_secs(30),
        "boot must fail fast, not retry; took {:?}",
        started.elapsed()
    );
}

/// PostgreSQL's `SSLRequest`: its length, then the code 80877103.
const SSL_REQUEST: [u8; 8] = [0, 0, 0, 8, 4, 210, 22, 47];
/// The first byte of a TLS handshake record.
const TLS_HANDSHAKE: u8 = 22;

/// Answers a PostgreSQL client's `SSLRequest` with yes, and returns the first
/// byte of what it sends next.
fn accept_tls(mut stream: TcpStream) -> std::io::Result<u8> {
    stream.set_read_timeout(Some(Duration::from_secs(10)))?;
    let mut request = [0; 8];
    stream.read_exact(&mut request)?;
    assert_eq!(request, SSL_REQUEST, "the client asks for TLS");
    stream.write_all(b"S")?;
    let mut first = [0];
    stream.read_exact(&mut first)?;
    Ok(first[0])
}

/// With two rustls crypto providers in the binary and no process default,
/// building the `verify-ca` verifier panics before a byte of TLS is sent.
#[test]
fn boot_starts_tls_with_a_database_whose_ca_it_verifies() {
    let listener = TcpListener::bind("127.0.0.1:0").expect("binds");
    let port = listener.local_addr().expect("has an address").port();
    let database = std::thread::spawn(move || accept_tls(listener.accept()?.0));

    let output = Command::new(env!("CARGO_BIN_EXE_crisp-server"))
        .env(
            "CRISP_DATABASE_URL",
            format!("postgresql://crisp@127.0.0.1:{port}/crisp?sslmode=verify-ca"),
        )
        .env("CRISP_PLATFORM_SEED", "2a".repeat(32))
        .env("CRISP_DB_ACQUIRE_TIMEOUT_SECS", "1")
        .env("CRISP_BIND_ADDR", "127.0.0.1:0")
        .output()
        .expect("the server binary runs");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(!stderr.contains("panicked"), "boot panicked: {stderr}");
    // The stand-in hangs up mid-handshake, so boot still fails, as an error.
    assert!(
        stderr.contains("Connection Error"),
        "boot must reach the database connect; stderr: {stderr}"
    );
    let first = database.join().expect("the stand-in database ran");
    assert_eq!(first.expect("the client sends TLS"), TLS_HANDSHAKE);
}

/// Files that each hold one secret, removed on drop.
struct SecretFiles(PathBuf);

impl SecretFiles {
    fn new(test: &str) -> Self {
        let directory = std::env::temp_dir().join(format!("crisp-{test}-{}", std::process::id()));
        std::fs::create_dir_all(&directory).expect("creates the directory");
        Self(directory)
    }

    /// Writes `value`, with the newline an editor leaves, to the file that
    /// `name`'s `_FILE` form names in `command`'s environment, and takes
    /// `name` itself out of that environment.
    fn give(&self, command: &mut Command, name: &str, value: &str) {
        let path = self.0.join(name);
        std::fs::write(&path, format!("{value}\n")).expect("writes the secret");
        command.env_remove(name).env(format!("{name}_FILE"), path);
    }
}

impl Drop for SecretFiles {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// `deploy/components/cloudnative-pg` mounts the URL its operator writes,
/// which names no `sslmode`, and asks for TLS through `PGSSLMODE`.
#[test]
fn boot_requires_tls_through_the_environment_for_a_url_from_a_file() {
    let listener = TcpListener::bind("127.0.0.1:0").expect("binds");
    let port = listener.local_addr().expect("has an address").port();
    let database = std::thread::spawn(move || {
        let mut stream = listener.accept()?.0;
        stream.set_read_timeout(Some(Duration::from_secs(10)))?;
        let mut request = [0; 8];
        stream.read_exact(&mut request)?;
        // No TLS here: a client that only prefers it goes on in clear text.
        stream.write_all(b"N")?;
        let mut rest = Vec::new();
        stream.read_to_end(&mut rest)?;
        std::io::Result::Ok((request, rest))
    });

    let files = SecretFiles::new("boot-tls");
    let mut server = Command::new(env!("CARGO_BIN_EXE_crisp-server"));
    let url = format!("postgresql://crisp@127.0.0.1:{port}/crisp");
    files.give(&mut server, "CRISP_DATABASE_URL", &url);
    files.give(&mut server, "CRISP_PLATFORM_SEED", &"2a".repeat(32));
    let output = server
        .env("PGSSLMODE", "require")
        .env("CRISP_DB_ACQUIRE_TIMEOUT_SECS", "1")
        .env("CRISP_BIND_ADDR", "127.0.0.1:0")
        .output()
        .expect("the server binary runs");
    assert!(!output.status.success(), "boot must fail without TLS");
    let (request, rest) = database
        .join()
        .expect("the stand-in database ran")
        .expect("the client connects");
    assert_eq!(request, SSL_REQUEST, "the client asks for TLS");
    assert!(rest.is_empty(), "the client went on without TLS: {rest:?}");
}

/// Needs `CRISP_TEST_DATABASE_URL`, like `tests/postgres.rs`.
#[test]
fn the_server_starts_with_every_secret_in_a_file() {
    let Ok(url) = std::env::var("CRISP_TEST_DATABASE_URL") else {
        assert!(
            std::env::var_os("CI").is_none(),
            "CI is set but CRISP_TEST_DATABASE_URL is not"
        );
        eprintln!("skipped: set CRISP_TEST_DATABASE_URL to run it");
        return;
    };
    let files = SecretFiles::new("boot-secrets");
    let mut server = Command::new(env!("CARGO_BIN_EXE_crisp-server"));
    let retired = format!("{}@1700000000", "01".repeat(32));
    files.give(&mut server, "CRISP_DATABASE_URL", &url);
    files.give(&mut server, "CRISP_PLATFORM_SEED", &"2a".repeat(32));
    files.give(&mut server, "CRISP_PLATFORM_RETIRED_SEEDS", &retired);
    files.give(&mut server, "CRISP_OIDC_CLIENT_SECRET", "hunter2");
    let mut server = server
        .env_remove("CRISP_TEST_DATABASE_URL")
        .env("CRISP_OIDC_ISSUER", "https://id.example")
        .env("CRISP_OIDC_CLIENT_ID", "crisp")
        .env(
            "CRISP_OIDC_REDIRECT_URL",
            "https://crisp.example/api/v1/auth/oidc/callback",
        )
        .env("CRISP_BIND_ADDR", "127.0.0.1:0")
        .env("CRISP_METRICS_BIND_ADDR", "off")
        .env("CRISP_LOG_FORMAT", "json")
        .env("RUST_LOG", "info")
        .stdout(Stdio::piped())
        .spawn()
        .expect("the server binary runs");

    // Everything up to the last line logged before the listener binds, or
    // up to the exit of a server that failed.
    let stdout = BufReader::new(server.stdout.take().expect("piped"));
    let mut log = String::new();
    let started = stdout.lines().map_while(Result::ok).any(|line| {
        log.push_str(&line);
        log.push('\n');
        line.contains("client addresses")
    });
    let _ = server.kill();
    let _ = server.wait();
    assert!(started, "the server did not start: {log}");
    assert!(log.contains("\"retired\":1"), "no retired key: {log}");
    assert!(log.contains("through an OpenID Connect provider"), "{log}");
    assert!(!log.contains("hunter2"), "a secret was logged: {log}");
}

/// Answers every request to `listener` as a provider whose clients may sign
/// with ES256 only.
fn serve_provider(listener: &TcpListener, issuer: &str) {
    let metadata = serde_json::json!({
        "issuer": issuer, "authorization_endpoint": format!("{issuer}/authorize"),
        "token_endpoint": format!("{issuer}/token"), "jwks_uri": format!("{issuer}/keys"),
        "response_types_supported": ["code"], "subject_types_supported": ["public"],
        "id_token_signing_alg_values_supported": ["ES256"],
        "token_endpoint_auth_methods_supported": ["private_key_jwt"],
        "token_endpoint_auth_signing_alg_values_supported": ["ES256"],
    });
    for stream in listener.incoming() {
        let mut stream = stream.expect("accepts");
        let mut request = String::new();
        let mut reader = BufReader::new(stream.try_clone().expect("clones"));
        reader.read_line(&mut request).expect("reads");
        let mut line = String::new();
        while reader.read_line(&mut line).expect("reads") > 2 {
            line.clear();
        }
        let body = if request.contains("/keys") {
            r#"{"keys":[]}"#.to_owned()
        } else {
            metadata.to_string()
        };
        let length = body.len();
        write!(
            stream,
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\n\
             Content-Length: {length}\r\nConnection: close\r\n\r\n{body}"
        )
        .expect("answers");
    }
}

/// Needs `CRISP_TEST_DATABASE_URL`, like `tests/postgres.rs`.
#[test]
fn boot_fails_when_the_provider_does_not_take_the_client_key() {
    let Ok(url) = std::env::var("CRISP_TEST_DATABASE_URL") else {
        assert!(
            std::env::var_os("CI").is_none(),
            "CI is set but CRISP_TEST_DATABASE_URL is not"
        );
        eprintln!("skipped: set CRISP_TEST_DATABASE_URL to run it");
        return;
    };
    let listener = TcpListener::bind("127.0.0.1:0").expect("binds");
    let address = listener.local_addr().expect("has an address");
    let issuer = format!("http://{address}");
    let served = issuer.clone();
    std::thread::spawn(move || serve_provider(&listener, &served));

    let files = SecretFiles::new("boot-client-key");
    let key = "MC4CAQAwBQYDK2VwBCIEIJ1hsZ3v/VpguoRK9JLsLMREScVpezJpGXA7rAMcrn9g";
    let mut server = Command::new(env!("CARGO_BIN_EXE_crisp-server"));
    files.give(&mut server, "CRISP_OIDC_CLIENT_KEY", key);
    // In the background, so that a server that starts is stopped.
    let mut server = server
        .env("CRISP_DATABASE_URL", url)
        .env("CRISP_PLATFORM_SEED", "2a".repeat(32))
        .env("CRISP_OIDC_ISSUER", issuer)
        .env("CRISP_OIDC_CLIENT_ID", "crisp")
        .env(
            "CRISP_OIDC_REDIRECT_URL",
            "https://crisp.example/api/v1/auth/oidc/callback",
        )
        .env("CRISP_BIND_ADDR", "127.0.0.1:0")
        .env("CRISP_METRICS_BIND_ADDR", "off")
        .env("RUST_LOG", "info")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("the server binary runs");
    let stdout = BufReader::new(server.stdout.take().expect("piped"));
    let mut log = String::new();
    let started = stdout.lines().map_while(Result::ok).any(|line| {
        log.push_str(&line);
        log.push('\n');
        line.contains("client addresses")
    });
    let _ = server.kill();
    let output = server.wait_with_output().expect("the server exits");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(!started, "the server started: {log}");
    let field = "token_endpoint_auth_signing_alg_values_supported";
    assert!(stderr.contains(field), "{stderr}");
    assert!(stderr.contains("EdDSA"), "{stderr}");
    // The public half of the key, to register at the provider.
    let public = "11qYAYKxCrfVS_7TyWQHOg7hcvPapiMlrwIaaPcHURo";
    assert!(log.contains(public), "no public key: {log}");
    assert!(!log.contains(key) && !stderr.contains(key), "a leaked key");
}
