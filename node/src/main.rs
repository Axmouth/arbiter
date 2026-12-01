use arbiter_config::NodeConfig;
use arbiter_core::{ArbiterError, Clock, SecretAdmin, SecretResolver, SystemClock, WorkerStore};
use arbiter_core::{NODE_REPORT_SECS, NodeInfo, NodeStore};
use arbiter_core::{Result, RuntimeDefaults, RuntimeSettings, SchedulerConfig, WorkerConfig};
use arbiter_scheduler::run_scheduler_loop;
use arbiter_store_pg::PgStore;
use arbiter_worker::{Shutdown, run_notifier_loop, run_worker_loop};
use fd_lock::RwLock;
use std::path::PathBuf;
use std::{path::Path, sync::Arc};
use tokio::fs::{File, OpenOptions};
use tokio::{fs, io::AsyncWriteExt};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

struct WorkerIdentity {
    id: Uuid,
    display_name: String,
    restart_count: u32,
    file_path: PathBuf,
}

impl WorkerIdentity {
    fn short_id(&self) -> String {
        self.id.to_string()[0..8].to_string()
    }
}

// TODO: Local node config management through admin panel. Maybe node has its own dashboard too?
#[tokio::main]
async fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt()
        .with_ansi(true)
        .with_max_level(tracing::Level::INFO)
        .init();

    let cfg = NodeConfig::try_load()?;

    let hostname_str = hostname::get()
        .unwrap_or_default()
        .to_string_lossy()
        .to_string();

    // The node's id comes from its identity file, which needs no database. It is wanted
    // before the database is touched: a node that has to hold a migration back says who
    // it is while it waits (PgStore::start).
    let (mut lock, identity_path, known_id) =
        open_identity_file(cfg.node.allow_multi_id, &cfg.node.data_dir).await?;
    let first_id = known_id.unwrap_or_else(Uuid::new_v4);
    let mut me = NodeInfo {
        id: first_id,
        display_name: uuid_readable_rs::generate_from(first_id),
        hostname: hostname_str.clone(),
        roles: role_names(&cfg.roles),
        build: env!("CARGO_PKG_VERSION").to_string(),
    };

    let store = Arc::new(PgStore::start(&cfg.database.url, &me).await?);

    let identity = register_identity(
        store.as_ref(),
        known_id,
        first_id,
        identity_path,
        &hostname_str,
        env!("CARGO_PKG_VERSION"),
    )
    .await?;

    // The id on file can turn out to be unknown to the database, and is then replaced.
    // The entry made under it while starting is taken out again.
    if identity.id != first_id {
        store.mark_node_stopped(first_id).await?;
    }
    me.id = identity.id;
    me.display_name = identity.display_name.clone();
    store.report_node(&me).await?;
    let reporter = tokio::spawn(report_node_loop(store.clone(), me.clone()));

    // Hold guard for whole process
    let _guard = lock.try_write().expect("failed to lock identity file");

    tracing::debug!("identity file locked at {}", identity.file_path.display());

    // worker config
    let worker_cfg = WorkerConfig {
        worker_id: identity.id,
        display_name: identity.display_name.clone(),
        hostname: hostname_str,
        capacity: 4,
        tick_interval_ms: 200,
        heartbeat_interval_ms: 2_000,
        dead_after_secs: 30,
        shutdown_grace_secs: cfg.worker.shutdown_grace_secs,
        restart_count: identity.restart_count,
        version: env!("CARGO_PKG_VERSION").to_string(),
    };

    let scheduler_cfg = SchedulerConfig {
        tick_interval_ms: 2_000,
        misfire_catchup_secs: cfg.scheduler.misfire_catchup_secs,
    };

    // Runtime settings: a typed, auto-refreshing view over the DB settings store, seeded
    // with the static config as defaults. Refreshes on a change notification with a poll
    // backstop. Shared by the scheduler and worker loops.
    let runtime_settings = RuntimeSettings::new(
        store.clone(),
        RuntimeDefaults {
            misfire_catchup_secs: cfg.scheduler.misfire_catchup_secs,
            run_retention_secs: cfg.retention.run_retention_days as u64 * 86_400,
            prune_interval_secs: cfg.retention.prune_interval_secs,
            scheduler_backstop_secs: cfg.scheduler.backstop_secs,
            worker_claim_backstop_secs: cfg.worker.claim_backstop_secs,
            max_log_bytes: cfg.worker.max_log_bytes,
        },
    );
    if let Err(e) = runtime_settings.refresh().await {
        tracing::warn!("initial runtime settings load failed: {e}");
    }
    runtime_settings
        .clone()
        .spawn_refresh(std::time::Duration::from_secs(30));

    tracing::info!(
        "🚀 Worker '{}' [{}…] starting (#{}), file={}, host={}, v{}",
        identity.display_name,
        identity.short_id(),
        identity.restart_count,
        identity.file_path.display(),
        worker_cfg.hostname,
        worker_cfg.version,
    );

    // Node crypto identity + secret manager. The KEK is bootstrapped on first run and
    // held in memory. Every node has an identity, so the manager exists regardless of
    // role: workers use it to resolve secrets, the api role to create them.
    let node_keyring = Arc::new(
        arbiter_secrets::load_or_generate(&arbiter_secrets::FileNodeIdentityStore::new(
            &cfg.node.identity_path,
        ))
        .map_err(|e| ArbiterError::DatabaseError(format!("node identity: {e}")))?,
    );
    let secret_store: Arc<dyn arbiter_core::SecretStore + Send + Sync> = store.clone();
    let secret_manager = Arc::new(
        load_or_join_kek(&secret_store, worker_cfg.worker_id, node_keyring)
            .await
            .map_err(|e| ArbiterError::DatabaseError(format!("secret manager: {e}")))?,
    );

    // KEK upkeep task, on every node that holds the KEK. Two idempotent steps each cycle:
    // reconcile (seal the active KEK to any approved node still missing a share, e.g. a node
    // waiting in load_or_join_kek) and refresh (pick up versions sealed to us since startup,
    // such as a rotation published elsewhere, and drop retired ones). Refresh keeps a
    // long-running node following rotations without a restart.
    {
        let sm = secret_manager.clone();
        tokio::spawn(async move {
            loop {
                match sm.reconcile_shares().await {
                    Ok(n) if n > 0 => tracing::info!("sealed KEK to {n} node(s)"),
                    Ok(_) => {}
                    Err(e) => tracing::warn!("KEK reconcile failed: {e}"),
                }
                match sm.refresh_keyring().await {
                    Ok(n) if n > 0 => tracing::info!("loaded {n} new KEK version(s)"),
                    Ok(_) => {}
                    Err(e) => tracing::warn!("KEK refresh failed: {e}"),
                }
                // Advance any in-flight rotation toward completion. Idempotent and safe to
                // run on every node (concurrent drives converge on the same end state), so a
                // cluster rotation finishes once every node has acked the new version.
                match sm.drive_rotation().await {
                    Ok(s) if s.phase != arbiter_core::RotationPhase::Idle => {
                        tracing::info!("rotation {:?}: {}/{} nodes, {}/{} secrets", s.phase, s.nodes_acked, s.nodes_total, s.secrets_rewrapped, s.secrets_total)
                    }
                    Ok(_) => {}
                    Err(e) => tracing::warn!("KEK rotation drive failed: {e}"),
                }
                tokio::time::sleep(std::time::Duration::from_secs(30)).await;
            }
        });
    }

    tracing::info!(
        "roles: api={} scheduler={} worker={}",
        cfg.roles.api,
        cfg.roles.scheduler,
        cfg.roles.worker,
    );

    // Stop signals, watched from here on. Before this point a signal ends the process
    // the default way, which is right: nothing has been claimed yet.
    let shutdown = Shutdown::default();
    tokio::spawn(watch_stop_signals(shutdown.clone()));

    // Scheduler role
    let scheduler = cfg.roles.scheduler.then(|| {
        let store_for_scheduler = store.clone();
        let worker_id = worker_cfg.worker_id;
        let settings = runtime_settings.clone();
        let clock: Arc<dyn Clock> = Arc::new(SystemClock);
        tokio::spawn(async move {
            run_scheduler_loop(store_for_scheduler, scheduler_cfg, worker_id, settings, clock).await;
        })
    });

    // Worker role
    let worker_id = worker_cfg.worker_id;
    let mut worker = cfg.roles.worker.then(|| {
        let store_for_worker = store.clone();
        let secrets: arbiter_worker::Secrets =
            Some(secret_manager.clone() as Arc<dyn SecretResolver + Send + Sync>);
        let settings = runtime_settings.clone();
        let clock: Arc<dyn Clock> = Arc::new(SystemClock);
        let shutdown = shutdown.clone();
        tokio::spawn(async move {
            run_worker_loop(store_for_worker, worker_cfg, secrets, settings, clock, shutdown).await;
        })
    });

    // Notifications are sent by the nodes that execute runs: they already make outbound
    // requests for jobs and can read the secrets a signing key is kept in. The sender has
    // a stop of its own, set after the worker has drained, so that word of a run that
    // fails during the drain still goes out.
    let notifier_stop = CancellationToken::new();
    let notifier = cfg.roles.worker.then(|| {
        let secrets: arbiter_worker::Secrets =
            Some(secret_manager.clone() as Arc<dyn SecretResolver + Send + Sync>);
        tokio::spawn(run_notifier_loop(store.clone(), secrets, notifier_stop.clone()))
    });

    // API role. Without it there is no server, and this future only waits to be told to
    // stop.
    let api_stop = CancellationToken::new();
    let api = async {
        if cfg.roles.api {
            arbiter_api::seed_admin(store.as_ref(), &cfg.admin).await?;
            let secret_admin: Option<Arc<dyn SecretAdmin>> = Some(secret_manager.clone());
            let stop = api_stop.clone().cancelled_owned();
            arbiter_api::run_http_api(store.clone(), secret_admin, &cfg.api, stop).await
        } else {
            api_stop.cancelled().await;
            Ok(())
        }
    };
    tokio::pin!(api);

    // Run until asked to stop. The API ending first is a failure (for example its port is
    // taken), and ends the node as it did before.
    tokio::select! {
        res = &mut api => return res,
        _ = shutdown.drain.cancelled() => {}
    }

    // Stopping, in the order that loses the least:
    // 1. The scheduler stops planning. It holds nothing that needs handing over: every
    //    insert of a run is one idempotent statement, and its leader lease runs out by
    //    itself within seconds.
    // 2. The worker takes no more runs and waits for the ones in progress, then hands
    //    back whatever is left (arbiter_worker::drain_and_release).
    // 3. Notifications still queued or in flight get a last pass.
    // 4. The API keeps serving until then, so that a page that is open shows the last
    //    runs finishing, and a run page keeps receiving output.
    tracing::info!("{worker_id}: stop requested; send the signal again to stop without waiting for runs");
    if let Some(scheduler) = scheduler {
        scheduler.abort();
    }
    if let Some(worker) = worker.as_mut() {
        tokio::select! {
            res = &mut api => return res,
            _ = worker => {}
        }
    }
    notifier_stop.cancel();
    if let Some(notifier) = notifier {
        // It finishes the requests it has in flight. What is still queued stays queued
        // for another node, or for this one once it is back.
        if tokio::time::timeout(NOTIFIER_STOP_WAIT, notifier).await.is_err() {
            tracing::debug!("notification requests did not end in {NOTIFIER_STOP_WAIT:?}");
        }
    }
    api_stop.cancel();
    if tokio::time::timeout(API_STOP_WAIT, &mut api).await.is_err() {
        tracing::debug!("open connections did not end in {API_STOP_WAIT:?}; closing them");
    }

    // Off the record, so that a newer node waiting for this one to stop can go ahead at
    // once instead of when the last report has aged.
    reporter.abort();
    if let Err(e) = store.mark_node_stopped(me.id).await {
        tracing::warn!("could not record that this node stopped: {e}");
    }
    tracing::info!("{worker_id}: node stopped");
    Ok(())
}

