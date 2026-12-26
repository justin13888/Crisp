//! Sign-in through an OpenID Connect provider, against an in-memory one:
//! the whole flow, linking, and every way its answers can be wrong. Key
//! rotation, outages, and logouts are in `tests/oidc_logout.rs`.

mod common;
#[path = "oidc/support.rs"]
mod support;

use common::{Fault, Harness, assert_code, build_recipe_bundle, now, signed_profile};
use crisp_server::error::code;
use kynos::http::StatusCode;
use serde_json::{Value, json};
use support::provider::{ISSUER, Key, MockProvider};
use support::{RETURN_TO, World, key, oidc_config, unchanged};

// ---------------------------------------------------------------------------
// Signing in
// ---------------------------------------------------------------------------

#[tokio::test]
async fn a_provider_login_and_the_key_together_open_a_session() {
    let world = World::new();
    let ada = key(1);
    let code = world.code("ada", Some("s1")).await;
    let registered = world.register(&ada, "ada", &code).await;
    registered.assert_status(StatusCode::OK);
    let response = world.login(&ada, "ada", &code).await;
    response.assert_status(StatusCode::OK);
    let session: Value = response.json();
    let left = session["expires_at"].as_i64().unwrap() - now();
    assert!((86_390..=86_400).contains(&left), "{left}s is not 24 hours");
    let token = session["token"].as_str().unwrap();
    assert!(world.is_live(token).await);

    // The web app is told nothing of the provider's tokens.
    assert!(!response.text().contains("provider-access-token"));
    // The session does everything a session does.
    let (bundle, doc_id) = build_recipe_bundle(&ada);
    let published = world.harness.publish(token, bundle).await;
    published.assert_status(StatusCode::CREATED);
    let path = format!("/api/v1/bundles/{doc_id}");
    let read = world.harness.client.get(&path).send().await;
    read.assert_status(StatusCode::OK);
}

#[tokio::test]
async fn an_ml_dsa_65_provider_signs_users_in_and_out() {
    let world = World::new();
    world.provider.use_keys(&[Key::MlDsa(7), Key::Ed25519(1)]);
    let token = world.sign_up(&key(1), "ada", "ada", None).await;
    assert!(world.is_live(&token).await);
    world.log_out(Some("ada"), None).await;
    assert!(!world.is_live(&token).await);
}

#[tokio::test]
async fn the_secret_goes_in_the_body_only_where_basic_is_not_offered() {
    let world = World::new();
    world.provider.take_secret_in_body();
    world.sign_up(&key(1), "ada", "ada", None).await;
}

#[tokio::test]
async fn the_key_alone_is_refused() {
    let world = World::new();
    let ada = key(1);
    let profile = json!({ "profile": signed_profile(&ada, "ada", "Ada") });
    let response = world.post("/auth/register", &profile).await;
    response.assert_status(StatusCode::FORBIDDEN);
    assert_code(&response, code::OIDC_REQUIRED);

    world.sign_up(&ada, "ada", "ada", None).await;
    let (nonce, audience) = world.harness.challenge("ada").await;
    let response = world.harness.login(&ada, &nonce, &audience).await;
    response.assert_status(StatusCode::FORBIDDEN);
    assert_code(&response, code::OIDC_REQUIRED);
}

#[tokio::test]
async fn the_provider_login_alone_is_refused() {
    let world = World::new();
    world.sign_up(&key(1), "ada", "ada", None).await;
    let code = world.code("ada", None).await;
    let response = world.login(&key(2), "ada", &code).await;
    response.assert_status(StatusCode::UNAUTHORIZED);
    assert_code(&response, code::UNAUTHORIZED);
}

