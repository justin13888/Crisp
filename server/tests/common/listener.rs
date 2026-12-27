//! The real router behind the configured listener, on a loopback socket.

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use crisp_server::config::{Config, ConnectionLimits};
use crisp_server::listener::listen;
use crisp_server::state::App;
use crisp_server::storage::Storage;
use kynos::server::{Running, Server};
use tokio::io::AsyncReadExt;
use tokio::net::TcpStream;
use tokio::time::timeout;

use super::{MockStorage, platform, test_config};

/// How long any one exchange may take before the test fails rather than hangs.
pub const BOUND: Duration = Duration::from_secs(10);

/// Serves the real router under `config` on an ephemeral loopback port,
/// returning its address and the handle that keeps it serving: dropping the
/// handle shuts the server down.
pub async fn serve(config: Config) -> (SocketAddr, Running<App>) {
    serve_over(config, Arc::new(MockStorage::default())).await
}

/// [`serve`] over `storage`.
pub async fn serve_over(config: Config, storage: Arc<MockStorage>) -> (SocketAddr, Running<App>) {
    let listeners = listen("127.0.0.1:0").await.expect("the listener binds");
    let running = listeners
        .into_iter()
        .fold(server_over(config, storage), |server, listener| {
            server.listener(listener)
        })
        .prepare()
        .await
        .expect("the server is prepared")
        .spawn();
    let address = running.local_addr().expect("a TCP listener is bound");
    (address, running)
}

/// The real router over mock storage, in the server `config` configures.
pub fn server(config: Config) -> Server<App> {
    server_over(config, Arc::new(MockStorage::default()))
}

/// [`server`] over `storage`.
pub fn server_over(config: Config, storage: Arc<MockStorage>) -> Server<App> {
    let storage: Arc<dyn Storage> = storage;
    let limits = config.http.connections;
    let service = crisp_server::router(&config.http)
        .build(App::new(storage, Arc::new(platform()), Arc::new(config)))
        .expect("router builds");
    crisp_server::routes::server(service, &limits)
}

/// A configuration whose listener is held to `limits`.
pub fn limited(limits: ConnectionLimits) -> Config {
    let mut config = test_config();
    config.http.connections = limits;
    config
}

/// Reads everything the server sends until it closes the connection.
pub async fn read_to_close(stream: &mut TcpStream) -> String {
    let mut response = Vec::new();
    timeout(BOUND, stream.read_to_end(&mut response))
        .await
        .expect("the server answers within the bound")
        .expect("reads");
    String::from_utf8_lossy(&response).into_owned()
}

/// The status code on a raw response's status line.
pub fn status(response: &str) -> u16 {
    response
        .split(' ')
        .nth(1)
        .and_then(|code| code.parse().ok())
        .unwrap_or_else(|| panic!("no status line in {response:?}"))
}