fn role_names(roles: &arbiter_config::RolesConfig) -> String {
    let mut names = Vec::new();
    if roles.api {
        names.push("api");
    }
    if roles.scheduler {
        names.push("scheduler");
    }
    if roles.worker {
        names.push("worker");
    }
    names.join(",")
}

/// Keeps the node on record as running, and says in the log when a node of a newer
/// build is waiting for older ones to stop.
///
/// That node cannot serve its own interface while it waits, so the nodes in its way are
/// the ones that have to pass the word on. This is one of two places they do (the other
/// is the interface, through `GET /nodes`).
async fn report_node_loop(store: Arc<PgStore>, me: NodeInfo) {
    let mut said: Vec<(Uuid, u32)> = Vec::new();
    loop {
        tokio::time::sleep(std::time::Duration::from_secs(NODE_REPORT_SECS)).await;
        if let Err(e) = store.report_node(&me).await {
            tracing::warn!("could not report to the node registry: {e}");
            continue;
        }
        let Ok(nodes) = store.list_nodes().await else { continue };
        let mine = nodes.iter().find(|n| n.id == me.id).map(|n| n.schema_version).unwrap_or(0);
        let waiting: Vec<(Uuid, u32)> = nodes
            .iter()
            .filter(|n| n.live)
            .filter_map(|n| n.waiting_migration.map(|v| (n.id, v)))
            .collect();
        // Said when the picture changes, not on every pass.
        if waiting != said {
            for node in nodes.iter().filter(|n| n.live && n.waiting_migration.is_some()) {
                let wants = node.waiting_migration.unwrap_or(0);
                tracing::warn!(
                    "node '{}' on {} runs a newer build and is waiting to upgrade the database \
                     (schema migration {wants}). It starts once the nodes of an older build have \
                     stopped{}",
                    node.display_name,
                    node.hostname,
                    if mine < wants { ", and this node is one of them." } else { "." }
                );
            }
            said = waiting;
        }
    }
}

