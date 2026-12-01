//! Runs claimed ahead of their time, on the embedded SQLite backend with real
//! subprocesses: a worker arms the run, starts it when its time comes and not before,
//! gives it back when told to stop, and leaves it alone once it has been cancelled.
//!
//! And what the worker sets up while a run is armed: an interpreter that has loaded the
//! job's module and run its `prepare`, and an open database connection. The interpreter
//! tests need `node` or `python3` and the database test `ARBITER_TEST_DATABASE_URL`; each
//! is skipped without what it needs.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration as StdDuration, Instant};

use arbiter_core::{
    ArbiterError, Clock, DEFAULT_TENANT_ID, DbEngine, JobRun, JobRunState, MAX_PREARM_SECS,
    MisfirePolicy, Result, RetryConfig, RunnerConfig, RuntimeDefaults, RuntimeSettings,
    SecretResolver, Store, SystemClock, WorkerConfig,
};
use arbiter_store_sqlite::SqliteStore;
use arbiter_worker::{Secrets, Shutdown, run_worker_loop};
use async_trait::async_trait;
use chrono::{DateTime, Duration, Utc};
use tokio::task::JoinHandle;
use uuid::Uuid;

type StoreRef = Arc<dyn Store + Send + Sync>;

async fn fresh_store() -> StoreRef {
    let path = std::env::temp_dir().join(format!("arbiter_prearm_{}.db", Uuid::new_v4().simple()));
    let store = SqliteStore::connect(path.to_str().expect("utf-8 temp path"))
        .await
        .expect("SqliteStore::connect");
    Arc::new(store)
}

fn worker_cfg() -> WorkerConfig {
    WorkerConfig {
        worker_id: Uuid::new_v4(),
        display_name: "test".to_string(),
        capacity: 4,
        hostname: "test".to_string(),
        tick_interval_ms: 50,
        heartbeat_interval_ms: 1_000,
        dead_after_secs: 30,
        shutdown_grace_secs: 30,
        restart_count: 0,
        version: "test".to_string(),
    }
}

/// Starts a worker on `store`. The returned handle resolves when the worker has stopped.
async fn start_worker(store: &StoreRef, secrets: Secrets) -> (Uuid, Shutdown, JoinHandle<()>) {
    let cfg = worker_cfg();
    let id = cfg.worker_id;
    store.insert_worker(id, "test", "test", "test", 0).await.expect("insert_worker");
    let settings = RuntimeSettings::new(
        store.clone(),
        RuntimeDefaults {
            misfire_catchup_secs: 0,
            run_retention_secs: 0,
            prune_interval_secs: 3600,
            scheduler_backstop_secs: 180,
            worker_claim_backstop_secs: 300,
            max_log_bytes: 0,
        },
    );
    let shutdown = Shutdown::default();
    let clock: Arc<dyn Clock> = Arc::new(SystemClock);
    let handle =
        tokio::spawn(run_worker_loop(store.clone(), cfg, secrets, settings, clock, shutdown.clone()));
    (id, shutdown, handle)
}

/// An enabled shell job that may be claimed `lead` seconds ahead, with one run `in_secs`
/// from now.
async fn job_with_run_ahead(
    store: &StoreRef,
    name: &str,
    command: String,
    env: &[(&str, &str)],
    lead: u32,
    in_secs: i64,
) -> (Uuid, DateTime<Utc>) {
    let runner = RunnerConfig::Shell { command, working_dir: None, timeout_sec: None };
    job_ahead(store, name, runner, env, lead, in_secs).await
}

