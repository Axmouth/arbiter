//! Schema migrations against a real PostgreSQL: what connecting a store does to an empty
//! database, to one made by the init script that preceded migrations, and to ones it has
//! to refuse.
//!
//! Uses `ARBITER_TEST_DATABASE_URL` when set and a throwaway container otherwise, and
//! creates a database of its own for each test.

use std::borrow::Cow;
use std::time::Duration;

use arbiter_core::{ALLOW_MIGRATION_SETTING, NodeInfo, NodeStore};
use arbiter_store_pg::PgStore;
use arbiter_store_pg::migrate::{
    self, Held, MIGRATIONS, NOTES, Note, OlderNodes, Plan, migrate_once, migrate_when_clear,
};
use sqlx::migrate::{Migration, MigrationType, Migrator};
use sqlx::{Connection, PgConnection};
use tokio::sync::OnceCell;
use uuid::Uuid;

/// The init script as it was at the first release, before any of the changes the first
/// migration has to make up for.
const FIRST_RELEASE_SCHEMA: &str = include_str!("fixtures/first_release_schema.sql");

static BASE: OnceCell<String> = OnceCell::const_new();

/// Server URL without the trailing `/<database>`.
async fn base() -> &'static str {
    BASE.get_or_init(|| async {
        if let Ok(url) = std::env::var("ARBITER_TEST_DATABASE_URL") {
            let idx = url.rfind('/').expect("database URL must contain a path");
            return url[..idx].to_string();
        }
        use testcontainers::runners::AsyncRunner;
        let container = testcontainers_modules::postgres::Postgres::default()
            .start()
            .await
            .expect("start postgres container");
        let port = container.get_host_port_ipv4(5432).await.expect("postgres container port");
        // Kept for the whole test process; the testcontainers reaper removes it afterwards.
        std::mem::forget(container);
        format!("postgres://postgres:postgres@localhost:{port}")
    })
    .await
}

/// Creates an empty database and returns its URL.
async fn empty_db() -> String {
    let base = base().await;
    let name = format!("mig_{}", Uuid::new_v4().simple());
    let mut admin = PgConnection::connect(&format!("{base}/postgres")).await.expect("connect");
    sqlx::raw_sql(&format!("CREATE DATABASE \"{name}\""))
        .execute(&mut admin)
        .await
        .expect("create database");
    admin.close().await.expect("close");
    format!("{base}/{name}")
}

async fn run_sql(url: &str, sql: &str) {
    let mut conn = PgConnection::connect(url).await.expect("connect");
    sqlx::raw_sql(sql).execute(&mut conn).await.expect("run sql");
    conn.close().await.expect("close");
}

async fn one_number(url: &str, sql: &str) -> i64 {
    let mut conn = PgConnection::connect(url).await.expect("connect");
    let (n,): (i64,) = sqlx::query_as(sql).fetch_one(&mut conn).await.expect("query");
    conn.close().await.expect("close");
    n
}

/// Every column, index and constraint of the database as one line of text each, sorted.
async fn schema_of(url: &str) -> Vec<String> {
    let mut conn = PgConnection::connect(url).await.expect("connect");
    let rows: Vec<(String,)> = sqlx::query_as(
        r#"
        SELECT format('column %s.%s #%s %s null=%s default=%s',
                      table_name, column_name, ordinal_position, data_type, is_nullable,
                      column_default)
        FROM information_schema.columns
        WHERE table_schema = 'public'
        UNION ALL
        SELECT format('index %s: %s', indexname, indexdef)
        FROM pg_indexes
        WHERE schemaname = 'public'
        UNION ALL
        SELECT format('constraint %s on %s: %s', conname, conrelid::regclass,
                      pg_get_constraintdef(oid))
        FROM pg_constraint
        WHERE connamespace = 'public'::regnamespace
        ORDER BY 1
        "#,
    )
    .fetch_all(&mut conn)
    .await
    .expect("read schema");
    conn.close().await.expect("close");
    rows.into_iter().map(|(line,)| line).collect()
}

