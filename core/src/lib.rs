use std::{collections::HashMap, fmt, str::FromStr};

use async_trait::async_trait;
use chrono::{DateTime, Duration, Utc};
use serde::{Deserialize, Serialize};
use ts_rs::TS;
use utoipa::ToSchema;
use uuid::Uuid;

// TODO: Secret type that holds id only, must be resolved at last moment from storage and secret handling.

#[derive(Debug, Clone)]
pub enum ArbiterError {
    Conflict(String),
    DatabaseError(String),
    ExecutionError(String),
    InvalidInput(String),
    NotFound(String),
    ValidationError(String),
}

impl From<sqlx::Error> for ArbiterError {
    fn from(err: sqlx::Error) -> Self {
        if let sqlx::Error::Database(dberr) = &err
            && dberr.is_unique_violation()
        {
            return ArbiterError::Conflict("Object".to_string());
        }
        ArbiterError::DatabaseError(err.to_string())
    }
}

impl From<std::num::ParseIntError> for ArbiterError {
    fn from(err: std::num::ParseIntError) -> Self {
        ArbiterError::InvalidInput(err.to_string())
    }
}

impl fmt::Display for ArbiterError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ArbiterError::Conflict(msg) => write!(f, "Conlfict error: {} already exists", msg),
            ArbiterError::DatabaseError(msg) => write!(f, "Database error: {}", msg),
            ArbiterError::ExecutionError(msg) => write!(f, "Execution error: {}", msg),
            ArbiterError::InvalidInput(msg) => write!(f, "Invalid input: {}", msg),
            ArbiterError::NotFound(msg) => write!(f, "Not found: {}", msg),
            ArbiterError::ValidationError(msg) => write!(f, "Validation Error: {}", msg),
        }
    }
}

impl std::error::Error for ArbiterError {}

pub type Result<T> = std::result::Result<T, ArbiterError>;

/// Wall-clock source for the scheduler/worker loops. Production uses [`SystemClock`];
/// tests inject a virtual clock (driven by tokio's paused time) so loop timing can be
/// advanced deterministically alongside `tokio::time`.
pub trait Clock: Send + Sync {
    fn now(&self) -> DateTime<Utc>;
}

/// The real wall clock.
pub struct SystemClock;

impl Clock for SystemClock {
    fn now(&self) -> DateTime<Utc> {
        Utc::now()
    }
}

/// Jitter a backstop interval *downward* by up to `pct`% so independent nodes and workers
/// do not wake in lockstep (and so a shared notification does not stampede them onto the
/// DB at once). Stays within the ceiling: result is in `[base - base*pct/100, base]`.
/// `0` stays `0` (unbounded / no backstop).
pub fn jittered_backstop_secs(base: u64, pct: u64) -> u64 {
    if base == 0 {
        return 0;
    }
    let max_sub = base.saturating_mul(pct) / 100;
    if max_sub == 0 {
        return base;
    }
    base - (rand::random::<u64>() % (max_sub + 1))
}

/// Sleep for a duration plus a random jitter up to `jitter`% of the duration.
pub async fn snooze(duration: std::time::Duration, jitter: u64) {
    let jitter_us = rand::random::<u64>() % ((duration.as_micros() as u64 / 100) * jitter);
    let duration = duration + std::time::Duration::from_micros(jitter_us);
    tokio::time::sleep(duration).await;
}

#[derive(Debug, Clone, Serialize, Deserialize, TS, ToSchema)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct JobSpec {
    pub id: Uuid,
    pub name: String,
    pub schedule_cron: Option<String>, // cron syntax, TODO: use a proper type instead of unsafe String
    pub enabled: bool,
    pub runner_cfg: RunnerConfig,
    /// How many runs of the job may be in progress at once. Enforced when runs are
    /// claimed (see `RunStore::claim_job_runs`); further due runs wait in the queue.
    pub max_concurrency: u32,
    pub misfire_policy: MisfirePolicy,
    /// Retry config. `max_attempts = 1` means no retry. A `retryable` run is requeued
    /// with a backoff (jittered) until attempts are exhausted, then it fails.
    pub max_attempts: u32,
    pub backoff_strategy: BackoffStrategy,
    pub backoff_base_secs: u32,
    pub backoff_cap_secs: u32,
    /// How many seconds before its time a run of this job may be claimed, so that the
    /// worker has done its preparation by then and starts the run on time instead of
    /// starting to prepare at that time. 0 = not ahead: the run is claimed when due. At
    /// most [`MAX_PREARM_SECS`].
    pub prearm_secs: u32,
}

/// The longest a run can be claimed ahead of its time. The scheduler creates runs about a
/// minute before they are due, so a longer lead would have nothing to claim; the margin
/// leaves room for a scheduler that wakes late or has just taken over.
pub const MAX_PREARM_SECS: u32 = 30;

#[derive(Debug, Clone, Serialize, Deserialize, TS, ToSchema)]
#[serde(rename_all = "camelCase", tag = "type")]
#[ts(export)]
pub enum RunnerConfig {
    #[serde(rename_all = "camelCase")]
    Shell {
        command: String,
        working_dir: Option<String>,
        /// Seconds the command may run before it is killed. `None` or 0 = no limit.
        timeout_sec: Option<u32>,
    },
    #[serde(rename_all = "camelCase")]
    Http {
        method: String,
        url: String,
        headers: Option<HashMap<String, String>>,
        body: Option<String>,
        timeout_sec: Option<u32>,
    },
    #[serde(rename_all = "camelCase")]
    PgSql {
        config_id: Uuid,
        query: String,
        timeout_sec: Option<u32>,
    },
    #[serde(rename_all = "camelCase")]
    MySql {
        config_id: Uuid,
        query: String,
        timeout_sec: Option<u32>,
    },
    #[serde(rename_all = "camelCase")]
    Python {
        module: String,
        class_name: String,
        timeout_sec: Option<u32>,
    },
    #[serde(rename_all = "camelCase")]
    Node {
        module: String,
        function_name: String,
        timeout_sec: Option<u32>,
    },
}

/// Per-job retry configuration. `Default` = no retry (`max_attempts = 1`).
#[derive(Debug, Clone, Copy, Serialize, Deserialize, TS, ToSchema)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct RetryConfig {
    pub max_attempts: u32,
    pub backoff_strategy: BackoffStrategy,
    pub backoff_base_secs: u32,
    pub backoff_cap_secs: u32,
}

impl Default for RetryConfig {
    fn default() -> Self {
        Self {
            max_attempts: 1,
            backoff_strategy: BackoffStrategy::Exponential,
            backoff_base_secs: 30,
            backoff_cap_secs: 3600,
        }
    }
}

impl RunnerConfig {
    pub fn type_of_str(&self) -> &str {
        match self {
            RunnerConfig::Shell { .. } => "shell",
            RunnerConfig::Http { .. } => "http",
            RunnerConfig::PgSql { .. } => "pgsql",
            RunnerConfig::MySql { .. } => "mysql",
            RunnerConfig::Python { .. } => "python",
            RunnerConfig::Node { .. } => "node",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, TS, ToSchema)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct SharedConfig {
    name: String,
    meta: SharedConfigMeta,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS, ToSchema)]
#[serde(rename_all = "camelCase", tag = "type")]
#[ts(export)]
pub enum SharedConfigMeta {
    #[serde(rename_all = "camelCase")]
    Shell { env: HashMap<String, String> },
    #[serde(rename_all = "camelCase")]
    PgSql {
        host: String,
        port: u16,
        username: String,
        password_secret: String,
        database: String,
    },
    #[serde(rename_all = "camelCase")]
    MySql {
        host: String,
        port: u16,
        username: String,
        password_secret: String,
        database: String,
    },
    // ... same idea for others
}

#[derive(Debug, Clone, Serialize, Deserialize, TS, ToSchema)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct ExecutableConfigSnapshot {
    pub name: Option<String>,
    pub job_name: String,
    pub meta: ExecutableConfigSnapshotMeta,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS, ToSchema)]
#[serde(rename_all = "camelCase", tag = "type")]
#[ts(export)]
pub enum ExecutableConfigSnapshotMeta {
    #[serde(rename_all = "camelCase")]
    Shell {
        command: String,
        working_dir: Option<String>,
        /// Absent in snapshots taken before the shell runner had a timeout.
        #[serde(default)]
        timeout_sec: Option<u32>,
        env: HashMap<String, String>,
    },
    #[serde(rename_all = "camelCase")]
    PgSql {
        host: String,
        port: u16,
        username: String,
        password_secret: String,
        database: String,
        query: String,
        timeout_sec: Option<u32>,
    },
    #[serde(rename_all = "camelCase")]
    MySql {
        host: String,
        port: u16,
        username: String,
        password_secret: String,
        database: String,
        query: String,
        timeout_sec: Option<u32>,
    },
    #[serde(rename_all = "camelCase")]
    Http {
        // TODO: stricter types
        method: String,
        url: String,
        headers: HashMap<String, String>,
        body: Option<String>,
        timeout_sec: Option<u32>,
    },
    #[serde(rename_all = "camelCase")]
    Node {
        module: String,
        function_name: String,
        timeout_sec: Option<u32>,
        env: HashMap<String, String>,
    },
    #[serde(rename_all = "camelCase")]
    Python {
        module: String,
        class_name: String,
        timeout_sec: Option<u32>,
        env: HashMap<String, String>,
    },
}

