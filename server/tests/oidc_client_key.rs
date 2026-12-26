//! Sign-in with a client key through a provider that enforces FAPI 2.0, and
//! what happens where the provider does not support it.

mod common;
#[path = "oidc/support.rs"]
mod support;

use std::sync::Arc;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use common::now;
use crisp_server::config::Config;
use crisp_server::oidc::{Provider, Transport};
use kynos::http::StatusCode;
use openidconnect::url::form_urlencoded;
use openidconnect::{HttpRequest, http};
use serde_json::{Value, json};
use support::provider::strict::{ASSERTION_TYPE, CLIENT, Nonces};
use support::provider::{CLIENT_ID, CLIENT_SECRET, ISSUER, Key, MockProvider, REDIRECT_URL};
use support::{RETURN_TO, World, client_key_config, key, oidc_config, unchanged};

/// Changes a discovery document or an assertion's claims.
type Tweak = fn(&mut Value);
/// Changes a proof's header and claims.
type JwtTweak = fn(&mut Value, &mut Value);

/// The query a strict provider sends the browser of the login at `url` back
/// with: it always names itself.
fn approve(world: &World, url: &str) -> Vec<(String, String)> {
    let mut query = world.provider.approve(url, "ada", None, &unchanged);
    query.push(("iss".to_owned(), ISSUER.to_owned()));
    query
}

/// A whole login; the fragment the web app reads.
async fn log_in(world: &World) -> String {
    let url = world.start().await;
    world.finish(&approve(world, &url)).await
}

/// The status of an attempt to start a login.
async fn start_status(world: &World) -> StatusCode {
    let body = json!({ "return_to": RETURN_TO });
    world.post("/auth/oidc/start", &body).await.status()
}

// ---------------------------------------------------------------------------
// The server, against the strict provider
// ---------------------------------------------------------------------------

#[tokio::test]
async fn a_client_key_signs_a_user_in_through_a_strict_provider() {
    let world = World::strict();
    let ada = key(1);
    let fragment = log_in(&world).await;
    let code = fragment.strip_prefix("oidc_code=").expect("a code");
    let registered = world.register(&ada, "ada", code).await;
    registered.assert_status(StatusCode::OK);
    let token = world.token(&ada, "ada", code).await;
    assert!(world.is_live(&token).await);
    assert_eq!(world.provider.count("/par"), 1);
    assert_eq!(world.provider.count("/token"), 1);

    // Each login proves itself with a key of its own.
    assert!(log_in(&world).await.starts_with("oidc_code="));
    let keys = world.provider.strictly(|strict| strict.proof_keys.clone());
    assert_eq!(keys.len(), 2);
    assert_ne!(keys[0], keys[1]);
}

#[tokio::test]
async fn a_wanted_nonce_is_sent_once() {
    for (nonces, expected, requests) in [
        (Nonces::On, "oidc_code=", 2),
        (Nonces::Rejected, "oidc_error=failed", 2),
        (Nonces::Withheld, "oidc_error=failed", 1),
    ] {
        let world = World::strict();
        world.provider.strictly(|strict| strict.nonces = nonces);
        let fragment = log_in(&world).await;
        assert!(fragment.starts_with(expected), "{nonces:?}: {fragment}");
        assert_eq!(world.provider.count("/token"), requests, "{nonces:?}");
    }
}

#[tokio::test]
async fn a_refused_code_is_not_sent_again_even_where_a_nonce_came_with_the_refusal() {
    let world = World::strict();
    world
        .provider
        .strictly(|strict| strict.nonces = Nonces::Offered);
    let url = world.start().await;
    let mut query = approve(&world, &url);
    query[1].1 = "another".to_owned();
    assert_eq!(world.finish(&query).await, "oidc_error=failed");
    assert_eq!(world.provider.count("/token"), 1);
}

#[tokio::test]
async fn a_callback_must_name_the_issuer_even_where_the_provider_does_not_promise_it() {
    let world = World::strict();
    for iss in [None, Some("https://evil.example")] {
        let url = world.start().await;
        let mut query = approve(&world, &url);
        query.pop();
        query.extend(iss.map(|iss| ("iss".to_owned(), iss.to_owned())));
        assert_eq!(world.finish(&query).await, "oidc_error=failed", "{iss:?}");
    }
    assert_eq!(world.provider.count("/token"), 0);
}

