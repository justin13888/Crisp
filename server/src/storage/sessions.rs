//! The SQL behind sessions: issuing, resolving, listing, and ending them.
//! Every row is keyed by [`session_digest`], never by the token itself.

use sea_orm::ActiveValue::Set;
use sea_orm::sea_query::{Expr, ExprTrait, Query, Value};
use sea_orm::{
    ActiveModelTrait, ColumnTrait, ConnectionTrait, DbErr, EntityTrait, QueryFilter, QueryOrder,
    QuerySelect, Select,
};
use sha2::{Digest, Sha256};

use super::{ProviderSession, Validity};
use crate::db::{session, suspension};
use crate::util::now_epoch;

/// The key a session is stored and looked up under: the hex-encoded SHA-256
/// digest of its bearer token.
///
/// The token is 256 bits of randomness, so an unsalted fast hash suffices: a
/// database read yields digests, which cannot be presented as tokens and
/// cannot be inverted to recover one.
#[must_use]
pub fn session_digest(token: &str) -> String {
    hex::encode(Sha256::digest(token.as_bytes()))
}

/// Stores `session` under the digest of the token it carries.
pub(super) async fn create(
    conn: &impl ConnectionTrait,
    mut session: session::ActiveModel,
) -> Result<(), DbErr> {
    let token = session
        .token
        .take()
        .ok_or_else(|| DbErr::Custom("a new session needs a token".to_owned()))?;
    session.token = Set(session_digest(&token));
    session.insert(conn).await?;
    Ok(())
}

/// The unexpired session for the presented `token`, if any, unless its
/// account is suspended.
///
/// The suspension is checked in the same statement that resolves the
/// session, so a session issued by a login that raced a committing
/// suspension never authenticates.
pub(super) async fn valid(
    conn: &impl ConnectionTrait,
    token: &str,
) -> Result<Option<session::Model>, DbErr> {
    find_valid(token).one(conn).await
}

/// The query behind [`valid`].
fn find_valid(token: &str) -> Select<session::Entity> {
    let suspended = Query::select()
        .column(suspension::Column::UsrId)
        .from(suspension::Entity)
        .to_owned();
    session::Entity::find_by_id(session_digest(token))
        .filter(session::Column::ExpiresAt.gt(now_epoch()))
        .filter(session::Column::UsrId.not_in_subquery(suspended))
}

/// [`valid`], for a session issued through the OpenID Connect provider
/// `validity` names, or to a device whose approval still counts: one from
/// before the server required either, or from another provider, no longer
/// authenticates.
pub(super) async fn valid_from(
    conn: &impl ConnectionTrait,
    token: &str,
    validity: Validity<'_>,
) -> Result<Option<ProviderSession>, DbErr> {
    let through_provider = Expr::cust_with_values(
        "EXISTS (SELECT 1 FROM oidc_sessions o WHERE o.token = sessions.token AND o.issuer = $1)",
        [validity.issuer],
    );
    let values: [Value; 2] = [validity.issuer.into(), validity.signed_in_after.into()];
    let through_device = Expr::cust_with_values(
        "EXISTS (SELECT 1 FROM device_sessions d JOIN oidc_identities i ON i.usr_id = d.usr_id \
         WHERE d.token = sessions.token AND i.issuer = $1 AND i.signed_in_at > $2)",
        values,
    );
    let device = "(SELECT d.device_id FROM device_sessions d WHERE d.token = sessions.token)";
    let row: Option<(String, String, i64, i64, Option<String>)> = find_valid(token)
        .filter(through_provider.or(through_device))
        .expr_as(Expr::cust(device), "device_id")
        .into_tuple()
        .one(conn)
        .await?;
    Ok(row.map(
        |(token, usr_id, created_at, expires_at, device)| ProviderSession {
            session: session::Model {
                token,
                usr_id,
                created_at,
                expires_at,
            },
            device,
        },
    ))
}

/// Deletes the session for the presented `token`.
pub(super) async fn delete(conn: &impl ConnectionTrait, token: &str) -> Result<(), DbErr> {
    session::Entity::delete_by_id(session_digest(token))
        .exec(conn)
        .await?;
    Ok(())
}

/// Deletes every session `usr_id` holds, expired or not, in one statement;
/// returns how many there were.
pub(super) async fn delete_for(conn: &impl ConnectionTrait, usr_id: &str) -> Result<u64, DbErr> {
    let deleted = session::Entity::delete_many()
        .filter(session::Column::UsrId.eq(usr_id))
        .exec(conn)
        .await?;
    Ok(deleted.rows_affected)
}

/// The unexpired sessions `usr_id` holds, newest first.
pub(super) async fn live_for(
    conn: &impl ConnectionTrait,
    usr_id: &str,
) -> Result<Vec<session::Model>, DbErr> {
    session::Entity::find()
        .filter(session::Column::UsrId.eq(usr_id))
        .filter(session::Column::ExpiresAt.gt(now_epoch()))
        .order_by_desc(session::Column::CreatedAt)
        .order_by_asc(session::Column::Token)
        .all(conn)
        .await
}