impl ExecutableConfigSnapshotMeta {
    pub fn type_of_str(&self) -> &str {
        match self {
            ExecutableConfigSnapshotMeta::Shell { .. } => "shell",
            ExecutableConfigSnapshotMeta::Http { .. } => "http",
            ExecutableConfigSnapshotMeta::PgSql { .. } => "pgsql",
            ExecutableConfigSnapshotMeta::MySql { .. } => "mysql",
            ExecutableConfigSnapshotMeta::Python { .. } => "python",
            ExecutableConfigSnapshotMeta::Node { .. } => "node",
        }
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, TS, ToSchema)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub enum JobRunState {
    Queued,
    /// Claimed by a worker ahead of its time, which prepares it and starts it when the
    /// time comes (see `JobSpec::prearm_secs`). Not started yet: nothing of the job has
    /// run. It holds a place against the job's concurrency limit and one of the worker's.
    Armed,
    Running,
    Succeeded,
    Failed,
    Cancelled,
}

impl JobRunState {
    /// Whether the run has reached a final state (no further transitions). A live stream
    /// closes once a run is terminal.
    pub fn is_terminal(&self) -> bool {
        matches!(
            self,
            JobRunState::Succeeded | JobRunState::Failed | JobRunState::Cancelled
        )
    }
}

impl fmt::Display for JobRunState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let s = match self {
            JobRunState::Queued => "queued",
            JobRunState::Armed => "armed",
            JobRunState::Running => "running",
            JobRunState::Succeeded => "succeeded",
            JobRunState::Failed => "failed",
            JobRunState::Cancelled => "cancelled",
        };
        write!(f, "{}", s)
    }
}

impl FromStr for JobRunState {
    type Err = ArbiterError;

    fn from_str(s: &str) -> Result<Self> {
        match s {
            "queued" => Ok(JobRunState::Queued),
            "armed" => Ok(JobRunState::Armed),
            "running" => Ok(JobRunState::Running),
            "succeeded" => Ok(JobRunState::Succeeded),
            "failed" => Ok(JobRunState::Failed),
            "cancelled" => Ok(JobRunState::Cancelled),
            _ => Err(ArbiterError::InvalidInput(format!(
                "invalid job run state: {}",
                s
            ))),
        }
    }
}

pub struct SchedulerConfig {
    pub tick_interval_ms: u64,
    /// Max look-back window for misfire catch-up. `0` disables backfill (only future
    /// fires materialize); per-job `MisfirePolicy` refines behavior within the window.
    pub misfire_catchup_secs: u64,
}

#[derive(Clone)]
pub struct WorkerConfig {
    pub worker_id: Uuid,
    pub display_name: String,
    pub capacity: u32,
    pub hostname: String,
    /// Recheck cadence when at capacity (a short floor; claiming is otherwise driven by
    /// the next due time and the runs notification).
    pub tick_interval_ms: u64,
    pub heartbeat_interval_ms: u64,
    pub dead_after_secs: u32,
    /// How long a stopping worker waits for runs in progress to finish before it ends
    /// them and hands them back to the queue. `0` = do not wait.
    pub shutdown_grace_secs: u64,
    pub restart_count: u32,
    pub version: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS, ToSchema)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub enum MisfirePolicy {
    Skip,
    RunIfLateWithin(Duration),
    RunImmediately,
    Coalesce,
    RunAll, // rarely used
}

impl fmt::Display for MisfirePolicy {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            MisfirePolicy::Skip => write!(f, "skip"),
            MisfirePolicy::RunIfLateWithin(dur) => write!(f, "run_if_late_within({})", dur),
            MisfirePolicy::RunImmediately => write!(f, "run_immediately"),
            MisfirePolicy::Coalesce => write!(f, "coalesce"),
            MisfirePolicy::RunAll => write!(f, "run_all"),
        }
    }
}

impl FromStr for MisfirePolicy {
    type Err = ArbiterError;

    fn from_str(s: &str) -> std::result::Result<Self, Self::Err> {
        match s {
            "skip" => Ok(MisfirePolicy::Skip),
            "run_immediately" => Ok(MisfirePolicy::RunImmediately),
            "coalesce" => Ok(MisfirePolicy::Coalesce),
            "run_all" => Ok(MisfirePolicy::RunAll),
            _ if s.starts_with("run_if_late_within(") && s.ends_with(")") => {
                let dur_str = &s["run_if_late_within(".len()..s.len() - 1];
                let dur = dur_str.parse::<u32>().map_err(|_| {
                    ArbiterError::InvalidInput(format!("Invalid duration: {}", dur_str))
                })?;
                Ok(MisfirePolicy::RunIfLateWithin(Duration::seconds(
                    dur as i64,
                )))
            }
            _ => Err(ArbiterError::InvalidInput(format!(
                "Unknown misfire policy: {}",
                s
            ))),
        }
    }
}

/// The classification a runner reports for a finished attempt, distinct from the
/// process `exit_code` and the lifecycle `state`. `Retryable` asks the scheduler to
/// requeue the run (up to the job's `max_attempts`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS, ToSchema)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub enum ResultStatus {
    Success,
    Failed,
    Retryable,
}

impl fmt::Display for ResultStatus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let s = match self {
            ResultStatus::Success => "success",
            ResultStatus::Failed => "failed",
            ResultStatus::Retryable => "retryable",
        };
        write!(f, "{}", s)
    }
}

impl FromStr for ResultStatus {
    type Err = ArbiterError;
    fn from_str(s: &str) -> Result<Self> {
        match s {
            "success" => Ok(ResultStatus::Success),
            "failed" => Ok(ResultStatus::Failed),
            "retryable" => Ok(ResultStatus::Retryable),
            _ => Err(ArbiterError::InvalidInput(format!(
                "invalid result status: {s}"
            ))),
        }
    }
}

/// Per-job retry backoff shape. Jitter is always applied on top (mandatory), so a
/// distributed fleet does not re-hit a recovering dependency in lockstep.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS, ToSchema)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub enum BackoffStrategy {
    Fixed,
    Exponential,
    Fibonacci,
}

impl fmt::Display for BackoffStrategy {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let s = match self {
            BackoffStrategy::Fixed => "fixed",
            BackoffStrategy::Exponential => "exponential",
            BackoffStrategy::Fibonacci => "fibonacci",
        };
        write!(f, "{}", s)
    }
}

impl FromStr for BackoffStrategy {
    type Err = ArbiterError;
    fn from_str(s: &str) -> Result<Self> {
        match s {
            "fixed" => Ok(BackoffStrategy::Fixed),
            "exponential" => Ok(BackoffStrategy::Exponential),
            "fibonacci" => Ok(BackoffStrategy::Fibonacci),
            _ => Err(ArbiterError::InvalidInput(format!(
                "invalid backoff strategy: {s}"
            ))),
        }
    }
}

fn fib(n: u32) -> u64 {
    let (mut a, mut b) = (1u64, 1u64);
    for _ in 1..n.max(1) {
        let c = a.saturating_add(b);
        a = b;
        b = c;
    }
    a
}

/// Raw (un-jittered) backoff in seconds for the attempt that just failed (1-based),
/// capped at `cap_secs`. Pure, so it is unit-testable; `next_retry_delay` jitters it.
pub fn retry_backoff_secs(
    strategy: BackoffStrategy,
    base_secs: u32,
    cap_secs: u32,
    attempt: u32,
) -> u64 {
    let n = attempt.max(1);
    let raw = match strategy {
        BackoffStrategy::Fixed => base_secs as u64,
        BackoffStrategy::Exponential => {
            (base_secs as u64).saturating_mul(1u64.checked_shl(n - 1).unwrap_or(u64::MAX))
        }
        BackoffStrategy::Fibonacci => (base_secs as u64).saturating_mul(fib(n)),
    };
    raw.min(cap_secs as u64)
}

/// Delay before the next attempt: capped backoff with mandatory full jitter
/// (uniform in `[0, raw]`).
pub fn next_retry_delay(
    strategy: BackoffStrategy,
    base_secs: u32,
    cap_secs: u32,
    attempt: u32,
) -> Duration {
    let raw = retry_backoff_secs(strategy, base_secs, cap_secs, attempt);
    let jittered = if raw == 0 {
        0
    } else {
        rand::random::<u64>() % (raw + 1)
    };
    Duration::seconds(jittered as i64)
}

/// The outcome of one execution attempt, reported by the worker. Streams
/// (`stdout`/`stderr`) are plain text; the typed payloads (`result`/`error`) carry a
/// media type so any format (json/text/html/...) is self-describing.
#[derive(Debug, Clone, Default)]
pub struct RunOutcome {
    pub status: Option<ResultStatus>,
    pub exit_code: Option<i32>,
    pub stdout: Option<String>,
    pub stderr: Option<String>,
    pub result: Option<String>,
    pub result_media_type: Option<String>,
    pub error: Option<String>,
    pub error_media_type: Option<String>,
}

