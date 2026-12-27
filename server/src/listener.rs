//! The socket the server accepts connections on.
//!
//! The kernel holds what a client has not taken of an answer in the
//! connection's send buffer, and by default grows that buffer to megabytes. A
//! bundle that fits it leaves the server's hands at once, and with them its
//! download slot ([`crate::limits::DownloadSlots`]), while a pod's memory
//! limit still counts it. So the buffer is kept to [`SEND_BUFFER_BYTES`]: past
//! that a bundle waits in its slot, and what the slots do not count is at most
//! one small buffer per connection.
//!
//! The connection cap bounds those buffers only while the connections are open.
//! One the server has closed gives its place back at once, while the kernel
//! keeps its buffer until the client takes the rest, or has taken nothing for
//! the response idle timeout. How many of those there are depends on the rate
//! of requests (docs/deployment.md, "Memory").

use std::io;
use std::net::{SocketAddr, TcpListener};

use eyre::WrapErr;
use tokio::net::{TcpSocket, lookup_host};

/// The send buffer asked for each connection: 64 KiB, of which Linux makes
/// twice as much, to cover its own bookkeeping. It fills a fast link to an
/// ingress in the same cluster.
pub const SEND_BUFFER_BYTES: u32 = 64 * 1024;

/// The longest queue of connections waiting to be accepted `listen(2)` can be
/// asked for; the kernel lowers it to its own ceiling (`somaxconn`).
const BACKLOG: u32 = i32::MAX.unsigned_abs();

/// Listens on every address `address`, the `host:port` in `CRISP_BIND_ADDR`,
/// resolves to, for [`crate::routes::server`] to serve.
///
/// # Errors
///
/// Returns an error that names the setting and `address` if `address` cannot be
/// resolved, or if any address it resolves to cannot be bound.
pub async fn listen(address: &str) -> eyre::Result<Vec<TcpListener>> {
    let mut listeners = Vec::new();
    let addresses = lookup_host(address)
        .await
        .wrap_err_with(|| format!("could not resolve CRISP_BIND_ADDR `{address}`"))?;
    for resolved in addresses {
        let listener = listen_on(resolved).wrap_err_with(|| {
            format!("could not bind {resolved}, from CRISP_BIND_ADDR `{address}`")
        })?;
        listeners.push(listener);
        tracing::info!(
            address = %resolved,
            send_buffer_bytes = SEND_BUFFER_BYTES,
            "listening"
        );
    }
    if listeners.is_empty() {
        eyre::bail!("CRISP_BIND_ADDR `{address}` resolves to no address");
    }
    Ok(listeners)
}

/// Listens on `address`. Accepted connections inherit the send buffer.
fn listen_on(address: SocketAddr) -> io::Result<TcpListener> {
    let socket = if address.is_ipv4() {
        TcpSocket::new_v4()
    } else {
        TcpSocket::new_v6()
    }?;
    // On Windows this would let another process take the port.
    #[cfg(not(windows))]
    socket.set_reuseaddr(true)?;
    socket.set_send_buffer_size(SEND_BUFFER_BYTES)?;
    socket.bind(address)?;
    socket.listen(BACKLOG)?.into_std()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_host_name_is_resolved_and_bound() {
        let listeners = listen("localhost:0").await.unwrap();
        assert!(!listeners.is_empty());
        for listener in listeners {
            assert!(listener.local_addr().unwrap().ip().is_loopback());
        }
    }

    /// Linux only: it reports twice what was asked for, and other systems
    /// count the buffer their own way.
    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn an_accepted_connection_has_the_bounded_send_buffer() {
        let listeners = listen("127.0.0.1:0").await.unwrap();
        let listener =
            tokio::net::TcpListener::from_std(listeners[0].try_clone().unwrap()).unwrap();
        let _client = tokio::net::TcpStream::connect(listener.local_addr().unwrap())
            .await
            .unwrap();
        let (accepted, _) = listener.accept().await.unwrap();
        let accepted = TcpSocket::from_std_stream(accepted.into_std().unwrap());
        assert_eq!(accepted.send_buffer_size().unwrap(), 2 * 65_536);
    }

    #[tokio::test]
    async fn an_address_in_use_is_refused_by_name() {
        let held = listen("127.0.0.1:0").await.unwrap();
        let taken = held[0].local_addr().unwrap().to_string();
        let error = listen(&taken).await.unwrap_err();
        assert_eq!(
            error.to_string(),
            format!("could not bind {taken}, from CRISP_BIND_ADDR `{taken}`")
        );
        let cause = error.downcast_ref::<io::Error>().unwrap();
        assert_eq!(cause.kind(), io::ErrorKind::AddrInUse);
    }

    #[tokio::test]
    async fn an_address_that_cannot_be_resolved_is_refused_by_name() {
        let error = listen("no port").await.unwrap_err();
        assert_eq!(
            error.to_string(),
            "could not resolve CRISP_BIND_ADDR `no port`"
        );
        assert!(error.downcast_ref::<io::Error>().is_some());
    }
}
