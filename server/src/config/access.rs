//! Who may sign in and who may read: the OpenID Connect provider
//! (`CRISP_OIDC_*`) and the read-access mode (`CRISP_READ_ACCESS`).

use std::fmt;

use eyre::{Context, eyre};
use openidconnect::url::{Host, Url};
use openidconnect::{ClientId, ClientSecret, IssuerUrl, RedirectUrl};

use super::parse::parse_positive;
use crate::oidc::ClientKey;
use crate::storage::Validity;

/// The default lifetime of a session signed in through the provider: 24 hours.
pub const DEFAULT_OIDC_SESSION_TTL_SECS: i64 = 24 * 60 * 60;

/// The default lifetime of an approved device's session: one hour.
pub const DEFAULT_DEVICE_SESSION_TTL_SECS: i64 = 60 * 60;
/// How long a device's approval outlasts its owner's last sign-in through
/// the provider by default: 30 days.
pub const DEFAULT_DEVICE_APPROVAL_TTL_SECS: i64 = 30 * 24 * 60 * 60;

/// What the configured redirect URL's path must end with: the callback route.
const CALLBACK_PATH: &str = "/auth/oidc/callback";

/// How this server proves to the provider that it is its client.
#[derive(Debug, Clone)]
pub enum ClientAuth {
    /// A shared secret (`CRISP_OIDC_CLIENT_SECRET`).
    Secret(ClientSecret),
    /// An Ed25519 key (`CRISP_OIDC_CLIENT_KEY`), used the way a provider that
    /// enforces FAPI 2.0 requires.
    Key(ClientKey),
}

/// The OpenID Connect provider every sign-in goes through.
#[derive(Debug, Clone)]
pub struct OidcOptions {
    /// The issuer identifier (`CRISP_OIDC_ISSUER`), exactly as the provider
    /// writes it in `iss`.
    pub issuer: IssuerUrl,
    /// This server's client id (`CRISP_OIDC_CLIENT_ID`).
    pub client_id: ClientId,
    /// This server's client secret or key; its `Debug` form shows neither.
    pub client_auth: ClientAuth,
    /// The public URL of `GET /auth/oidc/callback`
    /// (`CRISP_OIDC_REDIRECT_URL`), as registered at the provider.
    pub redirect_url: RedirectUrl,
    /// How long a session lasts, in seconds (`CRISP_OIDC_SESSION_TTL_SECS`).
    pub session_ttl_secs: i64,
    /// How long an approved device's session lasts, in seconds
    /// (`CRISP_DEVICE_SESSION_TTL_SECS`).
    pub device_session_ttl_secs: i64,
    /// How long a device stays approved after its owner's last sign-in
    /// through the provider, in seconds (`CRISP_DEVICE_APPROVAL_TTL_SECS`).
    pub device_approval_ttl_secs: i64,
}

impl OidcOptions {
    /// Which device approvals count at `now` (epoch seconds).
    #[must_use]
    pub fn device_validity(&self, now: i64) -> Validity<'_> {
        Validity {
            issuer: self.issuer.as_str(),
            signed_in_after: now.saturating_sub(self.device_approval_ttl_secs),
        }
    }
}

/// Who may read published recipes (`CRISP_READ_ACCESS`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum ReadAccess {
    /// Anyone.
    #[default]
    Public,
    /// Signed-in accounts only.
    Accounts,
}

impl ReadAccess {
    /// The mode's configured and advertised name.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Public => "public",
            Self::Accounts => "accounts",
        }
    }
}