/// Which runs a listing or a count covers. Each field narrows the set; `None` leaves that
/// dimension open. `before` and `after` compare against `scheduled_for`. `scope` is the
/// tenant scope: `None` reads across all tenants (system caller), `Some(t)` restricts to
/// runs of jobs in tenant `t`.
#[derive(Debug, Clone, Default)]
pub struct RunFilter {
    pub before: Option<DateTime<Utc>>,
    pub after: Option<DateTime<Utc>>,
    pub by_job_id: Option<Uuid>,
    pub by_worker_id: Option<Uuid>,
    pub state: Option<JobRunState>,
    pub scope: Option<Uuid>,
}

/// Number of runs in each state, for the runs a filter covers.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, TS, ToSchema)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct RunCounts {
    pub queued: u32,
    pub armed: u32,
    pub running: u32,
    pub succeeded: u32,
    pub failed: u32,
    pub cancelled: u32,
}

impl RunCounts {
    /// Records the count for one state, as read from a `GROUP BY state` query.
    pub fn set(&mut self, state: JobRunState, count: u32) {
        match state {
            JobRunState::Queued => self.queued = count,
            JobRunState::Armed => self.armed = count,
            JobRunState::Running => self.running = count,
            JobRunState::Succeeded => self.succeeded = count,
            JobRunState::Failed => self.failed = count,
            JobRunState::Cancelled => self.cancelled = count,
        }
    }

    pub fn total(&self) -> u32 {
        self.queued + self.armed + self.running + self.succeeded + self.failed + self.cancelled
    }
}

// TODO: Consider converting to enum for better state alignment?
#[derive(Debug, Clone, Serialize, Deserialize, TS, ToSchema)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct JobRun {
    pub id: Uuid,
    pub job_id: Uuid,
    pub scheduled_for: DateTime<Utc>,
    pub state: JobRunState,
    pub worker_id: Option<Uuid>,
    pub exit_code: Option<i32>,
    pub attempt: u32,
    pub started_at: Option<DateTime<Utc>>,
    pub finished_at: Option<DateTime<Utc>>,
    pub snapshot: Option<ExecutableConfigSnapshot>,
    pub result_status: Option<ResultStatus>,
    // Captured stdout/stderr are not on the run row: output lives in `run_log_chunks`
    // (append-only, read via the log endpoints), off this hot table.
    /// The typed result payload (return value / response body) and its media type.
    pub result: Option<String>,
    pub result_media_type: Option<String>,
    /// The typed error payload (structured failure) and its media type.
    pub error: Option<String>,
    pub error_media_type: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS, ToSchema)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct WorkerRecord {
    pub id: Uuid,
    pub display_name: String,
    pub hostname: String,
    pub last_seen: DateTime<Utc>,
    pub capacity: u32,
    pub restart_count: u32,
    pub version: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS, ToSchema)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub enum UserRole {
    Admin,
    Operator,
    Viewer,
}

impl std::str::FromStr for UserRole {
    type Err = ArbiterError;

    fn from_str(s: &str) -> Result<Self> {
        match s {
            "admin" => Ok(UserRole::Admin),
            "operator" => Ok(UserRole::Operator),
            "viewer" => Ok(UserRole::Viewer),
            _ => Err(ArbiterError::InvalidInput(format!("invalid role: {}", s))),
        }
    }
}

impl fmt::Display for UserRole {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            UserRole::Admin => write!(f, "admin"),
            UserRole::Operator => write!(f, "operator"),
            UserRole::Viewer => write!(f, "viewer"),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, TS, ToSchema)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct User {
    pub id: Uuid,
    pub username: String,
    #[serde(skip)]
    pub password_hash: String,
    pub role: UserRole,
    /// Scope: `None` = system-wide (all tenants), `Some(id)` = that tenant only.
    pub tenant_id: Option<Uuid>,
    pub created_at: DateTime<Utc>,
}

/// The well-known tenant that owns rows created before/without an explicit tenant.
pub const DEFAULT_TENANT_ID: Uuid = Uuid::from_u128(0x0000_0000_0000_0000_0000_0000_0000_0001);

/// A tenant: the unit of data isolation. Jobs, secrets, and configs belong to one.
#[derive(Debug, Clone, Serialize, Deserialize, TS, ToSchema)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct Tenant {
    pub id: Uuid,
    pub name: String,
    pub created_at: DateTime<Utc>,
}

/// Tenant CRUD. Scoping of other resources by tenant is enforced in their own queries.
#[async_trait]
pub trait TenantStore {
    async fn create_tenant(&self, name: &str) -> Result<Tenant>;
    async fn get_tenant(&self, id: Uuid) -> Result<Option<Tenant>>;
    async fn list_tenants(&self) -> Result<Vec<Tenant>>;
}

/// A database engine a shared connection config targets. The string form
/// (`pgsql`/`mysql`) matches the runner type and selects the backing table.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS, ToSchema)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub enum DbEngine {
    PgSql,
    MySql,
}

impl DbEngine {
    pub fn as_str(&self) -> &'static str {
        match self {
            DbEngine::PgSql => "pgsql",
            DbEngine::MySql => "mysql",
        }
    }
}

impl FromStr for DbEngine {
    type Err = ArbiterError;
    fn from_str(s: &str) -> Result<Self> {
        match s {
            "pgsql" => Ok(DbEngine::PgSql),
            "mysql" => Ok(DbEngine::MySql),
            _ => Err(ArbiterError::InvalidInput(format!("invalid db engine: {s}"))),
        }
    }
}

/// A shared database connection config, referenced by pgsql/mysql runners via id. The
/// password is held as a secret reference (`secret:<name>`) resolved at execution, never
/// as plaintext.
#[derive(Debug, Clone, Serialize, Deserialize, TS, ToSchema)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct SharedDbConfig {
    pub id: Uuid,
    pub engine: DbEngine,
    pub name: String,
    pub host: String,
    pub port: u16,
    pub username: String,
    /// A `secret:<name>` reference for the connection password. Never plaintext.
    pub password_secret: String,
    pub database: String,
    pub tenant_id: Uuid,
}

/// CRUD for shared DB connection configs (pgsql/mysql). Tenant-scoped like jobs/secrets:
/// `scope` = `None` for a system caller (all tenants), `Some(t)` restricts to tenant t.
/// Deletes are soft (runner rows reference configs), so a config in use stays resolvable.
#[async_trait]
pub trait ConfigStore {
    #[allow(clippy::too_many_arguments)]
    async fn create_db_config(
        &self,
        tenant_id: Uuid,
        engine: DbEngine,
        name: &str,
        host: &str,
        port: u16,
        username: &str,
        password_secret: &str,
        database: &str,
    ) -> Result<SharedDbConfig>;

    async fn get_db_config(&self, id: Uuid, scope: Option<Uuid>) -> Result<Option<SharedDbConfig>>;

    async fn list_db_configs(&self, scope: Option<Uuid>) -> Result<Vec<SharedDbConfig>>;

    #[allow(clippy::too_many_arguments)]
    async fn update_db_config(
        &self,
        id: Uuid,
        name: Option<&str>,
        host: Option<&str>,
        port: Option<u16>,
        username: Option<&str>,
        password_secret: Option<&str>,
        database: Option<&str>,
    ) -> Result<SharedDbConfig>;

    /// Soft-delete a config (set `deleted_at`). A snapshot built from a now-deleted config
    /// fails at claim time; existing references are not broken.
    async fn delete_db_config(&self, id: Uuid) -> Result<()>;
}

/// Which output stream a log chunk came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS, ToSchema)]
#[serde(rename_all = "lowercase")]
#[ts(export)]
pub enum LogStream {
    Stdout,
    Stderr,
}

impl fmt::Display for LogStream {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            LogStream::Stdout => "stdout",
            LogStream::Stderr => "stderr",
        })
    }
}

impl FromStr for LogStream {
    type Err = ArbiterError;
    fn from_str(s: &str) -> Result<Self> {
        match s {
            "stdout" => Ok(LogStream::Stdout),
            "stderr" => Ok(LogStream::Stderr),
            _ => Err(ArbiterError::InvalidInput(format!("invalid log stream: {s}"))),
        }
    }
}

/// One append-only chunk of a run attempt's captured output. Ordered within an attempt by
/// `seq` (assigned by the worker, which owns the running run, so it is a single writer).
#[derive(Debug, Clone, Serialize, Deserialize, TS, ToSchema)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct LogChunk {
    pub seq: i64,
    pub stream: LogStream,
    pub content: String,
    pub created_at: DateTime<Utc>,
}

/// Size summary of a run attempt's log, so a reader can decide whether to load it whole or
/// page it.
#[derive(Debug, Clone, Serialize, Deserialize, TS, ToSchema)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct LogSize {
    pub total_bytes: u64,
    pub chunk_count: u64,
    pub max_seq: Option<i64>,
}