/// How long the notification sender gets to finish the requests it has in flight. A
/// little more than one request may take.
const NOTIFIER_STOP_WAIT: std::time::Duration = std::time::Duration::from_secs(12);

/// How long the API gets to finish open requests once the node has otherwise stopped.
/// Event streams never end by themselves, so this is a limit and not an expectation.
const API_STOP_WAIT: std::time::Duration = std::time::Duration::from_secs(3);

/// Turns stop signals into the two steps of [`Shutdown`]: the first asks the node to stop
/// once its runs in progress are done, the second to stop without waiting for them, and
/// a third ends the process on the spot, in case stopping itself is stuck.
///
/// Signals: Ctrl+C everywhere; SIGTERM on Unix, which is what `docker stop`, systemd and
/// Kubernetes send; Ctrl+Break and the console being closed on Windows.
async fn watch_stop_signals(shutdown: Shutdown) {
    for step in 1.. {
        stop_signal().await;
        match step {
            1 => shutdown.drain.cancel(),
            2 => {
                tracing::info!("second stop signal: not waiting for runs in progress");
                shutdown.now.cancel();
            }
            _ => {
                tracing::warn!("third stop signal: exiting at once");
                std::process::exit(1);
            }
        }
    }
}

/// Resolves on the next stop signal.
#[cfg(unix)]
async fn stop_signal() {
    use tokio::signal::unix::{SignalKind, signal};
    // Registering can only fail if the runtime has no signal driver, in which case there
    // is nothing to wait for and the node keeps its default behaviour.
    let Ok(mut term) = signal(SignalKind::terminate()) else {
        return std::future::pending().await;
    };
    tokio::select! {
        _ = tokio::signal::ctrl_c() => {}
        _ = term.recv() => {}
    }
}

