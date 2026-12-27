//! The HTTP-surface settings: what the router enforces per request, and the
//! connection limits and timeouts the listener holds every socket to.

use std::net::IpAddr;
use std::num::NonZeroUsize;
use std::time::Duration;

use eyre::eyre;
use kynos::http::forwarded::{Network, ProxyHeader, TrustedProxies};

use super::DEFAULT_MAX_BUNDLE_BYTES;
use super::parse::parse_budget;
use crate::limits::{DownloadLimits, RateLimits, UploadLimits};

/// The default time a client has to send a request head, and the longest an
/// idle keep-alive connection is held open: 30 seconds.
pub const DEFAULT_HEADER_TIMEOUT_SECS: u64 = 30;
/// The default time a request body may go without a byte arriving before the
/// request is answered 408: 30 seconds.
pub const DEFAULT_BODY_IDLE_TIMEOUT_SECS: u64 = 30;
/// The default time a client may take nothing of its answer before its
/// connection is closed: 30 seconds.
pub const DEFAULT_RESPONSE_IDLE_TIMEOUT_SECS: u64 = 30;
/// The default cap on open connections.
pub const DEFAULT_MAX_CONNECTIONS: usize = 1024;

/// The HTTP-surface settings the router and listener are built from.
///
/// Kept apart from [`super::Config`] so the router (and the OpenAPI document
/// it describes) can be built without a database URL or signing seed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HttpOptions {
    /// The largest `.crisp` upload accepted, in bytes.
    pub max_bundle_bytes: u64,
    /// The CORS origin allowlist. `None` means any origin is allowed (the
    /// lenient default); `Some` restricts cross-origin access to the listed
    /// origins.
    pub allowed_origins: Option<Vec<String>>,
    /// The per-operation abuse budgets (`CRISP_LIMIT_*`).
    pub limits: RateLimits,
    /// How many uploads may be in flight at once (`CRISP_MAX_UPLOADS`,
    /// `CRISP_MAX_UPLOADS_PER_ACCOUNT`).
    pub uploads: UploadLimits,
    /// How many downloads may be in flight at once (`CRISP_MAX_DOWNLOADS`,
    /// `CRISP_MAX_DOWNLOADS_PER_CLIENT`).
    pub downloads: DownloadLimits,
    /// How many signature verifications and endorsements may run at once
    /// (`CRISP_VERIFY_CONCURRENCY`); see [`crate::state::CpuPool`].
    pub verify_concurrency: NonZeroUsize,
    /// Whose forwarding header names the client (`CRISP_TRUSTED_PROXIES`,
    /// `CRISP_PROXY_HEADER`).
    pub proxies: ProxyTrust,
    /// The listener's connection limits and timeouts.
    pub connections: ConnectionLimits,
}

impl Default for HttpOptions {
    fn default() -> Self {
        Self {
            max_bundle_bytes: DEFAULT_MAX_BUNDLE_BYTES,
            allowed_origins: None,
            limits: RateLimits::default(),
            uploads: UploadLimits::default(),
            downloads: DownloadLimits::default(),
            verify_concurrency: default_verify_concurrency(),
            proxies: ProxyTrust::default(),
            connections: ConnectionLimits::default(),
        }
    }
}

/// The default verification bound: one job per available CPU, so
/// verification alone can saturate the machine but never queue more threads
/// than it has cores to run them.
#[must_use]
pub fn default_verify_concurrency() -> NonZeroUsize {
    std::thread::available_parallelism().unwrap_or(NonZeroUsize::MIN)
}

/// Which peers may name the client in a forwarding header.
///
/// Forwarding headers are client-forgeable, so by default nobody is trusted
/// and the client is the TCP peer. The server is deployed behind an ingress,
/// so list the networks the ingress connects from (the cluster's pod CIDR):
/// the client is then the address the ingress wrote, and every per-address
/// rate limit counts real clients rather than the ingress.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ProxyTrust {
    /// The networks whose forwarding header is believed. Empty trusts nobody.
    pub networks: Vec<Network>,
    /// The header those proxies write.
    pub header: ProxyHeaderName,
}

impl ProxyTrust {
    /// The kynos trust policy these settings describe.
    #[must_use]
    pub fn policy(&self) -> TrustedProxies {
        if self.networks.is_empty() {
            return TrustedProxies::none();
        }
        let header = match self.header {
            ProxyHeaderName::XForwardedFor => ProxyHeader::XForwarded,
            ProxyHeaderName::Forwarded => ProxyHeader::Forwarded,
        };
        TrustedProxies::networks(header, self.networks.iter().copied())
    }

