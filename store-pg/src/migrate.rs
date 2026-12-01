//! Schema migrations for the PostgreSQL backend.
//!
//! The schema is the files in `migrations/`, applied in the order of their numbers. They
//! are compiled into the binary, and every node applies the ones its database lacks
//! before it does anything else, so an upgraded node needs no step done by hand first.
//! The database records what it has received in the `_sqlx_migrations` table.
//!
//! Rules that follow from how applied migrations are recognised (a number, and a checksum
//! of the file's bytes):
//!
//! - A migration that has reached any database is never edited again, not even in its
//!   comments or line endings. A node whose copy differs from the one applied refuses to
//!   start. `.gitattributes` pins these files to LF for the same reason.
//! - A schema change is a new file with the next number, `NNNN_what_it_does.sql`, and an
//!   entry in `RECORDED` below. The SQLite backend has its own set and usually needs the
//!   matching change.
//! - A node refuses a database that holds a migration it does not know. That is an older
//!   build pointed at a database a newer build has upgraded, and running it would mean
//!   queries against a schema it was not written for.
//!
//! Each migration runs in one transaction together with its record, so a failed one
//! leaves the database as it was.

use std::collections::HashSet;

use arbiter_core::{ArbiterError, Result};
use sqlx::migrate::{Migrate, MigrateError, Migrator};
use sqlx::{Connection, PgConnection};

/// The migrations in `migrations/`, embedded at compile time.
pub static MIGRATIONS: Migrator = sqlx::migrate!("./migrations");

/// Brings the database at `url` up to the schema this build expects.
///
/// Uses a connection of its own rather than one from a pool. The migrator serialises
/// nodes that start together with a session-level advisory lock, which a failed run does
/// not release; closing the connection does, where a pooled one would go back to the
/// pool still holding it.
pub async fn migrate(url: &str) -> Result<()> {
    let mut conn = PgConnection::connect(url)
        .await
        .map_err(|e| ArbiterError::DatabaseError(e.to_string()))?;
    let outcome = apply(&mut conn).await;
    let _ = conn.close().await;
    outcome.map_err(explain)
}

async fn apply(conn: &mut PgConnection) -> std::result::Result<(), MigrateError> {
    // PostgreSQL sends a notice for every IF NOT EXISTS that finds its object, and sqlx
    // logs each one: a line on every start for the migrations table, and some forty when
    // the first migration takes over an existing database. Warnings still come through.
    sqlx::query("SET client_min_messages = warning").execute(&mut *conn).await?;

    // Taken here as well as inside `run`, so that the list of what was already applied
    // and the run itself see the same state, and the log names what this node did.
    // Advisory locks nest within a session.
    conn.lock().await?;
    conn.ensure_migrations_table().await?;
    let before: HashSet<i64> = conn
        .list_applied_migrations()
        .await?
        .into_iter()
        .map(|m| m.version)
        .collect();

    MIGRATIONS.run_direct(conn).await?;
    conn.unlock().await?;

    for m in MIGRATIONS.iter().filter(|m| !before.contains(&m.version)) {
        tracing::info!(version = m.version, name = %m.description, "applied schema migration");
    }
    Ok(())
}

/// Says what a refusal means for whoever is starting the node.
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

    /// Every migration with the SHA-384 of its file. A mismatch means a file changed
    /// after it was recorded here, which no database that already has it would accept.
    /// A new migration is added with its checksum once its text is final.
    const RECORDED: &[(i64, &str)] = &[
        (
            1,
            "141873a855bcf25a76f303dca8fc01179af8e03a69223ee0c5a96e39d98db50081149cbd4ac1213cc7329542df48d8ef",
        ),
        (
            2,
            "a8541cc0b3c681284a4359079acd6f300912a3df6a2d24e2738bcbeda3d30bc249d33fb262d2119be788d8b767b828b8",
        ),
    ];

    fn hex(bytes: &[u8]) -> String {
        bytes.iter().map(|b| format!("{b:02x}")).collect()
    }

    #[test]
    fn migrations_match_their_recorded_checksums() {
        let found: Vec<(i64, String)> =
            MIGRATIONS.iter().map(|m| (m.version, hex(&m.checksum))).collect();
        for m in MIGRATIONS.iter() {
            assert!(
                !m.sql.contains('\r'),
                "migration {} has CRLF line endings, which changes its checksum",
                m.version
            );
        }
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
}
