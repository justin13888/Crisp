//! What the server remembers of agent devices: the ones an account's owner
//! approved, the ones waiting for approval, and the sessions each opened.
//!
//! An approval is valid while its owner keeps signing in through the
//! provider (see [`Validity`]). That is checked whenever a device session is
//! issued and whenever one authenticates, so nothing has to run for an
//! approval to lapse. Removing a device and issuing it a session both lock
//! its `devices` row, so whichever comes second sees the other.

use async_trait::async_trait;
use sea_orm::{ConnectionTrait, DbErr, QueryResult, TransactionTrait};

use super::oidc::statement;
use super::{PgStorage, session_digest, sessions};
use crate::db::session;
use crate::util::now_epoch;

/// When a device's approval counts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Validity<'a> {
    /// The issuer the account must be linked to.
    pub issuer: &'a str,
    /// The owner must have signed in through it after this (epoch seconds).
    pub signed_in_after: i64,
}

/// A device waiting for approval.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeviceRequest {
    /// The account it signs in to.
    pub usr_id: String,
    /// The hex fingerprint of its key.
    pub id: String,
    /// What it calls itself.
    pub name: String,
    /// The code its owner approves it with.
    pub code: String,
    /// When the code stops working (epoch seconds).
    pub expires_at: i64,
}

/// An approved device.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Device {
    /// The hex fingerprint of its key.
    pub id: String,
    /// What it called itself when it was approved.
    pub name: String,
    /// When it was approved (epoch seconds).
    pub approved_at: i64,
    /// When it last signed in (epoch seconds), if it did.
    pub last_used_at: Option<i64>,
}

/// The outcome of issuing a session to a device.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeviceSession {
    /// The session is stored.
    Created,
    /// The account has not approved the device.
    Unknown,
    /// The device is approved, but its owner has not signed in for too long.
    Lapsed,
}

/// The agent-device half of [`Storage`](super::Storage). Every operation is
/// atomic and holds across replicas.
#[allow(clippy::double_must_use)]
#[async_trait]
pub trait DeviceStore: Send + Sync {
    /// Stores a session for the approved device `id` of the session's
    /// account, and records that the device was used.
    async fn create_device_session(
        &self,
        session: session::ActiveModel,
        id: &str,
        validity: Validity<'_>,
    ) -> Result<DeviceSession, DbErr>;
    /// The unexpired request of device `id`, if it is waiting.
    async fn waiting_device(&self, usr_id: &str, id: &str) -> Result<Option<DeviceRequest>, DbErr>;
    /// Stores a request, unless an unexpired one of the same device is
    /// there; returns the one that stands.
    async fn request_device(&self, request: DeviceRequest) -> Result<DeviceRequest, DbErr>;
    /// The unexpired request `code` stands for in the account `usr_id`.
    async fn device_request(
        &self,
        usr_id: &str,
        code: &str,
    ) -> Result<Option<DeviceRequest>, DbErr>;
    /// Approves the device `id` that `code` stands for and spends the code;
    /// `None` when no unexpired request matches both.
    async fn approve_device(
        &self,
        usr_id: &str,
        code: &str,
        id: &str,
        at: i64,
    ) -> Result<Option<Device>, DbErr>;
    /// The devices `usr_id` approved, most recently approved first.
    async fn devices(&self, usr_id: &str) -> Result<Vec<Device>, DbErr>;
    /// Removes a device and ends its sessions; returns how many there were,
    /// or `None` when there is no such device.
    async fn remove_device(&self, usr_id: &str, id: &str) -> Result<Option<u64>, DbErr>;
}

/// The columns of a [`DeviceRequest`].
const REQUEST: &str = "usr_id, id, name, code, expires_at";

/// The [`DeviceRequest`] in `row`.
fn request(row: &QueryResult) -> Result<DeviceRequest, DbErr> {
    Ok(DeviceRequest {
        usr_id: row.try_get("", "usr_id")?,
        id: row.try_get("", "id")?,
        name: row.try_get("", "name")?,
        code: row.try_get("", "code")?,
        expires_at: row.try_get("", "expires_at")?,
    })
}

