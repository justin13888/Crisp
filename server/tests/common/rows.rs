//! The rows the server's active models describe, for the in-memory store.

use crisp_server::db::{account, bundle, session};
use crisp_server::quota::Usage;
use crisp_server::storage::session_digest;
use sea_orm::ActiveValue;

/// Extracts the value of a `Set` active-model field.
pub(super) fn taken<T>(value: ActiveValue<T>) -> T
where
    T: Into<sea_orm::Value> + sea_orm::sea_query::ValueType + std::fmt::Debug,
{
    value.unwrap()
}

/// The row `account` inserts.
pub(super) fn account_model(account: account::ActiveModel) -> account::Model {
    account::Model {
        usr_id: taken(account.usr_id),
        username: taken(account.username),
        display_name: taken(account.display_name),
        ed25519_pk: taken(account.ed25519_pk),
        ml_dsa_65_pk: taken(account.ml_dsa_65_pk),
        signed_profile: taken(account.signed_profile),
        created_at: taken(account.created_at),
    }
}

/// The row `session` inserts, keyed by its token's digest.
pub(super) fn session_model(session: session::ActiveModel) -> session::Model {
    session::Model {
        token: session_digest(&taken(session.token)),
        usr_id: taken(session.usr_id),
        created_at: taken(session.created_at),
        expires_at: taken(session.expires_at),
    }
}

/// What `usr_id` stores among `bundles`.
pub(super) fn usage_of(bundles: &[bundle::Model], usr_id: &str) -> Usage {
    let own = bundles.iter().filter(|b| b.published_by == usr_id);
    Usage {
        bytes: own.clone().map(|b| b.size_bytes as u64).sum(),
        bundles: own.count() as u64,
    }
}