fn error_of(outcome: arbiter_core::Result<PgStore>) -> String {
    match outcome {
        Ok(_) => panic!("the store connected, where a refusal was expected"),
        Err(e) => e.to_string(),
    }
}

#[tokio::test]
async fn an_empty_database_gets_the_schema_and_a_second_start_changes_nothing() {
    let url = empty_db().await;
    PgStore::new(&url).await.expect("first start");
    let after_first = schema_of(&url).await;
    assert!(after_first.iter().any(|l| l.starts_with("column jobs.id ")), "{after_first:#?}");
    assert!(after_first.iter().any(|l| l.starts_with("column notification_deliveries.id ")));

    PgStore::new(&url).await.expect("second start");
    assert_eq!(schema_of(&url).await, after_first);
    let applied = one_number(&url, "SELECT COUNT(*) FROM _sqlx_migrations WHERE success").await;
    assert_eq!(applied as usize, MIGRATIONS.iter().count());
}

#[tokio::test]
async fn a_database_from_the_first_release_ends_with_the_schema_of_a_new_one() {
    let new = empty_db().await;
    PgStore::new(&new).await.expect("new database");

    let old = empty_db().await;
    run_sql(&old, FIRST_RELEASE_SCHEMA).await;
    let job = Uuid::new_v4();
    run_sql(
        &old,
        &format!(
            "INSERT INTO jobs (id, name, runner_type) VALUES ('{job}', 'kept', 'shell');
             INSERT INTO job_runner_shell (job_id, command) VALUES ('{job}', 'echo kept');
             INSERT INTO pgsql_configs (name, host, username, password_secret, database)
             VALUES ('live', 'db.example', 'app', 'secret:p', 'main');"
        ),
    )
    .await;
    assert_ne!(schema_of(&old).await, schema_of(&new).await, "the fixture is the old schema");

    let store = PgStore::new(&old).await.expect("the old database is taken over");
    assert_eq!(schema_of(&old).await, schema_of(&new).await);

    // What was there is still there, and readable through the store.
    use arbiter_core::ApiStore;
    let kept = store.get_job(job, None).await.expect("the job from before");
    assert_eq!(kept.name, "kept");
    assert_eq!(one_number(&old, "SELECT COUNT(*) FROM pgsql_configs").await, 1);

    // The same target may now be added again once the first is deleted, which the old
    // table constraint refused.
    run_sql(
        &old,
        "UPDATE pgsql_configs SET deleted_at = now();
         INSERT INTO pgsql_configs (name, host, username, password_secret, database)
         VALUES ('again', 'db.example', 'app', 'secret:p', 'main');",
    )
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn nodes_starting_together_apply_each_migration_once() {
    let url = empty_db().await;
    let starts: Vec<_> = (0..6)
        .map(|_| {
            let url = url.clone();
            tokio::spawn(async move { PgStore::new(&url).await.map(|_| ()) })
        })
        .collect();
    for start in starts {
        start.await.expect("no panic").expect("every node starts");
    }
    let applied = one_number(&url, "SELECT COUNT(*) FROM _sqlx_migrations WHERE success").await;
    assert_eq!(applied as usize, MIGRATIONS.iter().count());
}

#[tokio::test]
async fn a_database_upgraded_by_a_newer_build_is_refused() {
    let url = empty_db().await;
    PgStore::new(&url).await.expect("first start");
    // What a later build would leave behind: a migration this one does not have.
    run_sql(
        &url,
        "INSERT INTO _sqlx_migrations (version, description, success, checksum, execution_time)
         VALUES (9999, 'from a later build', TRUE, '\\x00', 0)",
    )
    .await;
    let error = error_of(PgStore::new(&url).await);
    assert!(error.contains("migration 9999") && error.contains("newer build"), "{error}");
}

#[tokio::test]
async fn a_database_older_than_the_first_release_is_refused_and_left_as_it_was() {
    let url = empty_db().await;
    // The shape before run output moved to its own table.
    run_sql(
        &url,
        "CREATE TABLE jobs (id UUID PRIMARY KEY, name TEXT NOT NULL);
         CREATE TABLE job_runs (id UUID PRIMARY KEY, stdout TEXT, stderr TEXT);",
    )
    .await;
    let error = error_of(PgStore::new(&url).await);
    assert!(error.contains("predates the first released"), "{error}");

    // The migration is one transaction: nothing of it stays behind.
    let created = one_number(
        &url,
        "SELECT COUNT(*) FROM information_schema.tables
         WHERE table_schema = 'public' AND table_name IN ('tenants', 'workers', 'events')",
    )
    .await;
    assert_eq!(created, 0);
    assert_eq!(one_number(&url, "SELECT COUNT(*) FROM _sqlx_migrations").await, 0);
}

// ---- nodes of an older build ----
//
// A later build is stood in for by the build's own migrations with more added after
// them. The node of the "older build" is one that knows only the built-in ones.

/// The migrations of a later build: the built-in ones, then `extra` as (description,
/// what older nodes can do), each creating a table named after its description.
struct LaterBuild {
    migrator: Migrator,
    notes: Vec<Note>,
}

impl LaterBuild {
    fn with(extra: &[(&'static str, OlderNodes)]) -> Self {
        let mut migrations: Vec<Migration> = MIGRATIONS.iter().cloned().collect();
        let mut notes: Vec<Note> = NOTES.to_vec();
        for (name, older_nodes) in extra {
            let version = migrations.len() as i64 + 1;
            migrations.push(Migration::new(
                version,
                Cow::Borrowed(*name),
                MigrationType::Simple,
                Cow::Owned(format!("CREATE TABLE {name} (id INT)")),
                false,
            ));
            notes.push(Note { version, checksum: Cow::Borrowed(""), older_nodes: *older_nodes });
        }
        LaterBuild {
            migrator: Migrator { migrations: Cow::Owned(migrations), ..Migrator::DEFAULT },
            notes,
        }
    }

    fn plan(&self) -> Plan<'_> {
        Plan { migrator: &self.migrator, notes: &self.notes }
    }
}

fn node(name: &str) -> NodeInfo {
    NodeInfo {
        id: Uuid::new_v4(),
        display_name: name.to_string(),
        hostname: format!("{name}-host"),
        roles: "api,scheduler,worker".to_string(),
        build: "test".to_string(),
    }
}

/// A database with a node of the current build running on it. Returns the URL and the node.
async fn db_with_running_node(name: &str) -> (String, NodeInfo) {
    let url = empty_db().await;
    let old = node(name);
    assert_eq!(migrate_once(&url, Plan::built_in(), Some(&old)).await.expect("start"), None);
    (url, old)
}

async fn table_exists(url: &str, table: &str) -> bool {
    one_number(url, &format!("SELECT COUNT(*) FROM pg_tables WHERE tablename = '{table}'")).await == 1
}

fn held(outcome: Option<Held>) -> Held {
    outcome.expect("the migration is held back")
}

#[tokio::test]
async fn a_migration_older_nodes_cannot_live_with_waits_until_they_have_stopped() {
    let (url, old) = db_with_running_node("old").await;
    let later = LaterBuild::with(&[("breaking_change", OlderNodes::MustStop)]);
    let new = node("new");

    let waiting = held(migrate_once(&url, later.plan(), Some(&new)).await.expect("pass"));
    assert_eq!((waiting.version, waiting.name.as_str()), (later.plan().newest(), "breaking_change"));
    assert_eq!(waiting.by.len(), 1);
    assert_eq!(waiting.by[0].display_name, "old");
    assert_eq!(waiting.by[0].schema_version, Some(Plan::built_in().newest()));
    assert!(!table_exists(&url, "breaking_change").await, "nothing was changed under the old node");

    // The waiting node is on record, so the old one can show who waits and for what.
    let store = PgStore::new(&url).await.expect("the old build still connects");
    let nodes = store.list_nodes().await.expect("list_nodes");
    let me = nodes.iter().find(|n| n.id == new.id).expect("the waiting node is on record");
    assert_eq!(me.waiting_migration, Some(waiting.version as u32));
    assert_eq!(me.schema_version, waiting.version as u32);
    assert!(me.live);
    let it = nodes.iter().find(|n| n.id == old.id).expect("the old node");
    assert_eq!((it.waiting_migration, it.live), (None, true));

    // Still held on the next try, then the old node stops.
    assert!(migrate_once(&url, later.plan(), Some(&new)).await.expect("pass").is_some());
    store.mark_node_stopped(old.id).await.expect("mark_node_stopped");
    assert_eq!(migrate_once(&url, later.plan(), Some(&new)).await.expect("pass"), None);
    assert!(table_exists(&url, "breaking_change").await);

    // The database is the later build's now: the old build no longer reads the registry.
    let mut conn = PgConnection::connect(&url).await.expect("connect");
    let (waiting_migration,): (Option<i64>,) =
        sqlx::query_as("SELECT waiting_migration FROM nodes WHERE id = $1")
            .bind(new.id)
            .fetch_one(&mut conn)
            .await
            .expect("the new node's entry");
    assert_eq!(waiting_migration, None, "it is up, not waiting");
}

#[tokio::test]
async fn a_migration_older_nodes_can_live_with_is_applied_at_once() {
    let (url, _old) = db_with_running_node("old").await;
    let later = LaterBuild::with(&[("added_table", OlderNodes::CanStay)]);
    assert_eq!(migrate_once(&url, later.plan(), Some(&node("new"))).await.expect("pass"), None);
    assert!(table_exists(&url, "added_table").await);
}

#[tokio::test]
async fn what_comes_before_a_held_migration_is_applied_and_what_comes_after_is_not() {
    let (url, _old) = db_with_running_node("old").await;
    let later = LaterBuild::with(&[
        ("first_addition", OlderNodes::CanStay),
        ("breaking_change", OlderNodes::MustStop),
        ("later_addition", OlderNodes::CanStay),
    ]);
    let waiting = held(migrate_once(&url, later.plan(), Some(&node("new"))).await.expect("pass"));
    assert_eq!(waiting.name, "breaking_change");
    assert!(table_exists(&url, "first_addition").await);
    assert!(!table_exists(&url, "breaking_change").await);
    assert!(!table_exists(&url, "later_addition").await, "it may build on the one held back");
}

#[tokio::test]
async fn a_node_that_stopped_reporting_is_out_of_the_way() {
    let (url, old) = db_with_running_node("old").await;
    let later = LaterBuild::with(&[("breaking_change", OlderNodes::MustStop)]);
    let new = node("new");
    assert!(migrate_once(&url, later.plan(), Some(&new)).await.expect("pass").is_some());

    // Killed, not stopped: it says nothing, and its last report ages.
    run_sql(&url, &format!("UPDATE nodes SET last_seen = now() - interval '5 minutes' WHERE id = '{}'", old.id)).await;
    assert_eq!(migrate_once(&url, later.plan(), Some(&new)).await.expect("pass"), None);
}

#[tokio::test]
async fn an_admin_can_allow_the_migration_over_running_nodes() {
    let (url, _old) = db_with_running_node("old").await;
    let later = LaterBuild::with(&[("breaking_change", OlderNodes::MustStop)]);
    let new = node("new");
    let version = later.plan().newest();
    let allow = |v: i64| {
        format!(
            "INSERT INTO settings (key, value) VALUES ('{ALLOW_MIGRATION_SETTING}', '{v}')
             ON CONFLICT (key) DO UPDATE SET value = EXCLUDED.value"
        )
    };

    // Allowing another migration is not allowing this one.
    run_sql(&url, &allow(version + 1)).await;
    assert!(migrate_once(&url, later.plan(), Some(&new)).await.expect("pass").is_some());

    run_sql(&url, &allow(version)).await;
    assert_eq!(migrate_once(&url, later.plan(), Some(&new)).await.expect("pass"), None);
    assert!(table_exists(&url, "breaking_change").await);
    let left = one_number(&url, &format!("SELECT COUNT(*) FROM settings WHERE key = '{ALLOW_MIGRATION_SETTING}'")).await;
    assert_eq!(left, 0, "the allowance is used up");
}

#[tokio::test]
async fn a_worker_of_a_build_without_the_registry_is_in_the_way() {
    let url = empty_db().await;
    PgStore::new(&url).await.expect("schema");
    // What such a build leaves: a worker that reports, and no entry among the nodes.
    run_sql(
        &url,
        &format!(
            "INSERT INTO workers (id, display_name, hostname, last_seen, capacity, version)
             VALUES ('{}', 'ancient', 'ancient-host', now(), 4, '0.1.0')",
            Uuid::new_v4()
        ),
    )
    .await;
    let later = LaterBuild::with(&[("breaking_change", OlderNodes::MustStop)]);
    let new = node("new");
    let waiting = held(migrate_once(&url, later.plan(), Some(&new)).await.expect("pass"));
    assert_eq!(waiting.by.len(), 1);
    assert_eq!((waiting.by[0].display_name.as_str(), waiting.by[0].schema_version), ("ancient", None));

    run_sql(&url, "UPDATE workers SET last_seen = now() - interval '5 minutes'").await;
    assert_eq!(migrate_once(&url, later.plan(), Some(&new)).await.expect("pass"), None);
}

#[tokio::test]
async fn nodes_of_the_newer_build_do_not_hold_each_other_back() {
    let (url, old) = db_with_running_node("old").await;
    let later = LaterBuild::with(&[("breaking_change", OlderNodes::MustStop)]);
    let (first, second) = (node("new-1"), node("new-2"));

    held(migrate_once(&url, later.plan(), Some(&first)).await.expect("pass"));
    let waiting = held(migrate_once(&url, later.plan(), Some(&second)).await.expect("pass"));
    let names: Vec<&str> = waiting.by.iter().map(|n| n.display_name.as_str()).collect();
    assert_eq!(names, ["old"], "the other waiting node is not in the way");

    run_sql(&url, &format!("UPDATE nodes SET stopped_at = now() WHERE id = '{}'", old.id)).await;
    assert_eq!(migrate_once(&url, later.plan(), Some(&second)).await.expect("pass"), None);
    assert_eq!(migrate_once(&url, later.plan(), Some(&first)).await.expect("pass"), None);
}

#[tokio::test]
async fn without_a_node_to_wait_for_everything_is_applied() {
    // What tests and tools get through PgStore::new.
    let (url, _old) = db_with_running_node("old").await;
    let later = LaterBuild::with(&[("breaking_change", OlderNodes::MustStop)]);
    assert_eq!(migrate_once(&url, later.plan(), None).await.expect("pass"), None);
    assert!(table_exists(&url, "breaking_change").await);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_starting_node_waits_and_goes_ahead_when_the_way_is_clear() {
    let (url, old) = db_with_running_node("old").await;
    let later = LaterBuild::with(&[("breaking_change", OlderNodes::MustStop)]);
    let new = node("new");

    let start = {
        let url = url.clone();
        tokio::spawn(async move {
            migrate_when_clear(&url, later.plan(), &new, Duration::from_millis(100)).await
        })
    };
    tokio::time::sleep(Duration::from_millis(700)).await;
    assert!(!start.is_finished(), "it waits while the old node runs");
    assert!(!table_exists(&url, "breaking_change").await);

    run_sql(&url, &format!("UPDATE nodes SET stopped_at = now() WHERE id = '{}'", old.id)).await;
    tokio::time::timeout(Duration::from_secs(5), start)
        .await
        .expect("it goes ahead once the old node has stopped")
        .expect("no panic")
        .expect("the migration applies");
    assert!(table_exists(&url, "breaking_change").await);
}

#[tokio::test]
async fn the_build_s_own_migrations_all_let_older_nodes_stay() {
    // A reminder more than a rule: the day one of them cannot, this test is where to say
    // which, and the release notes are where to say that the upgrade needs a full stop.
    let must_stop: Vec<i64> =
        migrate::NOTES.iter().filter(|n| n.older_nodes == OlderNodes::MustStop).map(|n| n.version).collect();
    assert_eq!(must_stop, Vec::<i64>::new());
}
