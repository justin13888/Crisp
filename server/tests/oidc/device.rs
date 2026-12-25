//! An agent device and what its owner does about it, over [`World`].

#![allow(dead_code)] // Each test binary uses a different subset.

use crisp_core::identity::key_fingerprint;
use crisp_core::sign::{SecretKeySet, device_login_message};
use kynos::http::StatusCode;
use kynos::test::TestResponse;
use serde_json::{Value, json};

use super::World;

/// An agent on some machine: the account's key and its own.
pub struct Agent<'a> {
    pub identity: &'a SecretKeySet,
    pub key: SecretKeySet,
    pub username: String,
}

impl<'a> Agent<'a> {
    /// The agent of `username`, whose device key is of `seed`.
    pub fn new(identity: &'a SecretKeySet, username: &str, seed: u8) -> Self {
        Self {
            identity,
            key: SecretKeySet::from_seed(&[seed; 32]),
            username: username.to_owned(),
        }
    }

    /// The device's fingerprint.
    pub fn fingerprint(&self) -> [u8; 32] {
        key_fingerprint(&self.key.public_keyset()).unwrap()
    }

    /// The device's id.
    pub fn id(&self) -> String {
        hex::encode(self.fingerprint())
    }

    /// The body that answers a fresh challenge.
    pub async fn body(&self, world: &World) -> Value {
        let (nonce, audience) = world.harness.challenge(&self.username).await;
        self.answer(&nonce, &audience, &self.fingerprint())
    }

    /// The body that answers `nonce` for `audience`, both signatures naming
    /// `device`.
    pub fn answer(&self, nonce: &str, audience: &str, device: &[u8; 32]) -> Value {
        let bytes = hex::decode(nonce).unwrap();
        let message = device_login_message(audience, &bytes, device).unwrap();
        let key = self.key.public_keyset();
        json!({
            "nonce": nonce,
            "device_name": "laptop",
            "device_key": {
                "ed25519": hex::encode(key.ed25519),
                "ml_dsa_65": hex::encode(key.ml_dsa_65),
            },
            "signature": hex::encode(self.identity.sign(&message).unwrap()),
            "device_signature": hex::encode(self.key.sign(&message).unwrap()),
        })
    }

    /// Signs in.
    pub async fn sign_in(&self, world: &World) -> TestResponse {
        let body = self.body(world).await;
        world.post("/auth/devices/login", &body).await
    }

    /// Signs in as a device nobody approved; its code.
    pub async fn code(&self, world: &World) -> String {
        let response = self.sign_in(world).await;
        response.assert_status(StatusCode::OK);
        let body: Value = response.json();
        assert_eq!(body["session"], Value::Null);
        body["approval"]["code"]
            .as_str()
            .expect("a code")
            .to_owned()
    }

    /// Signs in as an approved device; its session token.
    pub async fn token(&self, world: &World) -> String {
        let response = self.sign_in(world).await;
        response.assert_status(StatusCode::OK);
        let body: Value = response.json();
        assert_eq!(body["approval"], Value::Null);
        let token = body["session"]["token"].as_str();
        token.expect("a session").to_owned()
    }

    /// Asks for approval and gets it from `owner`'s session; the token of
    /// the sign-in that follows.
    pub async fn approved(&self, world: &World, owner: &str) -> String {
        let code = self.code(world).await;
        let response = world.approve(owner, &code, &self.id()).await;
        response.assert_status(StatusCode::OK);
        self.token(world).await
    }
}

impl World {
    /// Posts `body` to `path` with the session `token`.
    pub async fn post_as(&self, token: &str, path: &str, body: &Value) -> TestResponse {
        let post = self.harness.client.post(&format!("/api/v1{path}"));
        post.bearer(token).json(body).send().await
    }

    /// Asks which device `code` belongs to.
    pub async fn review(&self, token: &str, code: &str) -> TestResponse {
        let body = json!({ "code": code });
        self.post_as(token, "/auth/devices/review", &body).await
    }

    /// Approves the device `id` with `code`.
    pub async fn approve(&self, token: &str, code: &str, id: &str) -> TestResponse {
        let body = json!({ "code": code, "id": id });
        self.post_as(token, "/auth/devices/approve", &body).await
    }

    /// Lists the approved devices.
    pub async fn devices(&self, token: &str) -> TestResponse {
        let list = self.harness.client.get("/api/v1/auth/devices");
        list.bearer(token).send().await
    }

    /// Removes the device `id`.
    pub async fn remove(&self, token: &str, id: &str) -> TestResponse {
        let path = format!("/api/v1/auth/devices/{id}");
        let delete = self.harness.client.delete(&path);
        delete.bearer(token).send().await
    }
}