impl fmt::Display for ReadAccess {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Reads the read-access mode through `set`.
///
/// # Errors
///
/// Returns an error for anything but `public` or `accounts`.
pub(super) fn read_access(set: &impl Fn(&str) -> Option<String>) -> eyre::Result<ReadAccess> {
    match set("CRISP_READ_ACCESS").as_deref().map(str::trim) {
        None | Some("public") => Ok(ReadAccess::Public),
        Some("accounts") => Ok(ReadAccess::Accounts),
        Some(other) => Err(eyre!(
            "CRISP_READ_ACCESS must be public or accounts, got {other:?}"
        )),
    }
}

/// Reads the provider settings through `set`: `None` when no `CRISP_OIDC_*`
/// variable is set.
///
/// # Errors
///
/// Returns an error if only some of the required variables are set, not
/// exactly one of the client secret and the client key is, the key cannot be
/// read, a URL is malformed or not `https` (`http` is accepted for a loopback
/// host, for development), or a lifetime is not positive.
pub(super) fn oidc(set: &impl Fn(&str) -> Option<String>) -> eyre::Result<Option<OidcOptions>> {
    const REQUIRED: [&str; 3] = [
        "CRISP_OIDC_ISSUER",
        "CRISP_OIDC_CLIENT_ID",
        "CRISP_OIDC_REDIRECT_URL",
    ];
    const CREDENTIALS: [&str; 2] = ["CRISP_OIDC_CLIENT_SECRET", "CRISP_OIDC_CLIENT_KEY"];
    const LIFETIMES: [(&str, i64); 3] = [
        ("CRISP_OIDC_SESSION_TTL_SECS", DEFAULT_OIDC_SESSION_TTL_SECS),
        (
            "CRISP_DEVICE_SESSION_TTL_SECS",
            DEFAULT_DEVICE_SESSION_TTL_SECS,
        ),
        (
            "CRISP_DEVICE_APPROVAL_TTL_SECS",
            DEFAULT_DEVICE_APPROVAL_TTL_SECS,
        ),
    ];
    let trimmed = |key| set(key).map(|value| value.trim().to_owned());
    let values = REQUIRED.map(trimmed);
    let credentials = CREDENTIALS.map(trimmed);
    let lifetimes = LIFETIMES.map(|(key, default)| (key, set(key), default));
    let mut required = values.iter().chain(&credentials);
    if required.all(Option::is_none) && lifetimes.iter().all(|(_, set, _)| set.is_none()) {
        return Ok(None);
    }
    let client_auth = match credentials {
        [Some(_), Some(_)] => {
            let both = CREDENTIALS.join(" and ");
            return Err(eyre!("{both} are both set: remove one"));
        }
        [Some(secret), None] => Some(ClientAuth::Secret(ClientSecret::new(secret))),
        [None, Some(key)] => {
            let key = ClientKey::parse(&key).wrap_err("CRISP_OIDC_CLIENT_KEY cannot be used")?;
            Some(ClientAuth::Key(key))
        }
        [None, None] => None,
    };
    let ([Some(issuer), Some(id), Some(redirect)], Some(client_auth)) = (values, client_auth)
    else {
        // Half a configuration would leave registration open to anyone.
        return Err(eyre!(
            "OIDC needs all of {} to be set, and one of {}",
            REQUIRED.join(", "),
            CREDENTIALS.join(" and ")
        ));
    };
    secure_url("CRISP_OIDC_ISSUER", &issuer)?;
    let callback = secure_url("CRISP_OIDC_REDIRECT_URL", &redirect)?;
    if !callback.path().ends_with(CALLBACK_PATH) {
        return Err(eyre!(
            "CRISP_OIDC_REDIRECT_URL must end with /api/v1{CALLBACK_PATH}, got {redirect:?}"
        ));
    }
    let [session, device_session, device_approval] =
        lifetimes.map(|(key, value, default)| parse_positive(key, value, default));
    Ok(Some(OidcOptions {
        issuer: IssuerUrl::new(issuer).wrap_err("CRISP_OIDC_ISSUER is not a URL")?,
        client_id: ClientId::new(id),
        client_auth,
        redirect_url: RedirectUrl::new(redirect)
            .wrap_err("CRISP_OIDC_REDIRECT_URL is not a URL")?,
        session_ttl_secs: session?,
        device_session_ttl_secs: device_session?,
        device_approval_ttl_secs: device_approval?,
    }))
}

/// Parses `value` as a URL a login may travel through: `https`, or `http` to
/// this machine, without a query or fragment.
fn secure_url(key: &str, value: &str) -> eyre::Result<Url> {
    let url = Url::parse(value).wrap_err_with(|| format!("{key} is not a URL: {value:?}"))?;
    let loopback = match url.host() {
        Some(Host::Domain(name)) => name == "localhost",
        Some(Host::Ipv4(address)) => address.is_loopback(),
        Some(Host::Ipv6(address)) => address.is_loopback(),
        None => false,
    };
    let secure = url.scheme() == "https" || (url.scheme() == "http" && loopback);
    if !secure || url.query().is_some() || url.fragment().is_some() {
        return Err(eyre!(
            "{key} must be an https URL without a query or fragment, got {value:?}"
        ));
    }
    Ok(url)
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use super::*;

    const FULL: [(&str, &str); 4] = [
        ("CRISP_OIDC_ISSUER", "https://id.example"),
        ("CRISP_OIDC_CLIENT_ID", "crisp"),
        ("CRISP_OIDC_CLIENT_SECRET", "hunter2"),
        (
            "CRISP_OIDC_REDIRECT_URL",
            "https://crisp.example/api/v1/auth/oidc/callback",
        ),
    ];

    fn load(vars: &[(&str, &str)]) -> eyre::Result<Option<OidcOptions>> {
        let vars: HashMap<String, String> = vars
            .iter()
            .map(|(key, value)| ((*key).to_owned(), (*value).to_owned()))
            .collect();
        oidc(&|key: &str| vars.get(key).cloned())
    }

    /// [`FULL`] with `key` replaced by `value`.
    fn with(key: &'static str, value: &'static str) -> Vec<(&'static str, &'static str)> {
        let mut vars: Vec<_> = FULL.into_iter().filter(|(name, _)| *name != key).collect();
        vars.push((key, value));
        vars
    }

    #[test]
    fn unset_means_off() {
        assert!(load(&[]).unwrap().is_none());
    }

    #[test]
    fn the_required_variables_turn_it_on() {
        let options = load(&FULL).unwrap().expect("on");
        assert_eq!(options.issuer.as_str(), "https://id.example");
        assert_eq!(options.client_id.as_str(), "crisp");
        assert_eq!(options.session_ttl_secs, 86_400);
        assert!(!format!("{options:?}").contains("hunter2"));
        let options = load(&with("CRISP_OIDC_SESSION_TTL_SECS", "60")).unwrap();
        assert_eq!(options.unwrap().session_ttl_secs, 60);
    }

    /// The key of RFC 8037, Appendix A.
    const KEY: &str = "MC4CAQAwBQYDK2VwBCIEIJ1hsZ3v/VpguoRK9JLsLMREScVpezJpGXA7rAMcrn9g";

    #[test]
    fn a_client_key_stands_in_for_the_secret() {
        let mut vars = FULL.to_vec();
        vars.retain(|(name, _)| *name != "CRISP_OIDC_CLIENT_SECRET");
        vars.push(("CRISP_OIDC_CLIENT_KEY", KEY));
        let options = load(&vars).unwrap().expect("on");
        assert!(matches!(options.client_auth, ClientAuth::Key(_)));
        assert!(!format!("{options:?}").contains(KEY));

        let error = load(&with("CRISP_OIDC_CLIENT_KEY", KEY)).unwrap_err();
        let error = error.to_string();
        assert!(error.contains("CRISP_OIDC_CLIENT_SECRET"), "{error}");
        assert!(error.contains("CRISP_OIDC_CLIENT_KEY"), "{error}");
        assert!(!error.contains(KEY), "{error}");
        assert!(load(&[("CRISP_OIDC_CLIENT_KEY", KEY)]).is_err(), "alone");

        vars.pop();
        vars.push(("CRISP_OIDC_CLIENT_KEY", "hunter2!"));
        let error = format!("{:?}", load(&vars).unwrap_err());
        assert!(error.contains("CRISP_OIDC_CLIENT_KEY"), "{error}");
        assert!(!error.contains("hunter2"), "{error}");
    }

    #[test]
    fn device_lifetimes_default_to_an_hour_and_thirty_days() {
        let options = load(&FULL).unwrap().expect("on");
        assert_eq!(options.device_session_ttl_secs, 3_600);
        assert_eq!(options.device_approval_ttl_secs, 2_592_000);
        let validity = options.device_validity(2_592_010);
        assert_eq!(validity.issuer, "https://id.example");
        assert_eq!(validity.signed_in_after, 10);

        let options = load(&with("CRISP_DEVICE_SESSION_TTL_SECS", "60")).unwrap();
        assert_eq!(options.unwrap().device_session_ttl_secs, 60);
        let options = load(&with("CRISP_DEVICE_APPROVAL_TTL_SECS", "61")).unwrap();
        assert_eq!(options.unwrap().device_approval_ttl_secs, 61);
    }

    #[test]
    fn half_a_configuration_is_refused() {
        for (missing, (name, _)) in FULL.iter().enumerate() {
            let mut vars = FULL.to_vec();
            vars.remove(missing);
            assert!(load(&vars).is_err(), "without {name}");
        }
        for lifetime in [
            "CRISP_OIDC_SESSION_TTL_SECS",
            "CRISP_DEVICE_SESSION_TTL_SECS",
            "CRISP_DEVICE_APPROVAL_TTL_SECS",
        ] {
            assert!(load(&[(lifetime, "60")]).is_err(), "{lifetime} alone");
            assert!(load(&with(lifetime, "0")).is_err(), "{lifetime}=0");
        }
    }

    #[test]
    fn urls_must_be_https_or_loopback() {
        for bad in ["id.example", "http://id.example", "https://id.example?x=1"] {
            let error = load(&with("CRISP_OIDC_ISSUER", bad)).unwrap_err();
            assert!(error.to_string().contains("CRISP_OIDC_ISSUER"), "{error}");
        }
        for good in [
            "http://localhost:8081",
            "http://127.0.0.1",
            "http://[::1]:1",
        ] {
            assert!(load(&with("CRISP_OIDC_ISSUER", good)).is_ok(), "{good}");
        }
        for bad in [
            "https://crisp.example/",
            "http://crisp.example/api/v1/auth/oidc/callback",
            "https://crisp.example/api/v1/auth/oidc/callback#x",
        ] {
            assert!(
                load(&with("CRISP_OIDC_REDIRECT_URL", bad)).is_err(),
                "{bad}"
            );
        }
    }

    #[test]
    fn read_access_is_public_unless_accounts() {
        let mode = |value: Option<&'static str>| read_access(&|_: &str| value.map(str::to_owned));
        assert_eq!(mode(None).unwrap(), ReadAccess::Public);
        assert_eq!(mode(Some("public")).unwrap(), ReadAccess::Public);
        assert_eq!(mode(Some(" accounts ")).unwrap(), ReadAccess::Accounts);
        assert!(mode(Some("private")).is_err());
        assert_eq!(ReadAccess::Accounts.to_string(), "accounts");
        assert_eq!(ReadAccess::Public.to_string(), "public");
    }
}
