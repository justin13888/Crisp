//! The responses the agent-device routes declare.

use std::sync::Arc;

use crisp_core::sign::SecretKeySet;
use crisp_server::error::code;
use kynos::http::StatusCode;
use kynos::test::{Coverage, TestClient, TestResponse};
use serde_json::{Value, json};

use super::outage::{DownStorage, assert_unavailable};
use super::support::device::Agent;
use super::support::provider::MockProvider;
use super::support::{self, World, oidc_config};
use super::{assert_throttled, json_rejections, throttled_config};
use crate::common::{Fault, Harness, assert_code, test_config};
use crisp_server::state::App;

const LOGIN: &str = "/auth/devices/login";
const REVIEW: &str = "/auth/devices/review";
const APPROVE: &str = "/auth/devices/approve";

/// A login body that passes the schema and answers no challenge.
fn login() -> Value {
    json!({
        "nonce": "00", "signature": "00", "device_signature": "00",
        "device_name": "x", "device_key": { "ed25519": "00", "ml_dsa_65": "00" },
    })
}

/// The four routes that manage devices, called with `token`, and the storage
/// operation each depends on.
async fn manage(client: &TestClient<App>, token: Option<&str>) -> Vec<TestResponse> {
    let code = json!({ "code": "x", "id": "x" });
    let list = "/api/v1/auth/devices";
    let mut responses = Vec::new();
    for request in [
        client.post(&format!("/api/v1{REVIEW}")).json(&code),
        client.post(&format!("/api/v1{APPROVE}")).json(&code),
        client.get(list),
        client.delete(&format!("{list}/x")),
    ] {
        let request = match token {
            Some(token) => request.bearer(token),
            None => request,
        };
        responses.push(request.send().await);
    }
    responses
}

/// Drives them all.
pub async fn device_responses(coverage: &Coverage) {
    let world = World::covered(oidc_config(), coverage);
    let ada = SecretKeySet::from_seed(&[91u8; 32]);
    let owner = world.sign_up(&ada, "ada", "ada", None).await;
    let agent = Agent::new(&ada, "ada", 50);
    let code = agent.code(&world).await;
    let review = world.review(&owner, &code).await;
    review.assert_status(StatusCode::OK);
    let approved = world.approve(&owner, &code, &agent.id()).await;
    approved.assert_status(StatusCode::OK);
    let device = agent.token(&world).await;
    let listed = world.devices(&owner).await;
    listed.assert_status(StatusCode::OK);

    let client = &world.harness.client;
    json_rejections(client, &format!("/api/v1{LOGIN}")).await;
    for path in [REVIEW, APPROVE] {
        signed_in_rejections(&world, &owner, path).await;
    }
    for refused in manage(client, None).await {
        refused.assert_status(StatusCode::UNAUTHORIZED);
    }
    for refused in manage(client, Some(&device)).await {
        refused.assert_status(StatusCode::FORBIDDEN);
        assert_code(&refused, code::OIDC_REQUIRED);
    }

    let storage = &world.harness.storage;
    storage.inject("take_challenge", Fault::Db);
    let failed = agent.sign_in(&world).await;
    failed.assert_status(StatusCode::INTERNAL_SERVER_ERROR);
    for op in [
        "device_request",
        "approve_device",
        "devices",
        "remove_device",
    ] {
        storage.inject(op, Fault::Db);
    }
    for failed in manage(client, Some(&owner)).await {
        failed.assert_status(StatusCode::INTERNAL_SERVER_ERROR);
        assert_code(&failed, code::INTERNAL);
    }
    storage.heal();

    let missing = world.remove(&owner, "x").await;
    missing.assert_status(StatusCode::NOT_FOUND);
    for path in [REVIEW, APPROVE] {
        let body = json!({ "code": "x", "id": "x" });
        let missing = world.post_as(&owner, path, &body).await;
        missing.assert_status(StatusCode::NOT_FOUND);
    }
    let removed = world.remove(&owner, &agent.id()).await;
    removed.assert_status(StatusCode::NO_CONTENT);
    let stranger = SecretKeySet::from_seed(&[92u8; 32]);
    let refused = Agent::new(&stranger, "ada", 50).sign_in(&world).await;
    refused.assert_status(StatusCode::UNAUTHORIZED);
    lapsed(&world, &ada, &owner).await;
    client.assert_conformance();

    without_a_provider(coverage).await;
    throttled(coverage).await;
    outages(coverage).await;
}

