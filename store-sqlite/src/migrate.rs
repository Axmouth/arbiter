//! Schema migrations for the SQLite backend.
//!
//! The schema is the files in `migrations/`, applied in the order of their numbers when a
//! store is opened; the file records what it has received in its `_sqlx_migrations`
//! table. The rules are those of the PostgreSQL backend (see `arbiter-store-pg`'s
//! `migrate` module): a migration that has been applied anywhere is never edited, a
//! change is a new file with the next number and an entry in `RECORDED` below, and a file
//! holding a migration this build does not know is refused.
//!
//! The two backends number their migrations separately. They hold the same schema in
//! different dialects, and a change usually needs a file on each side, but nothing
//! requires the numbers to line up.
//!
//! Nothing is held back here for the sake of older nodes, as the PostgreSQL backend does:
//! a SQLite file serves the one node that has it open.

use std::collections::HashSet;

use arbiter_core::{ArbiterError, Result};
use sqlx::SqlitePool;
use sqlx::migrate::{Migrate, MigrateError, Migrator};

/// The migrations in `migrations/`, embedded at compile time.
pub static MIGRATIONS: Migrator = sqlx::migrate!("./migrations");

/// Brings the file behind `pool` up to the schema this build expects.
///
/// SQLite has no lock for the migrator to take: two callers on the same new file would
/// both find it empty and both try to create the schema. `SqliteStore::connect` lets one
/// opening through at a time for this reason, among others.
pub async fn migrate(pool: &SqlitePool) -> Result<()> {
    let mut conn = pool
        .acquire()
        .await
        .map_err(|e| ArbiterError::DatabaseError(e.to_string()))?;

    // Before migrations the schema was a script run on every open, which left no record
    // of what a file holds. Such a file cannot be told apart from one at any older state,
    // and SQLite cannot add what an older one lacks without rebuilding its tables, so it
    // is refused rather than taken for current. No node has run on this backend, so the
    // files this turns away are leftovers of tests.
    let (recorded, has_tables): (bool, bool) = sqlx::query_as(
        "SELECT EXISTS (SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = '_sqlx_migrations'),
                EXISTS (SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'jobs')",
    )
    .fetch_one(&mut *conn)
    .await
    .map_err(|e| ArbiterError::DatabaseError(e.to_string()))?;
    if has_tables && !recorded {
        return Err(ArbiterError::DatabaseError(
            "this SQLite file was created before schema migrations and carries no record of \
             its schema, so it cannot be upgraded; start from a new file"
                .to_string(),
        ));
    }

    apply(&mut conn).await.map_err(explain)
}

async fn apply(conn: &mut sqlx::SqliteConnection) -> std::result::Result<(), MigrateError> {
    conn.ensure_migrations_table().await?;
    let before: HashSet<i64> = conn
        .list_applied_migrations()
        .await?
        .into_iter()
        .map(|m| m.version)
        .collect();

    MIGRATIONS.run_direct(conn).await?;

    for m in MIGRATIONS.iter().filter(|m| !before.contains(&m.version)) {
        tracing::info!(version = m.version, name = %m.description, "applied schema migration");
    }
    Ok(())
}

/// Says what a refusal means for whoever is opening the store.
fn explain(e: MigrateError) -> ArbiterError {
    let msg = match &e {
        MigrateError::VersionMissing(v) => format!(
            "the database has schema migration {v}, which this build does not know: it was \
             upgraded by a newer build of Arbiter, and an older one cannot use it"
        ),
        MigrateError::VersionMismatch(v) => format!(
            "schema migration {v} in this build is not the one that was applied to the \
             database: the build was made from a migration file that changed after release"
        ),
        other => format!("schema migration failed: {other}"),
    };
    ArbiterError::DatabaseError(msg)
}

#[cfg(test)]
mod tests {
    use super::MIGRATIONS;
    use crate::SqliteStore;

    /// Every migration with the SHA-384 of its file. A mismatch means a file changed
    /// after it was recorded here, which no database that already has it would accept.
    /// A new migration is added with its checksum once its text is final.
    const RECORDED: &[(i64, &str)] = &[
        (
            1,
            "f0a360582cac0a1cbea9763687f2a7d7c824dcfe9444e8df1c9d54ed4b57d16499b1fc4e1a346ad9b6b4b0ead0234f5a",
        ),
        (
            2,
            "a853c8ccab50048dc4aa76039e5799cee57ca6b5253ef7990ad5194ef573e624213f3fb9c191d17078baced63aadc712",
        ),
        (
            3,
            "bd22e8a1f029d63dd8b2e6f601f1f159b60545d1b745cfb7aceca734c0f01d05bab8fea45bdf166b426af48691da773d",
        ),
    ];