#[tokio::test]
async fn a_login_does_not_start_when_the_push_fails() {
    let world = World::strict();
    world.provider.strictly(|strict| strict.unregistered = true);
    assert_eq!(start_status(&world).await, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(world.provider.count("/par"), 1);

    world
        .provider
        .strictly(|strict| strict.unregistered = false);
    assert_eq!(start_status(&world).await, StatusCode::OK);
    world.provider.set_down(true);
    assert_eq!(start_status(&world).await, StatusCode::SERVICE_UNAVAILABLE);
}

#[tokio::test]
async fn a_provider_that_lacks_something_is_refused_by_name() {
    let lacking: [(&str, Tweak); 5] = [
        ("token_endpoint_auth_methods_supported", |m| {
            m["token_endpoint_auth_methods_supported"] = json!(["client_secret_basic"]);
        }),
        ("token_endpoint_auth_signing_alg_values_supported", |m| {
            m["token_endpoint_auth_signing_alg_values_supported"] = json!(["ES256", "PS256"]);
        }),
        ("token_endpoint_auth_signing_alg_values_supported", |m| {
            let field = "token_endpoint_auth_signing_alg_values_supported";
            m.as_object_mut().unwrap().remove(field);
        }),
        ("dpop_signing_alg_values_supported", |m| {
            m["dpop_signing_alg_values_supported"] = json!(["ES256"]);
        }),
        ("pushed_authorization_request_endpoint", |m| {
            let field = "pushed_authorization_request_endpoint";
            m.as_object_mut().unwrap().remove(field);
        }),
    ];
    for (field, describe) in lacking {
        let world = World::strict();
        world.provider.describe(describe);
        // At startup, and at a sign-in where the check at startup could not
        // read the metadata.
        let error = preflight(client_key_config(), &world.provider).await;
        let error = error.unwrap_err();
        assert!(error.contains(field), "{error}");
        assert!(error.contains("CRISP_OIDC_CLIENT_KEY"), "{error}");
        let status = start_status(&world).await;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{field}");
        assert_eq!(world.provider.count("/par"), 0, "{field}");
    }
}

/// What the check at startup says of `provider`.
async fn preflight(config: Config, provider: &Arc<MockProvider>) -> Result<(), String> {
    let options = config.oidc.expect("a provider");
    let provider = Provider::new(options, Arc::clone(provider) as _);
    provider.preflight().await.map_err(|e| e.to_string())
}

#[tokio::test]
async fn the_startup_check_passes_a_strict_provider_and_one_that_is_down() {
    let world = World::strict();
    let discovery = "/.well-known/openid-configuration";
    assert_eq!(
        preflight(client_key_config(), &world.provider).await,
        Ok(())
    );
    assert_eq!(world.provider.count(discovery), 1);
    // A client secret needs nothing of the provider at startup.
    assert_eq!(preflight(oidc_config(), &world.provider).await, Ok(()));
    assert_eq!(world.provider.count(discovery), 1);
    world.provider.set_down(true);
    assert_eq!(
        preflight(client_key_config(), &world.provider).await,
        Ok(())
    );
}

#[tokio::test]
async fn a_client_secret_does_not_get_past_a_strict_provider() {
    let world = World::new();
    world.provider.enforce_fapi();
    let body = json!({ "return_to": RETURN_TO });
    let response = world.post("/auth/oidc/start", &body).await;
    response.assert_status(StatusCode::OK);
    let body: Value = response.json();
    let url = body["authorization_url"].as_str().unwrap();
    let refusal = world.provider.parameters(url).unwrap_err();
    assert!(refusal.contains("not a pushed request"), "{refusal}");
}

// ---------------------------------------------------------------------------
// The strict provider itself: a mock that accepts anything proves nothing
// ---------------------------------------------------------------------------

/// The assertion the client would send, changed by `tweak`.
fn assertion(tweak: Tweak) -> String {
    let mut claims = json!({
        "iss": CLIENT_ID, "sub": CLIENT_ID, "aud": ISSUER, "exp": now() + 60,
        "jti": crisp_server::util::random_token(),
    });
    tweak(&mut claims);
    CLIENT.jwt(json!({}), &claims)
}

/// The proof the client would send to the token endpoint, changed by `tweak`.
fn proof(tweak: JwtTweak) -> String {
    let signer = Key::Ed25519(77);
    let mut jwk = signer.jwk();
    jwk.as_object_mut().unwrap().retain(|name, _| name != "kid");
    let mut header = json!({ "typ": "dpop+jwt", "jwk": jwk });
    let mut claims = json!({
        "htm": "POST", "htu": format!("{ISSUER}/token"), "iat": now(),
        "jti": crisp_server::util::random_token(),
    });
    tweak(&mut header, &mut claims);
    signer.jwt(header, &claims)
}

/// Posts a form with `assertion`, `extra`, and `headers` to `path`; the
/// status and the reason.
async fn send(
    provider: &MockProvider,
    path: &str,
    assertion: &str,
    extra: &[(&str, &str)],
    headers: &[(&str, &str)],
) -> (u16, String) {
    let body = form_urlencoded::Serializer::new(String::new())
        .append_pair("grant_type", "authorization_code")
        .append_pair("redirect_uri", REDIRECT_URL)
        .append_pair("code", "unknown")
        .append_pair("client_assertion_type", ASSERTION_TYPE)
        .append_pair("client_assertion", assertion)
        .extend_pairs(extra)
        .finish();
    let mut request = http::Request::post(format!("{ISSUER}{path}"));
    for (name, value) in headers {
        request = request.header(*name, *value);
    }
    let request: HttpRequest = request.body(body.into_bytes()).unwrap();
    let response = provider.send(request).await.unwrap();
    let body: Value = serde_json::from_slice(response.body()).unwrap();
    let why = body["error_description"].as_str().unwrap_or_default();
    (response.status().as_u16(), why.to_owned())
}

#[tokio::test]
async fn the_strict_provider_refuses_every_client_but_the_key_holder() {
    let world = World::strict();
    let provider = &*world.provider;
    let good = assertion(|_| {});
    assert_eq!(send(provider, "/par", &good, &[], &[]).await.0, 201);
    let refused = |why: &str| (401, why.to_owned());
    // The same assertion again.
    let answer = send(provider, "/par", &good, &[], &[]).await;
    assert_eq!(answer, refused("jti"));

    let tweaks: [(&str, Tweak); 6] = [
        ("aud", |c| c["aud"] = json!(format!("{ISSUER}/token"))),
        ("aud", |c| c["aud"] = json!([ISSUER])),
        ("iss or sub", |c| c["sub"] = json!("another")),
        ("exp", |c| c["exp"] = json!(now())),
        ("exp", |c| c["exp"] = json!(now() + 600)),
        ("jti", |c| c["jti"] = json!("")),
    ];
    for (why, tweak) in tweaks {
        let answer = send(provider, "/par", &assertion(tweak), &[], &[]).await;
        assert_eq!(answer, refused(why));
    }
    let stranger = Key::Ed25519(9).jwt(json!({}), &json!({ "aud": ISSUER }));
    let answer = send(provider, "/par", &stranger, &[], &[]).await;
    assert_eq!(answer, refused("signature"));

    let secret = [("client_secret", CLIENT_SECRET)];
    let answer = send(provider, "/par", &assertion(|_| {}), &secret, &[]).await;
    assert_eq!(answer, refused("a client secret"));
    let basic = STANDARD.encode(format!("{CLIENT_ID}:{CLIENT_SECRET}"));
    let basic = [("authorization", &*format!("Basic {basic}"))];
    let answer = send(provider, "/token", &assertion(|_| {}), &[], &basic).await;
    assert_eq!(answer, refused("a client secret"));
}

#[tokio::test]
async fn the_strict_provider_refuses_a_missing_or_invalid_proof() {
    let world = World::strict();
    let provider = &*world.provider;
    let refused = |why: &str| (400, why.to_owned());
    let answer = send(provider, "/token", &assertion(|_| {}), &[], &[]).await;
    assert_eq!(answer, refused("not one proof"));

    let good = proof(|_, _| {});
    let header = [("dpop", &*good)];
    let answer = send(provider, "/token", &assertion(|_| {}), &[], &header).await;
    assert_eq!(answer, refused(""), "the proof is fine, the code is not");
    let answer = send(provider, "/token", &assertion(|_| {}), &[], &header).await;
    assert_eq!(answer, refused("jti"));

    let tweaks: [(&str, JwtTweak); 6] = [
        ("header", |h, _| h["typ"] = json!("JWT")),
        ("header", |h, _| h["jwk"]["d"] = json!("private")),
        ("signature", |h, _| h["jwk"] = Key::Ed25519(9).jwk()),
        ("htm or htu", |_, c| c["htm"] = json!("GET")),
        ("htm or htu", |_, c| {
            c["htu"] = json!(format!("{ISSUER}/par"))
        }),
        ("iat", |_, c| c["iat"] = json!(now() - 60)),
    ];
    for (why, tweak) in tweaks {
        let proof = proof(tweak);
        let header = [("dpop", &*proof)];
        let answer = send(provider, "/token", &assertion(|_| {}), &[], &header).await;
        assert_eq!(answer, refused(why));
    }
}
