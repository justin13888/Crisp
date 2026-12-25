//! Agent devices: an agent such as `crisp-mcp` has no browser to log in at
//! the provider with, so its owner approves the machine it runs on once.
//!
//! 1. The device signs in with the account's key and a key of its own at
//!    [`login::device_login`]. Until it is approved it is told a short code
//!    instead of being given a session.
//! 2. The owner, signed in through the provider, types the code into the web
//!    app. [`review_device`] says which device it belongs to, and
//!    [`approve_device`] approves that one.
//! 3. The device's next sign-in opens a session. [`devices`] lists the
//!    approved devices and [`remove_device`] ends one at once.
//!
//! Only a session opened through the provider may do steps 2 and 3: a device
//! can neither approve another one nor remove it.

use kynos::prelude::*;
use rand::Rng;
use serde::{Deserialize, Serialize};

use super::oidc::options;
use super::{AuthAccount, SessionToken};
use crate::config::OidcOptions;
use crate::error::{BadRequest, NotFound, OidcRequired};
use crate::limits::{Operation, Throttle};
use crate::operation_error;
use crate::state::{Settings, Store};
use crate::storage::Device;
use crate::util::now_epoch;

pub mod login;

/// The characters of a code: no vowels, so it spells nothing, and none that
/// is easily taken for another (RFC 8628 §6.1).
const CODE_ALPHABET: &[u8; 20] = b"BCDFGHJKLMNPQRSTVWXZ";
/// The characters in a code: 34 bits, for a code that lives minutes and is
/// guessable only by its own account.
const CODE_LEN: usize = 8;

/// A device waiting for approval, as its owner is asked about it.
#[derive(Debug, Clone, PartialEq, Eq, Schema, Serialize, Deserialize)]
pub struct WaitingDevice {
    /// The hex fingerprint of the device's key.
    pub id: String,
    /// What the device calls itself. It is the device's own claim.
    pub name: String,
    /// When the code stops working (epoch seconds).
    pub expires_at: i64,
}

/// An approved device.
#[derive(Debug, Clone, PartialEq, Eq, Schema, Serialize, Deserialize)]
pub struct DeviceInfo {
    /// The hex fingerprint of the device's key.
    pub id: String,
    /// What the device called itself when it was approved.
    pub name: String,
    /// When it was approved (epoch seconds).
    pub approved_at: i64,
    /// When it last signed in (epoch seconds), or `null` if it has not yet.
    /// A device in use signs in once per session, hourly by default.
    pub last_used_at: Option<i64>,
}

impl From<Device> for DeviceInfo {
    fn from(device: Device) -> Self {
        Self {
            id: device.id,
            name: device.name,
            approved_at: device.approved_at,
            last_used_at: device.last_used_at,
        }
    }
}

/// The `GET /api/v1/auth/devices` response body.
#[derive(Debug, Schema, Serialize, Deserialize)]
pub struct DeviceList {
    /// The caller's approved devices, most recently approved first.
    pub devices: Vec<DeviceInfo>,
}

/// The `POST /api/v1/auth/devices/review` request body.
#[derive(Debug, Schema, Serialize, Deserialize)]
pub struct ReviewDeviceRequest {
    /// The code the device shows. Case, spaces, and dashes do not matter.
    pub code: String,
}

/// The `POST /api/v1/auth/devices/approve` request body.
#[derive(Debug, Schema, Serialize, Deserialize)]
pub struct ApproveDeviceRequest {
    /// The code the device shows. Case, spaces, and dashes do not matter.
    pub code: String,
    /// The `id` the review of that code named, so that what is approved is
    /// what the owner was shown.
    pub id: String,
}

/// What `DELETE /auth/devices/{id}` captures.
#[derive(Debug, Schema, PathParams)]
pub struct DevicePath {
    /// The device's `id`.
    pub id: String,
}

operation_error! {
    /// What `GET /auth/devices` can fail with.
    pub enum DevicesError { BadRequest, OidcRequired }
}

operation_error! {
    /// What `POST /auth/devices/review` and `/approve` can fail with.
    pub enum ApproveDeviceError { BadRequest, OidcRequired, NotFound, TooManyRequests } throttled
}

operation_error! {
    /// What `DELETE /auth/devices/{id}` can fail with.
    pub enum RemoveDeviceError { BadRequest, OidcRequired, NotFound }
}

/// A fresh code, as it is stored.
fn new_code() -> String {
    let mut rng = rand::rng();
    let mut code = String::with_capacity(CODE_LEN);
    while code.len() < CODE_LEN {
        let mut byte = [0u8; 1];
        rng.fill_bytes(&mut byte);
        // 240 is the largest multiple of 20 a byte holds, so none is likelier.
        if byte[0] < 240 {
            code.push(char::from(CODE_ALPHABET[usize::from(byte[0] % 20)]));
        }
    }
    code
}

/// `code` as it is shown: `BCDF-GHJK`.
fn shown(code: &str) -> String {
    let (first, second) = code.split_at_checked(CODE_LEN / 2).unwrap_or((code, ""));
    format!("{first}-{second}")
}

/// What a person typed, as the code is stored.
fn typed(code: &str) -> String {
    code.chars()
        .filter(char::is_ascii_alphanumeric)
        .map(|c| c.to_ascii_uppercase())
        .collect()
}