/// Append-only storage for run output, kept as per-entry chunks (not one consolidated blob),
/// so a chatty job appends rows instead of rewriting a growing field, and output lives off
/// the hot `job_runs` table. Chunks are the source of truth for a run's output. In the shared
/// store, so any node can read or tail any run's log (the worker never writes to local disk).
#[async_trait]
pub trait LogStore {
    /// Append one output chunk for a run attempt. `seq` must be monotonic per (run, attempt).
    async fn append_run_log(
        &self,
        run_id: Uuid,
        attempt: u32,
        seq: i64,
        stream: LogStream,
        content: &str,
    ) -> Result<()>;

    /// Up to `limit` chunks of a run attempt with `seq` greater than `after_seq` (or from the
    /// start when `None`), ascending. Used for live tail (follow a cursor) and loading newer.
    async fn read_run_log(
        &self,
        run_id: Uuid,
        attempt: u32,
        after_seq: Option<i64>,
        limit: u32,
    ) -> Result<Vec<LogChunk>>;

    /// The newest up to `limit` chunks with `seq` less than `before_seq` (or the very end when
    /// `None`), returned ascending. Used to load the tail first, then page earlier.
    async fn read_run_log_tail(
        &self,
        run_id: Uuid,
        attempt: u32,
        before_seq: Option<i64>,
        limit: u32,
    ) -> Result<Vec<LogChunk>>;

    /// Total byte size, chunk count, and highest seq for a run attempt.
    async fn run_log_size(&self, run_id: Uuid, attempt: u32) -> Result<LogSize>;
}

// ---------------------------------------------------------------------------------------
// Events and notifications (see NOTIFICATIONS.md)
//
// An event is a record that something happened to a tenant's jobs. It is written in the
// same transaction as the change it describes, together with one delivery per rule that
// wants to hear of it, so that a crash between the two cannot lose the intent to notify.
// Deliveries are then claimed and sent by nodes, with retries, like a small job queue.
// ---------------------------------------------------------------------------------------

/// What happened. The string form is what is stored and what a receiver sees.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS, ToSchema)]
#[ts(export)]
pub enum EventKind {
    /// A run ended as failed, with no attempts left.
    #[serde(rename = "run.failed")]
    RunFailed,
    /// Sent on request, to check that a rule's address receives.
    #[serde(rename = "test")]
    Test,
}

impl fmt::Display for EventKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            EventKind::RunFailed => "run.failed",
            EventKind::Test => "test",
        })
    }
}

impl FromStr for EventKind {
    type Err = ArbiterError;
    fn from_str(s: &str) -> Result<Self> {
        match s {
            "run.failed" => Ok(EventKind::RunFailed),
            "test" => Ok(EventKind::Test),
            _ => Err(ArbiterError::InvalidInput(format!("invalid event kind: {s}"))),
        }
    }
}

/// The job an event is about, as it was when the event was recorded.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS, ToSchema)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct EventJob {
    pub id: Uuid,
    pub name: String,
}

/// The run an event is about, as it was when the event was recorded.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS, ToSchema)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct EventRun {
    pub id: Uuid,
    pub scheduled_for: DateTime<Utc>,
    pub started_at: Option<DateTime<Utc>>,
    pub finished_at: Option<DateTime<Utc>>,
    pub attempt: u32,
    pub exit_code: Option<i32>,
    /// The run's error text, cut to [`EVENT_ERROR_MAX_CHARS`].
    pub error: Option<String>,
}

/// An event as stored and as sent: the body of a webhook request is this, as JSON. It
/// carries copies, not references, so that it still says what happened after the job is
/// renamed or the run is pruned.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS, ToSchema)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct EventPayload {
    pub id: Uuid,
    pub kind: EventKind,
    pub created_at: DateTime<Utc>,
    pub tenant_id: Uuid,
    pub job: Option<EventJob>,
    pub run: Option<EventRun>,
}

/// Longest error text copied into an event. A run's error can be a whole stack trace or
/// a query result; a notification needs enough to recognise the failure, not all of it.
pub const EVENT_ERROR_MAX_CHARS: usize = 2000;

impl EventPayload {
    /// The event for a run that ended as failed.
    #[allow(clippy::too_many_arguments)]
    pub fn run_failed(
        id: Uuid,
        created_at: DateTime<Utc>,
        tenant_id: Uuid,
        job: EventJob,
        mut run: EventRun,
    ) -> Self {
        run.error = run.error.map(|e| {
            if e.chars().count() > EVENT_ERROR_MAX_CHARS {
                let mut cut: String = e.chars().take(EVENT_ERROR_MAX_CHARS).collect();
                cut.push_str("...");
                cut
            } else {
                e
            }
        });
        Self { id, kind: EventKind::RunFailed, created_at, tenant_id, job: Some(job), run: Some(run) }
    }

    /// The event behind a "send a test" request.
    pub fn test(id: Uuid, created_at: DateTime<Utc>, tenant_id: Uuid) -> Self {
        Self { id, kind: EventKind::Test, created_at, tenant_id, job: None, run: None }
    }
}

/// Where to send word of a tenant's failed runs: a web address that receives a POST for
/// each one. Tenant-scoped like jobs and connections.
#[derive(Debug, Clone, Serialize, Deserialize, TS, ToSchema)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct NotificationRule {
    pub id: Uuid,
    pub tenant_id: Uuid,
    pub name: String,
    pub enabled: bool,
    /// The one job the rule is about. `None` = every job of the tenant.
    pub job_id: Option<Uuid>,
    /// The address requests are posted to: an http or https URL, or a `secret:<name>`
    /// reference when the address itself is kept in a secret.
    pub url: String,
    /// A `secret:<name>` reference to the key requests are signed with, so the receiver
    /// can tell they are genuine. `None` = unsigned. Never plaintext.
    pub signing_secret: Option<String>,
    pub created_at: DateTime<Utc>,
}

/// The changes of one edit to a rule. `None` leaves a field as it is; for the two fields
/// that can be empty, `Some(None)` clears them.
#[derive(Debug, Clone, Default)]
pub struct NotificationRuleUpdate {
    pub name: Option<String>,
    pub enabled: Option<bool>,
    pub job_id: Option<Option<Uuid>>,
    pub url: Option<String>,
    pub signing_secret: Option<Option<String>>,
}

/// Where a delivery stands. `Pending` covers both "not tried yet" and "waiting to be
/// tried again".
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS, ToSchema)]
#[serde(rename_all = "lowercase")]
#[ts(export)]
pub enum DeliveryState {
    Pending,
    Delivered,
    Failed,
}

impl fmt::Display for DeliveryState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            DeliveryState::Pending => "pending",
            DeliveryState::Delivered => "delivered",
            DeliveryState::Failed => "failed",
        })
    }
}

impl FromStr for DeliveryState {
    type Err = ArbiterError;
    fn from_str(s: &str) -> Result<Self> {
        match s {
            "pending" => Ok(DeliveryState::Pending),
            "delivered" => Ok(DeliveryState::Delivered),
            "failed" => Ok(DeliveryState::Failed),
            _ => Err(ArbiterError::InvalidInput(format!("invalid delivery state: {s}"))),
        }
    }
}

/// One event on its way to one rule's address, for display.
#[derive(Debug, Clone, Serialize, Deserialize, TS, ToSchema)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct NotificationDelivery {
    pub id: Uuid,
    pub rule_id: Uuid,
    pub event: EventPayload,
    pub state: DeliveryState,
    /// How many times sending was tried.
    pub attempts: u32,
    /// The HTTP status of the last try, when the receiver answered at all.
    pub response_status: Option<u16>,
    /// Why the last try did not count as delivered.
    pub last_error: Option<String>,
    pub created_at: DateTime<Utc>,
    /// When it was delivered or given up on.
    pub finished_at: Option<DateTime<Utc>>,
}

/// A delivery handed to a node to send.
#[derive(Debug, Clone)]
pub struct ClaimedDelivery {
    pub id: Uuid,
    /// The number of this try, counting from 1.
    pub attempt: u32,
    pub tenant_id: Uuid,
    pub url: String,
    pub signing_secret: Option<String>,
    pub event: EventPayload,
}

/// What became of one try at sending a delivery.
#[derive(Debug, Clone)]
pub enum DeliveryOutcome {
    Delivered { status: u16 },
    /// Not delivered, to be tried again at `at`.
    Retry { at: DateTime<Utc>, status: Option<u16>, error: String },
    /// Not delivered, and given up on.
    Failed { status: Option<u16>, error: String },
}

/// Rules, and the queue of deliveries they produce. Events themselves are written by the
/// store as part of the change they describe (a run finalized as failed), not through
/// this trait.
#[async_trait]
pub trait NotificationStore {
    async fn create_notification_rule(
        &self,
        tenant_id: Uuid,
        name: &str,
        job_id: Option<Uuid>,
        url: &str,
        signing_secret: Option<&str>,
    ) -> Result<NotificationRule>;

    async fn get_notification_rule(
        &self,
        id: Uuid,
        scope: Option<Uuid>,
    ) -> Result<Option<NotificationRule>>;

    /// Rules that are not deleted, by name. `scope` as for jobs: `None` = all tenants.
    async fn list_notification_rules(&self, scope: Option<Uuid>) -> Result<Vec<NotificationRule>>;