/// An enabled job that may be claimed `lead` seconds ahead, with one run `in_secs` from now.
async fn job_ahead(
    store: &StoreRef,
    name: &str,
    runner: RunnerConfig,
    env: &[(&str, &str)],
    lead: u32,
    in_secs: i64,
) -> (Uuid, DateTime<Utc>) {
    let job = store
        .create_job(
            DEFAULT_TENANT_ID,
            name,
            None,
            runner,
            1,
            MisfirePolicy::RunImmediately,
            RetryConfig::default(),
        )
        .await
        .expect("create_job");
    if !env.is_empty() {
        let vars = env.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect();
        store.set_job_env(job.id, vars).await.expect("set_job_env");
    }
    store.set_job_prearm(job.id, lead).await.expect("set_job_prearm");
    store.enable_job(job.id).await.expect("enable_job");
    let at = Utc::now() + Duration::seconds(in_secs);
    store.insert_job_run_if_missing(job.id, at).await.expect("insert run");
    (job.id, at)
}

async fn only_run(store: &StoreRef, job: Uuid) -> JobRun {
    let runs = store
        .list_recent_runs(None, None, None, Some(job), None, None)
        .await
        .expect("list_recent_runs");
    assert_eq!(runs.len(), 1, "the job has one run");
    runs[0].clone()
}

/// Polls the job's one run until `done` holds, and returns it.
async fn wait_for(store: &StoreRef, job: Uuid, what: &str, done: impl Fn(&JobRun) -> bool) -> JobRun {
    let started = Instant::now();
    while started.elapsed() < StdDuration::from_secs(15) {
        let run = only_run(store, job).await;
        if done(&run) {
            return run;
        }
        tokio::time::sleep(StdDuration::from_millis(10)).await;
    }
    panic!("never happened: {what} (the run is {:?})", only_run(store, job).await.state);
}

fn finished(run: &JobRun) -> bool {
    run.state.is_terminal()
}