/// The [`Device`] in `row`.
fn device(row: &QueryResult) -> Result<Device, DbErr> {
    Ok(Device {
        id: row.try_get("", "id")?,
        name: row.try_get("", "name")?,
        approved_at: row.try_get("", "approved_at")?,
        last_used_at: row.try_get("", "last_used_at")?,
    })
}

/// The unexpired request of `usr_id` whose `column` is `value`.
async fn find_request(
    conn: &impl ConnectionTrait,
    column: &'static str,
    usr_id: &str,
    value: &str,
) -> Result<Option<DeviceRequest>, DbErr> {
    let sql = format!(
        "SELECT {REQUEST} FROM device_requests \
         WHERE usr_id = $1 AND {column} = $2 AND expires_at > $3"
    );
    let values = [usr_id.into(), value.into(), now_epoch().into()];
    let row = conn.query_one_raw(statement(&sql, values)).await?;
    row.as_ref().map(request).transpose()
}

/// Deletes every request that expired at or before `now`.
pub(super) async fn purge(conn: &impl ConnectionTrait, now: i64) -> Result<(), DbErr> {
    let sql = "DELETE FROM device_requests WHERE expires_at <= $1";
    let deleted = conn.execute_raw(statement(sql, [now.into()])).await?;
    tracing::debug!(rows = deleted.rows_affected(), "purged device requests");
    Ok(())
}

#[async_trait]
impl DeviceStore for PgStorage {
    #[tracing::instrument(level = "debug", skip_all, fields(device = id))]
    async fn create_device_session(
        &self,
        session: session::ActiveModel,
        id: &str,
        validity: Validity<'_>,
    ) -> Result<DeviceSession, DbErr> {
        let missing = || DbErr::Custom("a new session needs a token and an account".to_owned());
        let token = session.token.try_as_ref().ok_or_else(missing)?;
        let token = session_digest(token);
        let usr_id = session.usr_id.try_as_ref().ok_or_else(missing)?.clone();
        let txn = self.db.begin().await?;
        let approved = txn
            .query_one_raw(statement(
                "SELECT EXISTS (SELECT 1 FROM oidc_identities i WHERE i.usr_id = d.usr_id \
                     AND i.issuer = $3 AND i.signed_in_at > $4) AS valid \
                 FROM devices d WHERE d.usr_id = $1 AND d.id = $2 FOR UPDATE OF d",
                [
                    usr_id.as_str().into(),
                    id.into(),
                    validity.issuer.into(),
                    validity.signed_in_after.into(),
                ],
            ))
            .await?;
        let Some(approved) = approved else {
            return Ok(DeviceSession::Unknown);
        };
        if !approved.try_get::<bool>("", "valid")? {
            return Ok(DeviceSession::Lapsed);
        }
        sessions::create(&txn, session).await?;
        txn.execute_raw(statement(
            "INSERT INTO device_sessions (token, usr_id, device_id) VALUES ($1, $2, $3)",
            [token.into(), usr_id.as_str().into(), id.into()],
        ))
        .await?;
        txn.execute_raw(statement(
            "UPDATE devices SET last_used_at = $3 WHERE usr_id = $1 AND id = $2",
            [usr_id.into(), id.into(), now_epoch().into()],
        ))
        .await?;
        txn.commit().await?;
        Ok(DeviceSession::Created)
    }

    #[tracing::instrument(level = "trace", skip(self))]
    async fn waiting_device(&self, usr_id: &str, id: &str) -> Result<Option<DeviceRequest>, DbErr> {
        find_request(&self.db, "id", usr_id, id).await
    }

