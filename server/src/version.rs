//! Liveness and readiness probes, API/format version negotiation, and
//! platform-key publication (plan Stage 15).
//!
//! Clients and servers can drift: a client may ship an older or newer build
//! of `crisp-core` than the server. To make drift visible and recoverable:
//!
//! - the URL carries the API version (`/api/v1`);
//! - every response carries `crisp-api-version` and `crisp-format-version`
//!   headers (added by the [`VersionStamp`] interceptor, and therefore
//!   declared on every operation in the OpenAPI document);
//! - `GET /api/v1/server-info` advertises the exact supported ranges and the
//!   platform keys, so a client can detect a mismatch before it publishes.

use std::convert::Infallible;

use kynos::http;
use kynos::middleware::{Continued, Interceptor, Next};
use kynos::prelude::*;
use serde::{Deserialize, Serialize};

use crate::config::ReadAccess;
use crate::error::ServiceUnavailable;
use crate::platform::PlatformKey;
use crate::state::{Platform, Settings, Store};

/// The single API version this build serves.
pub const API_VERSION: &str = "v1";

// The format version is advertised as a static header; keep that string and
// `crisp_core`'s constant from drifting apart.
const _: () = assert!(crisp_core::FORMAT_VERSION == 0x01_0000);
/// The `crisp-format-version` header value (decimal of
/// `crisp_core::FORMAT_VERSION`).
pub const FORMAT_VERSION_HEADER: &str = "65536";

/// The version of the `crisp-core` crate this server links.
///
/// `crisp-core` exports no native version constant (its `core_version()` is
/// WASM-only), so this reads the workspace package version, which `core` and
/// `server` share through `version.workspace = true` and therefore always
/// equals core's.
#[must_use]
pub fn core_version() -> &'static str {
    env!("CARGO_PKG_VERSION")
}

/// The version headers stamped onto every response.
#[derive(Debug, Clone, HeaderParams)]
pub struct VersionHeaders {
    /// The API version that served the response.
    #[header(rename = "crisp-api-version")]
    pub api_version: String,
    /// The bundle format version this server implements.
    #[header(rename = "crisp-format-version")]
    pub format_version: String,
}

/// Interceptor stamping [`VersionHeaders`] onto every response.
#[derive(Debug, Clone, Copy, Default)]
pub struct VersionStamp;

impl<C: Sync + 'static> Interceptor<C> for VersionStamp {
    type Reads = ();
    type Adds = VersionHeaders;
    type Short = Infallible;

    async fn intercept(
        &self,
        request: http::Request,
        (): (),
        _context: &C,
        next: Next<'_, C>,
    ) -> Result<Continued<VersionHeaders>, Infallible> {
        Ok(next.run(request).await.with_headers(VersionHeaders {
            api_version: API_VERSION.to_owned(),
            format_version: FORMAT_VERSION_HEADER.to_owned(),
        }))
    }
}

/// The liveness state reported by `GET /health`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Schema, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum HealthStatus {
    /// The process is serving requests.
    Ok,
}

/// The body of `GET /api/v1/health`.
#[derive(Debug, Clone, PartialEq, Eq, Schema, Serialize, Deserialize)]
pub struct Health {
    /// Always `ok` when the server answers at all.
    pub status: HealthStatus,
}

/// A supported-version window.
#[derive(Debug, Clone, PartialEq, Eq, Schema, Serialize, Deserialize)]
pub struct FormatVersionRange {
    /// The format version this build implements.
    pub current: u64,
    /// The lowest bundle `min_v` this build can open.
    pub min_supported: u64,
    /// The highest bundle format version this build accepts.
    pub max_supported: u64,
}

/// A published platform key, with its validity window.
#[derive(Debug, Clone, PartialEq, Eq, Schema, Serialize, Deserialize)]
pub struct PlatformKeyInfo {
    /// The platform's `usr…` identifier.
    pub usr_id: String,
    /// The Ed25519 public key, hex-encoded.
    pub ed25519: String,
    /// The ML-DSA-65 public key, hex-encoded.
    pub ml_dsa_65: String,
    /// The start of the key's validity window, or `null` if open-ended.
    pub valid_from: Option<i64>,
    /// The end of the key's validity window, or `null` while the key is
    /// current. A retired key carries the last instant it may have signed.
    pub valid_until: Option<i64>,
}

/// A signature over the published platform key set (spec §8.5).
#[derive(Debug, Clone, PartialEq, Eq, Schema, Serialize, Deserialize)]
pub struct KeySetSignatureInfo {
    /// The `usr…` id of the key that signed.
    pub usr_id: String,
    /// The Composite ML-DSA signature over
    /// `canonical_cbor(["crisp/platform-key-set/1", .cbor platform-key-set])`,
    /// hex-encoded.
    pub sig: String,
}

