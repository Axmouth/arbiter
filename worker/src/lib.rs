use chrono::{DateTime, Duration, Utc};
use arbiter_core::{
    ArbiterError, Clock, ExecutableConfigSnapshotMeta, JobRun, JobRunState, LogStream, ResultStatus,
    Result, RunOutcome, RuntimeSettings, SecretResolver, Store, WorkerConfig, WorkerRecord,
    jittered_backstop_secs, next_retry_delay, snooze,
};
use serde::Deserialize;
use std::collections::HashMap;
use std::future::Future;
use std::sync::{Arc, Mutex};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use tokio::process::Command;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

pub mod notify;
pub use notify::run_notifier_loop;

/// Optional secret resolver shared with run execution. `None` disables secret refs.
pub type Secrets = Option<Arc<dyn SecretResolver + Send + Sync>>;

/// Prefix marking an env value or DB password as a secret reference (`secret:<name>`).
const SECRET_PREFIX: &str = "secret:";

/// Decrements the in-flight task counter when a spawned run finishes (any path).
struct RunGuard(Arc<AtomicU32>);
impl Drop for RunGuard {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::Relaxed);
    }
}

/// How a worker is told to stop, in two steps. Clones share the same state.
///
/// `drain` asks it to take no more runs and to wait for those in progress.
/// `now` ends that wait: the runs still in progress are stopped and handed back to the
/// queue. The worker sets `now` itself once its grace period is over; whoever started the
/// worker may set it earlier, for example on a second stop signal.
#[derive(Clone, Default)]
pub struct Shutdown {
    pub drain: CancellationToken,
    pub now: CancellationToken,
}

/// What a run task needs to know about the worker stopping.
struct RunCtl {
    /// Set when the run has to stop without finishing (`Shutdown::now`).
    stop: CancellationToken,
    /// Whether the run was stopped that way. Its outcome then says nothing about the job,
    /// and the run is left in the running state for the worker to hand back.
    interrupted: AtomicBool,
}

impl RunCtl {
    fn new(stop: CancellationToken) -> Self {
        Self { stop, interrupted: AtomicBool::new(false) }
    }

    fn interrupted(&self) -> bool {
        self.interrupted.load(Ordering::Relaxed)
    }

    /// Runs `work` unless the worker has to stop first, in which case `work` is dropped.
    /// For runners that hold nothing a drop does not release (a request, a database
    /// connection). A subprocess needs its process tree killed, so `run_subprocess`
    /// watches `stop` itself.
    async fn unless_stopped<T>(&self, work: impl Future<Output = Result<T>>) -> Result<T> {
        tokio::select! {
            out = work => out,
            _ = self.stop.cancelled() => {
                self.interrupted.store(true, Ordering::Relaxed);
                Err(ArbiterError::ExecutionError("interrupted: the worker is stopping".into()))
            }
        }
    }
}

/// How long a stopping worker waits for run tasks to end after telling them to stop,
/// before it hands their runs back regardless. Covers killing a process tree and the
/// bounded read of its remaining output.
const STOP_RUNS_WAIT: std::time::Duration = std::time::Duration::from_secs(5);

// TODO: algo to determine job's "work units" over time? And worker capacity?
/// Claims and executes runs until `shutdown.drain` is set, then drains (see
/// [`drain_and_release`]) and returns.
pub async fn run_worker_loop(
    store: Arc<dyn Store + Send + Sync>,
    cfg: WorkerConfig,
    secrets: Secrets,
    settings: Arc<RuntimeSettings>,
    clock: Arc<dyn Clock>,
    shutdown: Shutdown,
) {
    // In-flight run tasks, so the worker honors its capacity instead of over-spawning.
    let running = Arc::new(AtomicU32::new(0));

    // Heartbeat + dead-worker reclaim run on their own cadence so the claim loop can
    // sleep for minutes when idle without ever looking dead. It keeps going while the
    // worker drains: a worker that waits for its runs must not be declared dead and have
    // them taken away.
    let heartbeat = spawn_heartbeat(store.clone(), cfg.clone());

    let mut last_prune: Option<DateTime<Utc>> = None;
    loop {
        if shutdown.drain.is_cancelled() {
            break;
        }
        let now = clock.now();

        // Retention: the leader prunes old terminal runs on its own interval. Runtime
        // settings override the static config defaults (near-live via the cache).
        let retention_secs = settings.run_retention_secs();
        if retention_secs > 0 {
            let prune_interval = settings.prune_interval_secs();
            let due = last_prune
                .map(|t| (now - t).num_seconds() as u64 >= prune_interval)
                .unwrap_or(true);
            if due {
                match store.am_i_leader().await {
                    Ok(true) => {
                        let cutoff = now - Duration::seconds(retention_secs as i64);
                        match store.prune_runs(cutoff).await {
                            Ok(n) if n > 0 => {
                                tracing::info!("{}: pruned {n} runs past retention", cfg.worker_id)
                            }
                            Ok(_) => {}
                            Err(e) => {
                                tracing::error!("{}: prune_runs failed: {e:?}", cfg.worker_id)
                            }
                        }
                        last_prune = Some(now);
                    }
                    // Not leader: back off a full interval so we do not spam am_i_leader.
                    Ok(false) => last_prune = Some(now),
                    Err(e) => tracing::error!("{}: am_i_leader failed: {e:?}", cfg.worker_id),
                }
            }
        }

        // Claim + spawn due runs up to capacity. The output cap is read live per tick.
        let max_log_bytes = settings.max_log_bytes();
        if let Err(e) =
            claim_and_spawn(store.clone(), &cfg, &running, &secrets, max_log_bytes, &shutdown)
                .await
        {
            tracing::error!("{}: worker_tick error: {e:?}", cfg.worker_id);
        }

        // Sleep until the next run can be claimed (when it is due, or its job's lead before
        // that), so cron stays on time without polling, capped by the idle backstop, and wake immediately on a run notification. At capacity we
        // recheck on a short floor since a finishing task frees a slot with no signal.
        let available = cfg.capacity.saturating_sub(running.load(Ordering::Relaxed));
        let floor = std::time::Duration::from_millis(cfg.tick_interval_ms.max(1));
        let wake = if available == 0 {
            now + Duration::milliseconds(cfg.tick_interval_ms as i64)
        } else {
            let next_due = store.next_claimable_at().await.unwrap_or(None);
            let backstop = jittered_backstop_secs(settings.worker_claim_backstop_secs(), 15);
            worker_next_wake(now, next_due, backstop)
        };
        // Floor the sleep so an overdue-but-unclaimable run (e.g. a job at max
        // concurrency) cannot spin the loop.
        let sleep_for = (wake - now).to_std().unwrap_or(std::time::Duration::ZERO).max(floor);
        tokio::select! {
            _ = tokio::time::sleep(sleep_for) => {}
            _ = store.await_runs_change() => {}
            _ = shutdown.drain.cancelled() => {}
        }
    }

    drain_and_release(&store, &cfg, &running, &shutdown).await;
    heartbeat.abort();
}

/// The end of a worker's life: wait for the runs in progress, up to the grace period, then
/// stop the ones that are left and hand them back to the queue.
///
/// Runs that finish in time are recorded as usual. A run that does not is stopped (a
/// subprocess with everything it started) and requeued under the same attempt number,
/// exactly as if the worker had died and been reclaimed, only without the wait for it to
/// be declared dead. The job therefore has to tolerate starting again, which was already
/// true for a worker that crashes.
async fn drain_and_release(
    store: &Arc<dyn Store + Send + Sync>,
    cfg: &WorkerConfig,
    running: &Arc<AtomicU32>,
    shutdown: &Shutdown,
) {
    let wid = cfg.worker_id;
    let in_progress = || running.load(Ordering::Relaxed);
    let poll = std::time::Duration::from_millis(50);

    if in_progress() > 0 && !shutdown.now.is_cancelled() {
        tracing::info!(
            "{wid}: stopping: waiting up to {}s for {} run(s) in progress",
            cfg.shutdown_grace_secs,
            in_progress()
        );
        let grace = std::time::Duration::from_secs(cfg.shutdown_grace_secs);
        let wait = async {
            while in_progress() > 0 {
                tokio::time::sleep(poll).await;
            }
        };
        tokio::select! {
            _ = wait => {}
            _ = tokio::time::sleep(grace) => {}
            _ = shutdown.now.cancelled() => {}
        }
    }

    if in_progress() > 0 {
        tracing::info!(
            "{wid}: stopping {} run(s) still in progress; they go back to the queue",
            in_progress()
        );
        shutdown.now.cancel();
        let ended = async {
            while in_progress() > 0 {
                tokio::time::sleep(poll).await;
            }
        };
        if tokio::time::timeout(STOP_RUNS_WAIT, ended).await.is_err() {
            tracing::warn!("{wid}: {} run task(s) did not end in time", in_progress());
        }
    }

    // Covers every run still marked as this worker's: the ones just stopped, and any whose
    // task did not end in time. A run recorded as finished is no longer running and is
    // not touched.
    match store.release_worker_runs(wid).await {
        Ok(0) => tracing::info!("{wid}: stopped, no runs left in progress"),
        Ok(n) => tracing::info!("{wid}: stopped, handed {n} run(s) back to the queue"),
        Err(e) => tracing::error!(
            "{wid}: could not hand runs back, they wait to be reclaimed: {e:?}"
        ),
    }
}

