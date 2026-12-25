//! Agent devices through the real router: asking for approval, being
//! approved, signing in, and everything that ends it.

mod common;
#[path = "oidc/support.rs"]
mod support;

use std::num::NonZeroU32;
use std::time::Duration;

use common::{Harness, assert_code, now, test_config};
use crisp_core::sign::SecretKeySet;
use crisp_server::config::ReadAccess;
use crisp_server::error::code;
use crisp_server::limits::Budget;
use kynos::http::StatusCode;
use serde_json::{Value, json};
use support::device::Agent;
use support::{World, key, oidc_config};

/// The approval window of [`oidc_config`]: 30 days.
const APPROVAL_SECS: i64 = 2_592_000;

/// A server where Ada signed up through the provider; her key and session.
async fn ada() -> (World, SecretKeySet, String) {
    // Only the budgets of the device routes are of interest here.
    let budget = Budget::new(NonZeroU32::new(1_000).unwrap(), Duration::from_secs(60));
    let mut config = oidc_config();
    config.http.limits.challenge = budget;
    config.http.limits.login = budget;
    let world = World::with_config(config);
    let ada = key(1);
    let token = world.sign_up(&ada, "ada", "ada", Some("s1")).await;
    (world, ada, token)
}

/// Pretends Ada last signed in through the provider `secs` ago.
fn last_seen(world: &World, secs: i64) {
    let mut inner = world.harness.storage.inner.lock().unwrap();
    for (_, _, signed_in_at) in &mut inner.oidc.identities {
        *signed_in_at = now() - secs;
    }
}