/// The body of `GET /api/v1/server-info`.
#[derive(Debug, Clone, PartialEq, Eq, Schema, Serialize, Deserialize)]
pub struct ServerInfo {
    /// Every API version this server serves.
    pub api_versions: Vec<String>,
    /// The format-version window this server supports.
    pub format_version: FormatVersionRange,
    /// The platform keys clients use to verify endorsements offline: the
    /// current key first, then every retired key the server still holds.
    pub platform_keys: Vec<PlatformKeyInfo>,
    /// Signatures over `platform_keys`, one by each key in it, letting a
    /// client that pinned an earlier set accept this one (spec §8.5).
    /// Optional on the wire: a server older than this field omits it, and
    /// a client reads its absence as no signatures.
    #[serde(default)]
    pub key_set_signatures: Vec<KeySetSignatureInfo>,
    /// The `crisp-core` build version this server links.
    pub core_version: String,
    /// The version of the ingredient index this server embeds (the SHA-256
    /// hex in `spec/ingredients/VERSION`), so a client can tell whether its
    /// own index matches the one search expands slugs with. `null` when the
    /// embedded index failed to load. Optional on the wire: a server older
    /// than this field omits it.
    #[serde(default)]
    pub ingredient_index_version: Option<String>,
    /// Where to report abuse or send a takedown notice (an e-mail or web
    /// address), or `null` when the operator configured none.
    pub abuse_contact: Option<String>,
    /// The operator's terms of service, or `null` when none are configured.
    pub terms_url: Option<String>,
    /// Whether registering and signing in also need a login at the server's
    /// OpenID Connect provider, started at `POST /auth/oidc/start`. Optional
    /// on the wire: a server older than this field omits it and needs none.
    #[serde(default)]
    pub oidc_sign_in: bool,
    /// Whether browsing, searching, and downloading need a session
    /// (`CRISP_READ_ACCESS=accounts`). Optional on the wire: a server older
    /// than this field omits it and serves anyone.
    #[serde(default)]
    pub reads_need_account: bool,
}

/// The embedded ingredient index's version, or `None` when it failed to load
/// (`crisp_core` logs why on first use).
#[must_use]
pub fn ingredient_index_version() -> Option<String> {
    crisp_core::ingredients::index()
        .ok()
        .map(|index| index.version().to_owned())
}

/// Converts a timestamp to its published form: `null` for the epoch (an
/// open-ended start), the seconds otherwise.
fn instant(at: crisp_core::model::primitives::Timestamp) -> Option<i64> {
    (at.0 != 0).then(|| i64::try_from(at.0).unwrap_or(i64::MAX))
}

/// Builds the [`PlatformKeyInfo`] list for the running server, current key
/// first.
#[must_use]
pub fn platform_key_info(platform: &PlatformKey) -> Vec<PlatformKeyInfo> {
    platform
        .published()
        .iter()
        .map(|published| PlatformKeyInfo {
            usr_id: published.usr_id.clone(),
            ed25519: hex::encode(&published.key.keyset.ed25519),
            ml_dsa_65: hex::encode(&published.key.keyset.ml_dsa_65),
            valid_from: instant(published.key.valid_from),
            valid_until: published.key.valid_until.and_then(instant),
        })
        .collect()
}

/// Builds the [`KeySetSignatureInfo`] list for the running server.
#[must_use]
pub fn key_set_signature_info(platform: &PlatformKey) -> Vec<KeySetSignatureInfo> {
    platform
        .key_set_signatures()
        .iter()
        .map(|signature| KeySetSignatureInfo {
            usr_id: signature.usr_id.clone(),
            sig: hex::encode(&signature.sig),
        })
        .collect()
}

/// The readiness state reported by `GET /ready`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Schema, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ReadinessStatus {
    /// The process is serving and its database answers.
    Ready,
}

/// The body of a successful `GET /api/v1/ready`.
#[derive(Debug, Clone, PartialEq, Eq, Schema, Serialize, Deserialize)]
pub struct Readiness {
    /// Always `ready`; an unready server answers 503 instead.
    pub status: ReadinessStatus,
}

/// The liveness probe: answers whenever the process is serving, without
/// touching the database, so a database outage never gets a healthy process
/// restarted. Use `GET /ready` to decide whether to route traffic to it.
#[kynos::get("/health")]
#[kynos::public]
pub async fn health() -> Json<Health> {
    Json(Health {
        status: HealthStatus::Ok,
    })
}

/// The readiness probe: 200 only while the database answers a ping, 503
/// otherwise. The ping waits at most the pool's acquire timeout
/// (`CRISP_DB_ACQUIRE_TIMEOUT_SECS`) for a connection.
#[kynos::get("/ready")]
#[kynos::public]
#[tracing::instrument(level = "debug", skip_all)]
pub async fn ready(Inject(storage): Inject<Store>) -> Result<Json<Readiness>, ServiceUnavailable> {
    storage
        .ping()
        .await
        .map_err(|error| ServiceUnavailable::logged("readiness probe", &error))?;
    Ok(Json(Readiness {
        status: ReadinessStatus::Ready,
    }))
}

/// Advertises supported API and format versions, the embedded ingredient
/// index's version, the platform keys, and the
/// operator's abuse contact and terms (`CRISP_ABUSE_CONTACT`,
/// `CRISP_TERMS_URL`), and whether signing in needs its OpenID Connect
/// provider and reading needs an account.
#[kynos::get("/server-info")]
#[kynos::public]
pub async fn server_info(
    Inject(platform): Inject<Platform>,
    Inject(settings): Inject<Settings>,
) -> Json<ServerInfo> {
    Json(ServerInfo {
        api_versions: vec![API_VERSION.to_owned()],
        format_version: FormatVersionRange {
            current: crisp_core::FORMAT_VERSION,
            min_supported: crisp_core::MIN_READER_VERSION,
            max_supported: crisp_core::FORMAT_VERSION,
        },
        platform_keys: platform_key_info(&platform),
        key_set_signatures: key_set_signature_info(&platform),
        core_version: core_version().to_owned(),
        ingredient_index_version: ingredient_index_version(),
        abuse_contact: settings.moderation.abuse_contact.clone(),
        terms_url: settings.moderation.terms_url.clone(),
        oidc_sign_in: settings.oidc.is_some(),
        reads_need_account: settings.read_access == ReadAccess::Accounts,
    })
}

/// Lists just the platform keys, for offline endorsement verification.
#[kynos::get("/platform-keys")]
#[kynos::public]
pub async fn platform_keys(Inject(platform): Inject<Platform>) -> Json<Vec<PlatformKeyInfo>> {
    Json(platform_key_info(&platform))
}