/// Heartbeat + dead-worker reclaim on a fixed cadence, independent of the claim loop's
/// (possibly long) idle sleeps, so liveness detection is never starved.
fn spawn_heartbeat(
    store: Arc<dyn Store + Send + Sync>,
    cfg: WorkerConfig,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        loop {
            let rec = WorkerRecord {
                id: cfg.worker_id,
                display_name: cfg.display_name.clone(),
                hostname: cfg.hostname.clone(),
                last_seen: Utc::now(),
                capacity: cfg.capacity,
                restart_count: cfg.restart_count,
                version: env!("CARGO_PKG_VERSION").to_string(),
            };
            if let Err(e) = store.heartbeat(&rec).await {
                tracing::error!("{}: heartbeat failed: {e:?}", cfg.worker_id);
            }
            // TODO: later, only do this on the leader/reaper node.
            if let Err(e) = store.reclaim_dead_workers_jobs(cfg.dead_after_secs).await {
                tracing::error!("{}: reclaim_dead_workers_jobs failed: {e:?}", cfg.worker_id);
            }
            snooze(std::time::Duration::from_millis(cfg.heartbeat_interval_ms), 30).await;
        }
    })
}

/// When the worker should next wake to claim: at the next run's due time, but never later
/// than the idle backstop (`0` = unbounded, rely on the notification). With nothing due
/// and no backstop it parks far out, waiting to be notified. Never returns the past.
fn worker_next_wake(
    now: DateTime<Utc>,
    next_due: Option<DateTime<Utc>>,
    backstop_secs: u64,
) -> DateTime<Utc> {
    let by_backstop =
        (backstop_secs > 0).then(|| now + Duration::seconds(backstop_secs as i64));
    let wake = match (next_due, by_backstop) {
        (Some(d), Some(b)) => d.min(b),
        (Some(d), None) => d,
        (None, Some(b)) => b,
        (None, None) => now + Duration::days(1),
    };
    wake.max(now)
}

/// One claim pass for a worker that is not being stopped: claims runs up to the free
/// capacity and starts them, or holds the ones claimed ahead until their time.
pub async fn worker_tick(
    store: Arc<dyn Store + Sync + Send>,
    cfg: &WorkerConfig,
    running: &Arc<AtomicU32>,
    secrets: &Secrets,
    max_log_bytes: u64,
) -> Result<()> {
    claim_and_spawn(store, cfg, running, secrets, max_log_bytes, &Shutdown::default()).await
}

/// Claims runs up to the free capacity and gives each a task. A run that is due starts at
/// once. One claimed ahead of its time (armed) takes a place just the same: its task
/// prepares it and starts it when the time comes. The tasks watch `shutdown` to give an
/// armed run back, or to stop a started one without finishing.
async fn claim_and_spawn(
    store: Arc<dyn Store + Sync + Send>,
    cfg: &WorkerConfig,
    running: &Arc<AtomicU32>,
    secrets: &Secrets,
    max_log_bytes: u64,
    shutdown: &Shutdown,
) -> Result<()> {
    let available = cfg.capacity.saturating_sub(running.load(Ordering::Relaxed));
    if available == 0 {
        // At capacity; the caller decides when to recheck.
        return Ok(());
    }

    let runs = store.claim_job_runs(cfg.worker_id, available).await?;
    let runs_num = runs.len();

    let wid = cfg.worker_id;
    for run in runs {
        running.fetch_add(1, Ordering::Relaxed);
        spawn_run_task(
            store.clone(),
            wid,
            run,
            running.clone(),
            secrets.clone(),
            max_log_bytes,
            shutdown.clone(),
        );
    }

    if runs_num > 0 {
        tracing::info!("{wid}: claimed and spawned {runs_num} job runs");
    }

    Ok(())
}

fn spawn_run_task(
    store: Arc<dyn Store + Sync + Send>,
    worker_id: Uuid,
    run: JobRun,
    running: Arc<AtomicU32>,
    secrets: Secrets,
    max_log_bytes: u64,
    shutdown: Shutdown,
) {
    tokio::spawn(async move {
        let _guard = RunGuard(running);
        let ctl = RunCtl::new(shutdown.now.clone());
        let armed = matches!(run.state, JobRunState::Armed);
        if !armed {
            tracing::info!(
                "{worker_id}: starting job run {}, for Job {}, Scheduled for {}",
                run.id,
                run.job_id,
                run.scheduled_for
            );
        }

        let snapshot = match run.snapshot.clone() {
            Some(snap) => snap,
            None => {
                return store
                    .finalize_run(
                        run.id,
                        JobRunState::Failed,
                        RunOutcome {
                            status: Some(ResultStatus::Failed),
                            error: Some("No config snapshot found, aborting run".to_string()),
                            error_media_type: Some("text/plain".to_string()),
                            ..Default::default()
                        },
                    )
                    .await;
            }
        };

        // The run's tenant scopes any secret references it resolves (I7).
        let tenant = store.job_tenant(run.job_id).await.unwrap_or(None);

        // Everything that can be looked up before the work itself. For a run claimed
        // ahead this happens before its time, so that less is left to do at that time.
        let mut plan = prepare(&snapshot.meta, &secrets, tenant).await;

        let mut warm = None;
        if armed {
            let (held, warmed) =
                hold_and_warm(&store, worker_id, &run, &shutdown, plan.as_ref().ok()).await;
            if let Held::NotStarted = held {
                if let Some(warmed) = warmed {
                    warmed.discard().await;
                }
                return Ok(());
            }
            warm = warmed;
            tracing::info!(
                "{worker_id}: starting job run {}, for Job {}, Scheduled for {}, prepared ahead",
                run.id,
                run.job_id,
                run.scheduled_for
            );
            // A preparation that failed ahead of time gets the try it would have had
            // without the head start: what it lacked, such as a secret, may exist by now.
            // Claiming a run early must not fail one that would have worked.
            if plan.is_err() {
                plan = prepare(&snapshot.meta, &secrets, tenant).await;
            }
        }

        let run_output: Result<RunOutcome> = match plan {
            Ok(plan) => execute(plan, warm, &store, worker_id, &run, max_log_bytes, &ctl).await,
            Err(e) => Err(e),
        };

        // Stopped because the worker is stopping: nothing is recorded. The run stays in
        // the running state under this worker until the worker hands its runs back, which
        // requeues it (see drain_and_release).
        if ctl.interrupted() {
            tracing::info!("{worker_id}: run {} stopped before it finished", run.id);
            return Ok(());
        }

        // Any execution error (incl. unimplemented runners) becomes a failed outcome,
        // so the run is finalized rather than left stuck in `running`.
        let outcome = run_output.unwrap_or_else(|e| RunOutcome {
            status: Some(ResultStatus::Failed),
            error: Some(e.to_string()),
            error_media_type: Some("text/plain".to_string()),
            ..Default::default()
        });

        match outcome.status.unwrap_or(ResultStatus::Failed) {
            ResultStatus::Success => {
                store
                    .finalize_run(run.id, JobRunState::Succeeded, outcome)
                    .await
            }
            ResultStatus::Failed => {
                store.finalize_run(run.id, JobRunState::Failed, outcome).await
            }
            ResultStatus::Retryable => {
                // Requeue with backoff while attempts remain; otherwise it fails.
                match store.get_job(run.job_id, None).await {
                    Ok(job) if run.attempt < job.max_attempts => {
                        let delay = next_retry_delay(
                            job.backoff_strategy,
                            job.backoff_base_secs,
                            job.backoff_cap_secs,
                            run.attempt,
                        );
                        let next = Utc::now() + delay;
                        tracing::info!(
                            "{worker_id}: run {} retryable (attempt {}/{}), retrying in {}s",
                            run.id,
                            run.attempt,
                            job.max_attempts,
                            delay.num_seconds()
                        );
                        store
                            .reschedule_for_retry(run.id, run.attempt + 1, next, outcome)
                            .await
                    }
                    Ok(_) => store.finalize_run(run.id, JobRunState::Failed, outcome).await,
                    Err(e) => {
                        tracing::error!("{worker_id}: get_job for retry failed: {e:?}");
                        store.finalize_run(run.id, JobRunState::Failed, outcome).await
                    }
                }
            }
        }
    });
}