    fn hex(bytes: &[u8]) -> String {
        bytes.iter().map(|b| format!("{b:02x}")).collect()
    }

    fn temp_path() -> String {
        let path = std::env::temp_dir()
            .join(format!("arbiter_migrate_{}.db", uuid::Uuid::new_v4().simple()));
        path.to_str().expect("utf-8 temp path").to_string()
    }

    fn error_of(outcome: arbiter_core::Result<SqliteStore>) -> String {
        match outcome {
            Ok(_) => panic!("the store opened, where a refusal was expected"),
            Err(e) => e.to_string(),
        }
    }

    async fn count(store: &SqliteStore, sql: &str) -> i64 {
        let (n,): (i64,) = sqlx::query_as(sql).fetch_one(&store.pool).await.expect("query");
        n
    }

    #[test]
    fn migrations_match_their_recorded_checksums() {
        for m in MIGRATIONS.iter() {
            assert!(
                !m.sql.contains('\r'),
                "migration {} has CRLF line endings, which changes its checksum",
                m.version
            );
        }
        let found: Vec<(i64, String)> =
            MIGRATIONS.iter().map(|m| (m.version, hex(&m.checksum))).collect();
        let recorded: Vec<(i64, String)> =
            RECORDED.iter().map(|(v, c)| (*v, c.to_string())).collect();
        assert_eq!(
            found, recorded,
            "a migration was edited after it was recorded, or a new one is not recorded yet"
        );
    }

    #[test]
    fn migrations_are_numbered_without_gaps() {
        let versions: Vec<i64> = MIGRATIONS.iter().map(|m| m.version).collect();
        let expected: Vec<i64> = (1..=versions.len() as i64).collect();
        assert_eq!(versions, expected);
    }

    #[tokio::test]
    async fn a_new_file_gets_the_schema_and_reopening_changes_nothing() {
        let path = temp_path();
        let first = SqliteStore::connect(&path).await.expect("first open");
        let objects = "SELECT COUNT(*) FROM sqlite_master";
        let before = count(&first, objects).await;
        assert_eq!(count(&first, "SELECT COUNT(*) FROM tenants").await, 1, "the default tenant");
        drop(first);

        let again = SqliteStore::connect(&path).await.expect("second open");
        assert_eq!(count(&again, objects).await, before);
        assert_eq!(
            count(&again, "SELECT COUNT(*) FROM _sqlx_migrations WHERE success").await as usize,
            MIGRATIONS.iter().count()
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn stores_opened_together_on_a_new_file_all_open() {
        let path = temp_path();
        let opens: Vec<_> = (0..16)
            .map(|_| {
                let path = path.clone();
                tokio::spawn(async move { SqliteStore::connect(&path).await })
            })
            .collect();
        let mut stores = Vec::new();
        for open in opens {
            stores.push(open.await.expect("no panic").expect("every store opens"));
        }
        assert_eq!(
            count(&stores[0], "SELECT COUNT(*) FROM _sqlx_migrations").await as usize,
            MIGRATIONS.iter().count()
        );
    }

    #[tokio::test]
    async fn a_file_upgraded_by_a_newer_build_is_refused() {
        let path = temp_path();
        let store = SqliteStore::connect(&path).await.expect("first open");
        // What a later build would leave behind: a migration this one does not have.
        sqlx::query(
            "INSERT INTO _sqlx_migrations (version, description, success, checksum, execution_time)
             VALUES (9999, 'from a later build', 1, x'00', 0)",
        )
        .execute(&store.pool)
        .await
        .expect("insert");
        drop(store);

        let error = error_of(SqliteStore::connect(&path).await);
        assert!(error.contains("migration 9999") && error.contains("newer build"), "{error}");
    }

    #[tokio::test]
    async fn a_file_from_before_migrations_is_refused() {
        let path = temp_path();
        {
            use sqlx::Connection;
            let mut conn = sqlx::SqliteConnection::connect(&format!("sqlite:{path}?mode=rwc"))
                .await
                .expect("create file");
            sqlx::raw_sql("CREATE TABLE jobs (id TEXT PRIMARY KEY, name TEXT NOT NULL)")
                .execute(&mut conn)
                .await
                .expect("old table");
            conn.close().await.expect("close");
        }
        let error = error_of(SqliteStore::connect(&path).await);
        assert!(error.contains("before schema migrations"), "{error}");
    }
}
