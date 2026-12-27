//! # crisp-server
//!
//! The Crisp backend. It is a thin application layer over [`crisp_core`]: the
//! HTTP surface, a PostgreSQL store, crypto-bound accounts, bundle publication
//! with server endorsement, full-text search, and version negotiation. Every
//! format detail — canonical CBOR, identity derivation, signatures, the A–E
//! verification pipeline — lives in `crisp-core` and is *never* re-implemented
//! here, so the server and client cannot drift in format semantics.
//!
//! The HTTP layer is [`kynos`]: every operation, body, and error is described
//! by the OpenAPI 3.2 document committed at `spec/openapi.json`.
//!
//! ## Module map
//!
//! - [`config`] — process configuration loaded from the environment.
//! - [`db`] — SeaORM entities and the schema migrations, applied under an
//!   advisory lock.
//! - [`storage`] — the mockable repository trait and its PostgreSQL backing.
//! - [`index`] — pure extraction of search metadata from a bundle payload.
//! - [`limits`] — the per-operation rate-limit budgets and their counters.
//! - [`platform`] — the server's endorsement signing key.
//! - [`error`] — the API error kinds and their RFC 9457 projection.
//! - [`auth`] — crypto-bound account registration, challenge, and login.
//! - [`oidc`] — sign-in through an OpenID Connect provider, and its
//!   back-channel logout.
//! - [`bundles`] — bundle publication, endorsement, and retrieval.
//! - [`quota`] — per-account storage quotas, the server cap, and usage.
//! - [`moderation`] — reports, takedowns, suspension, and their audit trail.
//! - [`ingredients`] — ingredient-index suggestions, their triage, and their
//!   export as override patches.
//! - [`revocations`] — the signed list of revoked endorsements.
//! - [`search`] — full-text and faceted recipe search.
//! - [`version`] — liveness, version negotiation, and version headers.
//! - [`purge`] — the background purge of expired sessions and challenges.
//! - [`metrics`] — the Prometheus metrics and their separate listener.
//! - [`state`], [`routes`] — the application context and the router.
//! - [`util`] — wall-clock time and random token generation.

pub mod auth;
pub mod bundles;
pub mod config;
pub mod db;
pub mod error;
pub mod index;
pub mod ingredients;
pub mod limits;
pub mod listener;
pub mod metrics;
pub mod moderation;
pub mod oidc;
pub mod platform;
pub mod purge;
pub mod quota;
pub mod revocations;
pub mod routes;
pub mod search;
pub mod state;
pub mod storage;
pub mod util;
pub mod version;

pub use routes::router;

use std::sync::Arc;
use std::time::Duration;

use kynos::server::shutdown::Shutdown;

use crate::config::Config;
use crate::limits::{Limiter, PgLimiter};
use crate::metrics::exporter::{Exporter, MetricsListener, Pool, PoolProbe};
use crate::oidc::HttpTransport;
use crate::platform::PlatformKey;
use crate::purge::Purger;
use crate::state::App;
use crate::storage::{PgStorage, Storage};

/// How long in-flight requests may drain after a shutdown signal.
const SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(20);

/// Makes `aws-lc-rs` the process's rustls provider, unless one is installed.
///
/// The binary links two (`ring` for PostgreSQL, `aws-lc-rs` for the OpenID
/// Connect provider), and rustls panics rather than choose where a caller
/// asks for the default, as the driver's `sslmode=verify-ca` does. So it must
/// run before the first connection.
fn install_crypto_provider() {
    let provider = rustls::crypto::aws_lc_rs::default_provider();
    let installed = provider.install_default().is_ok();
    tracing::debug!(installed, "rustls default provider: aws-lc-rs");
}