    async fn update_notification_rule(
        &self,
        id: Uuid,
        changes: NotificationRuleUpdate,
    ) -> Result<NotificationRule>;

    /// Soft-delete. Deliveries already queued for the rule are not sent.
    async fn delete_notification_rule(&self, id: Uuid) -> Result<()>;

    /// Record a test event and queue it for this one rule, enabled or not.
    async fn queue_test_delivery(&self, rule_id: Uuid) -> Result<NotificationDelivery>;

    /// The rule's most recent deliveries, newest first.
    async fn list_notification_deliveries(
        &self,
        rule_id: Uuid,
        limit: u32,
    ) -> Result<Vec<NotificationDelivery>>;

    /// Take up to `limit` deliveries that are due, oldest first, for the caller to send.
    /// Each is counted as tried and hidden from other callers for `lease_secs`; a caller
    /// that dies before reporting back therefore costs one try and a delay, not the
    /// delivery. Deliveries of deleted rules are not handed out.
    async fn claim_notification_deliveries(
        &self,
        limit: u32,
        lease_secs: u32,
    ) -> Result<Vec<ClaimedDelivery>>;

    /// Report what became of a claimed delivery.
    async fn finish_notification_delivery(&self, id: Uuid, outcome: DeliveryOutcome) -> Result<()>;

    /// When the next pending delivery is due, if there is one. May be in the past.
    async fn next_notification_delivery_at(&self) -> Result<Option<DateTime<Utc>>>;

    /// Resolve when a delivery may have been queued. Best-effort, same contract as
    /// [`RunStore::await_runs_change`]: paired with a bounded sleep by the caller.
    async fn await_notification_deliveries(&self) {
        std::future::pending::<()>().await
    }
}

pub trait Store:
    ApiStore
    + JobStore
    + RunStore
    + WorkerStore
    + SettingsStore
    + SecretStore
    + TenantStore
    + ConfigStore
    + LogStore
    + NotificationStore
    + NodeStore
{
}

/// What a node says about itself to the other nodes of the cluster.
#[derive(Debug, Clone)]
pub struct NodeInfo {
    pub id: Uuid,
    pub display_name: String,
    pub hostname: String,
    /// The roles the node runs, comma separated: `api`, `scheduler`, `worker`.
    pub roles: String,
    /// The version of the build.
    pub build: String,
}

/// A node as the registry has it.
#[derive(Debug, Clone, Serialize, Deserialize, TS, ToSchema)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct NodeRecord {
    pub id: Uuid,
    pub display_name: String,
    pub hostname: String,
    pub roles: String,
    pub build: String,
    /// The newest schema migration the node's build knows. A node whose number is lower
    /// than a migration cannot be assumed to work once that migration is applied.
    pub schema_version: u32,
    pub started_at: DateTime<Utc>,
    pub last_seen: DateTime<Utc>,
    /// Set when the node stopped in an orderly way.
    pub stopped_at: Option<DateTime<Utc>>,
    /// The migration the node holds back because older nodes are still running, while it
    /// waits to start. `None` for a node that is up.
    pub waiting_migration: Option<u32>,
    /// Whether the node counts as running: not stopped, and seen within
    /// [`NODE_LIVE_SECS`].
    pub live: bool,
}

/// How long after its last report a node still counts as running. A node that ends
/// without saying so (a crash, a kill) is in other nodes' way for this long.
pub const NODE_LIVE_SECS: u32 = 30;

/// How often a node reports to the registry.
pub const NODE_REPORT_SECS: u64 = 5;

/// The setting through which an admin lets a waiting node apply a migration although
/// older nodes are still running. Its value is the migration's number.
pub const ALLOW_MIGRATION_SETTING: &str = "upgrade.allow_migration";

/// The registry of nodes. Unlike the worker records, which only nodes with the worker
/// role keep fresh, every node reports here, whatever its roles. It is what lets a node
/// that carries a newer schema see whether nodes of an older build are still running.
///
/// The defaults do nothing, for stores that stand in for a real one in tests.
#[async_trait]
pub trait NodeStore {
    /// Record that the node is running: creates or refreshes its entry, with the newest
    /// migration the calling build knows. Clears a stop or a wait recorded earlier.
    async fn report_node(&self, _node: &NodeInfo) -> Result<()> {
        Ok(())
    }

    /// Record that the node has stopped, so that it is out of other nodes' way at once
    /// rather than when its last report has aged.
    async fn mark_node_stopped(&self, _id: Uuid) -> Result<()> {
        Ok(())
    }

    /// Every node on record, most recently seen first.
    async fn list_nodes(&self) -> Result<Vec<NodeRecord>> {
        Ok(Vec::new())
    }
}

/// A runtime, admin-settable configuration entry. Values are opaque strings;
/// consumers parse them (with a static-config default fallback) at use-time.
#[derive(Debug, Clone, Serialize, Deserialize, TS, ToSchema)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct Setting {
    pub key: String,
    pub value: String,
}

/// Cluster-wide runtime settings, stored in the shared backend and read live.
#[async_trait]
pub trait SettingsStore {
    async fn get_setting(&self, key: &str) -> Result<Option<String>>;
    async fn set_setting(&self, key: &str, value: &str) -> Result<()>;
    async fn list_settings(&self) -> Result<Vec<Setting>>;

    /// Resolve when settings may have changed (notification-driven: Postgres
    /// `LISTEN`/`NOTIFY`, in-process for single-node SQLite). Best-effort and may miss
    /// events, so callers pair it with a periodic reload. The default never fires, so a
    /// backend that does not implement it falls back to poll-only refresh.
    async fn await_settings_change(&self) {
        std::future::pending::<()>().await
    }
}

/// Fallback values for runtime settings, taken from the static startup config. Used when
/// a key is absent from the live [`SettingsStore`].
#[derive(Debug, Clone)]
pub struct RuntimeDefaults {
    pub misfire_catchup_secs: u64,
    pub run_retention_secs: u64,
    pub prune_interval_secs: u64,
    /// Scheduler bounded-sleep cap in seconds; `0` = no bound (sleep to the next fire,
    /// relying on change notifications).
    pub scheduler_backstop_secs: u64,
    /// Worker idle-poll cap in seconds: how long a worker sleeps when nothing is due,
    /// before re-checking. The runs notification handles promptness; this is the backstop.
    /// `0` = no bound (rely on the notification). Minutes-scale by default.
    pub worker_claim_backstop_secs: u64,
    /// Per-run cap on captured output in bytes (stdout + stderr combined). Past it the run's
    /// log is truncated with a marker, so a runaway job cannot fill storage. `0` = no cap.
    pub max_log_bytes: u64,
}

/// A typed, auto-refreshing view over the runtime [`SettingsStore`]. Reads are sync and
/// cheap (a cached snapshot); [`RuntimeSettings::spawn_refresh`] keeps the cache fresh by
/// reloading on a change notification, with a periodic poll as a backstop against a missed
/// notification. Accessors fall back to [`RuntimeDefaults`] when a key is unset.
pub struct RuntimeSettings {
    store: std::sync::Arc<dyn SettingsStore + Send + Sync>,
    cache: std::sync::RwLock<HashMap<String, String>>,
    defaults: RuntimeDefaults,
}

impl RuntimeSettings {
    pub fn new(
        store: std::sync::Arc<dyn SettingsStore + Send + Sync>,
        defaults: RuntimeDefaults,
    ) -> std::sync::Arc<Self> {
        std::sync::Arc::new(Self {
            store,
            cache: std::sync::RwLock::new(HashMap::new()),
            defaults,
        })
    }

    /// Load the current settings snapshot into the cache.
    pub async fn refresh(&self) -> Result<()> {
        let all = self.store.list_settings().await?;
        let map = all.into_iter().map(|s| (s.key, s.value)).collect();
        *self.cache.write().unwrap_or_else(|p| p.into_inner()) = map;
        Ok(())
    }

    /// Spawn the background refresher: reload on a change notification, or every
    /// `backstop` as insurance against a missed one.
    pub fn spawn_refresh(self: std::sync::Arc<Self>, backstop: std::time::Duration) {
        tokio::spawn(async move {
            loop {
                tokio::select! {
                    _ = self.store.await_settings_change() => {}
                    _ = tokio::time::sleep(backstop) => {}
                }
                if let Err(e) = self.refresh().await {
                    tracing::warn!("runtime settings refresh failed: {e}");
                }
            }
        });
    }

    fn raw(&self, key: &str) -> Option<String> {
        self.cache
            .read()
            .unwrap_or_else(|p| p.into_inner())
            .get(key)
            .cloned()
    }

    fn u64_or(&self, key: &str, default: u64) -> u64 {
        self.raw(key).and_then(|v| v.parse().ok()).unwrap_or(default)
    }

    pub fn misfire_catchup_secs(&self) -> u64 {
        self.u64_or(
            "scheduler.misfire_catchup_secs",
            self.defaults.misfire_catchup_secs,
        )
    }

