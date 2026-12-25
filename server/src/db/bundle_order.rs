//! The migration numbering `bundles` in the order they were stored.
//!
//! `published_at` counts whole seconds, so two revisions published within one
//! could not be told apart. `seq` settles which is the later. PostgreSQL
//! assigns it, so it is absent from the [`bundle`](super::bundle) model:
//! queried, never written.

pub(super) use migration::BundleOrder;

/// The migration adding `bundles.seq`.
mod migration {
    use sea_orm_migration::prelude::*;
    use sea_orm_migration::sea_orm::ConnectionTrait;

    /// Adds `bundles.seq` and puts it in the latest-revision index.
    pub struct BundleOrder;

    impl MigrationName for BundleOrder {
        fn name(&self) -> &str {
            "m20261225_000011_bundle_order"
        }
    }

    #[async_trait::async_trait]
    impl MigrationTrait for BundleOrder {
        async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
            manager.get_connection().execute_unprepared(UP).await?;
            Ok(())
        }

        async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
            manager.get_connection().execute_unprepared(DOWN).await?;
            Ok(())
        }
    }

    /// The forward migration. Bundles already stored are numbered by
    /// publication time, and within a second by their index rows, whose ids
    /// were assigned as they were stored. The index carries `content_hash` so
    /// a listing finds each document's latest revision without reading
    /// `bundles` itself.
    const UP: &str = "
        ALTER TABLE bundles ADD COLUMN seq BIGINT;
        UPDATE bundles SET seq = stored.seq
            FROM (
                SELECT b.content_hash,
                       ROW_NUMBER() OVER (
                           ORDER BY b.published_at, MIN(r.id), b.content_hash
                       ) AS seq
                FROM bundles b
                LEFT JOIN recipes_index r ON r.bundle_hash = b.content_hash
                GROUP BY b.content_hash
            ) AS stored
            WHERE stored.content_hash = bundles.content_hash;
        ALTER TABLE bundles ALTER COLUMN seq SET NOT NULL;
        ALTER TABLE bundles ALTER COLUMN seq ADD GENERATED ALWAYS AS IDENTITY;
        SELECT setval(
            pg_get_serial_sequence('bundles', 'seq'),
            (SELECT COALESCE(MAX(seq), 0) + 1 FROM bundles),
            false
        );
        DROP INDEX bundles_doc_published_idx;
        CREATE INDEX bundles_doc_latest_idx
            ON bundles (doc_id, published_at DESC, seq DESC) INCLUDE (content_hash);
    ";

    /// The reverse migration.
    const DOWN: &str = "
        DROP INDEX IF EXISTS bundles_doc_latest_idx;
        CREATE INDEX bundles_doc_published_idx ON bundles (doc_id, published_at DESC);
        ALTER TABLE bundles DROP COLUMN IF EXISTS seq;
    ";
}
