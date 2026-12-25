//! The tables behind agent devices (see [`crate::storage::DeviceStore`]).
//! They are read and written only by raw SQL, so they have no entities.
//!
//! - `devices`: the devices each account approved, by key fingerprint.
//! - `device_requests`: devices waiting for approval, with their code.
//! - `device_sessions`: which device a session was issued to.
//!
//! `oidc_identities.signed_in_at` holds when an account's owner last signed
//! in through the provider, which an approval's validity is counted from.

pub use migration::Devices;

/// The migration creating the device tables.
mod migration {
    use sea_orm_migration::prelude::*;
    use sea_orm_migration::sea_orm::ConnectionTrait;

    /// Creates the device tables and adds `oidc_identities.signed_in_at`.
    ///
    /// The previous release runs unchanged against the migrated schema: a
    /// link it adds during a rolling update reads as never signed in, which
    /// keeps that account's devices out until its next sign-in.
    pub struct Devices;

    impl MigrationName for Devices {
        fn name(&self) -> &str {
            "m20261224_000010_devices"
        }
    }

    #[async_trait::async_trait]
    impl MigrationTrait for Devices {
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
        ALTER TABLE oidc_identities ADD COLUMN signed_in_at BIGINT NOT NULL DEFAULT 0;
        UPDATE oidc_identities SET signed_in_at = linked_at;
        CREATE TABLE devices (
            usr_id        TEXT NOT NULL REFERENCES accounts(usr_id) ON DELETE CASCADE,
            id            TEXT NOT NULL,
            name          TEXT NOT NULL,
            approved_at   BIGINT NOT NULL,
            last_used_at  BIGINT,
            PRIMARY KEY (usr_id, id)
        );
        CREATE TABLE device_requests (
            usr_id      TEXT NOT NULL REFERENCES accounts(usr_id) ON DELETE CASCADE,
            id          TEXT NOT NULL,
            name        TEXT NOT NULL,
            code        TEXT NOT NULL,
            expires_at  BIGINT NOT NULL,
            PRIMARY KEY (usr_id, id),
            UNIQUE (usr_id, code)
        );
        CREATE INDEX device_requests_expires_idx ON device_requests (expires_at);
        CREATE TABLE device_sessions (
            token      TEXT PRIMARY KEY REFERENCES sessions(token) ON DELETE CASCADE,
            usr_id     TEXT NOT NULL,
            device_id  TEXT NOT NULL,
            FOREIGN KEY (usr_id, device_id) REFERENCES devices(usr_id, id) ON DELETE CASCADE
        );
        CREATE INDEX device_sessions_device_idx ON device_sessions (usr_id, device_id);
    ";

    /// The reverse migration. A device's sessions go with it: the previous
    /// release would not know them for what they are.
    const DOWN: &str = "
        DELETE FROM sessions WHERE token IN (SELECT token FROM device_sessions);
        DROP TABLE IF EXISTS device_sessions;
        DROP TABLE IF EXISTS device_requests;
        DROP TABLE IF EXISTS devices;
        ALTER TABLE oidc_identities DROP COLUMN IF EXISTS signed_in_at;
    ";
}