    /// Retention window in seconds (stored as days under `retention.run_retention_days`).
    pub fn run_retention_secs(&self) -> u64 {
        self.raw("retention.run_retention_days")
            .and_then(|v| v.parse::<u64>().ok())
            .map(|days| days * 86_400)
            .unwrap_or(self.defaults.run_retention_secs)
    }

    pub fn prune_interval_secs(&self) -> u64 {
        self.u64_or(
            "retention.prune_interval_secs",
            self.defaults.prune_interval_secs,
        )
    }

    /// Scheduler bounded-sleep cap in seconds (`0` = unbounded; sleep to the next fire).
    pub fn scheduler_backstop_secs(&self) -> u64 {
        self.u64_or(
            "scheduler.backstop_secs",
            self.defaults.scheduler_backstop_secs,
        )
    }

    /// Worker idle-poll cap in seconds (`0` = unbounded; rely on the notification).
    pub fn worker_claim_backstop_secs(&self) -> u64 {
        self.u64_or(
            "worker.claim_backstop_secs",
            self.defaults.worker_claim_backstop_secs,
        )
    }

    /// Per-run captured-output cap in bytes (`0` = no cap).
    pub fn max_log_bytes(&self) -> u64 {
        self.u64_or("worker.max_log_bytes", self.defaults.max_log_bytes)
    }
}

/// An encrypted secret as stored: ciphertext + wrapped DEK + the KEK version that
/// wrapped it. The store treats all of these as opaque bytes (no crypto knowledge).
#[derive(Debug, Clone)]
pub struct StoredSecret {
    pub id: Uuid,
    pub name: String,
    pub value_ct: Vec<u8>,
    pub value_nonce: Vec<u8>,
    pub aead_algo: String,
    pub dek_wrapped: Vec<u8>,
    pub kek_version: u32,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

/// Secret metadata without any ciphertext (listing never exposes secret bytes).
#[derive(Debug, Clone)]
pub struct SecretMeta {
    pub id: Uuid,
    pub name: String,
    pub kek_version: u32,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

/// A KEK keyring version and its lifecycle state (e.g. pending/active/retired).
#[derive(Debug, Clone)]
pub struct StoredKekVersion {
    pub version: u32,
    pub state: String,
    pub created_at: DateTime<Utc>,
    pub retired_at: Option<DateTime<Utc>>,
}

/// A KEK version sealed to one node's public key, with the node's ack once loaded.
#[derive(Debug, Clone)]
pub struct StoredKekShare {
    pub version: u32,
    pub node_id: Uuid,
    pub wrapped_kek: Vec<u8>,
    pub acked_at: Option<DateTime<Utc>>,
}

/// A node's registered public key (one per node key version) and approval status.
#[derive(Debug, Clone)]
pub struct StoredNodeKey {
    pub node_id: Uuid,
    pub key_version: u32,
    pub public_key: Vec<u8>,
    pub status: String,
    pub created_at: DateTime<Utc>,
    pub approved_at: Option<DateTime<Utc>>,
}

/// Persistence for the secrets subsystem. Stores only ciphertext, sealed key blobs,
/// and public keys plus metadata, never plaintext values or unwrapped keys. The crypto
/// envelope (DEK/KEK semantics) lives in `arbiter-secrets` on top of this.
#[async_trait]
pub trait SecretStore {
    /// Create or replace a secret by (tenant, name); returns its id.
    #[allow(clippy::too_many_arguments)]
    async fn upsert_secret(
        &self,
        tenant_id: Uuid,
        name: &str,
        value_ct: &[u8],
        value_nonce: &[u8],
        aead_algo: &str,
        dek_wrapped: &[u8],
        kek_version: u32,
    ) -> Result<Uuid>;

    /// Look up a secret by name within `tenant` (tenant isolation, SECRETS.md I7).
    async fn get_secret_by_name(
        &self,
        tenant: Uuid,
        name: &str,
    ) -> Result<Option<StoredSecret>>;
    /// `scope` = `None` lists/gets across all tenants (system caller), `Some(t)` restricts.
    async fn get_secret(&self, id: Uuid, scope: Option<Uuid>) -> Result<Option<StoredSecret>>;
    async fn list_secret_names(&self, scope: Option<Uuid>) -> Result<Vec<SecretMeta>>;
    async fn delete_secret(&self, id: Uuid) -> Result<()>;

    async fn insert_kek_version(&self, version: u32, state: &str) -> Result<()>;
    async fn list_kek_versions(&self) -> Result<Vec<StoredKekVersion>>;

    /// Set a KEK version's lifecycle state (e.g. `active` -> `retired`). Stamps
    /// `retired_at` when the state is `retired`.
    async fn set_kek_version_state(&self, version: u32, state: &str) -> Result<()>;

    /// Re-wrap a secret's DEK under a different KEK version during rotation: the value
    /// ciphertext is unchanged, only the wrapped DEK and its `kek_version`.
    async fn rewrap_secret(
        &self,
        id: Uuid,
        dek_wrapped: &[u8],
        kek_version: u32,
    ) -> Result<()>;

    async fn put_kek_share(&self, version: u32, node_id: Uuid, wrapped_kek: &[u8]) -> Result<()>;
    async fn get_kek_share(&self, version: u32, node_id: Uuid) -> Result<Option<StoredKekShare>>;

    /// Mark a node's share of a KEK version as loaded (stamps `acked_at` if not already
    /// set). The rotation ack barrier waits until every approved node has acked the new
    /// version before retiring the old one.
    async fn ack_kek_share(&self, version: u32, node_id: Uuid) -> Result<()>;

    /// Delete every node's share of a KEK version (called when a version is retired, so no
    /// node keeps a usable copy of a dead key, SECRETS.md I6).
    async fn delete_kek_shares(&self, version: u32) -> Result<()>;

    async fn upsert_node_key(
        &self,
        node_id: Uuid,
        key_version: u32,
        public_key: &[u8],
        status: &str,
    ) -> Result<()>;
    async fn list_node_keys(&self) -> Result<Vec<StoredNodeKey>>;

    /// Set the approval status of all of a node's keys (admin gate for who may receive the
    /// KEK). `approved` stamps `approved_at`; any other status clears it.
    async fn set_node_key_status(&self, node_id: Uuid, status: &str) -> Result<()>;
}

/// Resolves a secret reference to its plaintext at execution time. Implemented by the
/// secrets layer; the worker depends only on this trait, not the crypto stack.
#[async_trait]
pub trait SecretResolver: Send + Sync {
    /// Resolve a secret by name within the job's tenant. Refuses a secret from another
    /// tenant (fail closed), enforcing tenant isolation (SECRETS.md I7).
    async fn resolve_secret(&self, tenant: Uuid, name: &str) -> Result<String>;
}

/// Where a KEK rotation is in its lifecycle. A rotation publishes a new KEK version, waits
/// for every approved node to ack it (so no node is locked out mid-cutover), re-wraps every
/// secret under it, then retires the old versions.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RotationPhase {
    /// No rotation in flight.
    Idle,
    /// The new version is published and sealed; waiting for approved nodes to ack it.
    Distributing,
    /// All nodes acked; re-wrapping secrets onto the new version.
    Rewrapping,
    /// The rotation just completed (new version active, old ones retired).
    Done,
}

/// A snapshot of rotation progress, for the rotate response and the progress UI.
#[derive(Debug, Clone)]
pub struct RotationStatus {
    pub phase: RotationPhase,
    /// The current active KEK version (what secrets are wrapped under now). Distinct from a
    /// node's identity key version. `None` only before the first KEK exists.
    pub active_version: Option<u32>,
    /// The version being rotated to (the new KEK), if a rotation is in flight or just done.
    pub target_version: Option<u32>,
    pub nodes_acked: u32,
    pub nodes_total: u32,
    pub secrets_rewrapped: u32,
    pub secrets_total: u32,
}

/// Derive the current rotation status purely from stored state, no KEK required, so any
/// node (even a keyless one) can report progress. Phase is read from the KEK version
/// lifecycle: a `pending` version means the new key is still being distributed/acked; a
/// `retiring` version (with no pending) means re-wrapping is underway; otherwise no rotation
/// is in flight. `nodes_acked` counts approved nodes whose share of the target version is
/// acked; `secrets_rewrapped` counts secrets already on the target.
pub async fn rotation_status(
    store: &(dyn SecretStore + Send + Sync),
) -> Result<RotationStatus> {
    let versions = store.list_kek_versions().await?;
    let pending = versions.iter().find(|v| v.state == "pending");
    let retiring = versions.iter().any(|v| v.state == "retiring");
    let active = versions.iter().find(|v| v.state == "active").map(|v| v.version);

    let (phase, target) = if let Some(p) = pending {
        (RotationPhase::Distributing, Some(p.version))
    } else if retiring {
        (RotationPhase::Rewrapping, active)
    } else {
        (RotationPhase::Idle, None)
    };

    let secrets = store.list_secret_names(None).await?;
    let secrets_total = secrets.len() as u32;

    let (nodes_acked, nodes_total, secrets_rewrapped) = match target {
        Some(t) => {
            // Latest approved key per node.
            let mut approved: std::collections::HashMap<Uuid, u32> =
                std::collections::HashMap::new();
            for nk in store.list_node_keys().await? {
                if nk.status == "approved" {
                    let e = approved.entry(nk.node_id).or_insert(nk.key_version);
                    if nk.key_version > *e {
                        *e = nk.key_version;
                    }
                }
            }
            let nodes_total = approved.len() as u32;
            let mut nodes_acked = 0u32;
            for node_id in approved.keys() {
                if let Some(share) = store.get_kek_share(t, *node_id).await?
                    && share.acked_at.is_some()
                {
                    nodes_acked += 1;
                }
            }
            let rewrapped = secrets.iter().filter(|m| m.kek_version == t).count() as u32;
            (nodes_acked, nodes_total, rewrapped)
        }
        None => (0, 0, 0),
    };

    Ok(RotationStatus {
        phase,
        active_version: active,
        target_version: target,
        nodes_acked,
        nodes_total,
        secrets_rewrapped,
        secrets_total,
    })
}

/// Encrypt-and-store surface for managing secrets (the write side). Implemented by the
/// secrets layer; the API depends only on this trait, not the crypto stack. Requires a
/// KEK, so it is available only on a node that holds one (see SECRETS.md). Reads (listing
/// metadata, deletion) go through [`SecretStore`] and need no key.
#[async_trait]
pub trait SecretAdmin: Send + Sync {
    /// Create or replace a secret by (tenant, name); returns its id. The value is
    /// encrypted before it touches storage.
    async fn set_secret(&self, tenant: Uuid, name: &str, value: &[u8]) -> Result<Uuid>;

