//! What [`OidcStore`](super::OidcStore) takes and returns, and which
//! sign-ins a logout ends.

use sea_orm::DbErr;

use crate::db::session;
use crate::storage::InsertError;

/// A login being sent to the provider.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewLogin {
    /// The `state` the browser returns with; only its digest is stored.
    pub state: String,
    /// The `nonce` the ID token must carry.
    pub nonce: String,
    /// The PKCE verifier the provider's code is exchanged with.
    pub pkce_verifier: String,
    /// Where the browser goes once the login is over.
    pub return_to: String,
    /// The S256 challenge whose verifier the web app kept.
    pub challenge: String,
    /// When the login is abandoned (epoch seconds).
    pub expires_at: i64,
}

/// A login that came back from the provider.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StartedLogin {
    /// See [`NewLogin::nonce`].
    pub nonce: String,
    /// See [`NewLogin::pkce_verifier`].
    pub pkce_verifier: String,
    /// See [`NewLogin::return_to`].
    pub return_to: String,
    /// See [`NewLogin::challenge`].
    pub challenge: String,
    /// The login's place in the order it shares with logouts.
    pub seq: i64,
}

/// Who a login proved to be at the provider.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LinkedSubject {
    /// The provider's issuer identifier.
    pub issuer: String,
    /// The user (`sub`).
    pub sub: String,
    /// The provider session (`sid`), when named.
    pub sid: Option<String>,
}

/// A one-time code for the web app, standing for a finished login.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewCode {
    /// The code; only its digest is stored.
    pub code: String,
    /// See [`NewLogin::challenge`].
    pub challenge: String,
    /// Who logged in.
    pub subject: LinkedSubject,
    /// See [`StartedLogin::seq`].
    pub login_seq: i64,
    /// When the code stops being redeemable (epoch seconds).
    pub expires_at: i64,
}

/// An unredeemed code, as found by its value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SignInCode {
    /// See [`NewLogin::challenge`].
    pub challenge: String,
    /// Who logged in.
    pub subject: LinkedSubject,
}

/// An accepted logout token.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewLogout {
    /// The provider's issuer identifier.
    pub issuer: String,
    /// The token's unique id.
    pub jti: String,
    /// What it ends.
    pub scope: LogoutScope,
    /// Until when it is kept (epoch seconds): past the token's own expiry and
    /// any login in flight.
    pub expires_at: i64,
}

/// What a logout ends at its issuer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LogoutScope {
    /// The user, when named.
    pub sub: Option<String>,
    /// The provider session, when named.
    pub sid: Option<String>,
}

/// How a logout covers a sign-in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Ends {
    /// It does not.
    No,
    /// It ends the provider session the sign-in came from, whichever of the
    /// two came first.
    Session,
    /// It ends everything the user had when it arrived, so a login begun
    /// after it is not covered.
    User,
}

impl LogoutScope {
    /// Whether this logout ends a sign-in by `subject` at the same issuer:
    /// by `sid` where both name one, and by `sub` otherwise.
    #[must_use]
    pub fn ends(&self, subject: &LinkedSubject) -> Ends {
        match (&self.sid, &subject.sid) {
            (Some(ended), Some(sid)) if ended == sid => Ends::Session,
            (Some(_), Some(_)) => Ends::No,
            _ if self.sub.as_ref() == Some(&subject.sub) => Ends::User,
            _ => Ends::No,
        }
    }
}

/// A session on a server that signs in through a provider.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProviderSession {
    /// The session.
    pub session: session::Model,
    /// The approved device it was issued to, by the fingerprint of its key;
    /// `None` for one its owner opened through the provider.
    pub device: Option<String>,
}

/// The outcome of issuing a session for a code.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LinkedSession {
    /// The session is stored, its code is spent, and the account is linked.
    Created,
    /// The code is unknown, spent, expired, or ended by a logout.
    CodeGone,
    /// The account is linked to another subject.
    LinkedElsewhere,
}

/// Why an account was not created for a code.
#[derive(Debug, thiserror::Error)]
pub enum LinkError {
    /// The code is unknown, spent, expired, or ended by a logout.
    #[error("the sign-in code is no longer valid")]
    CodeGone,
    /// The account row was refused.
    #[error(transparent)]
    Insert(#[from] InsertError),
}

impl From<DbErr> for LinkError {
    fn from(error: DbErr) -> Self {
        Self::Insert(InsertError::Db(error))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_logout_ends_its_session_or_else_its_user() {
        let some = |value: &str| (!value.is_empty()).then(|| value.to_owned());
        let cases = [
            // Logout sub and sid, sign-in sub and sid.
            ("ada", "s1", "ada", "s1", Ends::Session),
            ("", "s1", "ada", "s1", Ends::Session),
            ("ada", "s1", "ada", "s2", Ends::No),
            ("ada", "", "ada", "s2", Ends::User),
            ("ada", "", "ada", "", Ends::User),
            ("ada", "s1", "ada", "", Ends::User),
            ("bob", "", "ada", "s1", Ends::No),
            ("", "s1", "ada", "", Ends::No),
        ];
        for (sub, sid, login, session, expected) in cases {
            let scope = LogoutScope {
                sub: some(sub),
                sid: some(sid),
            };
            let subject = LinkedSubject {
                issuer: "i".to_owned(),
                sub: login.to_owned(),
                sid: some(session),
            };
            assert_eq!(scope.ends(&subject), expected, "{scope:?} {subject:?}");
        }
    }
}