    /// The warning logged at WARN when these settings are read and nobody is
    /// trusted, `None` otherwise. Start-up then logs the policy itself at
    /// INFO, as the `client addresses` line, whose policy names the header.
    ///
    /// Behind an ingress an empty `CRISP_TRUSTED_PROXIES` keys every client to
    /// the ingress's own address, so one client can spend the client-address
    /// budgets for everyone. It is a warning rather than a refusal so a
    /// server run directly on a developer's machine (`just dev`) still starts.
    #[must_use]
    pub fn startup_warning(&self) -> Option<&'static str> {
        self.networks.is_empty().then_some(
            "CRISP_TRUSTED_PROXIES is unset: no forwarding header is believed, so behind \
             an ingress every client shares the ingress's client-address rate budgets; \
             set it to the cluster's pod CIDR (docs/deployment.md, \"Client addresses\")",
        )
    }
}

/// The forwarding header a trusted proxy writes (`CRISP_PROXY_HEADER`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum ProxyHeaderName {
    /// `X-Forwarded-For` (`x-forwarded-for`), what every common ingress
    /// controller and Gateway API implementation sends. The default.
    #[default]
    XForwardedFor,
    /// RFC 7239 `Forwarded` (`forwarded`).
    Forwarded,
}

/// The limits the listener holds every connection to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ConnectionLimits {
    /// How long a client may take to send a request head, and how long an idle
    /// keep-alive connection is kept (`CRISP_HEADER_TIMEOUT_SECS`).
    pub header_timeout: Duration,
    /// How long a request body may go without a byte arriving before the
    /// request is answered 408 (`CRISP_BODY_IDLE_TIMEOUT_SECS`).
    pub body_idle_timeout: Duration,
    /// How long a client may take nothing of its answer before its
    /// connection is closed (`CRISP_RESPONSE_IDLE_TIMEOUT_SECS`). Kept by the
    /// kernel, on Linux only.
    pub response_idle_timeout: Duration,
    /// The most connections open at once; more wait in the accept backlog
    /// (`CRISP_MAX_CONNECTIONS`). Each HTTP/1.1 connection carries one
    /// request at a time, so this also bounds the requests in flight.
    pub max_connections: NonZeroUsize,
}

impl Default for ConnectionLimits {
    fn default() -> Self {
        Self {
            header_timeout: Duration::from_secs(DEFAULT_HEADER_TIMEOUT_SECS),
            body_idle_timeout: Duration::from_secs(DEFAULT_BODY_IDLE_TIMEOUT_SECS),
            response_idle_timeout: Duration::from_secs(DEFAULT_RESPONSE_IDLE_TIMEOUT_SECS),
            max_connections: NonZeroUsize::new(DEFAULT_MAX_CONNECTIONS)
                .unwrap_or(NonZeroUsize::MIN),
        }
    }
}

/// Reads the abuse budgets (`CRISP_LIMIT_*`) through `set`.
///
/// # Errors
///
/// Returns an error if a budget is malformed.
pub(super) fn rate_limits(set: &impl Fn(&str) -> Option<String>) -> eyre::Result<RateLimits> {
    let defaults = RateLimits::default();
    let limit = |key: &str, default| parse_budget(key, set(key), default);
    Ok(RateLimits {
        register: limit("CRISP_LIMIT_REGISTER", defaults.register)?,
        challenge: limit("CRISP_LIMIT_CHALLENGE", defaults.challenge)?,
        challenge_peer: limit("CRISP_LIMIT_CHALLENGE_PEER", defaults.challenge_peer)?,
        login: limit("CRISP_LIMIT_LOGIN", defaults.login)?,
        device_code: limit("CRISP_LIMIT_DEVICE_CODE", defaults.device_code)?,
        device_approve: limit("CRISP_LIMIT_DEVICE_APPROVE", defaults.device_approve)?,
        publish: limit("CRISP_LIMIT_PUBLISH", defaults.publish)?,
        suggest: limit("CRISP_LIMIT_SUGGEST", defaults.suggest)?,
        report: limit("CRISP_LIMIT_REPORT", defaults.report)?,
        query: limit("CRISP_LIMIT_QUERY", defaults.query)?,
    })
}

/// Reads the positive count `key` names through `set`.
fn count(
    set: &impl Fn(&str) -> Option<String>,
    key: &str,
    default: NonZeroUsize,
) -> eyre::Result<NonZeroUsize> {
    NonZeroUsize::new(super::parse_positive(key, set(key), default.get())?)
        .ok_or_else(|| eyre!("{key} must be positive"))
}

