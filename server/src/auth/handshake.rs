//! The key half of registering and signing in, shared by the key-only routes
//! and the ones behind an OpenID Connect provider: a self-signed profile
//! proves the key it registers, and a signed challenge proves the account's.

use crisp_core::identity::derive_user_id;
use crisp_core::model::meta::PublicKeySet;
use crisp_core::model::profile::AccountProfile;
use crisp_core::profile::verify_profile;
use crisp_core::sign::{login_message, verify_composite};
use sea_orm::ActiveValue::Set;

use super::{LoginError, LoginRequest, RegisterError};
use crate::db::account;
use crate::error::{AccountSuspended, BadRequest, Conflict, Unauthorized};
use crate::state::{CpuPool, Platform, Store};
use crate::util::now_epoch;

/// Decodes a hex string into bytes, mapping failure to a 400.
pub(super) fn from_hex(label: &str, value: &str) -> Result<Vec<u8>, BadRequest> {
    hex::decode(value.trim()).map_err(|_| BadRequest::new(format!("{label} is not valid hex")))
}

/// Verifies a client's answer to a login challenge: a composite signature
/// over `crisp_core::sign::login_message(audience, nonce)`, where `audience`
/// is this server's platform `usr…` id (spec §8.7).
///
/// # Errors
///
/// Returns an error if the signature does not verify under `keyset`.
pub fn verify_login_signature(
    keyset: &PublicKeySet,
    audience: &str,
    nonce: &[u8],
    signature: &[u8],
) -> crisp_core::Result<()> {
    verify_composite(keyset, &login_message(audience, nonce)?, signature)
}

/// Rebuilds a [`PublicKeySet`] from a stored account row.
#[must_use]
pub fn account_keyset(account: &account::Model) -> PublicKeySet {
    PublicKeySet {
        ed25519: account.ed25519_pk.clone(),
        ml_dsa_65: account.ml_dsa_65_pk.clone(),
    }
}

/// An account ready to be stored: its profile is verified and, when it was
/// checked, its key and username were free.
pub(super) struct NewAccount {
    /// The `usr…` id derived from the key.
    pub usr_id: String,
    /// The username.
    pub username: String,
    /// The row to insert.
    pub row: account::ActiveModel,
}

/// Verifies a hex-encoded `signed-profile` and checks that it may register.
/// The unique constraints stay the real arbiter of a race.
///
/// # Errors
///
/// [`BadRequest`] for a profile that does not verify, [`AccountSuspended`]
/// for a suspended key, and [`Conflict`] for a taken key or username.
pub(super) async fn verified_account(
    storage: &Store,
    cpu: &CpuPool,
    profile: &str,
) -> Result<NewAccount, RegisterError> {
    let signed_profile = from_hex("profile", profile)?;
    let (signed_profile, verified) = cpu
        .run("register", move || {
            let verified = verify_profile(&signed_profile);
            (signed_profile, verified)
        })
        .await?;
    let AccountProfile {
        keyset,
        username,
        display_name,
        ..
    } = verified.map_err(|e| {
        tracing::info!(error = %e, "register rejected: invalid profile");
        BadRequest::new(format!("invalid account profile: {e}"))
    })?;
    let usr_id = derive_user_id(&keyset).map_err(BadRequest::from)?.0;

    if storage.suspension(&usr_id).await?.is_some() {
        tracing::info!(%usr_id, "register rejected: key is suspended");
        return Err(AccountSuspended::new().into());
    }
    // The key is checked first: a duplicate key means the caller re-derived an
    // identity that already exists (a returning user), which the client uses
    // to fall through to sign-in — so it must win over a username clash.
    if storage.account_by_usr_id(&usr_id).await?.is_some() {
        tracing::info!(%usr_id, "register rejected: key already registered");
        return Err(Conflict::new("this key is already registered").into());
    }
    if storage.account_by_username(&username).await?.is_some() {
        tracing::info!(%username, "register rejected: username taken");
        return Err(Conflict::new("username is already taken").into());
    }

    let row = account::ActiveModel {
        usr_id: Set(usr_id.clone()),
        username: Set(username.clone()),
        display_name: Set(display_name),
        ed25519_pk: Set(keyset.ed25519),
        ml_dsa_65_pk: Set(keyset.ml_dsa_65),
        signed_profile: Set(signed_profile),
        created_at: Set(now_epoch()),
    };
    Ok(NewAccount {
        usr_id,
        username,
        row,
    })
}

