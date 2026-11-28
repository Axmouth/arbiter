use chrono::{DateTime, Utc};
use arbiter_core::{
    ArbiterError, ExecutableConfigSnapshotMeta, JobRun, JobRunState, Result, Store, WorkerConfig,
    WorkerRecord, snooze,
};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncRead, BufReader};
use tokio::process::Command;
use uuid::Uuid;

/// How often output collected from a running command is written to the store. This is the
/// delay before new output becomes visible through the API.
const OUTPUT_FLUSH_INTERVAL: Duration = Duration::from_millis(1000);

// TODO: algo to determine job's "work units" over time? And worker capacity?
pub async fn run_worker_loop(store: Arc<dyn Store + Send + Sync>, cfg: WorkerConfig) -> ! {
    let mut last_heartbeat: Option<DateTime<Utc>> = None;

    loop {
        let now = Utc::now();

        // Heartbeat periodically
        let needs_heartbeat = last_heartbeat
            .map(|t| (now - t).num_milliseconds() >= cfg.heartbeat_interval_ms as i64)
            .unwrap_or(true);

        if needs_heartbeat {
            let rec = WorkerRecord {
                id: cfg.worker_id,
                display_name: cfg.display_name.clone(),
                hostname: cfg.hostname.clone(),
                last_seen: now,
                capacity: cfg.capacity,
                restart_count: cfg.restart_count,
                version: env!("CARGO_PKG_VERSION").to_string(),
            };

            if let Err(e) = store.heartbeat(&rec).await {
                tracing::error!("{}: heartbeat failed: {e:?}", cfg.worker_id);
            } else {
                last_heartbeat = Some(now);
            }

            // TODO: later, only do this on leader/reaper worker
            // Reclaim dead workers' jobs as part of "maintenance"
            if let Err(e) = store.reclaim_dead_workers_jobs(cfg.dead_after_secs).await {
                tracing::error!("{}: reclaim_dead_workers_jobs failed: {e:?}", cfg.worker_id);
            }

            // TODO: Prune older runs occasionally? different soft and hard delete windows.
            // TODO: Soft to make smaller index queries, hard to keep storage in check
        }

        // Run a worker tick: claim + spawn jobs
        if let Err(e) = worker_tick(store.clone(), &cfg).await {
            tracing::error!("{}: worker_tick error: {e:?}", cfg.worker_id);
        }

        snooze(std::time::Duration::from_millis(cfg.tick_interval_ms), 30).await;
    }
}

pub async fn worker_tick(store: Arc<dyn Store + Sync + Send>, cfg: &WorkerConfig) -> Result<()> {
    let available = cfg.capacity - count_local_running_tasks();
    if available == 0 {
        snooze(std::time::Duration::from_millis(200), 30).await;
        return Ok(());
    }

    let runs = store.claim_job_runs(cfg.worker_id, available).await?;
    let runs_num = runs.len();

    let wid = cfg.worker_id;
    for run in runs {
        let store = store.clone();
        spawn_run_task(store, wid, run);
    }

    if runs_num > 0 {
        tracing::info!("{wid}: claimed and spawned {runs_num} job runs");
    }

    Ok(())
}

fn spawn_run_task(store: Arc<dyn Store + Sync + Send>, worker_id: Uuid, run: JobRun) {
    tokio::spawn(async move {
        tracing::info!(
            "{worker_id}: starting job run {}, for Job {}, Scheduled for {}",
            run.id,
            run.job_id,
            run.scheduled_for
        );

        let snapshot = match run.snapshot {
            Some(snap) => snap,
            None => {
                return store
                    .update_job_run_state(
                        run.id,
                        JobRunState::Failed,
                        None,
                        None,
                        Some("No config snapshot found, aborting run".to_string()),
                    )
                    .await;
            }
        };

        let exit_code = match snapshot.meta {
            ExecutableConfigSnapshotMeta::Shell {
                command,
                working_dir,
                env,
            } => execute_shell_command(&store, worker_id, run.id, &command).await,
            _ => {
                return Err(ArbiterError::ExecutionError(format!(
                    "Not Implemented {} yet",
                    snapshot.meta.type_of_str()
                )));
            }
        };

        // Output was written to the store while the command ran, so the final update passes
        // none and leaves what is stored in place.
        match exit_code {
            Ok(0) => {
                store
                    .update_job_run_state(run.id, JobRunState::Succeeded, Some(0), None, None)
                    .await
            }
            Ok(exit_code) => {
                store
                    .update_job_run_state(run.id, JobRunState::Failed, Some(exit_code), None, None)
                    .await
            }
            Err(e) => {
                store
                    .update_job_run_state(
                        run.id,
                        JobRunState::Failed,
                        None,
                        None,
                        Some(format!("{e}\n")),
                    )
                    .await
            }
        }
    });
}

/// Output read from a running command and not yet written to the store.
#[derive(Default)]
struct PendingOutput {
    output: String,
    error_output: String,
}

enum OutputStream {
    Stdout,
    Stderr,
}

