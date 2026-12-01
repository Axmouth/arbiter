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
//!   entry in [`NOTES`] below. The SQLite backend has its own set and usually needs the
//!   matching change.
//! - A node refuses a database that holds a migration it does not know. That is an older
//!   build pointed at a database a newer build has upgraded, and running it would mean
//!   queries against a schema it was not written for.
//!
//! Each migration runs in one transaction together with its record, so a failed one
//! leaves the database as it was.
//!
//! # Nodes of an older build
//!
//! Refusing to start protects an older node that starts late. It does nothing for one
//! that is already running when a newer node arrives and changes the schema under it.
//! So each migration says in [`NOTES`] whether nodes without it can go on working once
//! it is applied ([`OlderNodes`]):
//!
//! - `CanStay`: the change only adds, and nothing the older build reads or writes
//!   behaves differently. Applied at once. This is what a rolling upgrade needs.
//! - `MustStop`: the older build would fail or do the wrong thing. A node starting
//!   through [`migrate_when_clear`] does not apply such a migration while a node that
//!   lacks it is running. It applies what comes before, records in the node registry
//!   that it is waiting and for what, and tries again every few seconds. It goes ahead
//!   when the nodes in its way have stopped, or when an admin allows it through one of
//!   them (the [`ALLOW_MIGRATION_SETTING`] setting).
//!
//! Which nodes are running is read from the `nodes` table, where every node reports
//! (see `NodeStore`), and from the `workers` table for builds from before that table
//! existed: a worker that is reporting but has no entry among the nodes is such a build.
//! A node of such a build without the worker role cannot be seen at all.
//!
//! The check and the node's own entry in the registry are made under the migrator's
//! lock. A node that got past its own start before this one took the lock has therefore
//! put itself on record, and one that comes after finds the newer schema and refuses.

use std::borrow::Cow;
use std::collections::HashMap;
use std::time::Duration;

use arbiter_core::{ALLOW_MIGRATION_SETTING, ArbiterError, NODE_LIVE_SECS, NodeInfo, Result};
use sqlx::migrate::{Migrate, MigrateError, Migrator};
use sqlx::{Connection, PgConnection};

/// The migrations in `migrations/`, embedded at compile time.
pub static MIGRATIONS: Migrator = sqlx::migrate!("./migrations");

/// Whether nodes of a build without a migration can go on working once it is applied.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OlderNodes {
    CanStay,
    MustStop,
}

/// What is recorded about a migration besides its file.
#[derive(Debug, Clone)]
pub struct Note {
    pub version: i64,
    /// The SHA-384 of the file. A mismatch means the file changed after it was recorded
    /// here, which no database that already has it would accept.
    pub checksum: Cow<'static, str>,
    pub older_nodes: OlderNodes,
}

const fn note(version: i64, checksum: &'static str, older_nodes: OlderNodes) -> Note {
    Note { version, checksum: Cow::Borrowed(checksum), older_nodes }
}

/// One entry for every migration, added with it once its text is final. Deciding
/// `older_nodes` is part of writing a migration: `CanStay` is a claim about the previous
/// build, to be checked against what that build reads and writes.
pub static NOTES: &[Note] = &[
    note(
        1,
        "141873a855bcf25a76f303dca8fc01179af8e03a69223ee0c5a96e39d98db50081149cbd4ac1213cc7329542df48d8ef",
        OlderNodes::CanStay,
    ),
    note(
        2,
        "a8541cc0b3c681284a4359079acd6f300912a3df6a2d24e2738bcbeda3d30bc249d33fb262d2119be788d8b767b828b8",
        OlderNodes::CanStay,
    ),
    note(3, "e5b29fedacd223eae590061f991c7b22a26db788a500590d164bbe07810641a3cb9610744921031a6f4d7b7982c79db9", OlderNodes::CanStay),
];

/// A set of migrations with their notes. The build's own is [`Plan::built_in`]; tests
/// make others to stand for a later build.
#[derive(Clone, Copy)]
pub struct Plan<'a> {
    pub migrator: &'a Migrator,
    pub notes: &'a [Note],
}

impl Plan<'static> {
    pub fn built_in() -> Self {
        Plan { migrator: &MIGRATIONS, notes: NOTES }
    }
}

impl Plan<'_> {
    /// The newest migration of the plan: what a node of this build knows.
    pub fn newest(&self) -> i64 {
        self.migrator.iter().map(|m| m.version).max().unwrap_or(0)
    }

    /// A migration without a note is treated as one older nodes cannot live with. The
    /// tests refuse a build in which a note is missing, so this is a fallback only.
    fn older_nodes(&self, version: i64) -> OlderNodes {
        self.notes
            .iter()
            .find(|n| n.version == version)
            .map(|n| n.older_nodes)
            .unwrap_or(OlderNodes::MustStop)
    }
}

/// A node in the way of a migration.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OlderNode {
    pub display_name: String,
    pub hostname: String,
    /// The newest migration its build knows. `None` for a build from before nodes
    /// recorded that.
    pub schema_version: Option<i64>,
}