/// A run's configuration with the values behind its secret references looked up: what is
/// left is the work itself.
enum Plan {
    Shell {
        command: String,
        working_dir: Option<String>,
        timeout_sec: Option<u32>,
        env: HashMap<String, String>,
    },
    Runtime {
        lang: Lang,
        module: String,
        entry: String,
        timeout_sec: Option<u32>,
        env: HashMap<String, String>,
    },
    Http {
        method: String,
        url: String,
        headers: HashMap<String, String>,
        body: Option<String>,
        timeout_sec: Option<u32>,
    },
    PgSql {
        host: String,
        port: u16,
        username: String,
        password: String,
        database: String,
        query: String,
        timeout_sec: Option<u32>,
    },
    MySql {
        host: String,
        port: u16,
        username: String,
        password: String,
        database: String,
        query: String,
        timeout_sec: Option<u32>,
    },
}

/// Turns a configuration snapshot into a [`Plan`]: resolves the secret references in the
/// environment and the database password. Starts nothing.
async fn prepare(
    meta: &ExecutableConfigSnapshotMeta,
    secrets: &Secrets,
    tenant: Option<Uuid>,
) -> Result<Plan> {
    Ok(match meta {
        ExecutableConfigSnapshotMeta::Shell { command, working_dir, timeout_sec, env } => {
            Plan::Shell {
                command: command.clone(),
                working_dir: working_dir.clone(),
                timeout_sec: *timeout_sec,
                env: resolve_env(env, secrets, tenant).await?,
            }
        }
        ExecutableConfigSnapshotMeta::Python { module, class_name, timeout_sec, env } => {
            Plan::Runtime {
                lang: Lang::Python,
                module: module.clone(),
                entry: class_name.clone(),
                timeout_sec: *timeout_sec,
                env: resolve_env(env, secrets, tenant).await?,
            }
        }
        ExecutableConfigSnapshotMeta::Node { module, function_name, timeout_sec, env } => {
            Plan::Runtime {
                lang: Lang::Node,
                module: module.clone(),
                entry: function_name.clone(),
                timeout_sec: *timeout_sec,
                env: resolve_env(env, secrets, tenant).await?,
            }
        }
        ExecutableConfigSnapshotMeta::Http { method, url, headers, body, timeout_sec } => {
            Plan::Http {
                method: method.clone(),
                url: url.clone(),
                headers: headers.clone(),
                body: body.clone(),
                timeout_sec: *timeout_sec,
            }
        }
        ExecutableConfigSnapshotMeta::PgSql {
            host,
            port,
            username,
            password_secret,
            database,
            query,
            timeout_sec,
        } => Plan::PgSql {
            host: host.clone(),
            port: *port,
            username: username.clone(),
            password: resolve_ref(secrets, tenant, password_secret).await?,
            database: database.clone(),
            query: query.clone(),
            timeout_sec: *timeout_sec,
        },
        ExecutableConfigSnapshotMeta::MySql {
            host,
            port,
            username,
            password_secret,
            database,
            query,
            timeout_sec,
        } => Plan::MySql {
            host: host.clone(),
            port: *port,
            username: username.clone(),
            password: resolve_ref(secrets, tenant, password_secret).await?,
            database: database.clone(),
            query: query.clone(),
            timeout_sec: *timeout_sec,
        },
    })
}

/// What was set up for an armed run while it waited for its time, so that it does not
/// have to be done at that time.
enum Warm {
    /// An interpreter that has imported the job's module and run its `prepare`, and waits
    /// for the word to call the entrypoint.
    Runtime(Box<HeldChild>),
    /// An open connection to the database the query goes to.
    Pg(sqlx::postgres::PgConnection),
    MySql(sqlx::mysql::MySqlConnection),
}

impl Warm {
    /// Lets go of what was set up for a run that will not be started here.
    async fn discard(self) {
        use sqlx::Connection as _;
        match self {
            Warm::Runtime(held) => held.spawned.discard().await,
            Warm::Pg(conn) => {
                let _ = conn.close().await;
            }
            Warm::MySql(conn) => {
                let _ = conn.close().await;
            }
        }
    }
}

/// Sets up ahead of time what the plan allows. `None` when the runner has nothing to set
/// up, or when it did not work: the run then does everything at its time, as it would
/// have without the head start, and a failure there is the one that counts.
async fn warm_up(plan: &Plan, worker_id: Uuid, run: &JobRun) -> Option<Warm> {
    use sqlx::Connection as _;
    let warmed = match plan {
        Plan::Runtime { lang, module, entry, env, .. } => {
            hold_runtime(*lang, module, entry, env, run.id).map(|held| Warm::Runtime(Box::new(held)))
        }
        Plan::PgSql { host, port, username, password, database, .. } => {
            let opts = pg_options(host, *port, username, password, database);
            sqlx::postgres::PgConnection::connect_with(&opts)
                .await
                .map(Warm::Pg)
                .map_err(|e| ArbiterError::ExecutionError(e.to_string()))
        }
        Plan::MySql { host, port, username, password, database, .. } => {
            let opts = mysql_options(host, *port, username, password, database);
            sqlx::mysql::MySqlConnection::connect_with(&opts)
                .await
                .map(Warm::MySql)
                .map_err(|e| ArbiterError::ExecutionError(e.to_string()))
        }
        Plan::Shell { .. } | Plan::Http { .. } => return None,
    };
    match warmed {
        Ok(warm) => Some(warm),
        Err(e) => {
            tracing::info!(
                "{worker_id}: could not prepare run {} ahead, it sets up at its time: {e}",
                run.id
            );
            None
        }
    }
}

/// Holds an armed run until its time (see [`hold_until_due`]) and sets up what can be set
/// up meanwhile. The setting up is given no longer than the wait: a connection that is
/// still being opened at the run's time is dropped, and the run opens its own.
async fn hold_and_warm(
    store: &Arc<dyn Store + Send + Sync>,
    worker_id: Uuid,
    run: &JobRun,
    shutdown: &Shutdown,
    plan: Option<&Plan>,
) -> (Held, Option<Warm>) {
    use futures::FutureExt as _;
    let until_due = (run.scheduled_for - Utc::now()).to_std().unwrap_or_default();
    let warming = async {
        match plan {
            Some(plan) => tokio::time::timeout(until_due, warm_up(plan, worker_id, run))
                .await
                .ok()
                .flatten(),
            None => None,
        }
    };
    tokio::pin!(warming);
    let hold = hold_until_due(store, worker_id, run, shutdown);
    tokio::pin!(hold);

    let mut warm = None;
    let mut warming_done = false;
    let held = loop {
        tokio::select! {
            held = &mut hold => break held,
            warmed = &mut warming, if !warming_done => {
                warm = warmed;
                warming_done = true;
            }
        }
    };
    // Finished in the same instant as the wait: take it rather than drop it unseen, since
    // a held process has to be either used or stopped.
    if !warming_done {
        warm = (&mut warming).now_or_never().flatten();
    }
    (held, warm)
}

