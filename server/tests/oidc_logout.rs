//! What the provider does after a sign-in, against an in-memory one: it
//! rotates its keys, goes away, and logs users out at every stage.

mod common;
#[path = "oidc/support.rs"]
mod support;

use std::time::Duration;

use common::{assert_code, now};
use crisp_server::error::code;
use kynos::http::StatusCode;
use serde_json::{Value, json};
use support::provider::{Key, MockProvider};
use support::{RETURN_TO, World, key, unchanged};

// ---------------------------------------------------------------------------
// Key rotation and outages
// ---------------------------------------------------------------------------

#[tokio::test(start_paused = true)]
async fn a_rotated_signing_key_is_picked_up_without_a_restart() {
    let world = World::new();
    let token = world.sign_up(&key(1), "ada", "ada", Some("s1")).await;
    assert_eq!(world.provider.count("/keys"), 1, "one read, then cached");
    world.provider.use_keys(&[Key::Ed25519(2)]);
    // Within the cooldown an unknown key is refused without asking again.
    let fragment = world.log_in_with("ada", None, &unchanged).await;
    assert_eq!(fragment, "oidc_error=failed");
    assert_eq!(world.provider.count("/keys"), 1);

    tokio::time::advance(Duration::from_secs(31)).await;
    world.code("ada", None).await;
    assert_eq!(world.provider.count("/keys"), 2);
    // A logout token triggers the same.
    world.provider.use_keys(&[Key::Ed25519(3)]);
    tokio::time::advance(Duration::from_secs(31)).await;
    world.log_out(None, Some("s1")).await;
    assert!(!world.is_live(&token).await);
    // The retired key signs nothing any more.
    let claims = MockProvider::logout_claims(Some("ada"), None);
    let retired = Key::Ed25519(1).jwt(json!({}), &claims);
    let response = world.deliver(&retired).await;
    response.assert_status(StatusCode::BAD_REQUEST);
}

#[tokio::test(start_paused = true)]
async fn an_outage_stops_new_sign_ins_and_nothing_else() {
    let world = World::new();
    let token = world.sign_up(&key(1), "ada", "ada", None).await;
    let url = world.start().await;
    let query = world.provider.approve(&url, "ada", None, &unchanged);
    world.provider.set_down(true);
    // A login under way cannot finish, and says why.
    assert_eq!(world.finish(&query).await, "oidc_error=unavailable");
    tokio::time::advance(Duration::from_secs(16 * 60)).await;
    let body = json!({ "return_to": RETURN_TO });
    for _ in 0..3 {
        let response = world.post("/auth/oidc/start", &body).await;
        response.assert_status(StatusCode::SERVICE_UNAVAILABLE);
        assert_code(&response, code::UNAVAILABLE);
    }
    let reads = world.provider.count("/.well-known/openid-configuration");
    assert_eq!(reads, 2, "the first failure answers for the next seconds");
    // A logout that cannot be verified is not acknowledged.
    let claims = MockProvider::logout_claims(Some("ada"), None);
    let logout = Key::Ed25519(1).jwt(json!({}), &claims);
    let response = world.deliver(&logout).await;
    response.assert_status(StatusCode::SERVICE_UNAVAILABLE);
    assert!(world.is_live(&token).await);

    world.provider.set_down(false);
    tokio::time::advance(Duration::from_secs(6)).await;
    world.start().await;
    // Unacknowledged, so the provider sends it again.
    let response = world.deliver(&logout).await;
    response.assert_status(StatusCode::OK);
    assert!(!world.is_live(&token).await);
}

// ---------------------------------------------------------------------------
// Back-channel logout
// ---------------------------------------------------------------------------

#[tokio::test]
async fn a_logout_ends_sessions_by_sid_or_by_sub() {
    let world = World::new();
    let ada = key(1);
    let laptop = world.sign_up(&ada, "ada", "ada", Some("laptop")).await;
    let code = world.code("ada", Some("phone")).await;
    let phone = world.token(&ada, "ada", &code).await;
    let bob = world.sign_up(&key(2), "bob", "bob", Some("desk")).await;

    world.log_out(None, Some("laptop")).await;
    assert!(!world.is_live(&laptop).await);
    assert!(world.is_live(&phone).await);
    world.log_out(Some("ada"), None).await;
    assert!(!world.is_live(&phone).await);
    assert!(world.is_live(&bob).await);
}

#[tokio::test]
async fn a_logout_during_a_sign_in_wins() {
    let world = World::new();
    let ada = key(1);
    world.sign_up(&ada, "ada", "ada", None).await;
    // While the browser is at the provider.
    let url = world.start().await;
    let query = world.provider.approve(&url, "ada", Some("s1"), &unchanged);
    world.log_out(Some("ada"), None).await;
    assert_eq!(world.finish(&query).await, "oidc_error=failed");
    // After the callback, before the code is redeemed.
    let code = world.code("ada", Some("s2")).await;
    world.log_out(None, Some("s2")).await;
    let response = world.login(&ada, "ada", &code).await;
    response.assert_status(StatusCode::FORBIDDEN);
    assert_code(&response, code::OIDC_REQUIRED);
    // A sign-in begun afterwards is not affected.
    let code = world.code("ada", Some("s3")).await;
    world.token(&ada, "ada", &code).await;
}

#[tokio::test]
async fn a_replayed_logout_token_is_refused_and_ends_nothing() {
    let world = World::new();
    let ada = key(1);
    world.sign_up(&ada, "ada", "ada", None).await;
    let claims = MockProvider::logout_claims(Some("ada"), None);
    let logout = world.provider.key().jwt(json!({}), &claims);
    world.deliver(&logout).await.assert_status(StatusCode::OK);
    let code = world.code("ada", None).await;
    let token = world.token(&ada, "ada", &code).await;
    let replay = world.deliver(&logout).await;
    replay.assert_status(StatusCode::BAD_REQUEST);
    assert_code(&replay, code::BAD_REQUEST);
    assert!(world.is_live(&token).await);
}

#[tokio::test]
async fn an_invalid_logout_token_ends_nothing() {
    let world = World::new();
    let token = world.sign_up(&key(1), "ada", "ada", None).await;
    let signer = world.provider.key();
    type Break = fn(&mut Value, &mut Value);
    let broken: [Break; 9] = [
        |_, c| c["iss"] = json!("https://evil.example"),
        |_, c| c["aud"] = json!("another"),
        |_, c| c["exp"] = json!(now() - 61),
        |_, c| c["iat"] = json!(now() + 120),
        |_, c| c["nonce"] = json!("n"),
        |_, c| c["events"] = json!({}),
        |h, _| h["alg"] = json!("none"),
        |h, _| h["alg"] = json!("HS256"),
        |h, _| h["alg"] = json!("ML-DSA-65"),
    ];
    let reads = world.provider.count("/keys");
    for (index, tweak) in broken.into_iter().enumerate() {
        let mut header = json!({});
        let mut claims = MockProvider::logout_claims(Some("ada"), None);
        tweak(&mut header, &mut claims);
        let response = world.deliver(&signer.jwt(header, &claims)).await;
        response.assert_status(StatusCode::BAD_REQUEST);
        assert_code(&response, code::BAD_REQUEST);
        assert!(world.is_live(&token).await, "case {index}");
    }
    world
        .deliver("junk")
        .await
        .assert_status(StatusCode::BAD_REQUEST);
    assert_eq!(world.provider.count("/keys"), reads, "junk reads no keys");
}
