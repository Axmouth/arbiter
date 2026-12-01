//! Runs claimed ahead of their time, on the embedded SQLite backend with real
//! subprocesses: a worker arms the run, starts it when its time comes and not before,
//! gives it back when told to stop, and leaves it alone once it has been cancelled.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration as StdDuration, Instant};

use arbiter_core::{
    ArbiterError, Clock, DEFAULT_TENANT_ID, JobRun, JobRunState, MAX_PREARM_SECS, MisfirePolicy,
    Result, RetryConfig, RunnerConfig, RuntimeDefaults, RuntimeSettings, SecretResolver, Store,
    SystemClock, WorkerConfig,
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

/// An enabled job that may be claimed `lead` seconds ahead, with one run `in_secs` from now.
async fn job_with_run_ahead(
    store: &StoreRef,
    name: &str,
    command: String,
    env: &[(&str, &str)],
    lead: u32,
    in_secs: i64,
) -> (Uuid, DateTime<Utc>) {
    let job = store
        .create_job(
            DEFAULT_TENANT_ID,
            name,
            None,
            RunnerConfig::Shell { command, working_dir: None, timeout_sec: None },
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