/// Does the work of a run from its [`Plan`], using what was set up ahead for it, if
/// anything was.
async fn execute(
    plan: Plan,
    warm: Option<Warm>,
    store: &Arc<dyn Store + Send + Sync>,
    worker_id: Uuid,
    run: &JobRun,
    max_log_bytes: u64,
    ctl: &RunCtl,
) -> Result<RunOutcome> {
    match plan {
        Plan::Shell { command, working_dir, timeout_sec, env } => {
            let mut cmd = build_shell_command(&command);
            if let Some(dir) = &working_dir {
                cmd.current_dir(dir);
            }
            run_subprocess(
                store, worker_id, run.id, run.attempt, cmd, &env, timeout_sec, max_log_bytes, ctl,
            )
            .await
            .map(process_outcome)
        }
        Plan::Runtime { lang, module, entry, timeout_sec, env } => {
            if let Some(Warm::Runtime(held)) = warm {
                match held.release().await {
                    Some((spawned, result_path)) => {
                        let raw = supervise(
                            spawned, store, worker_id, run.id, run.attempt, timeout_sec,
                            max_log_bytes, ctl,
                        )
                        .await?;
                        return Ok(runtime_outcome(raw, &result_path).await);
                    }
                    // Its `prepare` failed, or it died some other way. A process started
                    // at the run's time would have had its own try, so the run gets one.
                    None => tracing::info!(
                        "{worker_id}: the process prepared for run {} ended before its time, \
                         starting another",
                        run.id
                    ),
                }
            }
            execute_runtime(
                store,
                worker_id,
                run.id,
                run.attempt,
                lang,
                &module,
                &entry,
                &env,
                timeout_sec,
                max_log_bytes,
                ctl,
            )
            .await
        }
        Plan::Http { method, url, headers, body, timeout_sec } => {
            ctl.unless_stopped(execute_http_request(
                worker_id,
                run.id,
                &method,
                &url,
                &headers,
                body.as_deref(),
                timeout_sec,
            ))
            .await
        }
        Plan::PgSql { host, port, username, password, database, query, timeout_sec } => {
            if let Some(Warm::Pg(conn)) = warm {
                tracing::debug!("{worker_id}: pgsql run {} on the connection opened ahead", run.id);
                return ctl
                    .unless_stopped(async {
                        Ok(db_outcome(run_with_timeout(timeout_sec, pg_run(conn, &query)).await))
                    })
                    .await;
            }
            ctl.unless_stopped(execute_pgsql_query(
                worker_id, run.id, &host, port, &username, &password, &database, &query,
                timeout_sec,
            ))
            .await
        }
        Plan::MySql { host, port, username, password, database, query, timeout_sec } => {
            if let Some(Warm::MySql(conn)) = warm {
                tracing::debug!("{worker_id}: mysql run {} on the connection opened ahead", run.id);
                return ctl
                    .unless_stopped(async {
                        Ok(db_outcome(run_with_timeout(timeout_sec, mysql_run(conn, &query)).await))
                    })
                    .await;
            }
            ctl.unless_stopped(execute_mysql_query(
                worker_id, run.id, &host, port, &username, &password, &database, &query,
                timeout_sec,
            ))
            .await
        }
    }
}

/// How the wait of an armed run ended.
enum Held {
    /// Its time has come and the store has made it running: do the work.
    Start,
    /// It is not this worker's to start any more. Nothing is recorded for it here.
    NotStarted,
}

/// Holds a run that was claimed ahead of its time until that time, then asks the store to
/// make it running.
///
/// The store has the last word, at the cost of one round trip at the moment of starting:
/// a run cancelled while it was armed, deleted with its job, or taken back because this
/// worker was thought dead must not start here. The time is read from this node's clock.
///
/// A worker that is told to stop gives the run back at once instead of starting it, so
/// that another worker can still start it on time.
async fn hold_until_due(
    store: &Arc<dyn Store + Send + Sync>,
    worker_id: Uuid,
    run: &JobRun,
    shutdown: &Shutdown,
) -> Held {
    let wait = (run.scheduled_for - Utc::now()).to_std().unwrap_or_default();
    tracing::info!(
        "{worker_id}: armed job run {}, for Job {}, due in {:.1}s",
        run.id,
        run.job_id,
        wait.as_secs_f64()
    );
    tokio::select! {
        _ = tokio::time::sleep(wait) => {}
        _ = shutdown.drain.cancelled() => return give_back(store, worker_id, run).await,
        _ = shutdown.now.cancelled() => return give_back(store, worker_id, run).await,
    }

    let mut retry_in = std::time::Duration::from_millis(200);
    loop {
        match store.start_armed_run(run.id, worker_id).await {
            Ok(true) => return Held::Start,
            Ok(false) => {
                // Still armed only if its job was disabled; then it goes back to the queue.
                let requeued = store.unarm_run(run.id, worker_id).await.unwrap_or(false);
                tracing::info!(
                    "{worker_id}: armed run {} is not started: {}",
                    run.id,
                    if requeued {
                        "its job is disabled, back in the queue"
                    } else {
                        "cancelled or taken back meanwhile"
                    }
                );
                return Held::NotStarted;
            }
            // Without an answer the run is neither started nor dropped: it would stay
            // armed under a worker that is alive, where nothing takes it back.
            Err(e) => {
                tracing::error!("{worker_id}: could not start armed run {}: {e:?}", run.id);
                tokio::select! {
                    _ = tokio::time::sleep(retry_in) => {}
                    _ = shutdown.drain.cancelled() => return give_back(store, worker_id, run).await,
                }
                retry_in = (retry_in * 2).min(std::time::Duration::from_secs(5));
            }
        }
    }
}

/// Puts an armed run back in the queue because this worker will not be starting it.
async fn give_back(
    store: &Arc<dyn Store + Send + Sync>,
    worker_id: Uuid,
    run: &JobRun,
) -> Held {
    match store.unarm_run(run.id, worker_id).await {
        Ok(true) => tracing::info!("{worker_id}: gave armed run {} back to the queue", run.id),
        Ok(false) => {}
        // Covered by the hand-back of all the worker's runs when it stops.
        Err(e) => tracing::error!("{worker_id}: could not give armed run {} back: {e:?}", run.id),
    }
    Held::NotStarted
}

/// The raw streams + exit code from a spawned process (the universal denominator).
pub struct CommandRunOutput {
    exit_code: i32,
    stdout: Option<String>,
    stderr: Option<String>,
    /// Set when the process was killed for running past its timeout: the limit, in seconds.
    timed_out_after: Option<u32>,
}

/// Classify a process exit code: 0 = success, 75 (EX_TEMPFAIL) = retryable, else failed.
fn status_from_exit(code: i32) -> ResultStatus {
    match code {
        0 => ResultStatus::Success,
        75 => ResultStatus::Retryable,
        _ => ResultStatus::Failed,
    }
}

/// Map a plain process result (shell, or a runtime that wrote no result file) onto a
/// `RunOutcome`: streams stay text, no typed result/error, status from the exit code.
fn process_outcome(c: CommandRunOutput) -> RunOutcome {
    // A killed process has no exit code of its own to explain it, and the run's output is
    // already stored by the time the kill happens, so the timeout is reported as the run's
    // error. Without that a timed-out run shows as failed with no reason anywhere.
    let (error, error_media_type) = match c.timed_out_after {
        Some(secs) => (
            Some(format!("run exceeded timeout of {secs}s")),
            Some("text/plain".to_string()),
        ),
        None => (None, None),
    };
    RunOutcome {
        status: Some(status_from_exit(c.exit_code)),
        exit_code: Some(c.exit_code),
        stdout: c.stdout,
        stderr: c.stderr,
        error,
        error_media_type,
        ..Default::default()
    }
}

/// Build the command for a shell runner (platform shell + the script string).
fn build_shell_command(command: &str) -> Command {
    #[cfg(windows)]
    {
        let mut cmd = Command::new("cmd");
        cmd.arg("/C").arg(command);
        cmd
    }
    #[cfg(not(windows))]
    {
        let mut cmd = Command::new("sh");
        cmd.arg("-c").arg(command);
        cmd
    }
}

/// Vendored, dependency-free language runtimes (Layer B). The worker writes one
/// into the run's temp dir and invokes it; it imports the user's module, runs the
/// entrypoint, and writes a structured result document. See RUNNER_RESULT_PROTOCOL.md.
const PYTHON_RUNTIME: &str = include_str!("../runtimes/arbiter_runtime.py");
const NODE_RUNTIME: &str = include_str!("../runtimes/arbiter_runtime.js");

const PROTOCOL_VERSION: &str = "1";

