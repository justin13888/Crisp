//! What sign-in through an OpenID Connect provider remembers: logins in
//! flight, one-time codes, the subject each account is linked to, where each
//! session came from, and the logouts already accepted.
//!
//! A logout must end every matching session and sign-in, including one that
//! is only half done on another replica. Three rules give that:
//!
//! 1. Issuing a code, issuing a session, and accepting a logout each run
//!    under one advisory lock, so they happen one after another.
//! 2. A logout deletes the matching sessions *and* codes, and a session is
//!    issued only by deleting its code.
//! 3. A login still at the provider has neither yet, so an accepted logout is
//!    kept, and a code it covers (see [`LogoutScope::ends`]) is not issued.

use async_trait::async_trait;
use sea_orm::ActiveModelTrait;
use sea_orm::{ConnectionTrait, DbBackend, DbErr, QueryResult, Statement, TransactionTrait, Value};

use super::{InsertError, PgStorage, Validity, session_digest, sessions};
use crate::db::{account, session};
use crate::util::now_epoch;

mod model;

pub use model::{
    Ends, LinkError, LinkedSession, LinkedSubject, LogoutScope, NewCode, NewLogin, NewLogout,
    ProviderSession, SignInCode, StartedLogin,
};

/// The transaction-scoped advisory lock of rule 1 (the bytes of `crispoid`).
/// The value is arbitrary; it only has to be the same on every replica.
const OIDC_LOCK: i64 = 0x6372_6973_706f_6964;

/// The OpenID Connect half of [`Storage`](super::Storage). Every operation is
/// atomic and holds across replicas; see the [module](self) for how a logout
/// always wins.
#[allow(clippy::double_must_use)]
#[async_trait]
pub trait OidcStore: Send + Sync {
    /// Remembers a login sent to the provider.
    async fn begin_login(&self, login: NewLogin) -> Result<(), DbErr>;
    /// Fetches and forgets the login `state` names, if it is not older than
    /// its lifetime: of any number of callers, at most one receives it.
    async fn take_login(&self, state: &str) -> Result<Option<StartedLogin>, DbErr>;
    /// Stores a one-time code, unless an accepted logout already covers the
    /// login; returns whether it was stored.
    async fn issue_code(&self, code: NewCode) -> Result<bool, DbErr>;
    /// Reads an unexpired code without spending it.
    async fn sign_in_code(&self, code: &str) -> Result<Option<SignInCode>, DbErr>;
    /// Creates an account linked to the subject of `code`, which stays
    /// redeemable for the sign-in that follows.
    async fn create_linked_account(
        &self,
        account: account::ActiveModel,
        code: &str,
    ) -> Result<(), LinkError>;
    /// Stores a session for the login `code` stands for and spends the code,
    /// linking the account to its subject if it was linked to none. It
    /// renews the approval of every device that subject's accounts hold.
    async fn create_linked_session(
        &self,
        session: session::ActiveModel,
        code: &str,
    ) -> Result<LinkedSession, DbErr>;
    /// [`Storage::valid_session`](super::Storage::valid_session), for a
    /// session issued through the issuer `validity` names, or to a device
    /// whose approval is still valid.
    async fn valid_linked_session(
        &self,
        token: &str,
        validity: Validity<'_>,
    ) -> Result<Option<ProviderSession>, DbErr>;
    /// Accepts a logout: ends every session and code it covers and returns
    /// how many sessions there were, or `None` if its `jti` was accepted
    /// before.
    async fn record_logout(&self, logout: NewLogout) -> Result<Option<u64>, DbErr>;
}

/// A Postgres statement with positional `values`.
pub(super) fn statement(sql: &str, values: impl IntoIterator<Item = Value>) -> Statement {
    Statement::from_sql_and_values(DbBackend::Postgres, sql, values)
}

/// Takes [`OIDC_LOCK`] until `txn` ends.
async fn lock(txn: &impl ConnectionTrait) -> Result<(), DbErr> {
    let sql = "SELECT pg_advisory_xact_lock($1)";
    txn.execute_raw(statement(sql, [OIDC_LOCK.into()])).await?;
    Ok(())
}

/// The subject columns of `row`.
fn subject(row: &QueryResult) -> Result<LinkedSubject, DbErr> {
    Ok(LinkedSubject {
        issuer: row.try_get("", "issuer")?,
        sub: row.try_get("", "sub")?,
        sid: row.try_get("", "sid")?,
    })
}

