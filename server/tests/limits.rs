//! Per-operation abuse limits, driven through the real router: each budget's
//! key, the 429 it answers with, the 503 it fails closed with, how long an
//! upload holds its slot, and the pagination offset cap.

mod common;
mod tour;

use std::num::{NonZeroU32, NonZeroUsize};
use std::sync::Arc;
use std::time::Duration;

use common::{Fault, Harness, assert_code, build_recipe_bundle, test_config};
use crisp_core::sign::SecretKeySet;
use crisp_server::limits::{Budget, Decision, Limiter, Operation};
use crisp_server::search::MAX_OFFSET;
use kynos::http::StatusCode;
use kynos::test::Coverage;
use sea_orm::DbErr;
use serde_json::json;
use tour::{assert_throttled, throttled_config, throttled_responses};

#[tokio::test]
async fn every_throttled_operation_answers_429_with_retry_after() {
    Box::pin(throttled_responses(&Coverage::new())).await;
}

fn plenty() -> Budget {
    Budget::new(NonZeroU32::new(10).unwrap(), Duration::from_secs(3600))
}

async fn send_challenge(h: &Harness, username: &str) -> kynos::test::TestResponse {
    h.client
        .post("/api/v1/auth/challenge")
        .json(&json!({ "username": username }))
        .send()
        .await
}

#[tokio::test]
async fn challenges_are_counted_per_username() {
    let mut config = throttled_config(1);
    config.http.limits.challenge_peer = plenty();
    let h = Harness::with_config(config);
    h.challenge("alice").await;
    assert_throttled(&send_challenge(&h, "alice").await);
    h.challenge("bob").await;
}

#[tokio::test]
async fn challenges_are_also_counted_per_peer() {
    let mut config = throttled_config(1);
    config.http.limits.challenge = plenty();
    let h = Harness::with_config(config);
    h.challenge("alice").await;
    // A fresh username does not buy a fresh budget from the same peer.
    assert_throttled(&send_challenge(&h, "bob").await);
}

#[tokio::test]
async fn publishes_are_counted_per_account() {
    let mut config = throttled_config(1);
    config.http.limits.register = plenty();
    config.http.limits.challenge = plenty();
    config.http.limits.challenge_peer = plenty();
    config.http.limits.login = plenty();
    let h = Harness::with_config(config);
    let alice = SecretKeySet::from_seed(&[70u8; 32]);
    let bob = SecretKeySet::from_seed(&[71u8; 32]);
    let alice_token = h.register_and_login(&alice, "alice").await;
    let bob_token = h.register_and_login(&bob, "bob").await;

    let (bundle, _) = build_recipe_bundle(&alice);
    h.publish(&alice_token, bundle)
        .await
        .assert_status(StatusCode::CREATED);
    let (bundle, _) = build_recipe_bundle(&alice);
    assert_throttled(&h.publish(&alice_token, bundle).await);
    let (bundle, _) = build_recipe_bundle(&bob);
    h.publish(&bob_token, bundle)
        .await
        .assert_status(StatusCode::CREATED);
}

#[tokio::test]
async fn reports_are_counted_per_account_before_the_document_is_looked_up() {
    let mut config = test_config();
    config.http.limits.report = Budget::new(NonZeroU32::MIN, Duration::from_secs(3600));
    let h = Harness::with_config(config);
    let alice = SecretKeySet::from_seed(&[74u8; 32]);
    let bob = SecretKeySet::from_seed(&[75u8; 32]);
    let alice_token = h.register_and_login(&alice, "alice").await;
    let bob_token = h.register_and_login(&bob, "bob").await;
    let report = json!({ "doc_id": "rcp1none", "category": "spam" });
    let file = |token: &str| {
        let request = h.client.post("/api/v1/reports").bearer(token);
        request.json(&report).send()
    };

    file(&alice_token)
        .await
        .assert_status(StatusCode::NOT_FOUND);
    // With the lookup failing, only a report refused before it answers 429.
    h.storage.inject("bundle_published", Fault::Db);
    assert_throttled(&file(&alice_token).await);
    file(&bob_token)
        .await
        .assert_status(StatusCode::INTERNAL_SERVER_ERROR);
}