    #[tracing::instrument(level = "debug", skip_all, fields(device = %new.id))]
    async fn request_device(&self, new: DeviceRequest) -> Result<DeviceRequest, DbErr> {
        // The conflicting row is locked either way, so it is still there for
        // the read that follows.
        let txn = self.db.begin().await?;
        let sql = "INSERT INTO device_requests AS r (usr_id, id, name, code, expires_at) \
                   VALUES ($1, $2, $3, $4, $5) ON CONFLICT (usr_id, id) DO UPDATE \
                   SET name = EXCLUDED.name, code = EXCLUDED.code, \
                       expires_at = EXCLUDED.expires_at \
                   WHERE r.expires_at <= $6";
        let values = [
            new.usr_id.as_str().into(),
            new.id.as_str().into(),
            new.name.into(),
            new.code.into(),
            new.expires_at.into(),
            now_epoch().into(),
        ];
        txn.execute_raw(statement(sql, values)).await?;
        let sql = format!("SELECT {REQUEST} FROM device_requests WHERE usr_id = $1 AND id = $2");
        let row = txn
            .query_one_raw(statement(&sql, [new.usr_id.into(), new.id.into()]))
            .await?
            .ok_or_else(|| DbErr::Custom("a stored device request is gone".to_owned()))?;
        txn.commit().await?;
        request(&row)
    }

    #[tracing::instrument(level = "trace", skip(self, code))]
    async fn device_request(
        &self,
        usr_id: &str,
        code: &str,
    ) -> Result<Option<DeviceRequest>, DbErr> {
        find_request(&self.db, "code", usr_id, code).await
    }

    #[tracing::instrument(level = "debug", skip(self, code))]
    async fn approve_device(
        &self,
        usr_id: &str,
        code: &str,
        id: &str,
        at: i64,
    ) -> Result<Option<Device>, DbErr> {
        let sql = "WITH spent AS ( \
                       DELETE FROM device_requests \
                       WHERE usr_id = $1 AND code = $2 AND id = $3 AND expires_at > $4 \
                       RETURNING usr_id, id, name) \
                   INSERT INTO devices (usr_id, id, name, approved_at) \
                   SELECT usr_id, id, name, $4 FROM spent \
                   ON CONFLICT (usr_id, id) DO UPDATE \
                   SET name = EXCLUDED.name, approved_at = EXCLUDED.approved_at \
                   RETURNING id, name, approved_at, last_used_at";
        let values = [usr_id.into(), code.into(), id.into(), at.into()];
        let row = self.db.query_one_raw(statement(sql, values)).await?;
        row.as_ref().map(device).transpose()
    }

    #[tracing::instrument(level = "trace", skip(self))]
    async fn devices(&self, usr_id: &str) -> Result<Vec<Device>, DbErr> {
        let sql = "SELECT id, name, approved_at, last_used_at FROM devices \
                   WHERE usr_id = $1 ORDER BY approved_at DESC, id";
        let rows = self
            .db
            .query_all_raw(statement(sql, [usr_id.into()]))
            .await?;
        rows.iter().map(device).collect()
    }

    #[tracing::instrument(level = "debug", skip(self))]
    async fn remove_device(&self, usr_id: &str, id: &str) -> Result<Option<u64>, DbErr> {
        let key = || [usr_id.into(), id.into()];
        let txn = self.db.begin().await?;
        // Waits for a session being issued, so the next statement sees it.
        let lock = "SELECT 1 FROM devices WHERE usr_id = $1 AND id = $2 FOR UPDATE";
        if txn.query_one_raw(statement(lock, key())).await?.is_none() {
            return Ok(None);
        }
        let sessions = "DELETE FROM sessions WHERE token IN \
                        (SELECT token FROM device_sessions WHERE usr_id = $1 AND device_id = $2)";
        let ended = txn.execute_raw(statement(sessions, key())).await?;
        let device = "DELETE FROM devices WHERE usr_id = $1 AND id = $2";
        txn.execute_raw(statement(device, key())).await?;
        txn.commit().await?;
        Ok(Some(ended.rows_affected()))
    }
}