/// Reads one output stream of a command to its end, a line at a time, into `pending`.
///
/// Whole lines are taken so that a multi-byte character is never split between two writes
/// to the store. NUL characters are dropped because PostgreSQL text cannot hold them.
async fn collect_stream(
    stream: Option<impl AsyncRead + Unpin>,
    which: OutputStream,
    pending: Arc<Mutex<PendingOutput>>,
) {
    let Some(stream) = stream else { return };
    let mut reader = BufReader::new(stream);
    let mut line = Vec::new();

    loop {
        line.clear();
        match reader.read_until(b'\n', &mut line).await {
            Ok(0) => break,
            Ok(_) => {
                let text = String::from_utf8_lossy(&line).replace('\0', "");
                let mut pending = pending.lock().unwrap_or_else(|e| e.into_inner());
                match which {
                    OutputStream::Stdout => pending.output.push_str(&text),
                    OutputStream::Stderr => pending.error_output.push_str(&text),
                }
            }
            Err(e) => {
                tracing::error!("failed to read command output: {e}");
                break;
            }
        }
    }
}

/// Writes collected output to the store. If the write fails the text is put back in front
/// of whatever arrived meanwhile, so the next flush retries it in order.
async fn flush_output(
    store: &Arc<dyn Store + Sync + Send>,
    worker_id: Uuid,
    run_id: Uuid,
    pending: &Mutex<PendingOutput>,
) {
    let taken = std::mem::take(&mut *pending.lock().unwrap_or_else(|e| e.into_inner()));
    if taken.output.is_empty() && taken.error_output.is_empty() {
        return;
    }

    fn non_empty(text: &str) -> Option<&str> {
        (!text.is_empty()).then_some(text)
    }
    let result = store
        .append_run_output(
            run_id,
            non_empty(&taken.output),
            non_empty(&taken.error_output),
        )
        .await;

    if let Err(e) = result {
        tracing::error!("{worker_id}: failed to store output for run {run_id}: {e}");
        let mut pending = pending.lock().unwrap_or_else(|e| e.into_inner());
        pending.output.insert_str(0, &taken.output);
        pending.error_output.insert_str(0, &taken.error_output);
    }
}

// TODO: run configs and different runners
// TODO: such as ssh config, pg/mysql etc, http api calls, docker, kubernetes, etc.
// TODO: config setups are separate and can be shared between jobs, also tested on the UI side, as test connecting to db for a db job config, etc.
// TODO: This can conveniently cover real world use cases like running DB backups, calling webhooks, running remote jobs etc.
// TODO: Optionally "preload" runners/setup before running jobs a tiny bit before the actual run time, e.g. docker images, ssh connections, db connections, authentication steps, etc.
// TODO: Potentially start by grabbing jobs a few seconds earlier than scheduled time to allow preloading/setup time. And wait until scheduled time to actually run the job.
/// Runs a shell command and returns its exit code. Output is written to the store while
/// the command runs, at `OUTPUT_FLUSH_INTERVAL`, and once more after it ends.
async fn execute_shell_command(
    store: &Arc<dyn Store + Sync + Send>,
    worker_id: Uuid,
    run_id: Uuid,
    command: &str,
) -> Result<i32> {
    #[cfg(windows)]
    let mut cmd = Command::new("cmd");
    #[cfg(windows)]
    cmd.arg("/C").arg(command);

    #[cfg(not(windows))]
    let mut cmd = Command::new("sh");
    #[cfg(not(windows))]
    cmd.arg("-c").arg(command);

    // TODO: Timeout
    let mut child = cmd
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .map_err(|e| ArbiterError::ExecutionError(e.to_string()))?;

    // Both streams are read while the command runs. Waiting for the command first and
    // reading afterwards would stall any command that fills the pipe buffer.
    let pending = Arc::new(Mutex::new(PendingOutput::default()));
    let stdout_reader = tokio::spawn(collect_stream(
        child.stdout.take(),
        OutputStream::Stdout,
        pending.clone(),
    ));
    let stderr_reader = tokio::spawn(collect_stream(
        child.stderr.take(),
        OutputStream::Stderr,
        pending.clone(),
    ));

    let mut flush_tick = tokio::time::interval(OUTPUT_FLUSH_INTERVAL);
    let status = loop {
        tokio::select! {
            status = child.wait() => break status,
            _ = flush_tick.tick() => flush_output(store, worker_id, run_id, &pending).await,
        }
    };

    // The readers finish when the streams close, which is after the command has exited.
    let _ = stdout_reader.await;
    let _ = stderr_reader.await;
    flush_output(store, worker_id, run_id, &pending).await;

    let status = status.map_err(|e| ArbiterError::ExecutionError(e.to_string()))?;
    let exit_code = status.code().unwrap_or(-1);
    tracing::debug!("{worker_id}: run {run_id} exited with code {exit_code}");

    Ok(exit_code)
}

fn count_local_running_tasks() -> u32 {
    // Placeholder implementation
    0
}