    /// Start a KEK rotation and drive it as far as it can go now. Completes synchronously
    /// on a single healthy node; on a cluster it may return `Distributing` while waiting for
    /// other nodes to ack the new version (a background driver finishes it). Locks out any
    /// node revoked beforehand.
    async fn rotate_kek(&self) -> Result<RotationStatus>;

    /// Advance an in-flight rotation as far as it can go now, reporting progress. Idempotent
    /// and safe to call repeatedly (e.g. from a periodic driver). `Idle` if none is running.
    async fn drive_rotation(&self) -> Result<RotationStatus>;
}

#[async_trait]
pub trait JobStore {
    async fn list_enabled_cron_jobs(&self) -> Result<Vec<JobSpec>>;

    async fn insert_job_run_if_missing(
        &self,
        job_id: Uuid,
        scheduled_for: DateTime<Utc>,
    ) -> Result<bool>; // true if inserted, false if existed

    /// The tenant a job belongs to (for resolving its secrets in scope). `None` if the
    /// job does not exist.
    async fn job_tenant(&self, job_id: Uuid) -> Result<Option<Uuid>>;

    /// Resolve when a job's scheduling-relevant state may have changed (create / update /
    /// enable / disable / delete), so the scheduler can replan instead of waiting out its
    /// sleep. Same notify-or-backstop contract as [`SettingsStore::await_settings_change`]:
    /// best-effort, may miss events, paired with the scheduler's bounded sleep. Default
    /// never fires.
    async fn await_jobs_change(&self) {
        std::future::pending::<()>().await
    }
}

#[async_trait]
pub trait RunStore {
    /// Hand up to `limit` queued runs to `worker_id`, oldest first, and return them with
    /// the configuration snapshot they execute from.
    ///
    /// A run that is due becomes running. A run that is not due yet but within its job's
    /// `prearm_secs` becomes armed: it belongs to the worker, which prepares it and calls
    /// [`Self::start_armed_run`] when its time comes. Runs further ahead are left alone.
    ///
    /// A job never has more runs armed or running than its `max_concurrency`. A run over
    /// that limit stays queued and is not counted against `limit`, so a job with a
    /// backlog does not keep other jobs' runs from being claimed. The limit holds across
    /// workers that claim at the same moment. A run counts from its claim until it is
    /// finalized, put off for a retry, given back, or taken back from a worker that
    /// stopped reporting.
    async fn claim_job_runs(&self, worker_id: Uuid, limit: u32) -> Result<Vec<JobRun>>;

    /// Move a run armed by `worker_id` to running, and say whether that happened. The
    /// worker starts the run only on `true`. `false` means the run is no longer the
    /// worker's to start: it was cancelled, deleted with its job, or taken back, or its
    /// job has been disabled since. In the last case the run is still armed, and the
    /// worker gives it back with [`Self::unarm_run`].
    async fn start_armed_run(&self, run_id: Uuid, worker_id: Uuid) -> Result<bool>;

    /// Put a run armed by `worker_id` back in the queue, and say whether that happened.
    /// For a worker that will not be starting it, such as one that is stopping: another
    /// worker can then take the run in time. Output captured while it was armed is
    /// dropped, as for a run taken back from a dead worker.
    async fn unarm_run(&self, run_id: Uuid, worker_id: Uuid) -> Result<bool>;

    /// Finalize a run to a terminal state (succeeded/failed/cancelled), recording the
    /// attempt's outcome (streams, typed result/error, status, exit code).
    async fn finalize_run(
        &self,
        run_id: Uuid,
        new_state: JobRunState,
        outcome: RunOutcome,
    ) -> Result<()>;

    /// Requeue a retryable run for another attempt: record the failed attempt's
    /// outcome, then set state back to queued with the given attempt number and
    /// future `scheduled_for`, clearing the worker/started_at.
    async fn reschedule_for_retry(
        &self,
        run_id: Uuid,
        attempt: u32,
        scheduled_for: DateTime<Utc>,
        outcome: RunOutcome,
    ) -> Result<()>;

    /// Delete terminal runs (succeeded/failed/cancelled) scheduled before
    /// `older_than`. Active runs (queued/running) are never pruned regardless of
    /// age. Returns the number of runs deleted.
    async fn prune_runs(&self, older_than: DateTime<Utc>) -> Result<u64>;

    /// Resolve when claimable runs may have appeared (materialized by the scheduler, an
    /// ad-hoc run, or a retry requeue), so a worker can claim promptly instead of waiting
    /// out its poll. Same notify-or-backstop contract as the other `await_*` hooks:
    /// best-effort, paired with the worker's poll. Default never fires.
    async fn await_runs_change(&self) {
        std::future::pending::<()>().await
    }

    /// The earliest moment a queued run of an enabled, non-deleted job becomes claimable:
    /// its `scheduled_for` less its job's `prearm_secs`. `None` if there are none. Lets a
    /// worker sleep until then rather than polling, with the notification covering
    /// anything that appears sooner.
    async fn next_claimable_at(&self) -> Result<Option<DateTime<Utc>>>;
}

#[async_trait]
pub trait WorkerStore {
    async fn heartbeat(&self, worker: &WorkerRecord) -> Result<()>;

    async fn lookup_by_id(&self, id: Uuid) -> Result<Option<(String, u32)>>;

    async fn incr_restart_count(&self, id: Uuid, version: &str) -> Result<u32>;

    async fn insert_worker(
        &self,
        id: Uuid,
        display_name: &str,
        hostname: &str,
        version: &str,
        restart_count: u32,
    ) -> Result<()>;

    /// Put the running and armed runs of every worker not seen for `dead_after_secs` back
    /// in the queue, and return how many. A requeued run keeps its attempt number and loses the
    /// output captured so far for that attempt: it starts again from nothing, and output
    /// chunks are keyed by run, attempt and sequence, so chunks left behind would shadow
    /// the new ones.
    async fn reclaim_dead_workers_jobs(&self, dead_after_secs: u32) -> Result<u64>;

    /// Put the running and armed runs of one worker back in the queue, and return how many. For a
    /// worker that is stopping and could not let its runs finish: handing them back at
    /// once lets another worker start them without waiting for the stopped worker to be
    /// declared dead. Same effect on each run as [`Self::reclaim_dead_workers_jobs`].
    async fn release_worker_runs(&self, worker_id: Uuid) -> Result<u64>;

    /// Resolve when the worker set changes (a worker registers or a dead worker is reclaimed),
    /// so a live workers view updates promptly. Best-effort, same notify-or-backstop contract
    /// as the other `await_*` hooks (default never fires). Presence offline aging is time
    /// based, so a live view pairs this with a short poll backstop.
    async fn await_workers_change(&self) {
        std::future::pending::<()>().await
    }

    async fn am_i_leader(&self) -> Result<bool>;
}

#[async_trait]
pub trait ApiStore {
    async fn health_check(&self) -> Result<()>;

    /// `scope` = `None` for a system caller (any tenant), `Some(t)` restricts to tenant t
    /// (returns NotFound if the job is in another tenant).
    async fn get_job(&self, job_id: Uuid, scope: Option<Uuid>) -> Result<JobSpec>;

    #[allow(clippy::too_many_arguments)]
    async fn create_job(
        &self,
        tenant_id: Uuid,
        name: &str,
        schedule_cron: Option<String>,
        runner_cfg: RunnerConfig,
        max_concurrency: u32,
        misfire_policy: MisfirePolicy,
        retry: RetryConfig,
    ) -> Result<JobSpec>;

    async fn list_jobs(&self, scope: Option<Uuid>) -> Result<Vec<JobSpec>>;