/// Resolves on the next stop signal.
#[cfg(windows)]
async fn stop_signal() {
    use tokio::signal::windows::{ctrl_break, ctrl_close};
    let (Ok(mut brk), Ok(mut close)) = (ctrl_break(), ctrl_close()) else {
        return std::future::pending().await;
    };
    tokio::select! {
        _ = tokio::signal::ctrl_c() => {}
        _ = brk.recv() => {}
        _ = close.recv() => {}
    }
}

/// Load this node's KEK, or - when a KEK already exists but no share is sealed to this
/// node yet - register our key and wait for an existing holder to reconcile a share to us
/// (the multi-node join path). `load_or_bootstrap` registers our public key on each call,
/// so retrying simply waits for a holder's reconcile to seal it.
async fn load_or_join_kek(
    store: &Arc<dyn arbiter_core::SecretStore + Send + Sync>,
    node_id: Uuid,
    keyring: Arc<arbiter_secrets::NodeKeyring>,
) -> std::result::Result<arbiter_secrets::SecretManager, arbiter_secrets::SecretsError> {
    const ATTEMPTS: u32 = 60;
    const DELAY: std::time::Duration = std::time::Duration::from_secs(5);
    for attempt in 1..=ATTEMPTS {
        match arbiter_secrets::SecretManager::load_or_bootstrap(
            store.clone(),
            node_id,
            keyring.clone(),
        )
        .await
        {
            Ok(m) => return Ok(m),
            Err(arbiter_secrets::SecretsError::KeyUnavailable(_)) => {
                tracing::info!(
                    "waiting for a KEK share to be sealed to this node ({attempt}/{ATTEMPTS})"
                );
                tokio::time::sleep(DELAY).await;
            }
            Err(e) => return Err(e),
        }
    }
    Err(arbiter_secrets::SecretsError::KeyUnavailable(
        "timed out waiting for a KEK share; is an approving node online?".into(),
    ))
}

