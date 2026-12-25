//! `CRISP_READ_ACCESS`: what an anonymous caller may read, and that every
//! route is either guarded or deliberately open.

mod common;

use std::collections::BTreeSet;

use common::{Fault, Harness, build_recipe_bundle, now, test_config};
use crisp_core::identity::derive_user_id;
use crisp_core::sign::SecretKeySet;
use crisp_server::config::ReadAccess;
use kynos::http::StatusCode;
use serde_json::Value;

/// A server of `access` holding one recipe: its reads, and a session token.
async fn server(access: ReadAccess) -> (Harness, Vec<String>, String) {
    let mut config = test_config();
    config.read_access = access;
    let h = Harness::with_config(config);
    let ada = SecretKeySet::from_seed(&[1u8; 32]);
    let token = h.register_and_login(&ada, "ada").await;
    let usr_id = derive_user_id(&ada.public_keyset()).unwrap().0;
    let (bundle, doc_id) = build_recipe_bundle(&ada);
    let published = h.publish(&token, bundle).await;
    published.assert_status(StatusCode::CREATED);
    let revision = h.storage.inner.lock().unwrap().bundles[0].revision.clone();
    let reads = vec![
        "/api/v1/recipes".to_owned(),
        "/api/v1/search?q=x".to_owned(),
        format!("/api/v1/bundles/{doc_id}"),
        format!("/api/v1/bundles/{doc_id}/{revision}"),
        format!("/api/v1/accounts/{usr_id}"),
    ];
    (h, reads, token)
}

#[tokio::test]
async fn public_reads_need_no_session_and_ignore_a_stale_one() {
    let (h, reads, token) = server(ReadAccess::Public).await;
    // Nor does a public read depend on the session table.
    h.storage.inject("valid_session", Fault::Db);
    for path in &reads {
        let anonymous = h.client.get(path);
        anonymous.send().await.assert_status(StatusCode::OK);
        for token in ["stale", &token] {
            let response = h.client.get(path).bearer(token).send().await;
            response.assert_status(StatusCode::OK);
        }
    }
}

#[tokio::test]
async fn private_reads_need_a_live_session() {
    let (h, reads, token) = server(ReadAccess::Accounts).await;
    for path in &reads {
        let anonymous = h.client.get(path).send().await;
        anonymous.assert_status(StatusCode::UNAUTHORIZED);
        let stale = h.client.get(path).bearer("stale").send().await;
        stale.assert_status(StatusCode::UNAUTHORIZED);
        let basic = h.client.get(path).header("authorization", "Basic eDp5");
        basic.send().await.assert_status(StatusCode::UNAUTHORIZED);
        let live = h.client.get(path).bearer(&token).send().await;
        live.assert_status(StatusCode::OK);
    }
    // A failed lookup is not a refusal.
    h.storage.inject("valid_session", Fault::Db);
    let response = h.client.get(&reads[0]).bearer(&token).send().await;
    response.assert_status(StatusCode::INTERNAL_SERVER_ERROR);
    h.storage.heal();
    // An unknown recipe is unknown only to those who may ask.
    let missing = "/api/v1/bundles/doc1missing";
    let anonymous = h.client.get(missing).send().await;
    anonymous.assert_status(StatusCode::UNAUTHORIZED);
    let known = h.client.get(missing).bearer(&token).send().await;
    known.assert_status(StatusCode::NOT_FOUND);

    for session in &mut h.storage.inner.lock().unwrap().sessions {
        session.expires_at = now() - 1;
    }
    let expired = h.client.get(&reads[0]).bearer(&token).send().await;
    expired.assert_status(StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn private_reads_leave_signing_in_and_revocations_open() {
    let (h, ..) = server(ReadAccess::Accounts).await;
    for path in [
        "health",
        "ready",
        "server-info",
        "platform-keys",
        "revocations",
    ] {
        let response = h.client.get(&format!("/api/v1/{path}")).send().await;
        response.assert_status(StatusCode::OK);
    }
    let info: Value = h.client.get("/api/v1/server-info").send().await.json();
    assert_eq!(info["reads_need_account"], true);
    h.challenge("ada").await;
}

/// A route added without a guard fails here until someone decides it is open.
#[test]
fn every_unguarded_route_is_deliberately_open() {
    let document = crisp_server::router(&test_config().http).openapi().unwrap();
    let document = serde_json::to_value(&document).unwrap();
    let mut open = BTreeSet::new();
    for (path, item) in document["paths"].as_object().unwrap() {
        for (method, operation) in item.as_object().unwrap() {
            let guarded = operation["security"]
                .as_array()
                .is_some_and(|s| !s.is_empty());
            if !guarded {
                open.insert(format!("{method} {}", path.trim_start_matches("/api/v1/")));
            }
        }
    }
    let expected = [
        "get auth/oidc/callback",
        "get health",
        "get platform-keys",
        "get ready",
        "get revocations",
        "get server-info",
        "post auth/challenge",
        "post auth/devices/login",
        "post auth/login",
        "post auth/oidc/backchannel-logout",
        "post auth/oidc/login",
        "post auth/oidc/register",
        "post auth/oidc/start",
        "post auth/register",
    ];
    assert_eq!(open, expected.map(str::to_owned).into());
}
