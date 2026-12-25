//! Logout tokens (OpenID Connect Back-Channel Logout 1.0 §2.4 and §2.6): the
//! token's parts, and every check of its claims that needs no signature.
//!
//! The library's ID-token verifier cannot read one: a logout token may carry
//! `sid` without `sub`, and must not carry a `nonce`.

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use serde::Deserialize;
use serde_json::{Map, Value};

use super::MAX_ID_BYTES;
use super::keys::{SigningAlg, allowed_algorithms};

/// The member `events` must carry, naming this token a logout token.
pub const LOGOUT_EVENT: &str = "http://schemas.openid.net/event/backchannel-logout";
/// The largest logout token read, in bytes: a 3.3 KB ML-DSA-65 signature
/// leaves ample room for claims.
const MAX_TOKEN_BYTES: usize = 64 * 1024;
/// How far the provider's clock may run from this server's, in seconds.
pub(super) const CLOCK_SKEW_SECS: i64 = 60;

/// Which sessions a valid logout token ends.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LogoutToken {
    /// The user, when named.
    pub sub: Option<String>,
    /// The provider session, when named.
    pub sid: Option<String>,
    /// The token's unique id, refused a second time.
    pub jti: String,
    /// When the token stops being acceptable (epoch seconds), skew included.
    pub expires_at: i64,
}

/// The JOSE header members Crisp reads.
#[derive(Debug, Deserialize)]
struct Header {
    /// The signature algorithm.
    alg: SigningAlg,
    /// The signing key's id.
    kid: Option<String>,
    /// The token's type.
    typ: Option<String>,
    /// Extensions the reader must understand; Crisp understands none.
    crit: Option<Value>,
}

/// `aud`: one audience, or several.
#[derive(Debug, Deserialize)]
#[serde(untagged)]
enum Audience {
    /// One.
    One(String),
    /// Several.
    Many(Vec<String>),
}

/// The claims of a logout token.
#[derive(Debug, Deserialize)]
struct Claims {
    /// The issuer.
    iss: String,
    /// The audience.
    aud: Audience,
    /// When it was issued (epoch seconds).
    iat: f64,
    /// When it expires (epoch seconds).
    exp: f64,
    /// Its unique id.
    jti: String,
    /// The events it reports.
    events: Map<String, Value>,
    /// The user.
    sub: Option<String>,
    /// The provider session.
    sid: Option<String>,
}

/// A logout token whose signature nobody has checked yet.
#[derive(Debug)]
pub(super) struct Unverified<'t> {
    /// The algorithm its header names, already on the allowlist.
    pub alg: SigningAlg,
    /// The key its header names.
    pub kid: Option<String>,
    /// What the signature covers.
    pub message: &'t [u8],
    /// The signature.
    pub signature: Vec<u8>,
    /// Its claims.
    claims: Claims,
}

/// Decodes one base64url part of a token.
fn part(encoded: &str, name: &str) -> Result<Vec<u8>, String> {
    URL_SAFE_NO_PAD
        .decode(encoded)
        .map_err(|_| format!("the {name} is not base64url"))
}

impl<'t> Unverified<'t> {
    /// Splits `token` into its parts and checks its header.
    pub fn parse(token: &'t str) -> Result<Self, String> {
        if token.len() > MAX_TOKEN_BYTES {
            return Err("the token is too large".to_owned());
        }
        let malformed = || "the token is not a signed JWT".to_owned();
        let (signed, signature) = token.rsplit_once('.').ok_or_else(malformed)?;
        let (header, payload) = signed.split_once('.').ok_or_else(malformed)?;
        let header: Header = serde_json::from_slice(&part(header, "header")?)
            .map_err(|e| format!("unreadable header: {e}"))?;
        if !allowed_algorithms().contains(&header.alg) {
            return Err(format!("the algorithm {:?} is not allowed", header.alg));
        }
        if header.crit.is_some() {
            return Err("the token has critical extensions".to_owned());
        }
        // §2.4 recommends `logout+jwt`; providers written before that send
        // `JWT` or nothing. Any other type is a token for another purpose.
        if let Some(typ) = &header.typ {
            let typ = typ.to_ascii_lowercase();
            let typ = typ.strip_prefix("application/").unwrap_or(&typ);
            if !matches!(typ, "logout+jwt" | "jwt") {
                return Err(format!("the token's type is {typ:?}"));
            }
        }
        let payload = part(payload, "payload")?;
        let members: Map<String, Value> =
            serde_json::from_slice(&payload).map_err(|e| format!("unreadable claims: {e}"))?;
        // An ID token carries one; §2.4 forbids it here, whatever its value.
        if members.contains_key("nonce") {
            return Err("a logout token must not carry a nonce".to_owned());
        }
        let claims = serde_json::from_value(Value::Object(members))
            .map_err(|e| format!("unreadable claims: {e}"))?;
        Ok(Self {
            alg: header.alg,
            kid: header.kid,
            message: signed.as_bytes(),
            signature: part(signature, "signature")?,
            claims,
        })
    }

