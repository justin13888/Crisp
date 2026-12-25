//! Who may sign in and who may read: the OpenID Connect provider
//! (`CRISP_OIDC_*`) and the read-access mode (`CRISP_READ_ACCESS`).

use std::fmt;

use eyre::{Context, eyre};
use openidconnect::url::{Host, Url};
use openidconnect::{ClientId, ClientSecret, IssuerUrl, RedirectUrl};

use super::parse::parse_positive;

/// The default lifetime of a session signed in through the provider: 24 hours.
pub const DEFAULT_OIDC_SESSION_TTL_SECS: i64 = 24 * 60 * 60;

/// What the configured redirect URL's path must end with: the callback route.
const CALLBACK_PATH: &str = "/auth/oidc/callback";

/// The OpenID Connect provider every sign-in goes through.
#[derive(Debug, Clone)]
pub struct OidcOptions {
    /// The issuer identifier (`CRISP_OIDC_ISSUER`), exactly as the provider
    /// writes it in `iss`.
    pub issuer: IssuerUrl,
    /// This server's client id (`CRISP_OIDC_CLIENT_ID`).
    pub client_id: ClientId,
    /// This server's client secret (`CRISP_OIDC_CLIENT_SECRET`); its `Debug`
    /// form is redacted.
    pub client_secret: ClientSecret,
    /// The public URL of `GET /auth/oidc/callback`
    /// (`CRISP_OIDC_REDIRECT_URL`), as registered at the provider.
    pub redirect_url: RedirectUrl,
    /// How long a session lasts, in seconds (`CRISP_OIDC_SESSION_TTL_SECS`).
    pub session_ttl_secs: i64,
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
/// Returns an error if only some of the four required variables are set, a
/// URL is malformed or not `https` (`http` is accepted for a loopback host,
/// for development), or the session lifetime is not positive.
pub(super) fn oidc(set: &impl Fn(&str) -> Option<String>) -> eyre::Result<Option<OidcOptions>> {
    const REQUIRED: [&str; 4] = [
        "CRISP_OIDC_ISSUER",
        "CRISP_OIDC_CLIENT_ID",
        "CRISP_OIDC_CLIENT_SECRET",
        "CRISP_OIDC_REDIRECT_URL",
    ];
    const TTL: &str = "CRISP_OIDC_SESSION_TTL_SECS";
    let values = REQUIRED.map(|key| set(key).map(|value| value.trim().to_owned()));
    let ttl = set(TTL);
    if values.iter().all(Option::is_none) && ttl.is_none() {
        return Ok(None);
    }
    let [Some(issuer), Some(id), Some(secret), Some(redirect)] = values else {
        // Half a configuration would leave registration open to anyone.
        return Err(eyre!("OIDC needs all of {} to be set", REQUIRED.join(", ")));
    };
    secure_url("CRISP_OIDC_ISSUER", &issuer)?;
    let callback = secure_url("CRISP_OIDC_REDIRECT_URL", &redirect)?;
    if !callback.path().ends_with(CALLBACK_PATH) {
        return Err(eyre!(
            "CRISP_OIDC_REDIRECT_URL must end with /api/v1{CALLBACK_PATH}, got {redirect:?}"
        ));
    }
    Ok(Some(OidcOptions {
        issuer: IssuerUrl::new(issuer).wrap_err("CRISP_OIDC_ISSUER is not a URL")?,
        client_id: ClientId::new(id),
        client_secret: ClientSecret::new(secret),
        redirect_url: RedirectUrl::new(redirect)
            .wrap_err("CRISP_OIDC_REDIRECT_URL is not a URL")?,
        session_ttl_secs: parse_positive(TTL, ttl, DEFAULT_OIDC_SESSION_TTL_SECS)?,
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
    fn all_four_variables_turn_it_on() {
        let options = load(&FULL).unwrap().expect("on");
        assert_eq!(options.issuer.as_str(), "https://id.example");
        assert_eq!(options.client_id.as_str(), "crisp");
        assert_eq!(options.session_ttl_secs, 86_400);
        assert!(!format!("{options:?}").contains("hunter2"));
        let options = load(&with("CRISP_OIDC_SESSION_TTL_SECS", "60")).unwrap();
        assert_eq!(options.unwrap().session_ttl_secs, 60);
    }

    #[test]
    fn half_a_configuration_is_refused() {
        for (missing, (name, _)) in FULL.iter().enumerate() {
            let mut vars = FULL.to_vec();
            vars.remove(missing);
            assert!(load(&vars).is_err(), "without {name}");
        }
        assert!(load(&[("CRISP_OIDC_SESSION_TTL_SECS", "60")]).is_err());
        assert!(load(&with("CRISP_OIDC_SESSION_TTL_SECS", "0")).is_err());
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