/// Consumes the challenge `request` answers and returns the account whose key
/// signed it.
///
/// # Errors
///
/// [`BadRequest`] for a signature that is not hex, and otherwise as
/// [`answered_challenge`].
pub(super) async fn key_login(
    storage: &Store,
    platform: &Platform,
    cpu: &CpuPool,
    request: &LoginRequest,
) -> Result<account::Model, LoginError> {
    let signature = from_hex("signature", &request.signature)?;
    answered_challenge(
        storage,
        platform,
        cpu,
        &request.nonce,
        move |keyset, audience, nonce| verify_login_signature(keyset, audience, nonce, &signature),
    )
    .await
}

/// Consumes the challenge `nonce` names and returns the account it was issued
/// to, if `verify` accepts the answer. It is given the account's key, the
/// audience the answer must be bound to, and the nonce's bytes.
///
/// # Errors
///
/// [`Unauthorized`] for an unknown, used, expired, or wrongly answered
/// challenge, and [`AccountSuspended`] once the signature proved the key.
pub(super) async fn answered_challenge(
    storage: &Store,
    platform: &Platform,
    cpu: &CpuPool,
    nonce: &str,
    verify: impl FnOnce(&PublicKeySet, &str, &[u8]) -> crisp_core::Result<()> + Send + 'static,
) -> Result<account::Model, LoginError> {
    let refused = || Unauthorized::new("the challenge is unknown, expired, or was not answered");

    let Some(challenge) = storage.take_challenge(nonce).await? else {
        tracing::info!("login rejected: unknown or already-used nonce");
        return Err(refused().into());
    };
    if challenge.expires_at <= now_epoch() {
        tracing::info!(usr_id = %challenge.usr_id, "login rejected: challenge expired");
        return Err(refused().into());
    }
    let Some(account) = storage.account_by_usr_id(&challenge.usr_id).await? else {
        tracing::warn!(usr_id = %challenge.usr_id, "login rejected: challenge for missing account");
        return Err(refused().into());
    };

    let audience = platform.user_id().to_owned();
    let keyset = account_keyset(&account);
    let nonce = from_hex("nonce", nonce)?;
    let verified = cpu
        .run("login", move || verify(&keyset, &audience, &nonce))
        .await?;
    if let Err(error) = verified {
        tracing::info!(usr_id = %account.usr_id, %error, "login rejected: bad signature");
        return Err(refused().into());
    }
    // Only after the signature verifies, so a suspension is disclosed to the
    // key's holder alone.
    if storage.suspension(&account.usr_id).await?.is_some() {
        tracing::info!(usr_id = %account.usr_id, "login rejected: account suspended");
        return Err(AccountSuspended::new().into());
    }
    Ok(account)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn login_signature_round_trips_and_is_bound_to_its_audience() {
        let key = crisp_core::sign::SecretKeySet::from_seed(&[9u8; 32]);
        let message = login_message("usr1server", &[0xab, 0xcd]).unwrap();
        let signature = key.sign(&message).unwrap();
        let keyset = key.public_keyset();
        assert!(verify_login_signature(&keyset, "usr1server", &[0xab, 0xcd], &signature).is_ok());
        assert!(verify_login_signature(&keyset, "usr1other", &[0xab, 0xcd], &signature).is_err());
        assert!(verify_login_signature(&keyset, "usr1server", &[0xab, 0xce], &signature).is_err());
    }

    #[test]
    fn from_hex_rejects_garbage() {
        assert!(from_hex("x", "zz").is_err());
        assert_eq!(from_hex("x", " 0a ").unwrap(), vec![10]);
    }
}
