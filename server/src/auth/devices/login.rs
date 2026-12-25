//! Signing an agent device in: the account's key and the device's own key
//! both answer one challenge, and the device must be approved.

use crisp_core::identity::key_fingerprint;
use crisp_core::model::meta::PublicKeySet;
use crisp_core::sign::{device_login_message, verify_composite};
use kynos::http::forwarded::Forwarded;
use kynos::prelude::*;
use sea_orm::ActiveValue::Set;
use serde::{Deserialize, Serialize};

use super::{new_code, shown};
use crate::auth::handshake::{answered_challenge, from_hex};
use crate::auth::oidc::options;
use crate::auth::{LoginError, LoginResponse};
use crate::db::session;
use crate::error::{BadRequest, OidcRequired};
use crate::limits::{Operation, Throttle, client_key};
use crate::state::{CpuPool, Platform, Settings, Store};
use crate::storage::{DeviceRequest, DeviceSession};
use crate::util::{now_epoch, random_token};

/// How long an approval code lives, in seconds: time to open the web app and
/// sign in through the provider.
pub const CODE_TTL_SECS: i64 = 15 * 60;
/// The longest device name accepted, in characters.
const MAX_NAME_CHARS: usize = 64;

/// A device's public key set.
#[derive(Debug, Clone, Schema, Serialize, Deserialize)]
pub struct DeviceKey {
    /// The Ed25519 public key, hex-encoded.
    pub ed25519: String,
    /// The ML-DSA-65 public key, hex-encoded.
    pub ml_dsa_65: String,
}

/// The `POST /api/v1/auth/devices/login` request body.
#[derive(Debug, Schema, Serialize, Deserialize)]
pub struct DeviceLoginRequest {
    /// The nonce from the matching challenge.
    pub nonce: String,
    /// The device's public key.
    pub device_key: DeviceKey,
    /// What the device calls itself, shown to its owner: 1 to 64 printable
    /// characters.
    pub device_name: String,
    /// The account key's signature over the device login message (spec
    /// §8.7), hex-encoded.
    pub signature: String,
    /// The device key's signature over the same message, hex-encoded.
    pub device_signature: String,
}

/// What a device waits for: its owner typing `code` into the web app.
#[derive(Debug, Clone, PartialEq, Eq, Schema, Serialize, Deserialize)]
pub struct ApprovalNeeded {
    /// The code to show, e.g. `BCDF-GHJK`.
    pub code: String,
    /// When the code stops working (epoch seconds).
    pub expires_at: i64,
}

/// The `POST /api/v1/auth/devices/login` response body: exactly one of its
/// members is set.
#[derive(Debug, Schema, Serialize, Deserialize)]
pub struct DeviceLoginResponse {
    /// The session, once the device is approved.
    pub session: Option<LoginResponse>,
    /// What the device waits for, until it is.
    pub approval: Option<ApprovalNeeded>,
}

/// `name` without surrounding whitespace, if a person can read it for what
/// it is: no control characters, and none that hides or reorders others.
fn checked_name(name: &str) -> Result<String, BadRequest> {
    let name = name.trim();
    let misleading = |c: char| {
        c.is_control()
            || matches!(c, '\u{ad}' | '\u{61c}' | '\u{180e}' | '\u{feff}')
            || matches!(c, '\u{200b}'..='\u{200f}' | '\u{2028}'..='\u{202e}')
            || matches!(c, '\u{2060}'..='\u{206f}')
    };
    if name.is_empty() || name.chars().count() > MAX_NAME_CHARS || name.chars().any(misleading) {
        let detail = format!("device_name must be 1 to {MAX_NAME_CHARS} printable characters");
        return Err(BadRequest::new(detail));
    }
    Ok(name.to_owned())
}