#[tokio::test]
async fn an_unauthenticated_publish_is_refused_before_it_is_counted() {
    let h = Harness::with_config(throttled_config(1));
    for _ in 0..2 {
        h.publish("not-a-token", vec![0x00])
            .await
            .assert_status(StatusCode::UNAUTHORIZED);
    }
}

#[tokio::test]
async fn an_upload_holds_its_slot_until_its_answer_is_read() {
    let mut config = test_config();
    config.http.uploads.per_account = NonZeroUsize::MIN;
    let h = Harness::with_config(config);
    let author = SecretKeySet::from_seed(&[72u8; 32]);
    let token = h.register_and_login(&author, "slow").await;
    let answer = h
        .client
        .post("/api/v1/bundles")
        .bearer(&token)
        .body("application/octet-stream", build_recipe_bundle(&author).0)
        .send_streaming()
        .await;
    assert_eq!(answer.status(), StatusCode::CREATED);
    assert_throttled(&h.publish(&token, vec![0x00]).await);
    answer.finish().await;
    h.publish(&token, vec![0x00])
        .await
        .assert_status(StatusCode::UNPROCESSABLE_ENTITY);
}

#[tokio::test]
async fn an_upload_refused_for_want_of_a_slot_spends_no_budget() {
    let mut config = test_config();
    config.http.uploads.per_account = NonZeroUsize::MIN;
    config.http.limits.publish =
        Budget::new(NonZeroU32::new(2).unwrap(), Duration::from_secs(3600));
    let h = Harness::with_config(config);
    let author = SecretKeySet::from_seed(&[73u8; 32]);
    let token = h.register_and_login(&author, "eager").await;
    let upload = h.client.post("/api/v1/bundles").bearer(&token);
    let answer = upload
        .body("application/octet-stream", build_recipe_bundle(&author).0)
        .send_streaming()
        .await;
    for _ in 0..3 {
        assert_throttled(&h.publish(&token, vec![0x00]).await);
    }
    answer.finish().await;
    h.publish(&token, vec![0x00])
        .await
        .assert_status(StatusCode::UNPROCESSABLE_ENTITY);
    assert_throttled(&h.publish(&token, vec![0x00]).await);
}

#[tokio::test]
async fn pagination_offsets_are_capped() {
    let h = Harness::new();
    for path in ["/api/v1/recipes", "/api/v1/search"] {
        h.client
            .get(&format!("{path}?offset={MAX_OFFSET}"))
            .send()
            .await
            .assert_status(StatusCode::OK);
        let response = h
            .client
            .get(&format!("{path}?offset={}", MAX_OFFSET + 1))
            .send()
            .await;
        response.assert_status(StatusCode::BAD_REQUEST);
    }
}

/// A limiter whose counters are unreachable, as in a database outage.
struct Unreachable;

#[async_trait::async_trait]
impl Limiter for Unreachable {
    async fn spend(&self, _: Operation, _: &str, _: Budget) -> Result<Decision, DbErr> {
        Err(DbErr::Custom("connection refused".to_owned()))
    }

    async fn purge(&self) -> Result<u64, DbErr> {
        Err(DbErr::Custom("connection refused".to_owned()))
    }
}

#[tokio::test]
async fn a_throttled_operation_fails_closed_when_its_counters_are_unreachable() {
    let h = Harness::with_limiter(test_config(), Arc::new(Unreachable));
    let response = send_challenge(&h, "alice").await;
    response.assert_status(StatusCode::SERVICE_UNAVAILABLE);
    assert_code(&response, "unavailable");
    let response = h.client.get("/api/v1/search").send().await;
    response.assert_status(StatusCode::SERVICE_UNAVAILABLE);
    assert_code(&response, "unavailable");
}
