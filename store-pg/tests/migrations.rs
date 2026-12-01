//! Schema migrations against a real PostgreSQL: what connecting a store does to an empty
//! database, to one made by the init script that preceded migrations, and to ones it has
//! to refuse.
//!
//! Uses `ARBITER_TEST_DATABASE_URL` when set and a throwaway container otherwise, and
//! creates a database of its own for each test.

use arbiter_store_pg::PgStore;
use arbiter_store_pg::migrate::MIGRATIONS;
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