#[tokio::test]
async fn a_one_time_code_is_single_use_and_tied_to_its_verifier() {
    let world = World::new();
    let ada = key(1);
    let code = world.code("ada", None).await;
    let refused = |response: &kynos::test::TestResponse| {
        response.assert_status(StatusCode::FORBIDDEN);
        assert_code(response, code::OIDC_REQUIRED);
    };
    // Another browser holds the code but not the verifier.
    let mut body = json!({
        "profile": signed_profile(&ada, "ada", "Ada"), "code": code, "verifier": "another",
    });
    refused(&world.post("/auth/oidc/register", &body).await);
    body["verifier"] = json!(world.verifier(&code));
    body["code"] = json!("0".repeat(64));
    refused(&world.post("/auth/oidc/register", &body).await);

    let registered = world.register(&ada, "ada", &code).await;
    registered.assert_status(StatusCode::OK);
    let mut body = world.login_body(&ada, "ada", &code).await;
    body["verifier"] = json!("another");
    refused(&world.post("/auth/oidc/login", &body).await);
    world.token(&ada, "ada", &code).await;
    refused(&world.login(&ada, "ada", &code).await);
}

#[tokio::test]
async fn an_expired_code_or_login_is_refused() {
    let world = World::new();
    let code = world.code("ada", None).await;
    let url = world.start().await;
    {
        let oidc = &mut world.harness.storage.inner.lock().unwrap().oidc;
        oidc.codes[0].expires_at = now();
        oidc.logins[0].0.expires_at = now();
    }
    let response = world.register(&key(1), "ada", &code).await;
    assert_code(&response, code::OIDC_REQUIRED);
    let query = world.provider.approve(&url, "ada", None, &unchanged);
    let response = world.callback(&query).await;
    response.assert_status(StatusCode::BAD_REQUEST);
    assert_code(&response, code::BAD_REQUEST);
}

// ---------------------------------------------------------------------------
// Linking
// ---------------------------------------------------------------------------

#[tokio::test]
async fn one_subject_links_several_keys_and_a_key_one_subject() {
    let world = World::new();
    world.sign_up(&key(1), "ada", "ada", None).await;
    world.sign_up(&key(2), "ada-phone", "ada", None).await;

    let bobs = world.code("bob", None).await;
    let response = world.login(&key(1), "ada", &bobs).await;
    response.assert_status(StatusCode::FORBIDDEN);
    assert_code(&response, code::FORBIDDEN);
    // Registering the same key again is the usual conflict.
    let response = world.register(&key(1), "ada", &bobs).await;
    response.assert_status(StatusCode::CONFLICT);
}

#[tokio::test]
async fn turning_the_provider_on_ends_key_only_sessions_and_links_at_next_sign_in() {
    let before = Harness::new();
    let ada = key(1);
    let old = before.register_and_login(&ada, "ada").await;

    let mut world = World::new();
    let client = support::client(
        oidc_config(),
        std::sync::Arc::clone(&before.storage) as _,
        std::sync::Arc::clone(&world.provider),
    );
    let storage = before.storage;
    world.harness = Harness { client, storage };
    assert!(!world.is_live(&old).await);

    let code = world.code("ada", None).await;
    let token = world.token(&ada, "ada", &code).await;
    assert!(world.is_live(&token).await);
    let code = world.code("bob", None).await;
    let response = world.login(&ada, "ada", &code).await;
    assert_code(&response, code::FORBIDDEN);
}

// ---------------------------------------------------------------------------
// What the provider sends back
// ---------------------------------------------------------------------------

#[tokio::test]
async fn an_id_token_with_anything_wrong_signs_nobody_in() {
    type Break = fn(&mut Value, &mut Value);
    let broken: [(&str, Break); 14] = [
        ("issuer", |_, c| c["iss"] = json!("https://evil.example")),
        ("audience", |_, c| c["aud"] = json!("another")),
        ("extra audience", |_, c| c["aud"] = json!(["crisp", "x"])),
        ("authorized party", |_, c| c["azp"] = json!("another")),
        ("nonce", |_, c| c["nonce"] = json!("another")),
        ("no nonce", |_, c| {
            c.as_object_mut().unwrap().remove("nonce");
        }),
        ("expired", |_, c| c["exp"] = json!(now())),
        ("future", |_, c| c["iat"] = json!(now() + 120)),
        ("subject", |_, c| c["sub"] = json!("")),
        ("session", |_, c| c["sid"] = json!("x".repeat(513))),
        ("none", |h, _| h["alg"] = json!("none")),
        ("hmac", |h, _| h["alg"] = json!("HS256")),
        ("other algorithm", |h, _| h["alg"] = json!("RS256")),
        ("logout token", |h, _| h["typ"] = json!("logout+jwt")),
    ];
    let world = World::new();
    for (what, tweak) in broken {
        let fragment = world.log_in_with("ada", None, &tweak).await;
        assert_eq!(fragment, "oidc_error=failed", "{what}");
    }
    assert!(
        world
            .harness
            .storage
            .inner
            .lock()
            .unwrap()
            .oidc
            .codes
            .is_empty()
    );

    // The provider's own audiences are fine once `azp` names this client.
    let zitadel: Break = |_, c| {
        c["aud"] = json!(["crisp", "project"]);
        c["azp"] = json!("crisp");
    };
    let fragment = world.log_in_with("ada", None, &zitadel).await;
    assert!(fragment.starts_with("oidc_code="), "{fragment}");
}