#[derive(Clone, Copy)]
enum Lang {
    Python,
    Node,
}

/// The result document a runtime writes to `ARBITER_RESULT_FILE`.
#[derive(Deserialize)]
struct RuntimeResult {
    #[serde(default)]
    status: String,
    #[serde(default)]
    output: Option<serde_json::Value>,
    #[serde(default)]
    error: Option<RuntimeError>,
}

#[derive(Deserialize)]
struct RuntimeError {
    #[serde(rename = "type", default)]
    type_: Option<String>,
    #[serde(default)]
    message: Option<String>,
    #[serde(default)]
    stack: Option<Vec<String>>,
}

/// Ensure the vendored runtime file exists on disk and return its path. The file is
/// content-addressed (name carries a hash of the source), so it is written once and
/// reused across runs, and a runtime edit auto-invalidates the old file. The write
/// is atomic (temp + rename) so concurrent first-writers cannot read a partial file.
fn ensure_runtime_file(stem: &str, ext: &str, source: &str) -> Result<std::path::PathBuf> {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    source.hash(&mut hasher);
    let hash = hasher.finish();

    let dir = std::env::temp_dir().join("arbiter-runtime");
    std::fs::create_dir_all(&dir).map_err(|e| ArbiterError::ExecutionError(e.to_string()))?;
    let path = dir.join(format!("{stem}_{hash:016x}.{ext}"));
    if path.exists() {
        return Ok(path);
    }

    let mut tmp = tempfile::Builder::new()
        .prefix(".tmp-")
        .tempfile_in(&dir)
        .map_err(|e| ArbiterError::ExecutionError(e.to_string()))?;
    std::io::Write::write_all(&mut tmp, source.as_bytes())
        .map_err(|e| ArbiterError::ExecutionError(e.to_string()))?;
    match tmp.persist(&path) {
        Ok(_) => Ok(path),
        // A concurrent writer won the race; the file is present and valid.
        Err(_) if path.exists() => Ok(path),
        Err(e) => Err(ArbiterError::ExecutionError(e.to_string())),
    }
}

/// The command that runs a Python/Node job through the injected runtime, and the file
/// the runtime writes its result to. The (reused) runtime file is ensured to exist, and
/// the handshake travels on argv (module/entry/result-file/...). The result file is a
/// `tempfile` whose `TempPath` deletes it on drop (cleanup owned here, upstairs).
///
/// With `hold`, the runtime imports the module and runs its `prepare`, then waits for
/// the line "go" on its standard input before it calls the entrypoint. Standard input
/// closing without that line makes it exit without having called it.
fn runtime_command(
    lang: Lang,
    module: &str,
    entry: &str,
    run_id: Uuid,
    hold: bool,
) -> Result<(Command, tempfile::TempPath)> {
    let (stem, ext, source, program) = match lang {
        Lang::Python => ("arbiter_runtime", "py", PYTHON_RUNTIME, "python3"),
        Lang::Node => ("arbiter_runtime", "js", NODE_RUNTIME, "node"),
    };

    let runtime_path = ensure_runtime_file(stem, ext, source)?;

    // Unique result file; our handle is closed (into_temp_path) so the child can
    // write it (also on Windows), and it is deleted when `result_path` drops.
    let result_path = tempfile::Builder::new()
        .prefix("arbiter-result-")
        .suffix(".json")
        .tempfile()
        .map_err(|e| ArbiterError::ExecutionError(e.to_string()))?
        .into_temp_path();

    let mut cmd = Command::new(program);
    cmd.arg(&runtime_path)
        .arg("--module")
        .arg(module)
        .arg("--entry")
        .arg(entry)
        .arg("--result-file")
        .arg(&*result_path)
        .arg("--run-id")
        .arg(run_id.to_string())
        .arg("--transport")
        .arg("file")
        .arg("--protocol")
        .arg(PROTOCOL_VERSION);
    if hold {
        cmd.arg("--hold").arg("stdin");
    }
    Ok((cmd, result_path))
}

/// Run a Python/Node job through the injected runtime, start to finish, via the shared
/// `run_subprocess` with the job's env untouched. Falls back to the raw process outcome
/// (exit code + captured streams) if no valid result file is written.
#[allow(clippy::too_many_arguments)]
async fn execute_runtime(
    store: &Arc<dyn Store + Send + Sync>,
    worker_id: Uuid,
    run_id: Uuid,
    attempt: u32,
    lang: Lang,
    module: &str,
    entry: &str,
    env: &HashMap<String, String>,
    timeout_sec: Option<u32>,
    max_log_bytes: u64,
    ctl: &RunCtl,
) -> Result<RunOutcome> {
    let (cmd, result_path) = runtime_command(lang, module, entry, run_id, false)?;

    // Env carries only the job's own variables (PYTHONPATH/NODE_PATH/...); the
    // arbiter handshake travels on argv, so we never pollute the user's env.
    let raw =
        run_subprocess(store, worker_id, run_id, attempt, cmd, env, timeout_sec, max_log_bytes, ctl)
            .await?;
    Ok(runtime_outcome(raw, &result_path).await)
}

/// The outcome of a runtime process that has ended: its result document if it wrote a
/// valid one, the plain process outcome otherwise.
async fn runtime_outcome(raw: CommandRunOutput, result_path: &std::path::Path) -> RunOutcome {
    match tokio::fs::read(result_path).await {
        Ok(bytes) => match serde_json::from_slice::<RuntimeResult>(&bytes) {
            Ok(res) => synthesize_runtime_result(res, raw),
            Err(e) => RunOutcome {
                status: Some(ResultStatus::Failed),
                exit_code: Some(raw.exit_code),
                stdout: raw.stdout,
                stderr: raw.stderr,
                error: Some(format!("invalid runtime result document: {e}")),
                error_media_type: Some("text/plain".to_string()),
                ..Default::default()
            },
        },
        // No result file: the child died before reporting -> fall back to the plain
        // process outcome (carries timeout/transport errors and captured streams).
        Err(_) => process_outcome(raw),
    }
}

/// A runtime process started ahead of its run's time, which waits to be told to go.
///
/// Nothing it writes reaches the store while it waits: its output collects in memory and
/// becomes the run's first output once the run has started. A held process that is never
/// released therefore leaves no trace on a run that was not started here.
struct HeldChild {
    spawned: Spawned,
    stdin: tokio::process::ChildStdin,
    result_path: tempfile::TempPath,
}

/// Starts the runtime for a run that is armed, held before its entrypoint.
fn hold_runtime(
    lang: Lang,
    module: &str,
    entry: &str,
    env: &HashMap<String, String>,
    run_id: Uuid,
) -> Result<HeldChild> {
    let (cmd, result_path) = runtime_command(lang, module, entry, run_id, true)?;
    let mut spawned = spawn_child(cmd, env, Some(std::process::Stdio::piped()))?;
    let stdin = spawned.child.stdin.take().ok_or_else(|| {
        ArbiterError::ExecutionError("the held process has no standard input".to_string())
    })?;
    Ok(HeldChild { spawned, stdin, result_path })
}

impl HeldChild {
    /// Tells the process to go. `None` if it is no longer there to be told, in which case
    /// what is left of it has been cleared away.
    async fn release(mut self) -> Option<(Spawned, tempfile::TempPath)> {
        use tokio::io::AsyncWriteExt as _;
        let alive = matches!(self.spawned.child.try_wait(), Ok(None));
        if alive && self.stdin.write_all(b"go\n").await.is_ok() && self.stdin.flush().await.is_ok() {
            // Closing its standard input: the one line is all it is given.
            drop(self.stdin);
            return Some((self.spawned, self.result_path));
        }
        self.spawned.discard().await;
        None
    }
}