/// The unexpired code `code`, read through `conn`.
async fn code(conn: &impl ConnectionTrait, code: &str) -> Result<Option<SignInCode>, DbErr> {
    let sql = "SELECT challenge, issuer, sub, sid FROM oidc_codes \
               WHERE code = $1 AND expires_at > $2";
    let row = conn
        .query_one_raw(statement(
            sql,
            [session_digest(code).into(), now_epoch().into()],
        ))
        .await?;
    row.map(|row| {
        Ok(SignInCode {
            challenge: row.try_get("", "challenge")?,
            subject: subject(&row)?,
        })
    })
    .transpose()
}

/// Links `usr_id` to `subject` unless it is linked already; returns whether
/// it is now linked to that subject.
async fn link(
    txn: &impl ConnectionTrait,
    usr_id: &str,
    subject: &LinkedSubject,
) -> Result<bool, DbErr> {
    let LinkedSubject { issuer, sub, .. } = subject;
    txn.execute_raw(statement(
        "INSERT INTO oidc_identities (usr_id, issuer, sub, linked_at, signed_in_at) \
         VALUES ($1, $2, $3, $4, $4) ON CONFLICT (usr_id) DO NOTHING",
        [
            usr_id.into(),
            issuer.as_str().into(),
            sub.as_str().into(),
            now_epoch().into(),
        ],
    ))
    .await?;
    let linked = txn
        .query_one_raw(statement(
            "SELECT 1 FROM oidc_identities WHERE usr_id = $1 AND issuer = $2 AND sub = $3",
            [usr_id.into(), issuer.as_str().into(), sub.as_str().into()],
        ))
        .await?;
    Ok(linked.is_some())
}

/// Deletes every login, code, and logout that expired at or before `now`.
/// Sessions, and with them `oidc_sessions`, are purged by the caller.
pub(super) async fn purge(conn: &impl ConnectionTrait, now: i64) -> Result<(), DbErr> {
    for table in ["oidc_logins", "oidc_codes", "oidc_logouts"] {
        let sql = format!("DELETE FROM {table} WHERE expires_at <= $1");
        let deleted = conn.execute_raw(statement(&sql, [now.into()])).await?;
        tracing::debug!(table, rows = deleted.rows_affected(), "purged expired rows");
    }
    Ok(())
}

/// [`LogoutScope::ends`] over a table with `sub` and `sid` columns, for the
/// logout `(sub, sid) = ($2, $3)` at the issuer `$1`.
const COVERED: &str =
    "issuer = $1 AND (sid = $3 OR ((sid IS NULL OR $3::TEXT IS NULL) AND sub = $2))";

#[async_trait]
impl OidcStore for PgStorage {
    #[tracing::instrument(level = "trace", skip_all)]
    async fn begin_login(&self, login: NewLogin) -> Result<(), DbErr> {
        let sql = "INSERT INTO oidc_logins \
                   (state, nonce, pkce_verifier, return_to, challenge, expires_at) \
                   VALUES ($1, $2, $3, $4, $5, $6)";
        let values = [
            session_digest(&login.state).into(),
            login.nonce.into(),
            login.pkce_verifier.into(),
            login.return_to.into(),
            login.challenge.into(),
            login.expires_at.into(),
        ];
        self.db.execute_raw(statement(sql, values)).await?;
        Ok(())
    }

    #[tracing::instrument(level = "trace", skip_all)]
    async fn take_login(&self, state: &str) -> Result<Option<StartedLogin>, DbErr> {
        let sql = "DELETE FROM oidc_logins WHERE state = $1 AND expires_at > $2 \
                   RETURNING nonce, pkce_verifier, return_to, challenge, seq";
        let values = [session_digest(state).into(), now_epoch().into()];
        let row = self.db.query_one_raw(statement(sql, values)).await?;
        row.map(|row| {
            Ok(StartedLogin {
                nonce: row.try_get("", "nonce")?,
                pkce_verifier: row.try_get("", "pkce_verifier")?,
                return_to: row.try_get("", "return_to")?,
                challenge: row.try_get("", "challenge")?,
                seq: row.try_get("", "seq")?,
            })
        })
        .transpose()
    }

    #[tracing::instrument(level = "debug", skip_all)]
    async fn issue_code(&self, code: NewCode) -> Result<bool, DbErr> {
        let LinkedSubject { issuer, sub, sid } = code.subject;
        let txn = self.db.begin().await?;
        lock(&txn).await?;
        // `LogoutScope::ends` again, seen from the login: `$2` and `$3` are
        // its `sub` and `sid`, and only a user-wide logout is ordered.
        let sql = "INSERT INTO oidc_codes (code, challenge, issuer, sub, sid, expires_at) \
                   SELECT $4, $5, $1, $2, $3, $6 WHERE NOT EXISTS ( \
                       SELECT 1 FROM oidc_logouts WHERE issuer = $1 AND (sid = $3 OR \
                           ((sid IS NULL OR $3::TEXT IS NULL) AND sub = $2 AND seq > $7)))";
        let values = [
            issuer.into(),
            sub.into(),
            sid.into(),
            session_digest(&code.code).into(),
            code.challenge.into(),
            code.expires_at.into(),
            code.login_seq.into(),
        ];
        let stored = txn.execute_raw(statement(sql, values)).await?;
        txn.commit().await?;
        Ok(stored.rows_affected() == 1)
    }

