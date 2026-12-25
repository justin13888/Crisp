//! Signing in to a server that also asks for a login at its OpenID Connect
//! provider: start there, then redeem the one-time code it sends back
//! together with the key.

use reqwest::Url;
use serde::{Deserialize, Serialize};
use tsify::Tsify;
use wasm_bindgen::prelude::*;
use wasm_bindgen_futures::future_to_promise;

use super::problem::{self, server_failure};
use super::{CrispServer, Session};
use crate::api::types;
use crate::boundary::{encode_hex, failure, to_js};

/// A login begun at the server's provider.
#[derive(Serialize, Deserialize, Tsify)]
pub struct OidcLogin {
    /// The provider page to send the browser to.
    pub authorization_url: String,
    /// The secret to keep in this browser: the one-time code it comes back
    /// with is good only together with it.
    pub verifier: String,
}

/// Whether the browser may be sent to `url`: a web page, not a script or a
/// file a hostile server would like opened with the app's authority.
fn is_web_page(url: &str) -> bool {
    Url::parse(url).is_ok_and(|url| matches!(url.scheme(), "https" | "http"))
}

#[wasm_bindgen]
impl CrispServer {
    /// Begins a login at the server's provider. The browser comes back to
    /// `returnTo` with `#oidc_code=…` to redeem, or `#oidc_error=…`.
    #[wasm_bindgen(js_name = oidcStart, unchecked_return_type = "Promise<OidcLogin>")]
    pub fn oidc_start(&self, return_to: &str) -> js_sys::Promise {
        let client = self.client();
        let return_to = return_to.to_owned();
        future_to_promise(async move {
            let login = client?
                .oidc_start(&types::OidcStartRequest { return_to })
                .await
                .map_err(|e| server_failure!("starting the sign-in", &e))?
                .into_inner();
            if !is_web_page(&login.authorization_url) {
                let refused = "the server named a sign-in page that is no web address";
                return Err(failure(refused, None, None));
            }
            to_js(&OidcLogin {
                authorization_url: login.authorization_url,
                verifier: login.verifier,
            })
        })
    }

    /// Registers an account from `Signer.signProfile` bytes for the login
    /// `code` and `verifier` stand for; resolves to the account's `usr…` id.
    /// The code stays good for `oidcLogin`.
    #[wasm_bindgen(js_name = oidcRegister, unchecked_return_type = "Promise<string>")]
    pub fn oidc_register(
        &self,
        signed_profile: &[u8],
        code: &str,
        verifier: &str,
    ) -> js_sys::Promise {
        let client = self.client();
        let request = types::OidcRegisterRequest {
            profile: encode_hex(signed_profile),
            code: code.to_owned(),
            verifier: verifier.to_owned(),
        };
        future_to_promise(async move {
            let response = client?
                .oidc_register(&request)
                .await
                .map_err(|e| server_failure!("registering", &e))?;
            Ok(response.into_inner().usr_id.into())
        })
    }

    /// Exchanges a signed challenge and the login `code` and `verifier`
    /// stand for, which it spends, for a session. Rejects with code
    /// `oidc-required` (403) when the login is no longer good, and
    /// `forbidden` (403) when the key belongs to another of the provider's
    /// users.
    #[wasm_bindgen(js_name = oidcLogin, unchecked_return_type = "Promise<Session>")]
    pub fn oidc_login(
        &self,
        nonce: &str,
        signature: &[u8],
        code: &str,
        verifier: &str,
    ) -> js_sys::Promise {
        let client = self.client();
        let request = types::OidcLoginRequest {
            nonce: nonce.to_owned(),
            signature: encode_hex(signature),
            code: code.to_owned(),
            verifier: verifier.to_owned(),
        };
        future_to_promise(async move {
            let session = client?
                .oidc_login(&request)
                .await
                .map_err(|e| server_failure!("signing in", &e))?
                .into_inner();
            to_js(&Session {
                user_id: session.usr_id,
                token: session.token,
                expires_at: session.expires_at,
            })
        })
    }
}

#[cfg(test)]
mod tests {
    use super::is_web_page;
    use crate::api::types::ServerInfo;

    /// The body a server predating `CRISP_OIDC_ISSUER` sends still reads.
    #[test]
    fn a_server_that_names_neither_mode_still_decodes() {
        let info: ServerInfo = serde_json::from_value(serde_json::json!({
            "api_versions": ["v1"],
            "core_version": "0.1.0",
            "format_version": { "current": 1, "min_supported": 1, "max_supported": 1 },
            "platform_keys": [],
        }))
        .expect("decodes");
        assert_eq!((info.oidc_sign_in, info.reads_need_account), (None, None));
    }

    #[test]
    fn a_sign_in_page_is_a_web_address() {
        assert!(is_web_page("https://id.example/authorize?client_id=crisp"));
        assert!(is_web_page("http://127.0.0.1:8080/authorize"));
        for bad in ["javascript:alert(1)", "data:text/html,x", "/authorize", ""] {
            assert!(!is_web_page(bad), "{bad}");
        }
    }
}