/// Map a runtime result document onto a `RunOutcome`. The process streams stay text
/// (stdout/stderr); the return value becomes the typed `result` (a bare string is
/// `text/plain`, anything else `application/json`); a structured error becomes the
/// typed `error` (`application/json`).
fn synthesize_runtime_result(res: RuntimeResult, raw: CommandRunOutput) -> RunOutcome {
    let status = res
        .status
        .parse::<ResultStatus>()
        .unwrap_or(ResultStatus::Failed);

    let (result, result_media_type) = match res.output {
        Some(serde_json::Value::String(s)) => (Some(s), Some("text/plain".to_string())),
        Some(other) => (Some(other.to_string()), Some("application/json".to_string())),
        None => (None, None),
    };

    let (error, error_media_type) = match res.error {
        Some(e) => {
            let doc = serde_json::json!({
                "type": e.type_,
                "message": e.message,
                "stack": e.stack,
            });
            (Some(doc.to_string()), Some("application/json".to_string()))
        }
        None => (None, None),
    };

    RunOutcome {
        status: Some(status),
        exit_code: Some(raw.exit_code),
        stdout: raw.stdout,
        stderr: raw.stderr,
        result,
        result_media_type,
        error,
        error_media_type,
    }
}

// TODO: run configs and different runners
// TODO: such as ssh config, pg/mysql etc, docker, kubernetes, etc.
// TODO: config setups are separate and can be shared between jobs, also tested on the UI side, as test connecting to db for a db job config, etc.
// TODO: This can conveniently cover real world use cases like running DB backups, calling webhooks, running remote jobs etc.
// TODO: more to set up while a run is armed (see `Warm`): docker images, ssh connections, authentication steps, the connection of an http request.
/// A started child process with its output being collected in memory.
struct Spawned {
    child: tokio::process::Child,
    out_buf: Arc<Mutex<Vec<u8>>>,
    err_buf: Arc<Mutex<Vec<u8>>>,
    out_reader: tokio::task::JoinHandle<()>,
    err_reader: tokio::task::JoinHandle<()>,
}

impl Spawned {
    /// Stops the process with everything it started, and drops its output.
    async fn discard(mut self) {
        kill_process_tree(&mut self.child).await;
        self.out_reader.abort();
        self.err_reader.abort();
    }
}

/// Starts a prepared command with the job's env and begins collecting its output.
/// `stdin` is left as the command has it when `None`.
fn spawn_child(
    mut cmd: Command,
    env: &HashMap<String, String>,
    stdin: Option<std::process::Stdio>,
) -> Result<Spawned> {
    for (k, v) in env {
        cmd.env(k, v);
    }
    if let Some(stdin) = stdin {
        cmd.stdin(stdin);
    }

    // The child leads a process group of its own, so that a timeout can kill it together
    // with everything it started (see kill_process_tree). A side effect: an interrupt typed
    // at the node's terminal no longer reaches the child directly. The node receives it and
    // decides what happens to its runs (see drain_and_release).
    #[cfg(unix)]
    cmd.process_group(0);

    // kill_on_drop so a timed-out child is reaped when we drop the wait future.
    let mut child = cmd
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .map_err(|e| ArbiterError::ExecutionError(e.to_string()))?;

    // Drain both pipes concurrently into shared buffers, so a child that fills one pipe while
    // we wait on the other (or on exit) cannot deadlock, and so we can flush partial output
    // for live viewing as it arrives.
    let out_buf: Arc<Mutex<Vec<u8>>> = Arc::new(Mutex::new(Vec::new()));
    let err_buf: Arc<Mutex<Vec<u8>>> = Arc::new(Mutex::new(Vec::new()));
    let out_reader = spawn_pipe_reader(child.stdout.take(), out_buf.clone());
    let err_reader = spawn_pipe_reader(child.stderr.take(), err_buf.clone());
    Ok(Spawned { child, out_buf, err_buf, out_reader, err_reader })
}

/// Spawn a prepared subprocess command, apply the job env, optionally enforce a
/// timeout, and capture stdout/stderr into a `CommandRunOutput`. Shared by the
/// shell, python, and node runners so they map onto the same success/failure path.
#[allow(clippy::too_many_arguments)]
async fn run_subprocess(
    store: &Arc<dyn Store + Send + Sync>,
    worker_id: Uuid,
    run_id: Uuid,
    attempt: u32,
    cmd: Command,
    env: &HashMap<String, String>,
    timeout_sec: Option<u32>,
    max_log_bytes: u64,
    ctl: &RunCtl,
) -> Result<CommandRunOutput> {
    let spawned = spawn_child(cmd, env, None)?;
    supervise(spawned, store, worker_id, run_id, attempt, timeout_sec, max_log_bytes, ctl).await
}

/// Sees a started child through to its end: passes its output on to the store as it
/// arrives, enforces the timeout, and stops it when the worker has to stop. The timeout
/// counts from here, which for a process held ahead of its run is the moment it was
/// released.
#[allow(clippy::too_many_arguments)]
async fn supervise(
    spawned: Spawned,
    store: &Arc<dyn Store + Send + Sync>,
    worker_id: Uuid,
    run_id: Uuid,
    attempt: u32,
    timeout_sec: Option<u32>,
    max_log_bytes: u64,
    ctl: &RunCtl,
) -> Result<CommandRunOutput> {
    let Spawned { mut child, out_buf, err_buf, out_reader, err_reader } = spawned;

    // Append newly-captured output to the store as append-only chunks while the process runs,
    // so a live run view updates as it goes. One seq counter across both streams preserves
    // flush-order interleave, and the worker owns this run so it is the only writer. A periodic
    // flush plus a final flush after the pipes close cover the whole output.
    let finished = Arc::new(AtomicBool::new(false));
    let flush_now = Arc::new(tokio::sync::Notify::new());
    let flusher = {
        let store = store.clone();
        let out_buf = out_buf.clone();
        let err_buf = err_buf.clone();
        let finished = finished.clone();
        let flush_now = flush_now.clone();
        tokio::spawn(async move {
            let mut st = LogFlush::default();
            loop {
                tokio::select! {
                    _ = tokio::time::sleep(OUTPUT_FLUSH_INTERVAL) => {}
                    _ = flush_now.notified() => {}
                }
                flush_log_chunks(&store, run_id, attempt, &out_buf, &err_buf, &mut st, max_log_bytes)
                    .await;
                if finished.load(Ordering::Relaxed) {
                    break;
                }
            }
        })
    };

    // The child ends on its own, runs past its timeout, or is in the way of the worker
    // stopping. In the last two cases it is killed together with everything it started.
    enum Ended {
        Exited(std::io::Result<std::process::ExitStatus>),
        TimedOut,
        Stopped,
    }
    let limit = timeout_sec.filter(|secs| *secs > 0);
    let past_limit = async {
        match limit {
            Some(secs) => tokio::time::sleep(std::time::Duration::from_secs(secs as u64)).await,
            None => std::future::pending().await,
        }
    };
    let ended = tokio::select! {
        status = child.wait() => Ended::Exited(status),
        _ = past_limit => Ended::TimedOut,
        _ = ctl.stop.cancelled() => Ended::Stopped,
    };
    let timed_out = matches!(ended, Ended::TimedOut);
    let killed = !matches!(ended, Ended::Exited(_));
    let exit_code = match ended {
        Ended::Exited(status) => status
            .map_err(|e| ArbiterError::ExecutionError(e.to_string()))?
            .code()
            .unwrap_or(-1),
        Ended::TimedOut => {
            kill_process_tree(&mut child).await;
            -1
        }
        Ended::Stopped => {
            ctl.interrupted.store(true, Ordering::Relaxed);
            kill_process_tree(&mut child).await;
            -1
        }
    };

    // Drain readers to EOF (pipes close on child exit), then signal a final flush and wait for
    // it so no tail output is lost.
    let out_abort = out_reader.abort_handle();
    let err_abort = err_reader.abort_handle();
    let drain = async {
        let _ = out_reader.await;
        let _ = err_reader.await;
    };
    if killed {
        // The pipes close once every process holding them is gone. If something survived
        // the kill it would keep them open, and waiting for EOF would hold the run past
        // its timeout, so after a kill the wait is bounded and the readers are dropped.
        if tokio::time::timeout(KILL_DRAIN_GRACE, drain).await.is_err() {
            out_abort.abort();
            err_abort.abort();
        }
    } else {
        drain.await;
    }
    finished.store(true, Ordering::Relaxed);
    flush_now.notify_one();
    let _ = flusher.await;

    let (stdout, mut stderr) = snapshot_buffers(&out_buf, &err_buf);
    if timed_out {
        let msg = format!("run exceeded timeout of {}s", timeout_sec.unwrap_or(0));
        stderr = if stderr.is_empty() {
            msg
        } else {
            format!("{stderr}\n{msg}")
        };
    }

    tracing::debug!("{worker_id}: stdout for run {run_id}: {stdout}");
    if !stderr.is_empty() {
        tracing::debug!("{worker_id}: stderr for run {run_id}: {stderr}");
    }

    Ok(CommandRunOutput {
        exit_code,
        stdout: opt(&stdout),
        stderr: opt(&stderr),
        timed_out_after: if timed_out { timeout_sec } else { None },
    })
}

