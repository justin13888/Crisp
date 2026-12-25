//! Boot tests of the `crisp-server` binary: a database that cannot be
//! reached at startup fails the boot fast with a non-zero exit, leaving the
//! retry to the supervisor's restart policy rather than serving without one,
//! and connecting with a verified certificate gets as far as the TLS handshake.

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::process::Command;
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