    #[tracing::instrument(level = "trace", skip_all)]
    async fn sign_in_code(&self, value: &str) -> Result<Option<SignInCode>, DbErr> {
        code(&self.db, value).await
    }

    #[tracing::instrument(level = "debug", skip_all)]
    async fn create_linked_account(
        &self,
        account: account::ActiveModel,
        value: &str,
    ) -> Result<(), LinkError> {
        let txn = self.db.begin().await?;
        lock(&txn).await?;
        let Some(code) = code(&txn, value).await? else {
            return Err(LinkError::CodeGone);
        };
        let account = account.insert(&txn).await.map_err(InsertError::classify)?;
        link(&txn, &account.usr_id, &code.subject).await?;
        txn.commit().await?;
        Ok(())
    }

    #[tracing::instrument(level = "debug", skip_all)]
    async fn create_linked_session(
        &self,
        session: session::ActiveModel,
        value: &str,
    ) -> Result<LinkedSession, DbErr> {
        let missing = || DbErr::Custom("a new session needs a token and an account".to_owned());
        let token = session.token.try_as_ref().ok_or_else(missing)?;
        let token = session_digest(token);
        let usr_id = session.usr_id.try_as_ref().ok_or_else(missing)?.clone();
        let txn = self.db.begin().await?;
        lock(&txn).await?;
        let Some(code) = code(&txn, value).await? else {
            return Ok(LinkedSession::CodeGone);
        };
        if !link(&txn, &usr_id, &code.subject).await? {
            return Ok(LinkedSession::LinkedElsewhere);
        }
        let spend = "DELETE FROM oidc_codes WHERE code = $1";
        txn.execute_raw(statement(spend, [session_digest(value).into()]))
            .await?;
        sessions::create(&txn, session).await?;
        let LinkedSubject { issuer, sub, sid } = code.subject;
        let signed_in =
            "UPDATE oidc_identities SET signed_in_at = $3 WHERE issuer = $1 AND sub = $2";
        let values = [
            issuer.as_str().into(),
            sub.as_str().into(),
            now_epoch().into(),
        ];
        txn.execute_raw(statement(signed_in, values)).await?;
        txn.execute_raw(statement(
            "INSERT INTO oidc_sessions (token, issuer, sub, sid) VALUES ($1, $2, $3, $4)",
            [token.into(), issuer.into(), sub.into(), sid.into()],
        ))
        .await?;
        txn.commit().await?;
        Ok(LinkedSession::Created)
    }

    #[tracing::instrument(level = "trace", skip_all)]
    async fn valid_linked_session(
        &self,
        token: &str,
        validity: Validity<'_>,
    ) -> Result<Option<ProviderSession>, DbErr> {
        sessions::valid_from(&self.db, token, validity).await
    }

    #[tracing::instrument(level = "debug", skip_all)]
    async fn record_logout(&self, logout: NewLogout) -> Result<Option<u64>, DbErr> {
        let LogoutScope { sub, sid } = logout.scope;
        let txn = self.db.begin().await?;
        lock(&txn).await?;
        let sql = "INSERT INTO oidc_logouts (issuer, sub, sid, jti, expires_at) \
                   VALUES ($1, $2, $3, $4, $5) ON CONFLICT DO NOTHING";
        let covered: [Value; 3] = [logout.issuer.into(), sub.into(), sid.into()];
        let mut values = covered.to_vec();
        values.extend([logout.jti.into(), logout.expires_at.into()]);
        let recorded = txn.execute_raw(statement(sql, values)).await?;
        if recorded.rows_affected() == 0 {
            return Ok(None);
        }
        let codes = format!("DELETE FROM oidc_codes WHERE {COVERED}");
        txn.execute_raw(statement(&codes, covered.clone())).await?;
        let sessions = format!(
            "DELETE FROM sessions WHERE token IN (SELECT token FROM oidc_sessions WHERE {COVERED})"
        );
        let ended = txn.execute_raw(statement(&sessions, covered)).await?;
        txn.commit().await?;
        Ok(Some(ended.rows_affected()))
    }
}