/// How often a running process's captured output is flushed to the store for live viewing.
const OUTPUT_FLUSH_INTERVAL: std::time::Duration = std::time::Duration::from_millis(500);

/// How long to keep reading a killed child's output before giving up on its pipes.
const KILL_DRAIN_GRACE: std::time::Duration = std::time::Duration::from_secs(2);

/// Kills a child and everything it started: one that ran past its timeout, or one still
/// running when the worker has to stop.
///
/// Killing only the child is not enough for a shell command: `sh -c "a; b"` runs `a` as a
/// child of the shell, and killing the shell leaves `a` running with the output pipes still
/// open, so the run would neither stop nor finish. On Unix the child leads its own process
/// group (set where it is spawned) and the whole group is killed. On Windows `taskkill /T`
/// walks the process tree.
async fn kill_process_tree(child: &mut tokio::process::Child) {
    if let Some(pid) = child.id() {
        #[cfg(unix)]
        {
            // SAFETY: killpg only sends a signal. The id is this child's own process group,
            // created at spawn, and the child has not been reaped yet, so the id cannot
            // have been reused for another group.
            unsafe {
                libc::killpg(pid as libc::pid_t, libc::SIGKILL);
            }
        }
        #[cfg(windows)]
        {
            let _ = Command::new("taskkill")
                .args(["/PID", &pid.to_string(), "/T", "/F"])
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .status()
                .await;
        }
    }
    // Reaps the child, and kills it if the step above could not.
    let _ = child.kill().await;
}

/// Per-stream flush cursors and the shared seq/byte counters for appending log chunks.
#[derive(Default)]
struct LogFlush {
    out_off: usize,
    err_off: usize,
    seq: i64,
    total: u64,
    truncated: bool,
}

/// Append whatever each stream has accumulated since the last flush as new chunks. Best-effort
/// (append errors are ignored, like the live-output path). Stops appending once the per-run
/// `max_log_bytes` cap is reached, writing a one-time truncation marker.
async fn flush_log_chunks(
    store: &Arc<dyn Store + Send + Sync>,
    run_id: Uuid,
    attempt: u32,
    out_buf: &Mutex<Vec<u8>>,
    err_buf: &Mutex<Vec<u8>>,
    st: &mut LogFlush,
    max_log_bytes: u64,
) {
    flush_one_stream(
        store, run_id, attempt, out_buf, &mut st.out_off, &mut st.seq, &mut st.total,
        &mut st.truncated, max_log_bytes, LogStream::Stdout,
    )
    .await;
    flush_one_stream(
        store, run_id, attempt, err_buf, &mut st.err_off, &mut st.seq, &mut st.total,
        &mut st.truncated, max_log_bytes, LogStream::Stderr,
    )
    .await;
}

#[allow(clippy::too_many_arguments)]
async fn flush_one_stream(
    store: &Arc<dyn Store + Send + Sync>,
    run_id: Uuid,
    attempt: u32,
    buf: &Mutex<Vec<u8>>,
    off: &mut usize,
    seq: &mut i64,
    total: &mut u64,
    truncated: &mut bool,
    max_log_bytes: u64,
    stream: LogStream,
) {
    if *truncated {
        return;
    }
    let new: Vec<u8> = {
        let b = buf.lock().unwrap_or_else(|p| p.into_inner());
        if b.len() <= *off {
            return;
        }
        b[*off..].to_vec()
    };
    *off += new.len();
    let text = String::from_utf8_lossy(&new).into_owned();
    let _ = store.append_run_log(run_id, attempt, *seq, stream, &text).await;
    *seq += 1;
    *total += new.len() as u64;
    // Cap: stop after this chunk once over the limit (overshoot bounded by one flush).
    if max_log_bytes > 0 && *total >= max_log_bytes {
        let _ = store
            .append_run_log(
                run_id,
                attempt,
                *seq,
                LogStream::Stderr,
                "\n[log truncated: exceeded max_log_bytes]",
            )
            .await;
        *seq += 1;
        *truncated = true;
    }
}

/// Drain a child pipe into a shared byte buffer until EOF. Returns immediately if the pipe is
/// absent. Raw bytes are kept (decoded lossily on read) so multibyte characters split across
/// reads are not mangled.
fn spawn_pipe_reader<R>(reader: Option<R>, buf: Arc<Mutex<Vec<u8>>>) -> tokio::task::JoinHandle<()>
where
    R: tokio::io::AsyncRead + Unpin + Send + 'static,
{
    tokio::spawn(async move {
        use tokio::io::AsyncReadExt as _;
        let Some(mut reader) = reader else { return };
        let mut chunk = [0u8; 8192];
        loop {
            match reader.read(&mut chunk).await {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    if let Ok(mut b) = buf.lock() {
                        b.extend_from_slice(&chunk[..n]);
                    }
                }
            }
        }
    })
}

/// Decode the current stdout/stderr buffers to lossy UTF-8 strings.
fn snapshot_buffers(out: &Mutex<Vec<u8>>, err: &Mutex<Vec<u8>>) -> (String, String) {
    let decode = |m: &Mutex<Vec<u8>>| {
        m.lock()
            .map(|b| String::from_utf8_lossy(&b).into_owned())
            .unwrap_or_default()
    };
    (decode(out), decode(err))
}

/// `None` for empty output, else the owned string (so empty streams stay null in storage).
fn opt(s: &str) -> Option<String> {
    (!s.is_empty()).then(|| s.to_string())
}

// HTTP runner: the response body is the typed `result` (with its Content-Type) on
// 2xx, or the typed `error` on non-2xx. A transport error (DNS/connect/timeout) is
// retryable; so are the conventionally-transient statuses (408/425/429/5xx).
async fn execute_http_request(
    worker_id: Uuid,
    run_id: Uuid,
    method: &str,
    url: &str,
    headers: &HashMap<String, String>,
    body: Option<&str>,
    timeout_sec: Option<u32>,
) -> Result<RunOutcome> {
    let http_method = reqwest::Method::from_bytes(method.to_uppercase().as_bytes())
        .map_err(|e| ArbiterError::ExecutionError(format!("invalid HTTP method '{method}': {e}")))?;

    let mut req = reqwest::Client::new().request(http_method, url);
    for (k, v) in headers {
        req = req.header(k, v);
    }
    if let Some(body) = body {
        req = req.body(body.to_string());
    }
    if let Some(secs) = timeout_sec {
        req = req.timeout(std::time::Duration::from_secs(secs as u64));
    }

    let resp = match req.send().await {
        Ok(resp) => resp,
        Err(e) => {
            // transport-level failure: connection/timeout/DNS are transient -> retryable.
            return Ok(RunOutcome {
                status: Some(ResultStatus::Retryable),
                exit_code: Some(-1),
                error: Some(format!("request error: {e}")),
                error_media_type: Some("text/plain".to_string()),
                ..Default::default()
            });
        }
    };

    let status = resp.status();
    let content_type = resp
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .map(|s| s.to_string());
    let body = resp.text().await.unwrap_or_default();
    tracing::debug!("{worker_id}: http run {run_id} -> {status}");

    if status.is_success() {
        Ok(RunOutcome {
            status: Some(ResultStatus::Success),
            exit_code: Some(status.as_u16() as i32),
            result: (!body.is_empty()).then_some(body),
            result_media_type: content_type,
            ..Default::default()
        })
    } else {
        let retryable = matches!(status.as_u16(), 408 | 425 | 429 | 500 | 502 | 503 | 504);
        Ok(RunOutcome {
            status: Some(if retryable {
                ResultStatus::Retryable
            } else {
                ResultStatus::Failed
            }),
            exit_code: Some(status.as_u16() as i32),
            error: (!body.is_empty()).then_some(body),
            error_media_type: content_type,
            ..Default::default()
        })
    }
}

