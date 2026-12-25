//! [`MockStorage`]'s OpenID Connect half, over the same accounts and
//! sessions. One mutex guards every operation, standing in for the
//! PostgreSQL transactions and their advisory lock.

use async_trait::async_trait;
use crisp_server::db::{account, session};
use crisp_server::storage::{
    Ends, InsertError, LinkError, LinkedSession, LinkedSubject, NewCode, NewLogin, NewLogout,
    OidcStore, ProviderSession, SignInCode, StartedLogin, Validity, session_digest,
};
use sea_orm::DbErr;

use super::devices::DeviceTables;
use super::mock::{Inner, MockStorage};
use super::now;
use super::rows::{account_model, session_model};

/// The mock's `oidc_*` tables.
#[derive(Default)]
pub struct OidcTables {
    /// Logins in flight, with their place in the order.
    pub logins: Vec<(NewLogin, i64)>,
    /// Unredeemed codes.
    pub codes: Vec<NewCode>,
    /// `usr_id`, the subject it is linked to, and when that subject last
    /// signed in.
    pub identities: Vec<(String, LinkedSubject, i64)>,
    /// Session digests and where each came from.
    pub sessions: Vec<(String, LinkedSubject)>,
    /// Accepted logouts, with their place in the order.
    pub logouts: Vec<(NewLogout, i64)>,
    /// The `device*` tables.
    pub devices: DeviceTables,
    /// `oidc_order_seq`.
    seq: i64,
}

impl OidcTables {
    fn next(&mut self) -> i64 {
        self.seq += 1;
        self.seq
    }

    fn code(&self, code: &str) -> Option<&NewCode> {
        let now = now();
        self.codes
            .iter()
            .find(|c| c.code == code && c.expires_at > now)
    }

    /// Links `usr_id` unless it is linked; whether it is now linked to `to`.
    fn link(&mut self, usr_id: &str, to: &LinkedSubject) -> bool {
        match self.identities.iter().find(|(id, ..)| id == usr_id) {
            Some((_, subject, _)) => (&subject.issuer, &subject.sub) == (&to.issuer, &to.sub),
            None => {
                self.identities.push((usr_id.to_owned(), to.clone(), now()));
                true
            }
        }
    }

    /// Whether the owner of `usr_id` signed in recently enough.
    pub(super) fn valid(&self, usr_id: &str, validity: Validity<'_>) -> bool {
        self.identities.iter().any(|(id, subject, signed_in_at)| {
            id == usr_id
                && subject.issuer == validity.issuer
                && *signed_in_at > validity.signed_in_after
        })
    }

    /// Drops every expired row, as `purge_expired` does.
    pub(super) fn purge(&mut self, now: i64) {
        self.logins.retain(|(login, _)| login.expires_at > now);
        self.codes.retain(|code| code.expires_at > now);
        self.logouts.retain(|(logout, _)| logout.expires_at > now);
        self.devices.requests.retain(|r| r.expires_at > now);
    }
}

/// Whether `logout` covers `subject`.
fn covers(logout: &NewLogout, subject: &LinkedSubject) -> bool {
    logout.issuer == subject.issuer && logout.scope.ends(subject) != Ends::No
}

/// Drops the links and devices of accounts that are gone, as the schema's cascade does.
pub(super) fn cascade(inner: &mut Inner) {
    let accounts: Vec<String> = inner.accounts.iter().map(|a| a.usr_id.clone()).collect();
    (inner.oidc.identities).retain(|(usr_id, ..)| accounts.contains(usr_id));
    let devices = &mut inner.oidc.devices;
    (devices.approved).retain(|(usr_id, _)| accounts.contains(usr_id));
    (devices.requests).retain(|request| accounts.contains(&request.usr_id));
}

#[async_trait]
impl OidcStore for MockStorage {
    async fn begin_login(&self, login: NewLogin) -> Result<(), DbErr> {
        self.check("begin_login")?;
        let oidc = &mut self.inner.lock().unwrap().oidc;
        let seq = oidc.next();
        oidc.logins.push((login, seq));
        Ok(())
    }

    async fn take_login(&self, state: &str) -> Result<Option<StartedLogin>, DbErr> {
        self.check("take_login")?;
        let oidc = &mut self.inner.lock().unwrap().oidc;
        let live = |(login, _): &(NewLogin, i64)| login.state == state && login.expires_at > now();
        let found = oidc.logins.iter().position(live);
        Ok(found.map(|at| {
            let (login, seq) = oidc.logins.remove(at);
            StartedLogin {
                nonce: login.nonce,
                pkce_verifier: login.pkce_verifier,
                return_to: login.return_to,
                challenge: login.challenge,
                seq,
            }
        }))
    }

