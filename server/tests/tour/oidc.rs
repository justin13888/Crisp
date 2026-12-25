//! The responses the OpenID Connect routes and the guarded read routes
//! declare.

use std::sync::Arc;

use crisp_core::sign::SecretKeySet;
use crisp_server::config::ReadAccess;
use crisp_server::error::code;
use kynos::http::StatusCode;
use kynos::test::Coverage;
use serde_json::{Value, json};

use super::outage::{DownStorage, assert_unavailable};
use super::support::provider::MockProvider;
use super::support::{self, RETURN_TO, World, oidc_config, unchanged};
use super::{assert_stalled_body_times_out, assert_throttled, json_rejections, throttled_config};
use crate::common::{Fault, assert_code};

const LOGOUT: &str = "/api/v1/auth/oidc/backchannel-logout";
const CALLBACK: &str = "/api/v1/auth/oidc/callback";

/// The routes that take a JSON body, with one that passes the schema.
fn bodies() -> [(&'static str, Value); 3] {
    [
        ("/auth/oidc/start", json!({ "return_to": RETURN_TO })),
        (
            "/auth/oidc/register",
            json!({ "profile": "00", "code": "c", "verifier": "v" }),
        ),
        (
            "/auth/oidc/login",
            json!({ "nonce": "00", "signature": "00", "code": "c", "verifier": "v" }),
        ),
    ]
}

/// Drives them all.
pub async fn oidc_responses(coverage: &Coverage) {
    signing_in(coverage).await;
    failures(coverage).await;
    outages(coverage).await;
    reads(coverage).await;
    super::devices::device_responses(coverage).await;
}

/// Every success, and every refusal of a well-formed request.
async fn signing_in(coverage: &Coverage) {
    let world = World::covered(oidc_config(), coverage);
    let ada = SecretKeySet::from_seed(&[91u8; 32]);
    world.sign_up(&ada, "ada", "ada", None).await;
    let code = world.code("ada", None).await;
    let conflict = world.register(&ada, "ada", &code).await;
    conflict.assert_status(StatusCode::CONFLICT);
    let stranger = SecretKeySet::from_seed(&[92u8; 32]);
    let response = world.login(&stranger, "ada", &code).await;
    response.assert_status(StatusCode::UNAUTHORIZED);
    world.log_out(Some("ada"), None).await;

    let c = &world.harness.client;
    let refused = c.get(CALLBACK).send().await;
    refused.assert_status(StatusCode::BAD_REQUEST);
    for (path, body) in bodies() {
        json_rejections(c, &format!("/api/v1{path}")).await;
        if path != "/auth/oidc/start" {
            let response = world.post(path, &body).await;
            response.assert_status(StatusCode::FORBIDDEN);
            assert_code(&response, code::OIDC_REQUIRED);
        }
    }

    // The logout form's own rejections.
    world
        .deliver("x")
        .await
        .assert_status(StatusCode::BAD_REQUEST);
    let form = "application/x-www-form-urlencoded";
    assert_stalled_body_times_out(c.post(LOGOUT), form).await;
    for (media_type, body, status) in [
        (form, "other=1".to_owned(), StatusCode::UNPROCESSABLE_ENTITY),
        (
            "text/plain",
            "x".to_owned(),
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
        ),
        (form, "x".repeat(3 << 20), StatusCode::PAYLOAD_TOO_LARGE),
    ] {
        let response = c.post(LOGOUT).body(media_type, body).send().await;
        response.assert_status(status);
    }
    c.assert_conformance();

    let throttled = throttled_config(1);
    let mut config = oidc_config();
    config.http.limits = throttled.http.limits;
    let world = World::covered(config, coverage);
    for (path, body) in bodies() {
        world.post(path, &body).await;
        assert_throttled(&world.post(path, &body).await);
    }
}

/// 500 from each route, on a database error that is no outage.
async fn failures(coverage: &Coverage) {
    let world = World::covered(oidc_config(), coverage);
    let storage = &world.harness.storage;
    for ((path, body), op) in (bodies().iter()).zip(["begin_login", "sign_in_code", "sign_in_code"])
    {
        storage.inject(op, Fault::Db);
        let response = world.post(path, body).await;
        response.assert_status(StatusCode::INTERNAL_SERVER_ERROR);
        assert_code(&response, code::INTERNAL);
        storage.heal();
    }
    let url = world.start().await;
    let query = world.provider.approve(&url, "ada", None, &unchanged);
    storage.inject("take_login", Fault::Db);
    let response = world.callback(&query).await;
    response.assert_status(StatusCode::INTERNAL_SERVER_ERROR);
    storage.heal();
    storage.inject("record_logout", Fault::Db);
    let response = world.deliver(&logout(&world.provider)).await;
    response.assert_status(StatusCode::INTERNAL_SERVER_ERROR);
}

/// 503 from each route while the database is down.
async fn outages(coverage: &Coverage) {
    let provider = Arc::new(MockProvider::default());
    let c = support::client(oidc_config(), Arc::new(DownStorage), Arc::clone(&provider))
        .with_coverage(coverage);
    for (path, body) in bodies() {
        let request = c.post(&format!("/api/v1{path}")).json(&body);
        assert_unavailable(&request.send().await);
    }
    assert_unavailable(&c.get(CALLBACK).send().await);
    let form = [("logout_token", logout(&provider))];
    assert_unavailable(&c.post(LOGOUT).form(&form).send().await);
}

/// The 401 of each read route on a server that asks for an account.
async fn reads(coverage: &Coverage) {
    let mut config = oidc_config();
    config.read_access = ReadAccess::Accounts;
    let world = World::covered(config, coverage);
    for path in super::READS {
        let response = world.harness.client.get(path).send().await;
        response.assert_status(StatusCode::UNAUTHORIZED);
    }
}

/// A valid logout token.
fn logout(provider: &MockProvider) -> String {
    let claims = MockProvider::logout_claims(Some("ada"), None);
    provider.key().jwt(json!({}), &claims)
}