#[tokio::test]
async fn a_token_signed_by_a_stranger_signs_nobody_in() {
    let world = World::new();
    // The published key id over another key.
    let forged = Key::Ed25519(9).jwt(
        json!({ "kid": Key::Ed25519(1).kid() }),
        &MockProvider::logout_claims(Some("ada"), None),
    );
    let response = world.deliver(&forged).await;
    response.assert_status(StatusCode::BAD_REQUEST);
    let tweak = |header: &mut Value, _: &mut Value| header["kid"] = json!("unpublished");
    let fragment = world.log_in_with("ada", None, &tweak).await;
    assert_eq!(fragment, "oidc_error=failed");
}

#[tokio::test]
async fn state_must_match_and_a_callback_works_once() {
    let world = World::new();
    let url = world.start().await;
    let query = world.provider.approve(&url, "ada", None, &unchanged);
    let mut forged = query.clone();
    forged[0].1 = "another".to_owned();
    for wrong in [&forged[..], &query[1..], &[]] {
        let response = world.callback(wrong).await;
        response.assert_status(StatusCode::BAD_REQUEST);
        assert_code(&response, code::BAD_REQUEST);
    }
    let fragment = world.finish(&query).await;
    assert!(fragment.starts_with("oidc_code="));
    let replay = world.callback(&query).await;
    replay.assert_status(StatusCode::BAD_REQUEST);
    assert_eq!(world.provider.count("/token"), 1, "the replay sent nothing");

    // The provider refuses its own code a second time, under a new login.
    let url = world.start().await;
    let mut replayed = world.provider.approve(&url, "ada", None, &unchanged);
    replayed[1] = query[1].clone();
    assert_eq!(world.finish(&replayed).await, "oidc_error=failed");
}

#[tokio::test]
async fn a_declined_login_says_so_and_another_issuers_answer_is_refused() {
    let world = World::new();
    for (error, expected) in [("access_denied", "denied"), ("server_error", "failed")] {
        let url = world.start().await;
        let mut query = world.provider.approve(&url, "ada", None, &unchanged);
        query[1] = ("error".to_owned(), error.to_owned());
        let fragment = world.finish(&query).await;
        assert_eq!(fragment, format!("oidc_error={expected}"));
    }
    for (issuer, ok) in [("https://evil.example", false), (ISSUER, true)] {
        let url = world.start().await;
        let mut query = world.provider.approve(&url, "ada", None, &unchanged);
        query.push(("iss".to_owned(), issuer.to_owned()));
        let fragment = world.finish(&query).await;
        assert_eq!(fragment.starts_with("oidc_code="), ok, "{issuer}");
    }
    assert_eq!(world.provider.count("/token"), 1);
}

#[tokio::test]
async fn a_callback_without_iss_is_refused_only_where_the_provider_promises_one() {
    for (promised, iss, trusted) in [
        (false, None, true),
        (false, Some(ISSUER), true),
        (true, None, false),
        (true, Some(ISSUER), true),
        (true, Some("https://evil.example"), false),
        (true, Some(""), false),
    ] {
        let world = World::new();
        if promised {
            world.provider.promise_iss();
        }
        let case = format!("promised: {promised}, iss: {iss:?}");
        for declined in [false, true] {
            let url = world.start().await;
            let mut query = world.provider.approve(&url, "ada", None, &unchanged);
            if declined {
                query[1] = ("error".to_owned(), "access_denied".to_owned());
            }
            query.extend(iss.map(|iss| ("iss".to_owned(), iss.to_owned())));
            let fragment = world.finish(&query).await;
            match (trusted, declined) {
                (false, _) => assert_eq!(fragment, "oidc_error=failed", "{case}"),
                (true, true) => assert_eq!(fragment, "oidc_error=denied", "{case}"),
                (true, false) => assert!(fragment.starts_with("oidc_code="), "{case}"),
            }
        }
        // A code that may be another provider's is never sent to ours.
        let sent = world.provider.count("/token");
        assert_eq!(sent, usize::from(trusted), "{case}");
    }
}