    /// Checks the claims against this client at `now` (epoch seconds).
    pub fn check(&self, issuer: &str, client_id: &str, now: i64) -> Result<LogoutToken, String> {
        let claims = &self.claims;
        if claims.iss != issuer {
            return Err(format!("the issuer is {:?}", claims.iss));
        }
        let addressed = match &claims.aud {
            Audience::One(aud) => aud == client_id,
            Audience::Many(auds) => auds.iter().any(|aud| aud == client_id),
        };
        if !addressed {
            return Err("the audience is another client".to_owned());
        }
        // `NumericDate` may be fractional; whole seconds are enough here, and
        // the cast saturates.
        #[allow(clippy::cast_possible_truncation)]
        let (iat, exp) = (claims.iat as i64, claims.exp as i64);
        if iat > now.saturating_add(CLOCK_SKEW_SECS) {
            return Err("the token was issued in the future".to_owned());
        }
        let expires_at = exp.saturating_add(CLOCK_SKEW_SECS);
        if expires_at <= now {
            return Err("the token has expired".to_owned());
        }
        if !claims
            .events
            .get(LOGOUT_EVENT)
            .is_some_and(Value::is_object)
        {
            return Err("the token reports no logout event".to_owned());
        }
        if claims.sub.is_none() && claims.sid.is_none() {
            return Err("the token names neither a subject nor a session".to_owned());
        }
        for id in [Some(&claims.jti), claims.sub.as_ref(), claims.sid.as_ref()] {
            if id.is_some_and(|id| id.is_empty() || id.len() > MAX_ID_BYTES) {
                return Err("an identifier is empty or too long".to_owned());
            }
        }
        Ok(LogoutToken {
            sub: claims.sub.clone(),
            sid: claims.sid.clone(),
            jti: claims.jti.clone(),
            expires_at,
        })
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    const NOW: i64 = 1_800_000_000;

    fn token(header: &Value, claims: &Value) -> String {
        let part = |value: &Value| URL_SAFE_NO_PAD.encode(value.to_string());
        format!("{}.{}.{}", part(header), part(claims), "c2ln")
    }

    fn claims() -> Value {
        json!({
            "iss": "https://id.example", "aud": "crisp", "iat": NOW, "exp": NOW + 120,
            "jti": "j1", "events": { LOGOUT_EVENT: {} }, "sub": "ada", "sid": "s1",
        })
    }

    fn check(claims: &Value) -> Result<LogoutToken, String> {
        let token = token(&json!({ "alg": "EdDSA", "typ": "logout+jwt" }), claims);
        Unverified::parse(&token)?.check("https://id.example", "crisp", NOW)
    }

    /// [`claims`] with `name` set to `value`, or removed for `null`.
    fn with(name: &str, value: Value) -> Value {
        let mut claims = claims();
        let members = claims.as_object_mut().unwrap();
        members.remove(name);
        if !value.is_null() {
            members.insert(name.to_owned(), value);
        }
        claims
    }

    #[test]
    fn a_complete_token_names_what_to_end() {
        let expected = LogoutToken {
            sub: Some("ada".to_owned()),
            sid: Some("s1".to_owned()),
            jti: "j1".to_owned(),
            expires_at: NOW + 180,
        };
        assert_eq!(check(&claims()), Ok(expected));
        assert!(check(&with("aud", json!(["other", "crisp"]))).is_ok());
        assert!(check(&with("sid", Value::Null)).is_ok());
        assert!(check(&with("sub", Value::Null)).is_ok());
    }

    #[test]
    fn each_required_claim_is_checked() {
        let refused = [
            ("iss", json!("https://evil.example")),
            ("iss", Value::Null),
            ("aud", json!("other")),
            ("aud", json!([])),
            ("aud", Value::Null),
            ("iat", json!(NOW + 61)),
            ("iat", Value::Null),
            ("exp", json!(NOW - 60)),
            ("exp", Value::Null),
            ("jti", Value::Null),
            ("jti", json!("")),
            ("sub", json!("x".repeat(MAX_ID_BYTES + 1))),
            ("events", Value::Null),
            ("events", json!({})),
            ("events", json!({ LOGOUT_EVENT: true })),
            ("nonce", json!("n")),
        ];
        for (name, value) in refused {
            assert!(check(&with(name, value.clone())).is_err(), "{name}={value}");
        }
        let mut anonymous = with("sub", Value::Null);
        anonymous.as_object_mut().unwrap().remove("sid");
        assert!(check(&anonymous).is_err());
        // A present null is still a nonce.
        let mut null_nonce = claims();
        null_nonce["nonce"] = Value::Null;
        assert!(check(&null_nonce).is_err());
        // The clocks may differ by a minute.
        assert!(check(&with("iat", json!(NOW + 60))).is_ok());
        assert!(check(&with("exp", json!(NOW - 59))).is_ok());
    }

    #[test]
    fn the_header_is_checked_before_anything_is_verified() {
        for header in [
            json!({ "alg": "none" }),
            json!({ "alg": "HS256" }),
            json!({ "alg": "ES512" }),
            json!({ "alg": "future" }),
            json!({}),
            json!({ "alg": "EdDSA", "typ": "at+jwt" }),
            json!({ "alg": "EdDSA", "crit": ["b64"] }),
        ] {
            let token = token(&header, &claims());
            assert!(Unverified::parse(&token).is_err(), "{header}");
        }
        for typ in ["JWT", "logout+jwt", "application/logout+jwt"] {
            let token = token(&json!({ "alg": "EdDSA", "typ": typ }), &claims());
            assert!(Unverified::parse(&token).is_ok(), "{typ}");
        }
        for bad in ["", "a.b", "!.!.!", &"a".repeat(MAX_TOKEN_BYTES + 1)] {
            assert!(Unverified::parse(bad).is_err());
        }
    }
}