/// Checks that the owner opened the caller's session through the provider.
fn owner_session<'a, E>(settings: &'a Settings, caller: &AuthAccount) -> Result<&'a OidcOptions, E>
where
    E: From<BadRequest> + From<OidcRequired>,
{
    let options = options(settings)?;
    if let Some(device) = &caller.device {
        tracing::warn!(usr_id = %caller.account.usr_id, %device, "refused: a device session");
        let detail = "managing devices needs a session signed in through the provider";
        return Err(OidcRequired::new(detail).into());
    }
    Ok(options)
}

/// The refusal of a code that stands for no waiting device.
fn unknown_code() -> NotFound {
    NotFound::new("no device is waiting with that code, or the code has expired")
}

/// Lists the devices the caller approved, most recently approved first.
#[kynos::get("/auth/devices")]
#[tracing::instrument(level = "debug", skip_all)]
pub async fn devices(
    auth: Auth<SessionToken>,
    Inject(storage): Inject<Store>,
    Inject(settings): Inject<Settings>,
) -> Result<Json<DeviceList>, DevicesError> {
    let caller = auth.into_inner();
    owner_session::<DevicesError>(&settings, &caller)?;
    let devices = storage.devices(&caller.account.usr_id).await?;
    tracing::debug!(usr_id = %caller.account.usr_id, count = devices.len(), "listed devices");
    Ok(Json(DeviceList {
        devices: devices.into_iter().map(DeviceInfo::from).collect(),
    }))
}

/// Says which device a code belongs to, so its owner can compare the name
/// and key fingerprint before approving it. A code is known only to the
/// account it was issued for.
///
/// Throttled per account, together with approving.
#[kynos::post("/auth/devices/review")]
#[tracing::instrument(level = "info", skip_all)]
pub async fn review_device(
    auth: Auth<SessionToken>,
    Inject(storage): Inject<Store>,
    Inject(settings): Inject<Settings>,
    Inject(throttle): Inject<Throttle>,
    Json(request): Json<ReviewDeviceRequest>,
) -> Result<Json<WaitingDevice>, ApproveDeviceError> {
    let caller = auth.into_inner();
    let usr_id = &caller.account.usr_id;
    owner_session::<ApproveDeviceError>(&settings, &caller)?;
    throttle.check(Operation::DeviceApprove, usr_id).await?;
    let Some(waiting) = (storage.device_request(usr_id, &typed(&request.code))).await? else {
        tracing::info!(%usr_id, "no device waits with that code");
        return Err(unknown_code().into());
    };
    tracing::info!(%usr_id, device = %waiting.id, "device shown for approval");
    Ok(Json(WaitingDevice {
        id: waiting.id,
        name: waiting.name,
        expires_at: waiting.expires_at,
    }))
}

/// Approves the device a code belongs to, which spends the code. Refused 404
/// when the code no longer stands for the device named.
///
/// Throttled per account, together with reviewing.
#[kynos::post("/auth/devices/approve")]
#[tracing::instrument(level = "info", skip_all)]
pub async fn approve_device(
    auth: Auth<SessionToken>,
    Inject(storage): Inject<Store>,
    Inject(settings): Inject<Settings>,
    Inject(throttle): Inject<Throttle>,
    Json(request): Json<ApproveDeviceRequest>,
) -> Result<Json<DeviceInfo>, ApproveDeviceError> {
    let caller = auth.into_inner();
    let usr_id = &caller.account.usr_id;
    owner_session::<ApproveDeviceError>(&settings, &caller)?;
    throttle.check(Operation::DeviceApprove, usr_id).await?;
    let code = typed(&request.code);
    let approved = storage.approve_device(usr_id, &code, &request.id, now_epoch());
    let Some(device) = approved.await? else {
        tracing::info!(%usr_id, device = %request.id, "approval refused: no such request");
        return Err(unknown_code().into());
    };
    tracing::info!(%usr_id, device = %device.id, name = %device.name, "device approved");
    Ok(Json(device.into()))
}

/// Removes an approved device and ends its sessions at once. It may ask to
/// be approved again.
#[kynos::delete("/auth/devices/{id}")]
#[tracing::instrument(level = "info", skip_all)]
pub async fn remove_device(
    auth: Auth<SessionToken>,
    Inject(storage): Inject<Store>,
    Inject(settings): Inject<Settings>,
    Path(path): Path<DevicePath>,
) -> Result<NoContent, RemoveDeviceError> {
    let caller = auth.into_inner();
    let usr_id = &caller.account.usr_id;
    owner_session::<RemoveDeviceError>(&settings, &caller)?;
    let Some(ended) = storage.remove_device(usr_id, &path.id).await? else {
        return Err(NotFound::new("no approved device with that id").into());
    };
    tracing::info!(%usr_id, device = %path.id, ended, "device removed");
    Ok(NoContent)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_code_survives_being_shown_and_typed() {
        let code = new_code();
        assert_eq!(code.len(), CODE_LEN);
        assert!(code.bytes().all(|b| CODE_ALPHABET.contains(&b)), "{code}");
        assert_ne!(code, new_code());
        assert_eq!(shown("BCDFGHJK"), "BCDF-GHJK");
        assert_eq!(typed(&shown(&code)), code);
        assert_eq!(typed(" bcdf ghjk\n"), "BCDFGHJK");
    }
}