/// Resolve a value that may be a `secret:<name>` reference, within the run's tenant.
/// Plain values pass through. A secret reference needs both a resolver and a tenant.
async fn resolve_ref(secrets: &Secrets, tenant: Option<Uuid>, value: &str) -> Result<String> {
    match value.strip_prefix(SECRET_PREFIX) {
        Some(name) => {
            let resolver = secrets.as_ref().ok_or_else(|| {
                ArbiterError::ExecutionError(
                    "secret reference present but no secret resolver is configured".to_string(),
                )
            })?;
            let tenant = tenant.ok_or_else(|| {
                ArbiterError::ExecutionError(
                    "secret reference present but the run has no tenant".to_string(),
                )
            })?;
            resolver.resolve_secret(tenant, name).await
        }
        None => Ok(value.to_string()),
    }
}

/// Resolve every env value (each may be a `secret:<name>` reference) before exec.
async fn resolve_env(
    env: &HashMap<String, String>,
    secrets: &Secrets,
    tenant: Option<Uuid>,
) -> Result<HashMap<String, String>> {
    let mut out = HashMap::with_capacity(env.len());
    for (k, v) in env {
        out.insert(k.clone(), resolve_ref(secrets, tenant, v).await?);
    }
    Ok(out)
}

/// A DB query execution failure: a timeout, or an sqlx error (kept for classification).
enum DbExecError {
    Timeout,
    Sql(sqlx::Error),
}

async fn run_with_timeout<F>(
    timeout_sec: Option<u32>,
    fut: F,
) -> std::result::Result<u64, DbExecError>
where
    F: Future<Output = std::result::Result<u64, sqlx::Error>>,
{
    match timeout_sec {
        Some(secs) if secs > 0 => {
            match tokio::time::timeout(std::time::Duration::from_secs(secs as u64), fut).await {
                Ok(res) => res.map_err(DbExecError::Sql),
                Err(_) => Err(DbExecError::Timeout),
            }
        }
        _ => fut.await.map_err(DbExecError::Sql),
    }
}

/// Map a DB execution result onto a `RunOutcome`. Success reports rows affected as
/// JSON. A query/constraint error fails; a connection/io/timeout error is retryable
/// (transient), so the retry policy can requeue it.
fn db_outcome(result: std::result::Result<u64, DbExecError>) -> RunOutcome {
    match result {
        Ok(rows_affected) => RunOutcome {
            status: Some(ResultStatus::Success),
            exit_code: Some(0),
            result: Some(format!("{{\"rows_affected\":{rows_affected}}}")),
            result_media_type: Some("application/json".to_string()),
            ..Default::default()
        },
        Err(DbExecError::Timeout) => RunOutcome {
            status: Some(ResultStatus::Retryable),
            exit_code: Some(-1),
            error: Some("query timed out".to_string()),
            error_media_type: Some("text/plain".to_string()),
            ..Default::default()
        },
        Err(DbExecError::Sql(e)) => {
            let message = e.to_string();
            let retryable = !matches!(e, sqlx::Error::Database(_));
            RunOutcome {
                status: Some(if retryable {
                    ResultStatus::Retryable
                } else {
                    ResultStatus::Failed
                }),
                exit_code: Some(-1),
                error: Some(message),
                error_media_type: Some("text/plain".to_string()),
                ..Default::default()
            }
        }
    }
}

fn pg_options(
    host: &str,
    port: u16,
    username: &str,
    password: &str,
    database: &str,
) -> sqlx::postgres::PgConnectOptions {
    sqlx::postgres::PgConnectOptions::new()
        .host(host)
        .port(port)
        .username(username)
        .password(password)
        .database(database)
}

fn mysql_options(
    host: &str,
    port: u16,
    username: &str,
    password: &str,
    database: &str,
) -> sqlx::mysql::MySqlConnectOptions {
    sqlx::mysql::MySqlConnectOptions::new()
        .host(host)
        .port(port)
        .username(username)
        .password(password)
        .database(database)
}

/// Runs the query on an open connection and closes it. Success is the rows affected
/// (result-set capture is a future enhancement).
async fn pg_run(
    mut conn: sqlx::postgres::PgConnection,
    query: &str,
) -> std::result::Result<u64, sqlx::Error> {
    use sqlx::Connection as _;
    let result = sqlx::query(query).execute(&mut conn).await;
    let _ = conn.close().await;
    result.map(|r| r.rows_affected())
}

async fn mysql_run(
    mut conn: sqlx::mysql::MySqlConnection,
    query: &str,
) -> std::result::Result<u64, sqlx::Error> {
    use sqlx::Connection as _;
    let result = sqlx::query(query).execute(&mut conn).await;
    let _ = conn.close().await;
    result.map(|r| r.rows_affected())
}

// DB runners: connect to the target database with the resolved password and run the
// query. The timeout covers both. A run that was armed may arrive with the connection
// already open (see `Warm`), and then only the query is left for its time.
#[allow(clippy::too_many_arguments)]
async fn execute_pgsql_query(
    worker_id: Uuid,
    run_id: Uuid,
    host: &str,
    port: u16,
    username: &str,
    password: &str,
    database: &str,
    query: &str,
    timeout_sec: Option<u32>,
) -> Result<RunOutcome> {
    use sqlx::Connection as _;
    let opts = pg_options(host, port, username, password, database);
    let exec = async move {
        let conn = sqlx::postgres::PgConnection::connect_with(&opts).await?;
        pg_run(conn, query).await
    };
    tracing::debug!("{worker_id}: pgsql run {run_id} -> {host}:{port}/{database}");
    Ok(db_outcome(run_with_timeout(timeout_sec, exec).await))
}

#[allow(clippy::too_many_arguments)]
async fn execute_mysql_query(
    worker_id: Uuid,
    run_id: Uuid,
    host: &str,
    port: u16,
    username: &str,
    password: &str,
    database: &str,
    query: &str,
    timeout_sec: Option<u32>,
) -> Result<RunOutcome> {
    use sqlx::Connection as _;
    let opts = mysql_options(host, port, username, password, database);
    let exec = async move {
        let conn = sqlx::mysql::MySqlConnection::connect_with(&opts).await?;
        mysql_run(conn, query).await
    };
    tracing::debug!("{worker_id}: mysql run {run_id} -> {host}:{port}/{database}");
    Ok(db_outcome(run_with_timeout(timeout_sec, exec).await))
}

#[cfg(test)]
mod db_tests {
    use super::*;

    fn parse_pg_url(url: &str) -> Option<(String, u16, String, String, String)> {
        let rest = url
            .strip_prefix("postgres://")
            .or_else(|| url.strip_prefix("postgresql://"))?;
        let (creds, hostpart) = rest.split_once('@')?;
        let (user, pass) = creds.split_once(':')?;
        let (hostport, db) = hostpart.split_once('/')?;
        let db = db.split('?').next().unwrap_or(db);
        let (host, port) = hostport.split_once(':')?;
        Some((
            host.to_string(),
            port.parse().ok()?,
            user.to_string(),
            pass.to_string(),
            db.to_string(),
        ))
    }

    #[tokio::test]
    async fn pgsql_runner_executes_and_classifies() {
        let url = match std::env::var("ARBITER_TEST_DATABASE_URL") {
            Ok(u) => u,
            Err(_) => {
                eprintln!("skipping pgsql_runner: ARBITER_TEST_DATABASE_URL unset");
                return;
            }
        };
        let (host, port, user, pass, db) = parse_pg_url(&url).expect("parse pg url");
        let wid = Uuid::new_v4();

        let ok = execute_pgsql_query(wid, Uuid::new_v4(), &host, port, &user, &pass, &db, "SELECT 1", Some(10))
            .await
            .expect("exec");
        assert!(
            matches!(ok.status, Some(ResultStatus::Success)),
            "got {:?} ({:?})",
            ok.status,
            ok.error
        );

        let bad = execute_pgsql_query(wid, Uuid::new_v4(), &host, port, &user, &pass, &db, "NOT VALID SQL", Some(10))
            .await
            .expect("exec");
        assert!(
            matches!(bad.status, Some(ResultStatus::Failed)),
            "a query error should fail (not retry)"
        );

        let down = execute_pgsql_query(wid, Uuid::new_v4(), &host, 1, &user, &pass, &db, "SELECT 1", Some(5))
            .await
            .expect("exec");
        assert!(
            matches!(down.status, Some(ResultStatus::Retryable)),
            "an unreachable server should be retryable"
        );
    }
}