/// Reads the bounds on uploads in flight through `set`.
///
/// # Errors
///
/// Returns an error if a bound is not a positive integer.
pub(super) fn upload_limits(set: &impl Fn(&str) -> Option<String>) -> eyre::Result<UploadLimits> {
    let defaults = UploadLimits::default();
    Ok(UploadLimits {
        server: count(set, "CRISP_MAX_UPLOADS", defaults.server)?,
        per_account: count(set, "CRISP_MAX_UPLOADS_PER_ACCOUNT", defaults.per_account)?,
    })
}

/// Reads the bounds on downloads in flight through `set`.
///
/// # Errors
///
/// Returns an error if a bound is not a positive integer.
pub(super) fn download_limits(
    set: &impl Fn(&str) -> Option<String>,
) -> eyre::Result<DownloadLimits> {
    let defaults = DownloadLimits::default();
    Ok(DownloadLimits {
        server: count(set, "CRISP_MAX_DOWNLOADS", defaults.server)?,
        per_client: count(set, "CRISP_MAX_DOWNLOADS_PER_CLIENT", defaults.per_client)?,
        ..defaults
    })
}

/// Reads the connection limits through `set`, which yields a variable's value
/// only when it is set and non-blank.
pub(super) fn connection_limits(
    set: &impl Fn(&str) -> Option<String>,
) -> eyre::Result<ConnectionLimits> {
    let defaults = ConnectionLimits::default();
    let secs = |key: &str, default: Duration| -> eyre::Result<Duration> {
        Ok(Duration::from_secs(super::parse_positive(
            key,
            set(key),
            default.as_secs(),
        )?))
    };
    Ok(ConnectionLimits {
        header_timeout: secs("CRISP_HEADER_TIMEOUT_SECS", defaults.header_timeout)?,
        body_idle_timeout: secs("CRISP_BODY_IDLE_TIMEOUT_SECS", defaults.body_idle_timeout)?,
        response_idle_timeout: secs(
            "CRISP_RESPONSE_IDLE_TIMEOUT_SECS",
            defaults.response_idle_timeout,
        )?,
        max_connections: count(set, "CRISP_MAX_CONNECTIONS", defaults.max_connections)?,
    })
}

/// Reads the proxy trust settings through `set`.
///
/// `CRISP_TRUSTED_PROXIES` is a comma-separated list of `address/prefix`
/// networks or bare addresses (one host). `CRISP_PROXY_HEADER` is
/// `x-forwarded-for` (the default) or `forwarded`.
pub(super) fn proxy_trust(set: &impl Fn(&str) -> Option<String>) -> eyre::Result<ProxyTrust> {
    let header = match set("CRISP_PROXY_HEADER") {
        None => ProxyHeaderName::default(),
        Some(value) => match value.trim().to_ascii_lowercase().as_str() {
            "x-forwarded-for" => ProxyHeaderName::XForwardedFor,
            "forwarded" => ProxyHeaderName::Forwarded,
            _ => {
                return Err(eyre!(
                    "CRISP_PROXY_HEADER must be x-forwarded-for or forwarded, got {value:?}"
                ));
            }
        },
    };
    let networks = set("CRISP_TRUSTED_PROXIES")
        .unwrap_or_default()
        .split(',')
        .map(str::trim)
        .filter(|entry| !entry.is_empty())
        .map(parse_network)
        .collect::<eyre::Result<_>>()?;
    let trust = ProxyTrust { networks, header };
    if let Some(warning) = trust.startup_warning() {
        tracing::warn!("{warning}");
    }
    Ok(trust)
}

/// Reads one trusted-proxy entry: `address/prefix`, or a bare address as the
/// network holding only that host.
fn parse_network(entry: &str) -> eyre::Result<Network> {
    let invalid = |reason: &dyn std::fmt::Display| {
        eyre!("CRISP_TRUSTED_PROXIES contains an invalid entry {entry:?}: {reason}")
    };
    if entry.contains('/') {
        return entry.parse().map_err(|reason| invalid(&reason));
    }
    let address: IpAddr = entry.parse().map_err(|reason| invalid(&reason))?;
    let prefix = if address.is_ipv4() { 32 } else { 128 };
    Network::new(address, prefix).map_err(|reason| invalid(&reason))
}

#[cfg(test)]
mod tests;