#[tokio::test]
async fn a_callback_without_iss_is_not_trusted_while_the_metadata_cannot_be_read() {
    let mut world = World::new();
    world.provider.promise_iss();
    let url = world.start().await;
    let query = world.provider.approve(&url, "ada", None, &unchanged);
    // The browser returns to a replica that has not read the metadata yet.
    world.harness.client = support::client(
        oidc_config(),
        std::sync::Arc::clone(&world.harness.storage) as _,
        std::sync::Arc::clone(&world.provider),
    );
    world.provider.set_down(true);
    assert_eq!(world.finish(&query).await, "oidc_error=unavailable");
    assert_eq!(world.provider.count("/token"), 0);
}

#[tokio::test]
async fn a_login_starts_only_for_the_web_app() {
    let world = World::new();
    let body = json!({ "return_to": "https://evil.example/" });
    let response = world.post("/auth/oidc/start", &body).await;
    response.assert_status(StatusCode::BAD_REQUEST);
    assert_code(&response, code::BAD_REQUEST);
    assert_eq!(world.provider.count("/.well-known/openid-configuration"), 0);
}

// ---------------------------------------------------------------------------
// A server without a provider, and internal failures
// ---------------------------------------------------------------------------

#[tokio::test]
async fn without_a_provider_the_routes_refuse_and_nothing_else_changes() {
    let h = Harness::new();
    let start = json!({ "return_to": RETURN_TO });
    let post = |path: &str, body: &Value| {
        let request = h.client.post(&format!("/api/v1/auth/oidc/{path}"));
        request.json(body).send()
    };
    let register = json!({ "profile": "00", "code": "c", "verifier": "v" });
    let login = json!({ "nonce": "00", "signature": "00", "code": "c", "verifier": "v" });
    let callback = h.client.get("/api/v1/auth/oidc/callback").send();
    let logout = h.client.post("/api/v1/auth/oidc/backchannel-logout");
    let logout = logout.form(&[("logout_token", "x")]).send();
    for response in [
        post("start", &start).await,
        post("register", &register).await,
        post("login", &login).await,
        callback.await,
        logout.await,
    ] {
        response.assert_status(StatusCode::BAD_REQUEST);
        assert_code(&response, code::BAD_REQUEST);
    }
    let info: Value = h.client.get("/api/v1/server-info").send().await.json();
    assert_eq!(info["oidc_sign_in"], false);
    assert_eq!(info["reads_need_account"], false);
}

#[tokio::test]
async fn a_configured_provider_that_was_never_connected_fails_closed() {
    let h = Harness::with_config(oidc_config());
    let start = json!({ "return_to": RETURN_TO });
    let request = h.client.post("/api/v1/auth/oidc/start").json(&start);
    let response = request.send().await;
    response.assert_status(StatusCode::INTERNAL_SERVER_ERROR);
    let info: Value = h.client.get("/api/v1/server-info").send().await.json();
    assert_eq!(info["oidc_sign_in"], true);
    let profile = json!({ "profile": signed_profile(&key(1), "ada", "Ada") });
    let request = h.client.post("/api/v1/auth/register").json(&profile);
    request.send().await.assert_status(StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn a_failed_session_lookup_is_not_a_refusal() {
    let world = World::new();
    let token = world.sign_up(&key(1), "ada", "ada", None).await;
    let storage = &world.harness.storage;
    storage.inject("valid_linked_session", Fault::Db);
    let sessions = world.harness.client.get("/api/v1/auth/sessions");
    let response = sessions.bearer(&token).send().await;
    response.assert_status(StatusCode::INTERNAL_SERVER_ERROR);
    storage.heal();
    assert!(world.is_live(&token).await);
}
