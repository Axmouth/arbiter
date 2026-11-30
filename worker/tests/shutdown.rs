//! A worker that is asked to stop, on the embedded SQLite backend with real subprocesses:
//! it takes no more runs, lets the ones in progress finish within its grace period, and
//! hands back the ones that do not.

use std::sync::Arc;
use std::time::{Duration as StdDuration, Instant};

use arbiter_core::{
    Clock, DEFAULT_TENANT_ID, JobRun, JobRunState, MisfirePolicy, RetryConfig, RunnerConfig,
    RuntimeDefaults, RuntimeSettings, Store, SystemClock, WorkerConfig,
};
use arbiter_store_sqlite::SqliteStore;
use arbiter_worker::{Shutdown, run_worker_loop};
use chrono::{Duration, Utc};
use tokio::task::JoinHandle;
use uuid::Uuid;

type StoreRef = Arc<dyn Store + Send + Sync>;

async fn fresh_store() -> StoreRef {
    let path = std::env::temp_dir().join(format!("arbiter_stop_{}.db", Uuid::new_v4().simple()));
    let store = SqliteStore::connect(path.to_str().expect("utf-8 temp path"))
        .await
        .expect("SqliteStore::connect");
    Arc::new(store)
}

fn worker_cfg(shutdown_grace_secs: u64) -> WorkerConfig {
    WorkerConfig {
        worker_id: Uuid::new_v4(),
        display_name: "test".to_string(),
        capacity: 4,
        hostname: "test".to_string(),
        tick_interval_ms: 50,
        heartbeat_interval_ms: 1_000,
        dead_after_secs: 30,
        shutdown_grace_secs,
        restart_count: 0,
        version: "test".to_string(),
    }
}

/// A shell command that takes about `secs` seconds and then prints "done".
fn takes(secs: u32) -> String {
    if cfg!(windows) {
        // One echo request a second, the first at once.
        format!("ping -n {} 127.0.0.1 > NUL & echo done", secs + 1)
    } else {
        format!("sleep {secs}; echo done")
    }
}

/// An enabled job with one due run.
async fn job_with_due_run(store: &StoreRef, name: &str, command: String) -> Uuid {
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
    store.enable_job(job.id).await.expect("enable_job");
    store
        .insert_job_run_if_missing(job.id, Utc::now() - Duration::seconds(5))
        .await
        .expect("insert run");
    job.id
}

async fn only_run(store: &StoreRef, job: Uuid) -> JobRun {
    let runs = store
        .list_recent_runs(None, None, None, Some(job), None, None)
        .await
        .expect("list_recent_runs");
    assert_eq!(runs.len(), 1, "the job has one run");
    runs[0].clone()
}

async fn wait_until_running(store: &StoreRef, job: Uuid) {
    for _ in 0..400 {
        if matches!(only_run(store, job).await.state, JobRunState::Running) {
            return;
        }
        tokio::time::sleep(StdDuration::from_millis(25)).await;
    }
    panic!("the run never started");
}

/// Starts a worker on `store`. The returned handle resolves when the worker has stopped.
async fn start_worker(store: &StoreRef, cfg: WorkerConfig) -> (Shutdown, JoinHandle<()>) {
    store
        .insert_worker(cfg.worker_id, "test", "test", "test", 0)
        .await
        .expect("insert_worker");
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
    let handle = tokio::spawn(run_worker_loop(
        store.clone(),
        cfg,
        None,
        settings,
        clock,
        shutdown.clone(),
    ));
    (shutdown, handle)
}

async fn stopped_within(handle: JoinHandle<()>, limit: StdDuration) -> StdDuration {
    let started = Instant::now();
    tokio::time::timeout(limit, handle)
        .await
        .expect("the worker did not stop in time")
        .expect("the worker loop panicked");
    started.elapsed()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_run_in_progress_finishes_and_nothing_new_starts() {
    let store = fresh_store().await;
    let cfg = worker_cfg(30);
    let slow = job_with_due_run(&store, "in-progress", takes(2)).await;
    let (shutdown, worker) = start_worker(&store, cfg).await;
    wait_until_running(&store, slow).await;

    shutdown.drain.cancel();
    // Due from this moment on, with free capacity on the worker: it must stay queued.
    let late = job_with_due_run(&store, "arrives-late", "echo hi".to_string()).await;

    let took = stopped_within(worker, StdDuration::from_secs(20)).await;
    assert!(took < StdDuration::from_secs(15), "stopped when the run ended, not at the 30s grace: {took:?}");

    let run = only_run(&store, slow).await;
    assert!(matches!(run.state, JobRunState::Succeeded), "the run was left to finish: {:?}", run.state);
    let log = store.read_run_log(run.id, 1, None, 10).await.expect("read_run_log");
    assert!(log.iter().any(|c| c.content.contains("done")), "its output was recorded");

    let late_run = only_run(&store, late).await;
    assert!(matches!(late_run.state, JobRunState::Queued), "a stopping worker takes no new runs");
    assert!(late_run.worker_id.is_none());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_run_that_outlasts_the_grace_period_goes_back_to_the_queue() {
    let store = fresh_store().await;
    let cfg = worker_cfg(1);
    let slow = job_with_due_run(&store, "outlasts", takes(40)).await;
    let (shutdown, worker) = start_worker(&store, cfg).await;
    wait_until_running(&store, slow).await;

    shutdown.drain.cancel();
    let took = stopped_within(worker, StdDuration::from_secs(20)).await;
    assert!(took >= StdDuration::from_millis(900), "the grace period was given: {took:?}");
    assert!(took < StdDuration::from_secs(12), "the worker did not wait for the 40s command: {took:?}");
    assert!(shutdown.now.is_cancelled(), "the worker told its runs to stop");

    let run = only_run(&store, slow).await;
    assert!(matches!(run.state, JobRunState::Queued), "handed back, not failed: {:?}", run.state);
    assert!(run.worker_id.is_none(), "it belongs to no worker");
    assert_eq!(run.attempt, 1, "being handed back does not use up an attempt");
    assert!(run.error.is_none(), "nothing was recorded against the run");
    let log = store.read_run_log(run.id, 1, None, 10).await.expect("read_run_log");
    assert!(log.is_empty(), "the next execution starts with clean output");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_second_request_ends_the_wait() {
    let store = fresh_store().await;
    // A grace period far longer than the test allows.
    let cfg = worker_cfg(600);
    let slow = job_with_due_run(&store, "not-waited-for", takes(40)).await;
    let (shutdown, worker) = start_worker(&store, cfg).await;
    wait_until_running(&store, slow).await;

    shutdown.drain.cancel();
    tokio::time::sleep(StdDuration::from_millis(300)).await;
    assert!(!worker.is_finished(), "the worker waits for its run");
    shutdown.now.cancel();

    let took = stopped_within(worker, StdDuration::from_secs(20)).await;
    assert!(took < StdDuration::from_secs(12), "{took:?}");
    let run = only_run(&store, slow).await;
    assert!(matches!(run.state, JobRunState::Queued), "{:?}", run.state);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_idle_worker_stops_at_once() {
    let store = fresh_store().await;
    let (shutdown, worker) = start_worker(&store, worker_cfg(30)).await;
    tokio::time::sleep(StdDuration::from_millis(200)).await;
    shutdown.drain.cancel();
    let took = stopped_within(worker, StdDuration::from_secs(5)).await;
    assert!(took < StdDuration::from_secs(2), "{took:?}");
}