/// Signs an agent device in with the account's key and its own: answers a
/// session once the account's owner approved the device, and until then the
/// code to approve it with. The same code is answered until it expires.
///
/// Only a server that signs in through an OpenID Connect provider has
/// devices; any other answers 400, and its `POST /auth/login` takes the key
/// alone. Refused 403 `oidc_required` when the approval lapsed because the
/// owner has not signed in through the provider for too long; it counts
/// again once they do.
///
/// Throttled per client address with the other sign-ins, and per account for
/// each new code (see [`crate::limits`]).
#[kynos::post("/auth/devices/login")]
#[kynos::public]
#[tracing::instrument(level = "info", skip_all)]
pub async fn device_login(
    Inject(storage): Inject<Store>,
    Inject(settings): Inject<Settings>,
    Inject(platform): Inject<Platform>,
    Inject(throttle): Inject<Throttle>,
    Inject(cpu): Inject<CpuPool>,
    origin: Forwarded,
    Json(request): Json<DeviceLoginRequest>,
) -> Result<Json<DeviceLoginResponse>, LoginError> {
    throttle
        .check(Operation::Login, &client_key(&origin))
        .await?;
    let oidc = options(&settings)?;
    let name = checked_name(&request.device_name)?;
    let key = PublicKeySet {
        ed25519: from_hex("device_key.ed25519", &request.device_key.ed25519)?,
        ml_dsa_65: from_hex("device_key.ml_dsa_65", &request.device_key.ml_dsa_65)?,
    };
    let fingerprint = key_fingerprint(&key).map_err(BadRequest::from)?;
    let signature = from_hex("signature", &request.signature)?;
    let device_signature = from_hex("device_signature", &request.device_signature)?;

    let answered = answered_challenge(
        &storage,
        &platform,
        &cpu,
        &request.nonce,
        move |identity, audience, nonce| {
            let message = device_login_message(audience, nonce, &fingerprint)?;
            // Two keys, not one key twice: the identity proves the account,
            // and only a separate key can stand for the machine.
            if *identity == key {
                let detail = "the device key is the identity key";
                return Err(crisp_core::CrispError::input(detail));
            }
            verify_composite(identity, &message, &signature)?;
            verify_composite(&key, &message, &device_signature)
        },
    );
    let usr_id = answered.await?.usr_id;
    let id = hex::encode(fingerprint);

    let token = random_token();
    let now = now_epoch();
    let expires_at = now + oidc.device_session_ttl_secs;
    let row = session::ActiveModel {
        token: Set(token.clone()),
        usr_id: Set(usr_id.clone()),
        created_at: Set(now),
        expires_at: Set(expires_at),
    };
    match storage
        .create_device_session(row, &id, oidc.device_validity(now))
        .await?
    {
        DeviceSession::Created => {
            tracing::info!(%usr_id, device = %id, expires_at, "device login succeeded");
            Ok(Json(DeviceLoginResponse {
                session: Some(LoginResponse {
                    usr_id,
                    token,
                    expires_at,
                }),
                approval: None,
            }))
        }
        DeviceSession::Lapsed => {
            tracing::info!(%usr_id, device = %id, "device login refused: approval lapsed");
            let detail = "this device's approval lapsed: its owner has not signed in through \
                          the provider for too long; sign in to the web app to renew it";
            Err(OidcRequired::new(detail).into())
        }
        DeviceSession::Unknown => {
            let waiting = match storage.waiting_device(&usr_id, &id).await? {
                Some(waiting) => waiting,
                None => {
                    throttle.check(Operation::DeviceCode, &usr_id).await?;
                    let request = DeviceRequest {
                        usr_id: usr_id.clone(),
                        id: id.clone(),
                        name,
                        code: new_code(),
                        expires_at: now + CODE_TTL_SECS,
                    };
                    storage.request_device(request).await?
                }
            };
            tracing::info!(%usr_id, device = %id, "device waits for approval");
            Ok(Json(DeviceLoginResponse {
                session: None,
                approval: Some(ApprovalNeeded {
                    code: shown(&waiting.code),
                    expires_at: waiting.expires_at,
                }),
            }))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_device_name_is_short_and_shows_what_it_is() {
        assert_eq!(checked_name("  Ada's laptop ").unwrap(), "Ada's laptop");
        assert!(checked_name(&"é".repeat(MAX_NAME_CHARS)).is_ok());
        for bad in [
            "",
            "  ",
            &"x".repeat(MAX_NAME_CHARS + 1),
            "two\nlines",
            "lap\u{202e}pot",
            "zero\u{200b}width",
            "\u{2066}isolated",
            "soft\u{ad}hyphen",
        ] {
            assert!(checked_name(bad).is_err(), "{bad:?}");
        }
    }
}