/// Boots the server: loads configuration, connects to PostgreSQL, applies
/// pending migrations under the migration advisory lock (so replicas
/// starting together serialise; see [`db::migrate`]), keeps its rate-limit
/// counters in PostgreSQL where every replica shares them, starts the metrics listener (unless
/// `CRISP_METRICS_BIND_ADDR=off`) and the purge task, and serves the API
/// until a shutdown signal (SIGINT/SIGTERM) arrives.
///
/// The server runs as a container behind a Kubernetes ingress: it serves
/// plaintext HTTP/1.1 and never terminates TLS (docs/deployment.md).
///
/// Boot does not retry an unreachable database: it fails fast and exits
/// non-zero, and the kubelet's restart backoff provides the retry. Once
/// serving, a lost database answers 503 and fails the readiness probe until
/// it returns.
///
/// # Errors
///
/// Returns an error if configuration, the database connection, the migration
/// run (or its wait for the migration lock), the platform key, router construction, or either network bind (the
/// API's or the metrics listener's) fails.
pub async fn run() -> eyre::Result<()> {
    let config = Arc::new(Config::from_env()?);
    tracing::info!(bind = %config.bind_addr, "starting crisp-server");
    config.moderation.log_startup();
    install_crypto_provider();

    let pool = &config.database;
    tracing::info!(
        max_connections = pool.max_connections,
        acquire_timeout_secs = pool.acquire_timeout.as_secs(),
        statement_timeout_secs = pool.statement_timeout.as_secs(),
        "connecting to PostgreSQL"
    );
    let db = sea_orm::Database::connect(pool.connect_options(&config.database_url)).await?;
    tracing::info!("connected to PostgreSQL; applying migrations");
    db::migrate(
        pool.connect_options(&config.database_url),
        pool.migration_lock_timeout,
    )
    .await?;

    let platform = Arc::new(PlatformKey::new(
        &config.platform_seed,
        &config.platform_retired,
    )?);
    tracing::info!(
        usr_id = %platform.user_id(),
        retired = config.platform_retired.len(),
        "platform endorsement key ready"
    );

    let pool: Arc<dyn PoolProbe> = Arc::new(db.get_postgres_connection_pool().clone());
    let limiter: Arc<dyn Limiter> = Arc::new(PgLimiter::new(db.clone()));
    let storage: Arc<dyn Storage> = Arc::new(PgStorage::new(db));
    let mut app = App::new(Arc::clone(&storage), platform, Arc::clone(&config))
        .with_limiter(Arc::clone(&limiter));
    if let Some(oidc) = &config.oidc {
        app = app.with_oidc(Arc::new(HttpTransport::new()?));
        tracing::info!(
            issuer = oidc.issuer.as_str(),
            redirect_url = oidc.redirect_url.as_str(),
            session_ttl_secs = oidc.session_ttl_secs,
            "sign-in goes through an OpenID Connect provider"
        );
        if let Some(provider) = &app.oidc.0 {
            provider.preflight().await?;
        }
    } else {
        tracing::info!("sign-in needs a Crisp key only (CRISP_OIDC_ISSUER is unset)");
    }
    tracing::info!(read_access = %config.read_access, "read access");
    let metrics = app.metrics.clone();
    let service = router(&config.http)
        .observe(metrics.observer())
        .build(app)?;

    let listeners = listener::listen(&config.bind_addr).await?;
    let exporter = match &config.observability.metrics_bind_addr {
        Some(address) => {
            let exporter = Exporter {
                metrics: metrics.clone(),
                pool: Pool(Some(pool)),
            };
            Some(MetricsListener::start(address, exporter).await?)
        }
        None => {
            tracing::info!("metrics listener disabled (CRISP_METRICS_BIND_ADDR=off)");
            None
        }
    };

    let purger = Purger::spawn(
        Arc::clone(&storage),
        limiter,
        Duration::from_secs(config.purge_interval_secs),
        metrics,
    );

    tracing::info!(trusted_proxies = %config.http.proxies.policy(), "client addresses");
    let server = routes::server(service, &config.http.connections);
    let served = listeners
        .into_iter()
        .fold(server, |server, listener| server.listener(listener))
        .graceful_shutdown(Shutdown::signals())
        .shutdown_timeout(SHUTDOWN_TIMEOUT)
        .serve()
        .await;

    purger.shutdown().await;
    if let Some(exporter) = exporter {
        exporter.shutdown().await;
    }
    match served {
        Err(kynos::Error::Server(error)) if error.is_requested_shutdown() => {
            tracing::info!(%error, "server shut down");
            Ok(())
        }
        Ok(()) => {
            tracing::info!("server shut down");
            Ok(())
        }
        Err(error) => Err(error.into()),
    }
}