async fn stop(shutdown: Shutdown, handle: JoinHandle<()>) {
    shutdown.drain.cancel();
    tokio::time::timeout(StdDuration::from_secs(10), handle)
        .await
        .expect("the worker did not stop in time")
        .expect("the worker loop panicked");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_run_claimed_ahead_starts_at_its_time_and_not_before() {
    let store = fresh_store().await;
    let (job, at) = job_with_run_ahead(&store, "ahead", "echo done".into(), &[], 10, 2).await;
    let (worker, shutdown, handle) = start_worker(&store, None).await;

    let armed = wait_for(&store, job, "armed", |r| matches!(r.state, JobRunState::Armed)).await;
    assert!(Utc::now() < at, "it is armed ahead of its time");
    assert_eq!(armed.worker_id, Some(worker));
    assert!(armed.started_at.is_none());

    let done = wait_for(&store, job, "finished", finished).await;
    assert!(matches!(done.state, JobRunState::Succeeded), "{:?}", done.error);
    let started = done.started_at.expect("a start time");
    let late = started - at;
    assert!(late >= Duration::zero(), "started {late} before its time");
    assert!(late < Duration::milliseconds(500), "started {late} after its time");

    stop(shutdown, handle).await;
}

/// Knows the secret `late` only once it has been switched on.
struct LateSecret(Arc<AtomicBool>);

#[async_trait]
impl SecretResolver for LateSecret {
    async fn resolve_secret(&self, _tenant: Uuid, name: &str) -> Result<String> {
        if name == "late" && self.0.load(Ordering::Relaxed) {
            Ok("here".to_string())
        } else {
            Err(ArbiterError::NotFound(format!("secret {name}")))
        }
    }
}

// The values a run needs are looked up when it is armed. A lookup that fails then must not
// decide the run: it is made again at the run's time, as it would have been without the
// head start.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_secret_missing_when_armed_is_looked_up_again_at_the_time() {
    let store = fresh_store().await;
    let there = Arc::new(AtomicBool::new(false));
    let secrets: Secrets = Some(Arc::new(LateSecret(there.clone())));
    let env = [("TOKEN", "secret:late")];
    let (job, _at) = job_with_run_ahead(&store, "late-secret", "echo done".into(), &env, 10, 2).await;
    let (_worker, shutdown, handle) = start_worker(&store, secrets).await;

    wait_for(&store, job, "armed", |r| matches!(r.state, JobRunState::Armed)).await;
    // Armed means the first lookup has been made, or is about to be: give it a moment,
    // then create the secret, well before the run's time.
    tokio::time::sleep(StdDuration::from_millis(300)).await;
    there.store(true, Ordering::Relaxed);

    let done = wait_for(&store, job, "finished", finished).await;
    assert!(matches!(done.state, JobRunState::Succeeded), "{:?}", done.error);
    stop(shutdown, handle).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_run_that_cannot_be_prepared_fails_at_its_time_not_before() {
    let store = fresh_store().await;
    let secrets: Secrets = Some(Arc::new(LateSecret(Arc::new(AtomicBool::new(false)))));
    let env = [("TOKEN", "secret:late")];
    let (job, at) = job_with_run_ahead(&store, "no-secret", "echo done".into(), &env, 10, 2).await;
    let (_worker, shutdown, handle) = start_worker(&store, secrets).await;

    let done = wait_for(&store, job, "finished", finished).await;
    assert!(matches!(done.state, JobRunState::Failed));
    assert!(done.error.as_deref().unwrap_or("").contains("secret"), "{:?}", done.error);
    assert!(done.started_at.expect("a start time") >= at, "it is not failed ahead of its time");
    stop(shutdown, handle).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_stopping_worker_gives_an_armed_run_back_at_once() {
    let store = fresh_store().await;
    let (job, _at) =
        job_with_run_ahead(&store, "far", "echo done".into(), &[], MAX_PREARM_SECS, 25).await;
    let (_worker, shutdown, handle) = start_worker(&store, None).await;
    wait_for(&store, job, "armed", |r| matches!(r.state, JobRunState::Armed)).await;

    let asked = Instant::now();
    stop(shutdown, handle).await;
    assert!(
        asked.elapsed() < StdDuration::from_secs(3),
        "it does not wait for the run's time: {:?}",
        asked.elapsed()
    );
    let back = only_run(&store, job).await;
    assert!(matches!(back.state, JobRunState::Queued), "{:?}", back.state);
    assert_eq!(back.worker_id, None);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_run_cancelled_while_armed_never_starts() {
    let store = fresh_store().await;
    let marker = std::env::temp_dir().join(format!("arbiter_prearm_{}.txt", Uuid::new_v4().simple()));
    let command = format!("echo ran > \"{}\"", marker.display());
    let (job, at) = job_with_run_ahead(&store, "cancelled", command, &[], 10, 2).await;
    let (_worker, shutdown, handle) = start_worker(&store, None).await;

    let armed = wait_for(&store, job, "armed", |r| matches!(r.state, JobRunState::Armed)).await;
    store.cancel_run(armed.id).await.expect("cancel_run");

    // Past its time, with room for a command that had started to leave its mark.
    let past = (at - Utc::now()).to_std().unwrap_or_default() + StdDuration::from_millis(1500);
    tokio::time::sleep(past).await;
    assert!(matches!(only_run(&store, job).await.state, JobRunState::Cancelled));
    assert!(!marker.exists(), "the command ran");
    stop(shutdown, handle).await;
}

// ---- what is set up while a run is armed ----

fn has_binary(name: &str) -> bool {
    std::process::Command::new(name)
        .arg("--version")
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

/// Writes a runner module into a new temp dir and returns the dir.
fn write_module(file_name: &str, contents: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!("arbiter_prearm_mod_{}", Uuid::new_v4().simple()));
    std::fs::create_dir_all(&dir).expect("create module dir");
    std::fs::write(dir.join(file_name), contents).expect("write module");
    dir
}

fn millis(at: DateTime<Utc>) -> i64 {
    at.timestamp_millis()
}

/// What a module of the tests below returns: when its `prepare` ran and when its
/// entrypoint was called, in milliseconds since the epoch.
fn prepared_and_ran(run: &JobRun) -> (i64, i64) {
    let doc: serde_json::Value =
        serde_json::from_str(run.result.as_deref().expect("a result")).expect("a JSON result");
    (doc["preparedAt"].as_i64().expect("preparedAt"), doc["ranAt"].as_i64().expect("ranAt"))
}

/// The claim that matters: `prepare` took most of a second and ran ahead of the run's
/// time, and the entrypoint was still called at that time. Started when due instead, the
/// entrypoint would be late by the interpreter's start plus that second.
fn assert_prepared_ahead(run: &JobRun, at: DateTime<Utc>) {
    assert!(matches!(run.state, JobRunState::Succeeded), "{:?} {:?}", run.state, run.error);
    let (prepared, ran) = prepared_and_ran(run);
    assert!(prepared < millis(at) - 1000, "prepare ran {} ms before the time", millis(at) - prepared);
    let late = ran - millis(at);
    assert!((0..500).contains(&late), "the entrypoint was called {late} ms after the time");
}

const NODE_SLOW_PREPARE: &str = r#"
let preparedAt = null;
exports.prepare = async (ctx) => {
  preparedAt = Date.now();
  await new Promise((resolve) => setTimeout(resolve, 800));
};
exports.run = async (ctx) => ({ preparedAt, ranAt: Date.now() });
"#;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_node_job_is_loaded_and_prepared_ahead_and_called_on_time() {
    if !has_binary("node") {
        eprintln!("skipping: node not found");
        return;
    }
    let dir = write_module("slowprep.js", NODE_SLOW_PREPARE);
    let store = fresh_store().await;
    let runner = RunnerConfig::Node {
        module: "slowprep".to_string(),
        function_name: "run".to_string(),
        timeout_sec: Some(30),
    };
    let env = [("NODE_PATH", dir.to_str().expect("utf-8 path"))];
    let (job, at) = job_ahead(&store, "node-ahead", runner, &env, 10, 4).await;
    let (_worker, shutdown, handle) = start_worker(&store, None).await;

    let done = wait_for(&store, job, "finished", finished).await;
    assert_prepared_ahead(&done, at);
    stop(shutdown, handle).await;
}

const PYTHON_SLOW_PREPARE: &str = r#"
import time

_prepared_at = None


def prepare(ctx):
    global _prepared_at
    _prepared_at = int(time.time() * 1000)
    time.sleep(0.8)


def run(ctx):
    return {"preparedAt": _prepared_at, "ranAt": int(time.time() * 1000)}
"#;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_python_job_is_loaded_and_prepared_ahead_and_called_on_time() {
    if !has_binary("python3") {
        eprintln!("skipping: python3 not found");
        return;
    }
    let dir = write_module("slowprep.py", PYTHON_SLOW_PREPARE);
    let store = fresh_store().await;
    let runner = RunnerConfig::Python {
        module: "slowprep".to_string(),
        class_name: "run".to_string(),
        timeout_sec: Some(30),
    };
    let env = [("PYTHONPATH", dir.to_str().expect("utf-8 path"))];
    let (job, at) = job_ahead(&store, "python-ahead", runner, &env, 10, 4).await;
    let (_worker, shutdown, handle) = start_worker(&store, None).await;

    let done = wait_for(&store, job, "finished", finished).await;
    assert_prepared_ahead(&done, at);
    stop(shutdown, handle).await;
}

/// `prepare` fails until the file named by FLAG exists.
const NODE_PREPARE_NEEDS_FLAG: &str = r#"
const fs = require("fs");
let preparedAt = null;
exports.prepare = async (ctx) => {
  if (!fs.existsSync(process.env.FLAG)) {
    throw new Error("not ready yet");
  }
  preparedAt = Date.now();
};
exports.run = async (ctx) => ({ preparedAt, ranAt: Date.now() });
"#;

// A `prepare` that fails ahead of the time ends the held process. The run is then done by
// a process started at its time, whose `prepare` gets its own try, as it would have had
// without the head start.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_prepare_that_fails_ahead_is_tried_again_at_the_time() {
    if !has_binary("node") {
        eprintln!("skipping: node not found");
        return;
    }
    let dir = write_module("needsflag.js", NODE_PREPARE_NEEDS_FLAG);
    let flag = dir.join("ready.flag");
    let store = fresh_store().await;
    let runner = RunnerConfig::Node {
        module: "needsflag".to_string(),
        function_name: "run".to_string(),
        timeout_sec: Some(30),
    };
    let env = [
        ("NODE_PATH", dir.to_str().expect("utf-8 path")),
        ("FLAG", flag.to_str().expect("utf-8 path")),
    ];
    let (job, at) = job_ahead(&store, "node-second-try", runner, &env, 10, 4).await;
    let (_worker, shutdown, handle) = start_worker(&store, None).await;

    wait_for(&store, job, "armed", |r| matches!(r.state, JobRunState::Armed)).await;
    // Long enough for the held process to have started and failed, and well ahead of the time.
    tokio::time::sleep(StdDuration::from_millis(2000)).await;
    assert!(matches!(only_run(&store, job).await.state, JobRunState::Armed), "nothing is decided early");
    std::fs::write(&flag, "ready").expect("write flag");

    let done = wait_for(&store, job, "finished", finished).await;
    assert!(matches!(done.state, JobRunState::Succeeded), "{:?} {:?}", done.state, done.error);
    let (prepared, _ran) = prepared_and_ran(&done);
    assert!(prepared >= millis(at), "the prepare that worked is the one made at the time");
    stop(shutdown, handle).await;
}