    async fn list_recent_runs(
        &self,
        limit: Option<u32>,
        before: Option<DateTime<Utc>>,
        after: Option<DateTime<Utc>>,
        by_job_id: Option<Uuid>,
        by_worker_id: Option<Uuid>,
        scope: Option<Uuid>,
    ) -> Result<Vec<JobRun>>;

    /// Lists the runs a filter covers, newest `scheduled_for` first, at most `limit`.
    /// `list_recent_runs` is this without a state filter.
    async fn list_runs(&self, filter: &RunFilter, limit: Option<u32>) -> Result<Vec<JobRun>>;

    /// Counts the runs a filter covers, per state. The filter's own `state` is ignored, so
    /// one call gives the figure for every state of the same set of runs.
    async fn count_runs(&self, filter: &RunFilter) -> Result<RunCounts>;

    /// Fetch a single run by id. `scope` = `None` reads across all tenants (system caller),
    /// `Some(t)` restricts to runs of jobs in tenant `t`. `None` result if absent or out of
    /// scope.
    async fn get_run(&self, run_id: Uuid, scope: Option<Uuid>) -> Result<Option<JobRun>>;

    async fn set_job_enabled(&self, job_id: Uuid, enabled: bool) -> Result<()>;

    async fn enable_job(&self, job_id: Uuid) -> Result<()>;

    async fn disable_job(&self, job_id: Uuid) -> Result<()>;

    #[allow(clippy::too_many_arguments)]
    async fn update_job(
        &self,
        job_id: Uuid,
        name: Option<String>,
        schedule_cron: Option<Option<String>>,
        runner_cfg: Option<RunnerConfig>,
        max_concurrency: Option<u32>,
        misfire_policy: Option<MisfirePolicy>,
        retry: Option<RetryConfig>,
    ) -> Result<JobSpec>;

    async fn delete_job(&self, job_id: Uuid) -> Result<()>;

    /// Set how far ahead of their time the job's runs may be claimed (see
    /// `JobSpec::prearm_secs`). Applies to runs claimed from now on.
    async fn set_job_prearm(&self, job_id: Uuid, prearm_secs: u32) -> Result<()>;

    async fn create_adhoc_run(&self, job_id: Uuid) -> Result<JobRun>;

    async fn cancel_run(&self, run_id: Uuid) -> Result<()>;

    /// Replace a job's environment variables (injected into subprocess runners).
    /// Replace-all semantics: the supplied map becomes the job's complete env.
    ///
    /// Values are plaintext today. Once secrets land, a value may instead be a
    /// secret reference (convention: a `secret:<id>` prefix) resolved by the worker
    /// at execution time via the SecretStore -- the snapshot stores the reference,
    /// never the plaintext. See FOLLOWUPS §13.
    async fn set_job_env(&self, job_id: Uuid, env: HashMap<String, String>) -> Result<()>;

    async fn get_job_env(&self, job_id: Uuid) -> Result<HashMap<String, String>>;

    async fn list_workers(&self) -> Result<Vec<WorkerRecord>>;

    async fn get_user_by_username(&self, username: &str) -> Result<User>;
    async fn get_user_by_id(&self, user_id: Uuid) -> Result<User>;
    async fn create_user(
        &self,
        username: &str,
        password_hash: &str,
        role: UserRole,
        tenant_id: Option<Uuid>,
    ) -> Result<User>;
    async fn list_users(&self) -> Result<Vec<User>>;
    async fn delete_user(&self, user_id: Uuid) -> Result<()>;
    async fn update_password(&self, user_id: Uuid, password_hash: &str) -> Result<()>;
    async fn update_user(
        &self,
        user_id: Uuid,
        username: Option<&str>,
        password_hash: Option<&str>,
        role: Option<UserRole>,
    ) -> Result<User>;
    async fn count_users(&self) -> Result<u32>;
}

#[cfg(test)]
mod tests {
    use super::*;

    struct FakeSettings(std::sync::Mutex<HashMap<String, String>>);

    #[async_trait]
    impl SettingsStore for FakeSettings {
        async fn get_setting(&self, key: &str) -> Result<Option<String>> {
            Ok(self.0.lock().expect("lock").get(key).cloned())
        }
        async fn set_setting(&self, key: &str, value: &str) -> Result<()> {
            self.0
                .lock()
                .expect("lock")
                .insert(key.to_string(), value.to_string());
            Ok(())
        }
        async fn list_settings(&self) -> Result<Vec<Setting>> {
            Ok(self
                .0
                .lock()
                .expect("lock")
                .iter()
                .map(|(k, v)| Setting {
                    key: k.clone(),
                    value: v.clone(),
                })
                .collect())
        }
    }

    #[tokio::test]
    async fn runtime_settings_reads_live_values_and_falls_back_to_defaults() {
        let store = std::sync::Arc::new(FakeSettings(std::sync::Mutex::new(HashMap::new())));
        let defaults = RuntimeDefaults {
            misfire_catchup_secs: 7,
            run_retention_secs: 30 * 86_400,
            prune_interval_secs: 3600,
            scheduler_backstop_secs: 180,
            worker_claim_backstop_secs: 300,
            max_log_bytes: 0,
        };
        let settings = RuntimeSettings::new(store.clone(), defaults);

        // Before any refresh / with nothing stored, accessors return the defaults.
        settings.refresh().await.expect("refresh");
        assert_eq!(settings.misfire_catchup_secs(), 7);
        assert_eq!(settings.run_retention_secs(), 30 * 86_400);
        assert_eq!(settings.prune_interval_secs(), 3600);

        // A stored override is reflected after a refresh; retention is stored in days.
        store
            .set_setting("scheduler.misfire_catchup_secs", "120")
            .await
            .unwrap();
        store
            .set_setting("retention.run_retention_days", "2")
            .await
            .unwrap();
        settings.refresh().await.expect("refresh");
        assert_eq!(settings.misfire_catchup_secs(), 120);
        assert_eq!(settings.run_retention_secs(), 2 * 86_400);
        // Unset key still falls back.
        assert_eq!(settings.prune_interval_secs(), 3600);

        // A garbage value falls back to the default rather than panicking.
        store
            .set_setting("scheduler.misfire_catchup_secs", "not-a-number")
            .await
            .unwrap();
        settings.refresh().await.expect("refresh");
        assert_eq!(settings.misfire_catchup_secs(), 7);
    }

    #[test]
    fn jittered_backstop_stays_within_ceiling() {
        // 0 = unbounded, untouched.
        assert_eq!(jittered_backstop_secs(0, 15), 0);
        // pct that rounds to no subtraction leaves it unchanged.
        assert_eq!(jittered_backstop_secs(5, 0), 5);
        // Otherwise it stays in [base - base*pct/100, base].
        for _ in 0..200 {
            let v = jittered_backstop_secs(300, 15);
            assert!((255..=300).contains(&v), "jittered backstop {v} out of [255,300]");
        }
    }

    #[test]
    fn exponential_backoff_grows_and_caps() {
        let s = BackoffStrategy::Exponential;
        assert_eq!(retry_backoff_secs(s, 30, 3600, 1), 30);
        assert_eq!(retry_backoff_secs(s, 30, 3600, 2), 60);
        assert_eq!(retry_backoff_secs(s, 30, 3600, 3), 120);
        assert_eq!(retry_backoff_secs(s, 30, 3600, 4), 240);
        // caps at cap_secs
        assert_eq!(retry_backoff_secs(s, 30, 100, 4), 100);
        // huge attempt does not overflow
        assert_eq!(retry_backoff_secs(s, 30, 3600, 1000), 3600);
    }

    #[test]
    fn fibonacci_backoff_follows_sequence() {
        let s = BackoffStrategy::Fibonacci;
        // base * fib(n): fib = 1,1,2,3,5,8,...
        assert_eq!(retry_backoff_secs(s, 10, 100000, 1), 10);
        assert_eq!(retry_backoff_secs(s, 10, 100000, 2), 10);
        assert_eq!(retry_backoff_secs(s, 10, 100000, 3), 20);
        assert_eq!(retry_backoff_secs(s, 10, 100000, 4), 30);
        assert_eq!(retry_backoff_secs(s, 10, 100000, 5), 50);
        assert_eq!(retry_backoff_secs(s, 10, 100000, 6), 80);
    }

    #[test]
    fn fixed_backoff_is_constant() {
        let s = BackoffStrategy::Fixed;
        assert_eq!(retry_backoff_secs(s, 45, 3600, 1), 45);
        assert_eq!(retry_backoff_secs(s, 45, 3600, 9), 45);
    }

    #[test]
    fn jitter_stays_within_capped_backoff() {
        // full jitter: delay in [0, raw]; never exceeds the capped backoff.
        for attempt in 1..=6 {
            for _ in 0..100 {
                let d = next_retry_delay(BackoffStrategy::Exponential, 30, 600, attempt);
                let raw = retry_backoff_secs(BackoffStrategy::Exponential, 30, 600, attempt) as i64;
                let secs = d.num_seconds();
                assert!(secs >= 0 && secs <= raw, "delay {secs} out of [0,{raw}]");
            }
        }
    }
}