/// The 403 of a sign-in whose approval lapsed.
async fn lapsed(world: &World, ada: &SecretKeySet, owner: &str) {
    let agent = Agent::new(ada, "ada", 51);
    agent.approved(world, owner).await;
    for (_, _, signed_in_at) in &mut (world.harness.storage.inner.lock().unwrap().oidc).identities {
        *signed_in_at = 0;
    }
    let refused = agent.sign_in(world).await;
    refused.assert_status(StatusCode::FORBIDDEN);
    assert_code(&refused, code::OIDC_REQUIRED);
}

/// [`json_rejections`] of a route that asks for a session first.
async fn signed_in_rejections(world: &World, token: &str, path: &str) {
    let path = format!("/api/v1{path}");
    let post = || world.harness.client.post(&path).bearer(token);
    super::assert_stalled_body_times_out(post(), "application/json").await;
    let huge = format!("{{\"pad\":\"{}\"}}", "x".repeat(3 << 20));
    for (media_type, body, status) in [
        (
            "application/json",
            "{not json".to_owned(),
            StatusCode::BAD_REQUEST,
        ),
        ("application/json", huge, StatusCode::PAYLOAD_TOO_LARGE),
        (
            "text/plain",
            "x".to_owned(),
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
        ),
        (
            "application/json",
            "{}".to_owned(),
            StatusCode::UNPROCESSABLE_ENTITY,
        ),
    ] {
        let response = post().body(media_type, body).send().await;
        response.assert_status(status);
    }
}

/// The 400 of each route on a server without a provider.
async fn without_a_provider(coverage: &Coverage) {
    let h = Harness::covered(test_config(), Arc::default(), coverage);
    let ada = SecretKeySet::from_seed(&[91u8; 32]);
    let token = h.register_and_login(&ada, "ada").await;
    let post = h.client.post(&format!("/api/v1{LOGIN}")).json(&login());
    let refused = post.send().await;
    refused.assert_status(StatusCode::BAD_REQUEST);
    for refused in manage(&h.client, Some(&token)).await {
        refused.assert_status(StatusCode::BAD_REQUEST);
    }
}

/// The 429 of each throttled route.
async fn throttled(coverage: &Coverage) {
    let mut config = oidc_config();
    config.http.limits.login = throttled_config(2).http.limits.login;
    config.http.limits.device_approve = throttled_config(1).http.limits.device_approve;
    let world = World::covered(config, coverage);
    let ada = SecretKeySet::from_seed(&[91u8; 32]);
    let owner = world.sign_up(&ada, "ada", "ada", None).await;
    world.post(LOGIN, &login()).await;
    assert_throttled(&world.post(LOGIN, &login()).await);
    let spent = world.review(&owner, "x").await;
    spent.assert_status(StatusCode::NOT_FOUND);
    assert_throttled(&world.review(&owner, "x").await);
    assert_throttled(&world.approve(&owner, "x", "x").await);
}

/// The 503 of each route while the database is down.
async fn outages(coverage: &Coverage) {
    let provider = Arc::new(MockProvider::default());
    let client =
        support::client(oidc_config(), Arc::new(DownStorage), provider).with_coverage(coverage);
    let post = client.post(&format!("/api/v1{LOGIN}")).json(&login());
    assert_unavailable(&post.send().await);
    for refused in manage(&client, Some("some-token")).await {
        assert_unavailable(&refused);
    }
}