/// `prepare` keeps writing the time to the file named by BEAT for as long as the process
/// lives; the entrypoint leaves the file named by MARK.
const NODE_HEARTBEAT: &str = r#"
const fs = require("fs");
exports.prepare = async (ctx) => {
  setInterval(() => fs.writeFileSync(process.env.BEAT, String(Date.now())), 50);
};
exports.run = async (ctx) => {
  fs.writeFileSync(process.env.MARK, "ran");
  return "ran";
};
"#;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_held_process_is_stopped_when_its_run_is_cancelled() {
    if !has_binary("node") {
        eprintln!("skipping: node not found");
        return;
    }
    let dir = write_module("heartbeat.js", NODE_HEARTBEAT);
    let (beat, mark) = (dir.join("beat.txt"), dir.join("mark.txt"));
    let store = fresh_store().await;
    let runner = RunnerConfig::Node {
        module: "heartbeat".to_string(),
        function_name: "run".to_string(),
        timeout_sec: Some(30),
    };
    let env = [
        ("NODE_PATH", dir.to_str().expect("utf-8 path")),
        ("BEAT", beat.to_str().expect("utf-8 path")),
        ("MARK", mark.to_str().expect("utf-8 path")),
    ];
    let (job, at) = job_ahead(&store, "node-cancelled", runner, &env, 10, 4).await;
    let (_worker, shutdown, handle) = start_worker(&store, None).await;

    let armed = wait_for(&store, job, "armed", |r| matches!(r.state, JobRunState::Armed)).await;
    for _ in 0..300 {
        if beat.exists() {
            break;
        }
        tokio::time::sleep(StdDuration::from_millis(10)).await;
    }
    assert!(beat.exists(), "the held process is alive and has run prepare");
    store.cancel_run(armed.id).await.expect("cancel_run");

    // The worker finds out at the run's time, and stops the process then.
    let past = (at - Utc::now()).to_std().unwrap_or_default() + StdDuration::from_millis(1500);
    tokio::time::sleep(past).await;
    let before = std::fs::read_to_string(&beat).expect("beat");
    tokio::time::sleep(StdDuration::from_millis(500)).await;
    let after = std::fs::read_to_string(&beat).expect("beat");
    assert_eq!(before, after, "the held process is still running");
    assert!(!mark.exists(), "the entrypoint was called");
    assert!(matches!(only_run(&store, job).await.state, JobRunState::Cancelled));
    stop(shutdown, handle).await;
}

