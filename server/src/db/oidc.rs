//! The tables behind sign-in through an OpenID Connect provider (see
//! [`crate::storage::OidcStore`]). They are read and written only by raw
//! SQL, so they have no entities.
//!
//! - `oidc_logins`: a login sent to the provider and not yet back.
//! - `oidc_codes`: a finished login the web app has not redeemed yet.
//! - `oidc_identities`: the subject each account's key is linked to.
//! - `oidc_sessions`: which subject and provider session a session came from.
//! - `oidc_logouts`: accepted logout tokens, so none is replayed and a login
//!   they overlap is refused.
//!
//! `oidc_order_seq` numbers logins and logouts in one order, which every
//! replica shares whatever its clock says.

pub use migration::Oidc;

/// The migration creating the `oidc_*` tables.
mod migration {
    use sea_orm_migration::prelude::*;
    use sea_orm_migration::sea_orm::ConnectionTrait;

    /// Creates the `oidc_*` tables. It adds tables only, so the previous
    /// release runs unchanged against the migrated schema during a rolling
    /// update.
    pub struct Oidc;

    impl MigrationName for Oidc {
        fn name(&self) -> &str {
            "m20261224_000009_oidc"
        }
    }

    #[async_trait::async_trait]
    impl MigrationTrait for Oidc {
        async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
            manager.get_connection().execute_unprepared(UP).await?;
            Ok(())
        }

        async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
            manager.get_connection().execute_unprepared(DOWN).await?;
            Ok(())
        }
    }

    /// The forward migration.
    const UP: &str = "
        CREATE SEQUENCE oidc_order_seq;
        CREATE TABLE oidc_logins (
            state          TEXT PRIMARY KEY,
            nonce          TEXT NOT NULL,
            pkce_verifier  TEXT NOT NULL,
            return_to      TEXT NOT NULL,
            challenge      TEXT NOT NULL,
            seq            BIGINT NOT NULL DEFAULT nextval('oidc_order_seq'),
            expires_at     BIGINT NOT NULL
        );
        CREATE INDEX oidc_logins_expires_idx ON oidc_logins (expires_at);
        CREATE TABLE oidc_codes (
            code        TEXT PRIMARY KEY,
            challenge   TEXT NOT NULL,
            issuer      TEXT NOT NULL,
            sub         TEXT NOT NULL,
            sid         TEXT,
            expires_at  BIGINT NOT NULL
        );
        CREATE TABLE oidc_identities (
            usr_id     TEXT PRIMARY KEY REFERENCES accounts(usr_id) ON DELETE CASCADE,
            issuer     TEXT NOT NULL,
            sub        TEXT NOT NULL,
            linked_at  BIGINT NOT NULL
        );
        CREATE INDEX oidc_identities_subject_idx ON oidc_identities (issuer, sub);
        CREATE TABLE oidc_sessions (
            token   TEXT PRIMARY KEY REFERENCES sessions(token) ON DELETE CASCADE,
            issuer  TEXT NOT NULL,
            sub     TEXT NOT NULL,
            sid     TEXT
        );
        CREATE INDEX oidc_sessions_sub_idx ON oidc_sessions (issuer, sub);
        CREATE INDEX oidc_sessions_sid_idx ON oidc_sessions (issuer, sid);
        CREATE TABLE oidc_logouts (
            issuer      TEXT NOT NULL,
            jti         TEXT NOT NULL,
            sub         TEXT,
            sid         TEXT,
            seq         BIGINT NOT NULL DEFAULT nextval('oidc_order_seq'),
            expires_at  BIGINT NOT NULL,
            PRIMARY KEY (issuer, jti)
        );
        CREATE INDEX oidc_logouts_expires_idx ON oidc_logouts (expires_at);
    ";

    /// The reverse migration.
    const DOWN: &str = "
        DROP TABLE IF EXISTS oidc_logouts;
        DROP TABLE IF EXISTS oidc_sessions;
        DROP TABLE IF EXISTS oidc_identities;
        DROP TABLE IF EXISTS oidc_codes;
        DROP TABLE IF EXISTS oidc_logins;
        DROP SEQUENCE IF EXISTS oidc_order_seq;
    ";
}