/// A migration that was not applied because nodes that lack it are running.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Held {
    pub version: i64,
    pub name: String,
    pub by: Vec<OlderNode>,
}

/// Brings the database at `url` up to the schema this build expects, without regard to
/// other nodes. For tests and tools. A node starts through [`migrate_when_clear`].
pub async fn migrate(url: &str) -> Result<()> {
    match migrate_once(url, Plan::built_in(), None).await? {
        None => Ok(()),
        Some(held) => unreachable!("nothing is held back without a node to hold it for: {held:?}"),
    }
}

/// Brings the database up to date for the node `me`, waiting for as long as nodes of an
/// older build are in the way of a migration they cannot live with (see the module
/// documentation). Returns once every migration of `plan` is applied and the node is on
/// record as running.
pub async fn migrate_when_clear(
    url: &str,
    plan: Plan<'_>,
    me: &NodeInfo,
    retry_every: Duration,
) -> Result<()> {
    let mut last: Option<Held> = None;
    loop {
        let Some(held) = migrate_once(url, plan, Some(me)).await? else {
            if last.is_some() {
                tracing::info!("the nodes in the way are gone, or the upgrade was allowed: starting");
            }
            return Ok(());
        };
        // Said again whenever the picture changes, not on every try.
        if last.as_ref() != Some(&held) {
            let names: Vec<String> = held
                .by
                .iter()
                .map(|n| format!("'{}' on {}", n.display_name, n.hostname))
                .collect();
            tracing::warn!(
                "not starting yet: schema migration {} ({}) would break {} node(s) of an older \
                 build that are still running: {}. Waiting for them to stop. An admin can allow \
                 the upgrade from one of them.",
                held.version,
                held.name,
                held.by.len(),
                names.join(", ")
            );
        }
        last = Some(held);
        tokio::time::sleep(retry_every).await;
    }
}

/// One pass: applies what can be applied, and reports the migration that could not be,
/// if any. With `me` given, the node is put on record, as waiting for that migration or
/// as running.
///
/// Uses a connection of its own rather than one from a pool. The migrator serialises
/// nodes that start together with a session-level advisory lock, which a failed pass
/// does not release; closing the connection does, where a pooled one would go back to
/// the pool still holding it.
pub async fn migrate_once(url: &str, plan: Plan<'_>, me: Option<&NodeInfo>) -> Result<Option<Held>> {
    let mut conn = PgConnection::connect(url)
        .await
        .map_err(|e| ArbiterError::DatabaseError(e.to_string()))?;
    let outcome = pass(&mut conn, plan, me).await;
    let _ = conn.close().await;
    outcome.map_err(explain)
}

async fn pass(
    conn: &mut PgConnection,
    plan: Plan<'_>,
    me: Option<&NodeInfo>,
) -> std::result::Result<Option<Held>, MigrateError> {
    // PostgreSQL sends a notice for every IF NOT EXISTS that finds its object, and sqlx
    // logs each one: a line on every start for the migrations table, and some forty when
    // the first migration takes over an existing database. Warnings still come through.
    sqlx::query("SET client_min_messages = warning").execute(&mut *conn).await?;

    conn.lock().await?;
    conn.ensure_migrations_table().await?;
    if let Some(version) = conn.dirty_version().await? {
        return Err(MigrateError::Dirty(version));
    }

    let applied: HashMap<i64, Cow<'static, [u8]>> = conn
        .list_applied_migrations()
        .await?
        .into_iter()
        .map(|m| (m.version, m.checksum))
        .collect();
    // A migration this build does not have: the database was upgraded by a newer one.
    if let Some(unknown) = applied.keys().filter(|v| !plan.migrator.version_exists(**v)).min() {
        return Err(MigrateError::VersionMissing(*unknown));
    }

    let mut held = None;
    let mut used_allowance = false;
    for migration in plan.migrator.iter().filter(|m| !m.migration_type.is_down_migration()) {
        if let Some(checksum) = applied.get(&migration.version) {
            if *checksum != migration.checksum {
                return Err(MigrateError::VersionMismatch(migration.version));
            }
            continue;
        }
        if let Some(me) = me
            && plan.older_nodes(migration.version) == OlderNodes::MustStop
        {
            let by = nodes_lacking(conn, migration.version, me).await?;
            if !by.is_empty() {
                if allowed(conn, migration.version).await? {
                    used_allowance = true;
                    tracing::warn!(
                        "applying schema migration {} although {} node(s) of an older build are \
                         running: an admin allowed it",
                        migration.version,
                        by.len()
                    );
                } else {
                    held = Some(Held {
                        version: migration.version,
                        name: migration.description.to_string(),
                        by,
                    });
                    // Nothing after it either: migrations build on each other.
                    break;
                }
            }
        }
        conn.apply(migration).await?;
        tracing::info!(version = migration.version, name = %migration.description, "applied schema migration");
    }

    if used_allowance {
        // The allowance was for this upgrade, not for the next one.
        sqlx::query("DELETE FROM settings WHERE key = $1")
            .bind(ALLOW_MIGRATION_SETTING)
            .execute(&mut *conn)
            .await?;
    }
    // On record before the lock is let go, so that a node checking next sees this one.
    if let Some(me) = me
        && registry_exists(conn).await?
    {
        let waiting = held.as_ref().map(|h: &Held| h.version);
        put_node(&mut *conn, me, plan.newest(), waiting).await?;
    }
    conn.unlock().await?;
    Ok(held)
}