/// Knows the password of the test database under the name `pg`.
struct PgPassword(String);

#[async_trait]
impl SecretResolver for PgPassword {
    async fn resolve_secret(&self, _tenant: Uuid, name: &str) -> Result<String> {
        if name == "pg" {
            Ok(self.0.clone())
        } else {
            Err(ArbiterError::NotFound(format!("secret {name}")))
        }
    }
}

/// (host, port, user, password, database) of a `postgres://user:pass@host:port/db` URL.
fn parse_pg_url(url: &str) -> Option<(String, u16, String, String, String)> {
    let rest = url.strip_prefix("postgres://").or_else(|| url.strip_prefix("postgresql://"))?;
    let (creds, hostpart) = rest.split_once('@')?;
    let (user, pass) = creds.split_once(':')?;
    let (hostport, db) = hostpart.split_once('/')?;
    let db = db.split('?').next().unwrap_or(db);
    let (host, port) = hostport.split_once(':')?;
    Some((host.to_string(), port.parse().ok()?, user.to_string(), pass.to_string(), db.to_string()))
}

// The query records when its own connection was opened. For an armed run that is while
// it was held, well before the run's time; the query itself runs at the time. The store
// behind the worker is PostgreSQL here, on a database of its own, because the SQLite store
// does not hold database jobs; the query goes to that same database.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_database_job_runs_at_its_time_on_a_connection_opened_ahead() {
    use sqlx::Connection as _;
    let Ok(url) = std::env::var("ARBITER_TEST_DATABASE_URL") else {
        eprintln!("skipping: ARBITER_TEST_DATABASE_URL unset");
        return;
    };
    let (host, port, user, pass, _) = parse_pg_url(&url).expect("parse the database URL");
    let database = format!("prearm_{}", Uuid::new_v4().simple());
    let mut admin = sqlx::postgres::PgConnection::connect(&url).await.expect("connect");
    sqlx::query(&format!("CREATE DATABASE \"{database}\""))
        .execute(&mut admin)
        .await
        .expect("create database");
    let target = format!("{}/{database}", &url[..url.rfind('/').expect("a path")]);

    let store: StoreRef =
        Arc::new(arbiter_store_pg::PgStore::new(&target).await.expect("PgStore::new"));
    let mut probe = sqlx::postgres::PgConnection::connect(&target).await.expect("connect");
    sqlx::query("CREATE TABLE prearm_probe (ran_at TIMESTAMPTZ, connected_at TIMESTAMPTZ)")
        .execute(&mut probe)
        .await
        .expect("create probe table");

    let config = store
        .create_db_config(DEFAULT_TENANT_ID, DbEngine::PgSql, "target", &host, port, &user, "secret:pg", &database)
        .await
        .expect("create_db_config");
    let runner = RunnerConfig::PgSql {
        config_id: config.id,
        query: "INSERT INTO prearm_probe SELECT clock_timestamp(), backend_start \
                FROM pg_stat_activity WHERE pid = pg_backend_pid()"
            .to_string(),
        timeout_sec: Some(30),
    };
    let (job, at) = job_ahead(&store, "pg-ahead", runner, &[], 10, 4).await;
    let secrets: Secrets = Some(Arc::new(PgPassword(pass)));
    let (_worker, shutdown, handle) = start_worker(&store, secrets).await;

    let done = wait_for(&store, job, "finished", finished).await;
    assert!(matches!(done.state, JobRunState::Succeeded), "{:?} {:?}", done.state, done.error);
    // Milliseconds since the epoch, as the worker's sqlx is built without chrono.
    let (ran_at, connected_at): (f64, f64) = sqlx::query_as(
        "SELECT (extract(epoch FROM ran_at) * 1000)::float8,
                (extract(epoch FROM connected_at) * 1000)::float8
         FROM prearm_probe",
    )
    .fetch_one(&mut probe)
    .await
    .expect("the query left its row");

    let due = millis(at) as f64;
    assert!(connected_at < due - 1000.0, "connected {} ms before the time", due - connected_at);
    let late = ran_at - due;
    assert!((0.0..500.0).contains(&late), "the query ran {late} ms after the time");
    stop(shutdown, handle).await;
}
