//! Signing in through the provider over real PostgreSQL, through the router;
//! gated on `CRISP_TEST_DATABASE_URL` like `tests/postgres.rs`.

mod common;
#[allow(dead_code)] // No session here comes from a key-only login.
mod pg;
#[path = "oidc/support.rs"]
mod support;

use std::sync::Arc;

use common::Harness;
use crisp_server::storage::PgStorage;
use crisp_server::util::random_token;
use kynos::http::StatusCode;
use pg::{connect, fresh_identity};
use support::provider::MockProvider;
use support::{World, oidc_config};

/// The whole flow through the router: two replicas over one database share
/// a sign-in, and a logout delivered to one ends it on both.
#[tokio::test]
async fn a_sign_in_and_its_logout_hold_across_replicas() {
    let test = "a_sign_in_and_its_logout_hold_across_replicas";
    let Some(db) = connect(test).await else {
        return;
    };
    let provider = Arc::new(MockProvider::default());
    let browser = Arc::default();
    let replica = || {
        let storage = Arc::new(PgStorage::new(db.clone()));
        let world = World::with_config(oidc_config());
        let client = support::client(oidc_config(), storage, Arc::clone(&provider));
        World {
            harness: Harness {
                client,
                storage: world.harness.storage,
            },
            provider: Arc::clone(&provider),
            browser: Arc::clone(&browser),
        }
    };
    let (one, two) = (replica(), replica());
    let (key, username) = fresh_identity();
    // The database outlives a run, so each run is another user.
    let sub = random_token();
    let url = one.start().await;
    let query = provider.approve(&url, &sub, Some(&sub), &support::unchanged);
    let fragment = two.finish(&query).await;
    let code = fragment.strip_prefix("oidc_code=").expect("a code");
    let registered = one.register(&key, &username, code).await;
    registered.assert_status(StatusCode::OK);
    let token = two.token(&key, &username, code).await;
    assert!(one.is_live(&token).await && two.is_live(&token).await);
    let again = one.login(&key, &username, code).await;
    again.assert_status(StatusCode::FORBIDDEN);

    let claims = MockProvider::logout_claims(None, Some(&sub));
    let logout = provider.key().jwt(serde_json::json!({}), &claims);
    one.deliver(&logout).await.assert_status(StatusCode::OK);
    assert!(!one.is_live(&token).await && !two.is_live(&token).await);
    let replay = two.deliver(&logout).await;
    replay.assert_status(StatusCode::BAD_REQUEST);
}