/// Opens and locks the node's identity file, and reads the id it holds, if any. Needs no
/// database.
async fn open_identity_file(
    allow_multi: bool,
    data_dir: &str,
) -> Result<(RwLock<File>, PathBuf, Option<Uuid>)> {
    let (lock, path) = if allow_multi {
        acquire_identity_file(data_dir)
            .await
            .map_err(|e| ArbiterError::ExecutionError(e.to_string()))?
    } else {
        // Strict single identity
        let dir = PathBuf::from(data_dir);
        fs::create_dir_all(&dir)
            .await
            .map_err(|e| ArbiterError::ExecutionError(e.to_string()))?;
        let path = dir.join("worker-id");
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(&path)
            .await
            .map_err(|e| ArbiterError::ExecutionError(e.to_string()))?;
        let mut lock = RwLock::new(file);
        if let Err(_e) = lock.try_write() {
            tracing::error!(
                "Another worker already uses this identity file: {}",
                path.display()
            );
            std::process::exit(1);
        };
        (lock, path)
    };

    let known_id = tokio::fs::read_to_string(&path)
        .await
        .ok()
        .and_then(|s| Uuid::parse_str(s.trim()).ok());
    Ok((lock, path, known_id))
}

/// Settles the node's identity with the database: the id on file if the database knows
/// it, a new one otherwise. `fresh_id` is the id to use for a node that had none on file,
/// chosen by the caller, who has already used it to announce the node.
async fn register_identity(
    store: &PgStore,
    known_id: Option<Uuid>,
    fresh_id: Uuid,
    path: PathBuf,
    hostname: &str,
    version: &str,
) -> Result<WorkerIdentity> {
    if let Some(id) = known_id {
        if let Some((display_name, _)) = store.lookup_by_id(id).await? {
            let restart_count = store.incr_restart_count(id, version).await?;

            tracing::info!(
                "Recovered identity '{} [{}…]' restart #{} from {}",
                display_name,
                &id.to_string()[0..8],
                restart_count,
                path.display()
            );

            return Ok(WorkerIdentity {
                id,
                display_name,
                restart_count,
                file_path: path,
            });
        }

        tracing::warn!(
            "Identity file {} exists but DB has no record. Assuming stale ID.",
            path.display()
        );
    }

    // New identity case: no id on file, or one the database does not know.
    let id = if known_id.is_none() { fresh_id } else { Uuid::new_v4() };
    let display_name = uuid_readable_rs::generate_from(id);
    let restart_count = 1;

    store
        .insert_worker(id, &display_name, hostname, version, restart_count)
        .await?;
    persist_uuid_to_file(id, &path)
        .await
        .map_err(|e| ArbiterError::ExecutionError(e.to_string()))?;

    tracing::info!(
        "New identity '{}' [{}…] created at {}",
        display_name,
        &id.to_string()[0..8],
        path.display()
    );

    Ok(WorkerIdentity {
        id,
        display_name,
        restart_count,
        file_path: path,
    })
}

async fn persist_uuid_to_file(id: Uuid, path: &Path) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).await?;
    }
    let mut file = File::create(path).await?;
    file.write_all(id.to_string().as_bytes()).await?;
    file.flush().await?;
    Ok(())
}

async fn acquire_identity_file(
    data_dir: &str,
) -> std::io::Result<(RwLock<File>, PathBuf)> {
    let base = PathBuf::from(data_dir).join("worker-id");

    for i in 0..100 {
        let path = if i == 0 {
            base.to_owned()
        } else {
            base.with_extension(i.to_string()) // worker-id.2
        };

        // ensure dir exists
        if let Some(parent) = path.parent() {
            tokio::fs::create_dir_all(parent).await?;
        }

        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(&path)
            .await?;

        let mut lock = RwLock::new(file);

        // Try exclusive lock
        if lock.try_write().is_ok() {
            return Ok((lock, path));
        }

        // else file locked — try next suffix
    }

    Err(std::io::Error::other("Exhausted worker-id slots"))
}