async fn registry_exists(conn: &mut PgConnection) -> std::result::Result<bool, sqlx::Error> {
    sqlx::query_scalar("SELECT to_regclass('nodes') IS NOT NULL").fetch_one(conn).await
}

/// The running nodes whose build does not know migration `version`, other than `me`.
async fn nodes_lacking(
    conn: &mut PgConnection,
    version: i64,
    me: &NodeInfo,
) -> std::result::Result<Vec<OlderNode>, sqlx::Error> {
    type Row = (String, String, Option<i64>);
    let rows: Vec<Row> = if registry_exists(conn).await? {
        sqlx::query_as(
            r#"
            SELECT display_name, hostname, schema_version
            FROM nodes
            WHERE id <> $1
              AND stopped_at IS NULL
              AND last_seen > now() - $2 * interval '1 second'
              AND schema_version < $3
            UNION ALL
            SELECT w.display_name, w.hostname, NULL
            FROM workers w
            WHERE w.id <> $1
              AND w.last_seen > now() - $2 * interval '1 second'
              AND NOT EXISTS (SELECT 1 FROM nodes n WHERE n.id = w.id)
            ORDER BY 1
            "#,
        )
        .bind(me.id)
        .bind(NODE_LIVE_SECS as i32)
        .bind(version)
        .fetch_all(&mut *conn)
        .await?
    } else {
        // No registry yet: every worker that reports is a build from before it.
        sqlx::query_as(
            r#"
            SELECT display_name, hostname, NULL::BIGINT
            FROM workers
            WHERE id <> $1 AND last_seen > now() - $2 * interval '1 second'
            ORDER BY 1
            "#,
        )
        .bind(me.id)
        .bind(NODE_LIVE_SECS as i32)
        .fetch_all(&mut *conn)
        .await?
    };
    Ok(rows
        .into_iter()
        .map(|(display_name, hostname, schema_version)| OlderNode { display_name, hostname, schema_version })
        .collect())
}

/// Whether an admin has allowed migration `version` to be applied over running nodes.
async fn allowed(conn: &mut PgConnection, version: i64) -> std::result::Result<bool, sqlx::Error> {
    let value: Option<String> = sqlx::query_scalar("SELECT value FROM settings WHERE key = $1")
        .bind(ALLOW_MIGRATION_SETTING)
        .fetch_optional(conn)
        .await?;
    Ok(value.is_some_and(|v| v.trim() == version.to_string()))
}

/// Writes a node's entry in the registry: created, or refreshed as running now. Used by
/// a node before it has a store (above) and by the store's `report_node` afterwards, so
/// the statement only relies on the columns the `nodes` table was created with.
pub(crate) async fn put_node<'e, E>(
    executor: E,
    node: &NodeInfo,
    schema_version: i64,
    waiting_migration: Option<i64>,
) -> std::result::Result<(), sqlx::Error>
where
    E: sqlx::Executor<'e, Database = sqlx::Postgres>,
{
    sqlx::query(
        r#"
        INSERT INTO nodes (id, display_name, hostname, roles, build, schema_version,
                           started_at, last_seen, stopped_at, waiting_migration)
        VALUES ($1, $2, $3, $4, $5, $6, now(), now(), NULL, $7)
        ON CONFLICT (id) DO UPDATE
        SET display_name = EXCLUDED.display_name,
            hostname = EXCLUDED.hostname,
            roles = EXCLUDED.roles,
            build = EXCLUDED.build,
            schema_version = EXCLUDED.schema_version,
            -- A node that comes back after a stop has started anew.
            started_at = CASE WHEN nodes.stopped_at IS NULL THEN nodes.started_at ELSE now() END,
            last_seen = now(),
            stopped_at = NULL,
            waiting_migration = EXCLUDED.waiting_migration
        "#,
    )
    .bind(node.id)
    .bind(&node.display_name)
    .bind(&node.hostname)
    .bind(&node.roles)
    .bind(&node.build)
    .bind(schema_version)
    .bind(waiting_migration)
    .execute(executor)
    .await?;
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
    use super::{MIGRATIONS, NOTES};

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
            NOTES.iter().map(|n| (n.version, n.checksum.to_string())).collect();
        assert_eq!(
            found, recorded,
            "a migration was edited after it was recorded, or a new one has no note yet"
        );
    }

    #[test]
    fn migrations_are_numbered_without_gaps() {
        let versions: Vec<i64> = MIGRATIONS.iter().map(|m| m.version).collect();
        let expected: Vec<i64> = (1..=versions.len() as i64).collect();
        assert_eq!(versions, expected);
    }
}