#[tokio::test]
async fn a_device_waits_with_one_code_until_its_owner_approves_it() {
    let (world, ada, owner) = ada().await;
    let agent = Agent::new(&ada, "ada", 50);
    let response = agent.sign_in(&world).await;
    response.assert_status(StatusCode::OK);
    let body: Value = response.json();
    assert_eq!(body["session"], Value::Null);
    let code = body["approval"]["code"].as_str().unwrap().to_owned();
    assert_eq!((code.len(), code.find('-')), (9, Some(4)));
    let wait = body["approval"]["expires_at"].as_i64().unwrap() - now();
    assert!((890..=900).contains(&wait), "15 minutes, not {wait} s");
    assert_eq!(
        agent.code(&world).await,
        code,
        "asking again changes nothing"
    );
    let listed: Value = world.devices(&owner).await.json();
    assert_eq!(listed["devices"], json!([]), "waiting is not approved");

    // The owner sees what they approve, however they type the code.
    let typed = code.to_lowercase().replace('-', " ");
    let review = world.review(&owner, &typed).await;
    review.assert_status(StatusCode::OK);
    let review: Value = review.json();
    assert_eq!(review["name"], "laptop");
    assert_eq!(review["id"], agent.id());
    let approved = world.approve(&owner, &typed, &agent.id()).await;
    approved.assert_status(StatusCode::OK);
    let approved: Value = approved.json();
    assert_eq!(approved["last_used_at"], Value::Null);

    let token = agent.token(&world).await;
    assert!(world.is_live(&token).await);
    let listed: Value = world.devices(&owner).await.json();
    let device = &listed["devices"][0];
    assert_eq!(
        (&device["name"], &device["id"]),
        (&review["name"], &review["id"])
    );
    assert!(now() - device["last_used_at"].as_i64().unwrap() < 10);
    // The code is spent.
    let again = world.approve(&owner, &code, &agent.id()).await;
    again.assert_status(StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn a_device_session_lasts_an_hour_and_renews_without_its_owner() {
    let (world, ada, owner) = ada().await;
    let agent = Agent::new(&ada, "ada", 50);
    let token = agent.approved(&world, &owner).await;
    let response = agent.sign_in(&world).await;
    let body: Value = response.json();
    let lasts = body["session"]["expires_at"].as_i64().unwrap() - now();
    assert!((3_590..=3_600).contains(&lasts), "an hour, not {lasts} s");
    for session in &mut world.harness.storage.inner.lock().unwrap().sessions {
        session.expires_at = now() - 1;
    }
    assert!(!world.is_live(&token).await);
    let renewed = agent.token(&world).await;
    assert!(world.is_live(&renewed).await);
}

#[tokio::test]
async fn a_code_is_known_only_to_its_account_and_stands_for_one_device() {
    let (world, ada, owner) = ada().await;
    let bob = world.sign_up(&key(2), "bob", "bob", None).await;
    let agent = Agent::new(&ada, "ada", 50);
    let other = Agent::new(&ada, "ada", 51);
    let code = agent.code(&world).await;
    assert_ne!(other.code(&world).await, code);
    for refused in [
        world.review(&bob, &code).await,
        world.approve(&bob, &code, &agent.id()).await,
        world.approve(&owner, &code, &other.id()).await,
        world.review(&owner, "BCDF-GHJK").await,
        world.review(&owner, "").await,
    ] {
        refused.assert_status(StatusCode::NOT_FOUND);
        assert_code(&refused, code::NOT_FOUND);
    }
    let approved = world.approve(&owner, &code, &agent.id()).await;
    approved.assert_status(StatusCode::OK);
    agent.token(&world).await;
    other.code(&world).await;
    // Nor does another account see or remove it.
    let listed: Value = world.devices(&bob).await.json();
    assert_eq!(listed["devices"], json!([]));
    let removed = world.remove(&bob, &agent.id()).await;
    removed.assert_status(StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn an_expired_code_approves_nothing_and_a_new_one_replaces_it() {
    let (world, ada, owner) = ada().await;
    let agent = Agent::new(&ada, "ada", 50);
    let old = agent.code(&world).await;
    for request in &mut (world.harness.storage.inner.lock().unwrap().oidc.devices).requests {
        request.expires_at = now();
    }
    for refused in [
        world.review(&owner, &old).await,
        world.approve(&owner, &old, &agent.id()).await,
    ] {
        refused.assert_status(StatusCode::NOT_FOUND);
    }
    let new = agent.code(&world).await;
    assert_ne!(new, old);
    let approved = world.approve(&owner, &new, &agent.id()).await;
    approved.assert_status(StatusCode::OK);
}

#[tokio::test]
async fn removing_a_device_ends_its_sessions_at_once_and_no_others() {
    let (world, ada, owner) = ada().await;
    let agent = Agent::new(&ada, "ada", 50);
    let other = Agent::new(&ada, "ada", 51);
    let tokens = [
        agent.approved(&world, &owner).await,
        agent.token(&world).await,
    ];
    let kept = other.approved(&world, &owner).await;
    let removed = world.remove(&owner, &agent.id()).await;
    removed.assert_status(StatusCode::NO_CONTENT);
    for token in &tokens {
        assert!(!world.is_live(token).await);
    }
    assert!(world.is_live(&kept).await && world.is_live(&owner).await);
    let again = world.remove(&owner, &agent.id()).await;
    again.assert_status(StatusCode::NOT_FOUND);
    // It is a stranger again.
    agent.code(&world).await;
}

#[tokio::test]
async fn an_approval_lapses_with_its_owners_absence_and_returns_with_them() {
    let (world, ada, owner) = ada().await;
    let agent = Agent::new(&ada, "ada", 50);
    let token = agent.approved(&world, &owner).await;
    last_seen(&world, APPROVAL_SECS - 60);
    assert!(world.is_live(&token).await);
    agent.token(&world).await;

    last_seen(&world, APPROVAL_SECS + 1);
    assert!(!world.is_live(&token).await, "a session at hand ends too");
    let refused = agent.sign_in(&world).await;
    refused.assert_status(StatusCode::FORBIDDEN);
    assert_code(&refused, code::OIDC_REQUIRED);

    let code = world.code("ada", None).await;
    world.token(&ada, "ada", &code).await;
    assert!(world.is_live(&agent.token(&world).await).await);
}

#[tokio::test]
async fn both_keys_must_sign_for_this_server_nonce_and_device() {
    let (world, ada, owner) = ada().await;
    let agent = Agent::new(&ada, "ada", 50);
    agent.approved(&world, &owner).await;
    let nobody = key(9);
    let stranger = Agent::new(&nobody, "ada", 50);
    let impostor = Agent::new(&ada, "ada", 51);
    let itself = Agent::new(&ada, "ada", 1);

    // The approved device's public key, with another device's signature.
    let mut borrowed = agent.body(&world).await;
    let (nonce, audience) = world.harness.challenge("ada").await;
    borrowed["nonce"] = json!(nonce);
    let forged = impostor.answer(&nonce, &audience, &agent.fingerprint());
    borrowed["signature"] = forged["signature"].clone();
    borrowed["device_signature"] = forged["device_signature"].clone();

    // The identity's signature was made for another device.
    let mut swapped = agent.body(&world).await;
    let nonce = swapped["nonce"].as_str().unwrap().to_owned();
    let elsewhere = agent.answer(&nonce, &audience, &impostor.fingerprint());
    swapped["signature"] = elsewhere["signature"].clone();

    // Neither key's signature stands in for the other's.
    let mut twice = agent.body(&world).await;
    twice["device_signature"] = twice["signature"].clone();

    let (nonce, _) = world.harness.challenge("ada").await;
    let relayed = agent.answer(&nonce, "usr1other", &agent.fingerprint());
    // A web sign-in's answer is no device's.
    let mut plain = agent.body(&world).await;
    let bytes = hex::decode(plain["nonce"].as_str().unwrap()).unwrap();
    let message = crisp_core::sign::login_message(&audience, &bytes).unwrap();
    plain["signature"] = json!(hex::encode(ada.sign(&message).unwrap()));

    for (what, body) in [
        ("another identity", stranger.body(&world).await),
        ("a wrong device key", borrowed),
        ("a signature for another device", swapped),
        ("one key's signature twice", twice),
        ("another server's audience", relayed),
        ("a web sign-in's signature", plain),
        (
            "the identity key as the device's",
            itself.body(&world).await,
        ),
    ] {
        let refused = world.post("/auth/devices/login", &body).await;
        assert_eq!(refused.status(), StatusCode::UNAUTHORIZED, "{what}");
    }
}

#[tokio::test]
async fn a_misleading_name_or_broken_key_is_refused() {
    let (world, ada, _) = ada().await;
    let agent = Agent::new(&ada, "ada", 50);
    let good = agent.body(&world).await;
    for (member, value) in [
        ("device_name", json!("lap\u{202e}pot")),
        ("device_key", json!({ "ed25519": "zz", "ml_dsa_65": "00" })),
        ("signature", json!("zz")),
        ("device_signature", json!("zz")),
    ] {
        let mut body = good.clone();
        body[member] = value;
        let refused = world.post("/auth/devices/login", &body).await;
        assert_eq!(refused.status(), StatusCode::BAD_REQUEST, "{member}");
    }
    // None of them used the nonce up.
    let response = world.post("/auth/devices/login", &good).await;
    response.assert_status(StatusCode::OK);
}

#[tokio::test]
async fn a_nonce_signs_in_once() {
    let (world, ada, owner) = ada().await;
    let agent = Agent::new(&ada, "ada", 50);
    agent.approved(&world, &owner).await;
    let body = agent.body(&world).await;
    let first = world.post("/auth/devices/login", &body).await;
    first.assert_status(StatusCode::OK);
    let replay = world.post("/auth/devices/login", &body).await;
    replay.assert_status(StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn a_suspension_stops_an_accounts_devices_at_once() {
    let mut config = oidc_config();
    let admin = key(3);
    config.moderation.admins = [admin.user_id().unwrap().0].into_iter().collect();
    let world = World::with_config(config);
    let ada = key(1);
    let owner = world.sign_up(&ada, "ada", "ada", None).await;
    let admin = world.sign_up(&admin, "admin", "admin", None).await;
    let agent = Agent::new(&ada, "ada", 50);
    let token = agent.approved(&world, &owner).await;
    let usr_id = ada.user_id().unwrap().0;
    let path = format!("/admin/accounts/{usr_id}/suspend");
    let suspended = world
        .post_as(&admin, &path, &json!({ "reason": "spam" }))
        .await;
    suspended.assert_status(StatusCode::OK);
    assert!(!world.is_live(&token).await);
    let refused = agent.sign_in(&world).await;
    refused.assert_status(StatusCode::FORBIDDEN);
    assert_code(&refused, code::ACCOUNT_SUSPENDED);
}

#[tokio::test]
async fn a_back_channel_logout_leaves_approved_devices_alone() {
    let (world, ada, owner) = ada().await;
    let agent = Agent::new(&ada, "ada", 50);
    let token = agent.approved(&world, &owner).await;
    world.log_out(Some("ada"), None).await;
    assert!(!world.is_live(&owner).await);
    assert!(world.is_live(&token).await);
    assert!(world.is_live(&agent.token(&world).await).await);
}

#[tokio::test]
async fn only_a_session_from_the_provider_manages_devices() {
    let (world, ada, owner) = ada().await;
    let agent = Agent::new(&ada, "ada", 50);
    let device = agent.approved(&world, &owner).await;
    let other = Agent::new(&ada, "ada", 51);
    let code = other.code(&world).await;
    for refused in [
        world.review(&device, &code).await,
        world.approve(&device, &code, &other.id()).await,
        world.devices(&device).await,
        world.remove(&device, &agent.id()).await,
    ] {
        refused.assert_status(StatusCode::FORBIDDEN);
        assert_code(&refused, code::OIDC_REQUIRED);
    }
    // A session from before the provider was turned on is none at all.
    let usr_id = ada.user_id().unwrap().0;
    let storage = &world.harness.storage;
    storage.put_session("key-only", &usr_id, now() + 600);
    let refused = world.approve("key-only", &code, &other.id()).await;
    refused.assert_status(StatusCode::UNAUTHORIZED);
    other.code(&world).await;
}

#[tokio::test]
async fn a_device_may_do_an_agents_work_but_not_end_the_account() {
    let mut config = oidc_config();
    config.read_access = ReadAccess::Accounts;
    let ada = key(1);
    config.moderation.admins = [ada.user_id().unwrap().0].into_iter().collect();
    let world = World::with_config(config);
    let owner = world.sign_up(&ada, "ada", "ada", None).await;
    let token = Agent::new(&ada, "ada", 50).approved(&world, &owner).await;
    let client = &world.harness.client;
    let read = client.get("/api/v1/search?q=x").bearer(&token);
    read.send().await.assert_status(StatusCode::OK);
    let (bundle, _) = common::build_recipe_bundle(&ada);
    let published = world.harness.publish(&token, bundle).await;
    published.assert_status(StatusCode::CREATED);

    let deletion = client.delete("/api/v1/account").bearer(&token).send().await;
    deletion.assert_status(StatusCode::FORBIDDEN);
    assert_code(&deletion, code::REAUTHENTICATION_REQUIRED);
    let reports = |token| client.get("/api/v1/admin/reports").bearer(token).send();
    reports(&token).await.assert_status(StatusCode::FORBIDDEN);
    reports(&owner).await.assert_status(StatusCode::OK);
}

#[tokio::test]
async fn a_server_without_a_provider_has_no_devices() {
    let config = test_config();
    let world = World {
        harness: Harness::with_config(config),
        ..World::new()
    };
    let ada = key(1);
    let token = world.harness.register_and_login(&ada, "ada").await;
    let agent = Agent::new(&ada, "ada", 50);
    for refused in [
        agent.sign_in(&world).await,
        world.review(&token, "BCDF-GHJK").await,
        world.approve(&token, "BCDF-GHJK", &agent.id()).await,
        world.devices(&token).await,
        world.remove(&token, &agent.id()).await,
    ] {
        refused.assert_status(StatusCode::BAD_REQUEST);
    }
}

#[tokio::test]
async fn new_codes_and_guesses_are_rate_limited_per_account() {
    let (world, ada, owner) = ada().await;
    let bob_key = key(2);
    let bob = world.sign_up(&bob_key, "bob", "bob", None).await;
    for seed in 50..60 {
        Agent::new(&ada, "ada", seed).code(&world).await;
    }
    let refused = Agent::new(&ada, "ada", 60).sign_in(&world).await;
    refused.assert_status(StatusCode::TOO_MANY_REQUESTS);
    // A code already waiting is still shown, and another account's budget
    // is its own.
    Agent::new(&ada, "ada", 50).code(&world).await;
    Agent::new(&bob_key, "bob", 61).code(&world).await;

    for _ in 0..10 {
        world
            .review(&owner, "x")
            .await
            .assert_status(StatusCode::NOT_FOUND);
        let guess = world.approve(&owner, "x", "x").await;
        guess.assert_status(StatusCode::NOT_FOUND);
    }
    let refused = world.review(&owner, "x").await;
    refused.assert_status(StatusCode::TOO_MANY_REQUESTS);
    world
        .review(&bob, "x")
        .await
        .assert_status(StatusCode::NOT_FOUND);
}