    async fn issue_code(&self, code: NewCode) -> Result<bool, DbErr> {
        self.check("issue_code")?;
        let oidc = &mut self.inner.lock().unwrap().oidc;
        let ended = oidc.logouts.iter().any(|(logout, seq)| {
            logout.issuer == code.subject.issuer
                && match logout.scope.ends(&code.subject) {
                    Ends::No => false,
                    Ends::Session => true,
                    Ends::User => *seq > code.login_seq,
                }
        });
        if !ended {
            oidc.codes.push(code);
        }
        Ok(!ended)
    }

    async fn sign_in_code(&self, code: &str) -> Result<Option<SignInCode>, DbErr> {
        self.check("sign_in_code")?;
        let inner = self.inner.lock().unwrap();
        Ok(inner.oidc.code(code).map(|code| SignInCode {
            challenge: code.challenge.clone(),
            subject: code.subject.clone(),
        }))
    }

    async fn create_linked_account(
        &self,
        account: account::ActiveModel,
        code: &str,
    ) -> Result<(), LinkError> {
        self.check_insert("create_linked_account")?;
        let mut inner = self.inner.lock().unwrap();
        let subject = match inner.oidc.code(code) {
            Some(code) => code.subject.clone(),
            None => return Err(LinkError::CodeGone),
        };
        let account = account_model(account);
        let taken =
            |a: &account::Model| a.usr_id == account.usr_id || a.username == account.username;
        if inner.accounts.iter().any(taken) {
            return Err(InsertError::Duplicate("accounts".into()).into());
        }
        inner.oidc.link(&account.usr_id, &subject);
        inner.accounts.push(account);
        Ok(())
    }

    async fn create_linked_session(
        &self,
        session: session::ActiveModel,
        code: &str,
    ) -> Result<LinkedSession, DbErr> {
        self.check("create_linked_session")?;
        let mut inner = self.inner.lock().unwrap();
        let subject = match inner.oidc.code(code) {
            Some(code) => code.subject.clone(),
            None => return Ok(LinkedSession::CodeGone),
        };
        let session = session_model(session);
        if !inner.oidc.link(&session.usr_id, &subject) {
            return Ok(LinkedSession::LinkedElsewhere);
        }
        inner.oidc.codes.retain(|c| c.code != code);
        for (_, linked, signed_in_at) in &mut inner.oidc.identities {
            if (&linked.issuer, &linked.sub) == (&subject.issuer, &subject.sub) {
                *signed_in_at = now();
            }
        }
        inner.oidc.sessions.push((session.token.clone(), subject));
        inner.sessions.push(session);
        Ok(LinkedSession::Created)
    }

    async fn valid_linked_session(
        &self,
        token: &str,
        validity: Validity<'_>,
    ) -> Result<Option<ProviderSession>, DbErr> {
        self.check("valid_linked_session")?;
        let inner = self.inner.lock().unwrap();
        let digest = session_digest(token);
        let linked = |(token, subject): &(String, LinkedSubject)| {
            *token == digest && subject.issuer == validity.issuer
        };
        let device = inner.oidc.devices.session(&digest);
        let live = inner.live_session(token);
        Ok(live.and_then(|session| match device {
            Some(_) if !inner.oidc.valid(&session.usr_id, validity) => None,
            None if !inner.oidc.sessions.iter().any(linked) => None,
            device => Some(ProviderSession { session, device }),
        }))
    }

    async fn record_logout(&self, logout: NewLogout) -> Result<Option<u64>, DbErr> {
        self.check("record_logout")?;
        let mut inner = self.inner.lock().unwrap();
        let seen =
            |(old, _): &(NewLogout, i64)| (&old.issuer, &old.jti) == (&logout.issuer, &logout.jti);
        if inner.oidc.logouts.iter().any(seen) {
            return Ok(None);
        }
        inner
            .oidc
            .codes
            .retain(|code| !covers(&logout, &code.subject));
        let ended: Vec<String> = (inner.oidc.sessions.iter())
            .filter(|(_, subject)| covers(&logout, subject))
            .map(|(token, _)| token.clone())
            .collect();
        let before = inner.sessions.len();
        inner.sessions.retain(|s| !ended.contains(&s.token));
        let seq = inner.oidc.next();
        inner.oidc.logouts.push((logout, seq));
        Ok(Some((before - inner.sessions.len()) as u64))
    }
}
