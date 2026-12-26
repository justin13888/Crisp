//! The `sign_ins` table: when each account's owner last signed in.
//!
//! A session row cannot answer that, since it is deleted once it ends. The
//! table is read and written only by raw SQL (see
//! [`crate::storage::AccountDirectory`]), so it has no entity.

pub(super) use migration::SignIns;

/// The migration creating `sign_ins`.
mod migration {
    use sea_orm_migration::prelude::*;
    use sea_orm_migration::sea_orm::ConnectionTrait;

    /// Creates `sign_ins`. It adds a table only, so the previous release runs
    /// unchanged against the migrated schema during a rolling update.
    pub struct SignIns;

    impl MigrationName for SignIns {
        fn name(&self) -> &str {
            "m20261226_000012_sign_ins"
        }
    }

    #[async_trait::async_trait]
    impl MigrationTrait for SignIns {
        async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
            manager.get_connection().execute_unprepared(UP).await?;
            Ok(())
        }

        async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
            manager.get_connection().execute_unprepared(DOWN).await?;
            Ok(())
        }
    }

    /// The forward migration. Two records tell when an account's owner last
    /// signed in, and the later one counts:
    ///
    /// - the sessions still stored, except an agent device's, which signs in
    ///   by itself;
    /// - `oidc_identities.signed_in_at`, which outlives the sessions. It is 0
    ///   where no time is known, and covers the provider user, so accounts
    ///   that share one start from the same time.
    const UP: &str = "
        CREATE TABLE sign_ins (
            usr_id        TEXT PRIMARY KEY REFERENCES accounts(usr_id) ON DELETE CASCADE,
            signed_in_at  BIGINT NOT NULL
        );
        INSERT INTO sign_ins (usr_id, signed_in_at)
            SELECT usr_id, MAX(at) FROM (
                SELECT usr_id, created_at AS at FROM sessions
                WHERE token NOT IN (SELECT token FROM device_sessions)
                UNION ALL
                SELECT usr_id, signed_in_at FROM oidc_identities WHERE signed_in_at > 0
            ) known
            GROUP BY usr_id;
    ";

    /// The reverse migration.
    const DOWN: &str = "DROP TABLE IF EXISTS sign_ins;";
}
