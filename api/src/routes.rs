use crate::auth::jwt::{AuthClaims, SystemAdminRequired, WriterRequired};
use crate::extractors::ValidatedJson;
use crate::extractors::ValidatedPath;
use crate::extractors::ValidatedQuery;
use crate::queries::*;
use crate::requests::*;
use crate::responses::ApiResponse;
use crate::responses::CronPreview;
use crate::responses::HealthCheckResponse;
use crate::responses::RunLogPage;
use crate::state::AppState;
use axum::extract::State;
use axum::http::StatusCode;
use axum::response::IntoResponse;
use chrono::Duration;
use chrono::Timelike;
use chrono::Utc;
use arbiter_core::ArbiterError;
use arbiter_core::JobRunState;
use arbiter_core::MisfirePolicy;
use arbiter_core::RunCounts;
use arbiter_core::RunFilter;
use arbiter_core::Setting;
use arbiter_core::WorkerRecord;
use arbiter_core::{JobRun, JobSpec};
use std::collections::HashMap;
use std::str::FromStr;
use uuid::Uuid;

// TODO: Dashboard endpoint? Perhaps reenforce a sane-ish limit for listing runs too

/// Returns an error response if the job is outside the caller's tenant scope (or missing),
/// so a tenant caller cannot read or mutate another tenant's job. `None` for a system caller.
async fn job_scope_error(
    state: &AppState,
    job_id: Uuid,
    scope: Option<Uuid>,
) -> Option<(StatusCode, &'static str, String)> {
    match state.store.get_job(job_id, scope).await {
        Ok(_) => None,
        Err(ArbiterError::NotFound(_)) => {
            Some((StatusCode::NOT_FOUND, "not_found", format!("job {job_id} not found")))
        }
        Err(e) => Some((StatusCode::INTERNAL_SERVER_ERROR, "db_error", e.to_string())),
    }
}

/// The limit counts runs in progress, and runs are claimed only while the count is below
/// it, so a job limited to zero would never run. Refused instead of stored.
fn concurrency_below_one<T: serde::Serialize>() -> ApiResponse<T> {
    ApiResponse::error(
        StatusCode::BAD_REQUEST,
        "invalid_concurrency",
        "Max concurrency must be at least 1",
    )
}

/// A lead longer than the scheduler creates runs ahead would never be reached. Refused
/// instead of stored and silently cut short.
fn prearm_too_long<T: serde::Serialize>() -> ApiResponse<T> {
    ApiResponse::error(
        StatusCode::BAD_REQUEST,
        "invalid_prearm",
        format!(
            "A run can be prepared at most {} seconds ahead",
            arbiter_core::MAX_PREARM_SECS
        ),
    )
}

#[utoipa::path(
    post,
    path = "/jobs",
    request_body = CreateJobRequest,
    responses(
        (status = 201, body = ApiResponse<JobSpec>),
        (status = 400, description = "Invalid cron expression"),
        (status = 500, description = "Database error")
    )
)]
#[axum::debug_handler]
pub async fn create_job(
    State(state): State<AppState>,
    WriterRequired(claims): WriterRequired,
    ValidatedJson(req): ValidatedJson<CreateJobRequest>,
) -> Result<ApiResponse<JobSpec>, StatusCode> {
    // validate cron
    if let Err(e) = croner::Cron::from_str(req.schedule_cron.as_deref().unwrap_or("* * * * *")) {
        return Ok(ApiResponse::error(
            StatusCode::BAD_REQUEST,
            "invalid_cron",
            format!("{}", e),
        ));
    }
    if req.max_concurrency == Some(0) {
        return Ok(concurrency_below_one());
    }
    if req.prearm_secs.is_some_and(|secs| secs > arbiter_core::MAX_PREARM_SECS) {
        return Ok(prearm_too_long());
    }

    let mut job = match state
        .store
        .create_job(
            claims.create_tenant(),
            &req.name,
            req.schedule_cron.clone(),
            req.runner_config.clone(),
            req.max_concurrency.unwrap_or(1),
            req.misfire_policy.unwrap_or(MisfirePolicy::RunImmediately),
            req.retry.unwrap_or_default(),
        )
        .await
    {
        Ok(job) => job,
        Err(e) => {
            return Ok(ApiResponse::error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "db_error",
                e.to_string(),
            ));
        }
    };

    if let Some(env) = req.env
        && let Err(e) = state.store.set_job_env(job.id, env).await
    {
        return Ok(ApiResponse::error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "db_error",
            e.to_string(),
        ));
    }

    // A job is created disabled, so nothing can be claimed for it between the two steps.
    if let Some(secs) = req.prearm_secs.filter(|secs| *secs > 0) {
        if let Err(e) = state.store.set_job_prearm(job.id, secs).await {
            return Ok(ApiResponse::error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "db_error",
                e.to_string(),
            ));
        }
        job.prearm_secs = secs;
    }

    Ok(ApiResponse::ok(job, StatusCode::CREATED))
}

#[utoipa::path(
    get,
    path = "/jobs",
    responses(
        (status = 200, body = ApiResponse<Vec<JobSpec>>)
    )
)]
#[axum::debug_handler]
pub async fn list_jobs(
    State(state): State<AppState>,
    AuthClaims(claims): AuthClaims,
) -> Result<ApiResponse<Vec<JobSpec>>, StatusCode> {
    match state.store.list_jobs(claims.scope()).await {
        Ok(jobs) => Ok(ApiResponse::ok(jobs, StatusCode::OK)),
        Err(e) => Ok(ApiResponse::error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "db_error",
            e.to_string(),
        )),
    }
}

// TODO: Explore way to subscribe to changes with SSE/Websockets for more efficiency(low prio though, only used by admin UI).
// TODO: Perhaps notify from db on changes, or poll on backend for less overall traffic
#[utoipa::path(
    get,
    path = "/runs",
    params(
        ("before" = Option<DateTime<Utc>>, Query, description = "Fetch runs before this timestamp"),
        ("after" = Option<DateTime<Utc>>, Query, description = "Fetch runs after this timestamp"),
        ("byJobId" = Option<Uuid>, Query, description = "Fetch runs related to this job"),
        ("byWorkerId" = Option<Uuid>, Query, description = "Fetch runs that run on this worker"),
        ("state" = Option<arbiter_core::JobRunState>, Query, description = "Fetch runs in this state"),
        ("limit" = Option<u32>, Query, description = "Most runs to return"),
    ),
    responses(
        (status = 200, body = ApiResponse<Vec<JobRun>>)
    )
)]
#[axum::debug_handler]
pub async fn list_runs(
    State(state): State<AppState>,
    AuthClaims(claims): AuthClaims,
    ValidatedQuery(params): ValidatedQuery<ListRunsQuery>,
) -> Result<ApiResponse<Vec<JobRun>>, StatusCode> {
    let filter = RunFilter {
        before: params.before,
        after: params.after,
        by_job_id: params.by_job_id,
        by_worker_id: params.by_worker_id,
        state: params.state,
        scope: claims.scope(),
    };
    match state.store.list_runs(&filter, params.limit).await {
        Ok(runs) => Ok(ApiResponse::ok(runs, StatusCode::OK)),
        Err(e) => Ok(ApiResponse::error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "db_error",
            e.to_string(),
        )),
    }
}

/// Number of runs in each state among the runs the filters cover, within the caller's
/// tenant scope. It lets a page show a figure beside each state filter, and exact totals,
/// without reading the runs themselves.
#[utoipa::path(
    get,
    path = "/runs/counts",
    params(RunCountsQuery),
    responses(
        (status = 200, body = ApiResponse<RunCounts>)
    )
)]
#[axum::debug_handler]
pub async fn count_runs(
    State(state): State<AppState>,
    AuthClaims(claims): AuthClaims,
    ValidatedQuery(params): ValidatedQuery<RunCountsQuery>,
) -> Result<ApiResponse<RunCounts>, StatusCode> {
    let filter = RunFilter {
        before: params.before,
        after: params.after,
        by_job_id: params.by_job_id,
        by_worker_id: params.by_worker_id,
        state: None,
        scope: claims.scope(),
    };
    match state.store.count_runs(&filter).await {
        Ok(counts) => Ok(ApiResponse::ok(counts, StatusCode::OK)),
        Err(e) => Ok(ApiResponse::error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "db_error",
            e.to_string(),
        )),
    }
}

#[utoipa::path(
    get,
    path = "/jobs/{id}",
    responses(
        (status = 200, body = ApiResponse<JobSpec>),
        (status = 404, description = "Job not found")
    )
)]
#[axum::debug_handler]
pub async fn get_job(
    State(state): State<AppState>,
    AuthClaims(claims): AuthClaims,
    ValidatedPath(job_id): ValidatedPath<Uuid>,
) -> Result<ApiResponse<JobSpec>, StatusCode> {
    match state.store.get_job(job_id, claims.scope()).await {
        Ok(job) => Ok(ApiResponse::ok(job, StatusCode::OK)),
        Err(ArbiterError::NotFound(_)) => Ok(ApiResponse::error(
            StatusCode::NOT_FOUND,
            "not_found",
            format!("job {} not found", job_id),
        )),
        Err(e) => Ok(ApiResponse::error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "db_error",
            e.to_string(),
        )),
    }
}

#[utoipa::path(
    get,
    path = "/jobs/{id}/env",
    responses(
        (status = 200, body = ApiResponse<HashMap<String, String>>)
    )
)]
#[axum::debug_handler]
pub async fn get_job_env(
    State(state): State<AppState>,
    AuthClaims(claims): AuthClaims,
    ValidatedPath(job_id): ValidatedPath<Uuid>,
) -> Result<ApiResponse<HashMap<String, String>>, StatusCode> {
    if let Some((sc, code, msg)) = job_scope_error(&state, job_id, claims.scope()).await {
        return Ok(ApiResponse::error(sc, code, msg));
    }
    match state.store.get_job_env(job_id).await {
        Ok(env) => Ok(ApiResponse::ok(env, StatusCode::OK)),
        Err(e) => Ok(ApiResponse::error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "db_error",
            e.to_string(),
        )),
    }
}

#[utoipa::path(
    put,
    path = "/jobs/{id}/env",
    request_body = SetJobEnvRequest,
    responses(
        (status = 200, description = "Environment variables replaced")
    )
)]
#[axum::debug_handler]
pub async fn set_job_env(
    State(state): State<AppState>,
    WriterRequired(claims): WriterRequired,
    ValidatedPath(job_id): ValidatedPath<Uuid>,
    ValidatedJson(req): ValidatedJson<SetJobEnvRequest>,
) -> Result<ApiResponse<()>, StatusCode> {
    if let Some((sc, code, msg)) = job_scope_error(&state, job_id, claims.scope()).await {
        return Ok(ApiResponse::error(sc, code, msg));
    }
    match state.store.set_job_env(job_id, req.env).await {
        Ok(()) => Ok(ApiResponse::ok((), StatusCode::OK)),
        Err(e) => Ok(ApiResponse::error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "db_error",
            e.to_string(),
        )),
    }
}

#[utoipa::path(
    patch,
    path = "/jobs/{id}",
    request_body = UpdateJobRequest,
    responses(
        (status = 200, body = ApiResponse<JobSpec>),
        (status = 404, description = "Job not found")
    )
)]
#[axum::debug_handler]
pub async fn update_job(
    State(state): State<AppState>,
    WriterRequired(claims): WriterRequired,
    ValidatedPath(job_id): ValidatedPath<Uuid>,
    ValidatedJson(req): ValidatedJson<UpdateJobRequest>,
) -> Result<ApiResponse<JobSpec>, StatusCode> {
    if let Some((sc, code, msg)) = job_scope_error(&state, job_id, claims.scope()).await {
        return Ok(ApiResponse::error(sc, code, msg));
    }

    // validate cron if present
    if let Some(Some(cron)) = &req.schedule_cron
        && let Err(e) = croner::Cron::from_str(cron)
    {
        return Ok(ApiResponse::error(
            StatusCode::BAD_REQUEST,
            "invalid_cron",
            format!("{}", e),
        ));
    }
    if req.max_concurrency == Some(0) {
        return Ok(concurrency_below_one());
    }
    if req.prearm_secs.is_some_and(|secs| secs > arbiter_core::MAX_PREARM_SECS) {
        return Ok(prearm_too_long());
    }

    if let Some(env) = req.env
        && let Err(e) = state.store.set_job_env(job_id, env).await
    {
        return Ok(ApiResponse::error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "db_error",
            e.to_string(),
        ));
    }

    // Before the update below, whose answer is the job as it then is.
    if let Some(secs) = req.prearm_secs
        && let Err(e) = state.store.set_job_prearm(job_id, secs).await
    {
        return Ok(ApiResponse::error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "db_error",
            e.to_string(),
        ));
    }

    match state
        .store
        .update_job(
            job_id,
            req.name,
            req.schedule_cron,
            req.runner_config,
            req.max_concurrency,
            req.misfire_policy,
            req.retry,
        )
        .await
    {
        Ok(updated) => Ok(ApiResponse::ok(updated, StatusCode::OK)),
        Err(e) => Ok(ApiResponse::error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "db_error",
            e.to_string(),
        )),
    }
}

#[utoipa::path(
    delete,
    path = "/jobs/{id}",
    responses(
        (status = 204, description = "Job deleted"),
        (status = 404, description = "Job not found")
    )
)]
#[axum::debug_handler]
pub async fn delete_job(
    State(state): State<AppState>,
    WriterRequired(claims): WriterRequired,
    ValidatedPath(job_id): ValidatedPath<Uuid>,
) -> Result<ApiResponse<()>, StatusCode> {
    if let Some((sc, code, msg)) = job_scope_error(&state, job_id, claims.scope()).await {
        return Ok(ApiResponse::error(sc, code, msg));
    }
    match state.store.delete_job(job_id).await {
        Ok(()) => Ok(ApiResponse::ok((), StatusCode::NO_CONTENT)),
        Err(e) => Ok(ApiResponse::error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "db_error",
            e.to_string(),
        )),
    }
}

#[utoipa::path(
    post,
    path = "/jobs/{id}/enable",
    responses(
        (status = 200, description = "Job enabled"),
        (status = 404, description = "Job not found")
    )
)]
#[axum::debug_handler]
pub async fn enable_job(
    State(state): State<AppState>,
    WriterRequired(claims): WriterRequired,
    ValidatedPath(job_id): ValidatedPath<Uuid>,
) -> Result<ApiResponse<()>, StatusCode> {
    if let Some((sc, code, msg)) = job_scope_error(&state, job_id, claims.scope()).await {
        return Ok(ApiResponse::error(sc, code, msg));
    }
    match state.store.enable_job(job_id).await {
        Ok(()) => Ok(ApiResponse::ok((), StatusCode::OK)),
        Err(e) => Ok(ApiResponse::error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "db_error",
            e.to_string(),
        )),
    }
}

#[utoipa::path(
    post,
    path = "/jobs/{id}/disable",
    responses(
        (status = 200, description = "Job disabled"),
        (status = 404, description = "Job not found")
    )
)]
#[axum::debug_handler]
pub async fn disable_job(
    State(state): State<AppState>,
    WriterRequired(claims): WriterRequired,
    ValidatedPath(job_id): ValidatedPath<Uuid>,
) -> Result<ApiResponse<()>, StatusCode> {
    if let Some((sc, code, msg)) = job_scope_error(&state, job_id, claims.scope()).await {
        return Ok(ApiResponse::error(sc, code, msg));
    }
    match state.store.disable_job(job_id).await {
        Ok(()) => Ok(ApiResponse::ok((), StatusCode::OK)),
        Err(e) => Ok(ApiResponse::error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "db_error",
            e.to_string(),
        )),
    }
}

// TODO: Make a different endpoint to reenact a run.
#[utoipa::path(
    post,
    path = "/jobs/{id}/run",
    responses(
        (status = 201, body = ApiResponse<JobRun>),
        (status = 404, description = "Job not found")
    )
)]
#[axum::debug_handler]
pub async fn run_job_now(
    State(state): State<AppState>,
    WriterRequired(claims): WriterRequired,
    ValidatedPath(job_id): ValidatedPath<Uuid>,
) -> Result<ApiResponse<JobRun>, StatusCode> {
    if let Some((sc, code, msg)) = job_scope_error(&state, job_id, claims.scope()).await {
        return Ok(ApiResponse::error(sc, code, msg));
    }
    // TODO: rework to rely on run, and not have arbitrary command as option, but the past or current
    match state.store.create_adhoc_run(job_id).await {
        Ok(run) => Ok(ApiResponse::ok(run, StatusCode::CREATED)),
        Err(e) => Ok(ApiResponse::error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "db_error",
            e.to_string(),
        )),
    }
}

// Pruning deletes run history of every tenant, so only the platform owner may ask for it.
#[utoipa::path(
    post,
    path = "/runs/prune",
    params(
        ("older_than_days" = Option<u32>, Query, description = "Delete terminal runs older than this many days (default 30)")
    ),
    responses(
        (status = 200, body = ApiResponse<u64>, description = "Number of runs pruned"),
        (status = 403, description = "System admin only")
    )
)]
#[axum::debug_handler]
pub async fn prune_runs(
    State(state): State<AppState>,
    SystemAdminRequired(_claims): SystemAdminRequired,
    ValidatedQuery(params): ValidatedQuery<PruneRunsQuery>,
) -> Result<ApiResponse<u64>, StatusCode> {
    let cutoff = Utc::now() - Duration::days(params.older_than_days.unwrap_or(30) as i64);
    match state.store.prune_runs(cutoff).await {
        Ok(n) => Ok(ApiResponse::ok(n, StatusCode::OK)),
        Err(e) => Ok(ApiResponse::error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "db_error",
            e.to_string(),
        )),
    }
}

#[utoipa::path(
    post,
    path = "/runs/{id}/cancel",
    responses(
        (status = 204, description = "Run cancelled"),
        (status = 403, description = "Needs the operator or admin role"),
        (status = 404, description = "Run not found"),
        (status = 409, description = "The run is no longer queued")
    )
)]
#[axum::debug_handler]
pub async fn cancel_run(
    State(state): State<AppState>,
    WriterRequired(claims): WriterRequired,
    ValidatedPath(run_id): ValidatedPath<Uuid>,
) -> Result<ApiResponse<()>, StatusCode> {
    // The store cancels by run id alone, so the scoped read is what keeps a caller from
    // cancelling a run of another tenant. A run outside the scope looks missing.
    let not_cancellable = || {
        ApiResponse::error(
            StatusCode::CONFLICT,
            "not_cancellable",
            "Only a queued run can be cancelled",
        )
    };
    match state.store.get_run(run_id, claims.scope()).await {
        Ok(Some(run)) if matches!(run.state, JobRunState::Queued) => {}
        Ok(Some(_)) => return Ok(not_cancellable()),
        Ok(None) => {
            return Ok(ApiResponse::error(StatusCode::NOT_FOUND, "not_found", "Run not found"));
        }
        Err(e) => {
            return Ok(ApiResponse::error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "db_error",
                e.to_string(),
            ));
        }
    }
    match state.store.cancel_run(run_id).await {
        Ok(()) => Ok(ApiResponse::ok((), StatusCode::NO_CONTENT)),
        // The run was queued a moment ago, so the store refusing means a worker claimed it
        // in between.
        Err(ArbiterError::ValidationError(_)) => Ok(not_cancellable()),
        Err(e) => Ok(ApiResponse::error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "db_error",
            e.to_string(),
        )),
    }
}

#[utoipa::path(
    get,
    path = "/settings",
    responses(
        (status = 200, body = ApiResponse<Vec<Setting>>),
        (status = 403, description = "System users only")
    )
)]
#[axum::debug_handler]
pub async fn list_settings(
    State(state): State<AppState>,
    AuthClaims(claims): AuthClaims,
) -> Result<ApiResponse<Vec<Setting>>, StatusCode> {
    // Runtime settings belong to the platform, not to a tenant. Any system user may read
    // them; a tenant user may not.
    if claims.scope().is_some() {
        return Ok(ApiResponse::error(
            StatusCode::FORBIDDEN,
            "forbidden",
            "Runtime settings are visible to system users only",
        ));
    }
    match state.store.list_settings().await {
        Ok(settings) => Ok(ApiResponse::ok(settings, StatusCode::OK)),
        Err(e) => Ok(ApiResponse::error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "db_error",
            e.to_string(),
        )),
    }
}

// TODO: validate/whitelist setting keys.
#[utoipa::path(
    put,
    path = "/settings/{key}",
    request_body = SetSettingRequest,
    responses(
        (status = 200, description = "Setting updated"),
        (status = 403, description = "System admin only")
    )
)]
#[axum::debug_handler]
pub async fn set_setting(
    State(state): State<AppState>,
    SystemAdminRequired(_claims): SystemAdminRequired,
    ValidatedPath(key): ValidatedPath<String>,
    ValidatedJson(req): ValidatedJson<SetSettingRequest>,
) -> Result<ApiResponse<()>, StatusCode> {
    match state.store.set_setting(&key, &req.value).await {
        Ok(()) => Ok(ApiResponse::ok((), StatusCode::OK)),
        Err(e) => Ok(ApiResponse::error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "db_error",
            e.to_string(),
        )),
    }
}

#[utoipa::path(
    get,
    path = "/health",
    responses(
        (status = 200, body = ApiResponse<HealthCheckResponse>),
    )
)]
#[axum::debug_handler]
pub async fn health_check(
    State(state): State<AppState>,
) -> Result<ApiResponse<HealthCheckResponse>, StatusCode> {
    // TODO: Should it return OK when storage is disconnected?
    let storage = match state.store.health_check().await {
        Ok(_) => "ok",
        Err(e) => {
            eprintln!("Health check failed: {}", e);
            "disconnected"
        }
    };

    let response = HealthCheckResponse {
        status: "ok".into(),
        storage_connected: storage.into(),
    };
    Ok(ApiResponse::ok(response, StatusCode::OK))
}

#[utoipa::path(
    get,
    path = "/workers",
    responses(
        (status = 200, body = ApiResponse<Vec<WorkerRecord>>)
    )
)]
#[axum::debug_handler]
pub async fn list_workers(
    State(state): State<AppState>,
) -> Result<ApiResponse<Vec<WorkerRecord>>, StatusCode> {
    match state.store.list_workers().await {
        Ok(workers) => {
            // TODO: give workers more consistent IDs
            // Filter out workers not seen for an hour
            let filtered_workers = workers
                .into_iter()
                .filter(|w| w.last_seen > (Utc::now() - Duration::minutes(20)))
                .collect::<Vec<_>>();
            Ok(ApiResponse::ok(filtered_workers, StatusCode::OK))
        }
        Err(e) => Ok(ApiResponse::error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "db_error",
            e.to_string(),
        )),
    }
}

#[utoipa::path(
    get,
    path = "/runs/{id}",
    responses(
        (status = 200, body = ApiResponse<JobRun>),
        (status = 404, description = "Run not found or out of scope")
    )
)]
#[axum::debug_handler]
pub async fn get_run(
    State(state): State<AppState>,
    AuthClaims(claims): AuthClaims,
    ValidatedPath(id): ValidatedPath<Uuid>,
) -> Result<ApiResponse<JobRun>, StatusCode> {
    match state.store.get_run(id, claims.scope()).await {
        Ok(Some(run)) => Ok(ApiResponse::ok(run, StatusCode::OK)),
        Ok(None) => Ok(ApiResponse::error(
            StatusCode::NOT_FOUND,
            "not_found",
            format!("run {id} not found"),
        )),
        Err(e) => Ok(ApiResponse::error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "db_error",
            e.to_string(),
        )),
    }
}

/// How often a run's stream looks for new output while the run is running.
const RUN_STREAM_LOG_INTERVAL: std::time::Duration = std::time::Duration::from_secs(1);
/// Longest a run's stream waits for a change notification before re-reading the run anyway.
const RUN_STREAM_BACKSTOP: std::time::Duration = std::time::Duration::from_secs(15);

/// Server-Sent Events stream of a single run's state and captured output as it executes,
/// pushing a fresh `JobRun` snapshot on each runs-change notification and closing once the
/// run reaches a terminal state. Authenticated by the session cookie; tenant-scoped.
pub async fn run_stream(
    State(state): State<AppState>,
    AuthClaims(claims): AuthClaims,
    ValidatedPath(id): ValidatedPath<Uuid>,
    ValidatedQuery(q): ValidatedQuery<RunLogQuery>,
) -> axum::response::sse::Sse<
    impl futures::Stream<Item = Result<axum::response::sse::Event, std::convert::Infallible>>,
> {
    use axum::response::sse::Event;
    let scope = claims.scope();
    let store = state.store.clone();
    // Multiplexed: `state` events carry the latest run metadata (a replacement snapshot),
    // `log` events carry new output chunks after a cursor (append-only deltas, never re-sent).
    // The optional `after` query lets a client that already page-loaded the tail resume the
    // live stream past what it has, so chunks are not re-sent. The stream closes once the run
    // is terminal and its remaining chunks have been drained.
    let initial_cursor = q.after;
    let stream = async_stream::stream! {
        let mut cursor: Option<i64> = initial_cursor;
        let mut last_attempt: Option<u32> = None;
        loop {
            let run = match store.get_run(id, scope).await {
                Ok(Some(r)) => r,
                _ => break, // missing or out of scope
            };
            // A retry resets the per-attempt seq space, so follow the new attempt from 0. On
            // the first iteration keep the client-provided `after` cursor (do not reset).
            if let Some(prev) = last_attempt {
                if prev != run.attempt {
                    cursor = None;
                }
            }
            last_attempt = Some(run.attempt);
            let attempt = run.attempt;
            let terminal = run.state.is_terminal();
            if let Ok(ev) = Event::default().event("state").json_data(&run) {
                yield Ok(ev);
            }
            // Drain new chunks in batches, emitting each batch as one `log` event.
            loop {
                let chunks = store
                    .read_run_log(id, attempt, cursor, 1000)
                    .await
                    .unwrap_or_default();
                if chunks.is_empty() {
                    break;
                }
                cursor = chunks.last().map(|c| c.seq);
                if let Ok(ev) = Event::default().event("log").json_data(&chunks) {
                    yield Ok(ev);
                }
            }
            if terminal {
                break;
            }
            // Appending output does not fire the runs notification (only claim and finalize
            // do), so while the run is running the stream checks for new chunks on a short
            // interval. Without that, a run shorter than the backstop would deliver all of
            // its output at the end. A queued run has no output yet, so it waits on the
            // notification with the slow backstop.
            let wait = if matches!(run.state, arbiter_core::JobRunState::Running) {
                RUN_STREAM_LOG_INTERVAL
            } else {
                RUN_STREAM_BACKSTOP
            };
            tokio::select! {
                _ = store.await_runs_change() => {}
                _ = tokio::time::sleep(wait) => {}
            }
        }
    };
    axum::response::sse::Sse::new(stream)
        .keep_alive(axum::response::sse::KeepAlive::default())
}

#[utoipa::path(
    get,
    path = "/runs/{id}/logs",
    responses((status = 200, body = ApiResponse<RunLogPage>), (status = 404, description = "Run not found")),
)]
#[axum::debug_handler]
pub async fn get_run_logs(
    State(state): State<AppState>,
    AuthClaims(claims): AuthClaims,
    ValidatedPath(id): ValidatedPath<Uuid>,
    ValidatedQuery(q): ValidatedQuery<RunLogQuery>,
) -> Result<ApiResponse<RunLogPage>, StatusCode> {
    // Scope-check the run first (the log tables are not tenant-keyed themselves).
    let run = match state.store.get_run(id, claims.scope()).await {
        Ok(Some(r)) => r,
        Ok(None) => {
            return Ok(ApiResponse::error(
                StatusCode::NOT_FOUND,
                "not_found",
                format!("run {id} not found"),
            ));
        }
        Err(e) => {
            return Ok(ApiResponse::error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "db_error",
                e.to_string(),
            ));
        }
    };
    let limit = q.limit.unwrap_or(1000).min(5000);
    let chunks = if let Some(after) = q.after {
        state.store.read_run_log(id, run.attempt, Some(after), limit).await
    } else {
        // Default and `before` both page the tail backward.
        state.store.read_run_log_tail(id, run.attempt, q.before, limit).await
    };
    let chunks = match chunks {
        Ok(c) => c,
        Err(e) => {
            return Ok(ApiResponse::error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "db_error",
                e.to_string(),
            ));
        }
    };
    let size = state
        .store
        .run_log_size(id, run.attempt)
        .await
        .unwrap_or(arbiter_core::LogSize { total_bytes: 0, chunk_count: 0, max_seq: None });
    Ok(ApiResponse::ok(RunLogPage { chunks, size }, StatusCode::OK))
}

/// Server-Sent Events stream that pings whenever runs change (the `arbiter_runs` notify
/// channel) so the dashboard refetches on change instead of polling on a fixed timer.
/// Authenticated by the session cookie the browser `EventSource` sends. The ping carries no
/// data, so it needs no tenant scope; the client's refetch is already scoped.
pub async fn runs_stream(
    State(state): State<AppState>,
    AuthClaims(_claims): AuthClaims,
) -> axum::response::sse::Sse<
    impl futures::Stream<Item = Result<axum::response::sse::Event, std::convert::Infallible>>,
> {
    let store = state.store.clone();
    crate::sse::change_stream(std::time::Duration::from_secs(20), move || {
        let store = store.clone();
        Box::pin(async move {
            store.await_runs_change().await;
        })
    })
}

/// Server-Sent Events stream that pings whenever jobs change (the `arbiter_jobs` notify
/// channel) so the jobs list refetches on change instead of polling.
pub async fn jobs_stream(
    State(state): State<AppState>,
    AuthClaims(_claims): AuthClaims,
) -> axum::response::sse::Sse<
    impl futures::Stream<Item = Result<axum::response::sse::Event, std::convert::Infallible>>,
> {
    let store = state.store.clone();
    crate::sse::change_stream(std::time::Duration::from_secs(20), move || {
        let store = store.clone();
        Box::pin(async move {
            store.await_jobs_change().await;
        })
    })
}

/// Server-Sent Events stream for the workers view. Worker presence (online/offline) is
/// derived from each worker's last-seen age, so this combines a notify on register/reclaim
/// (the `arbiter_workers` channel) with a short backstop tick that refreshes the aging.
pub async fn workers_stream(
    State(state): State<AppState>,
    AuthClaims(_claims): AuthClaims,
) -> axum::response::sse::Sse<
    impl futures::Stream<Item = Result<axum::response::sse::Event, std::convert::Infallible>>,
> {
    let store = state.store.clone();
    crate::sse::change_stream(std::time::Duration::from_secs(5), move || {
        let store = store.clone();
        Box::pin(async move {
            store.await_workers_change().await;
        })
    })
}

/// Describes a cron expression and lists its next fire times, so a form can show what a
/// schedule means, or why it is invalid, before it is saved. Uses the same parser as job
/// validation and the scheduler. Reads no stored data, so it needs no tenant scope.
#[utoipa::path(
    get,
    path = "/cron/preview",
    params(CronPreviewQuery),
    responses(
        (status = 200, body = ApiResponse<CronPreview>),
        (status = 400, description = "Invalid cron expression")
    )
)]
#[axum::debug_handler]
pub async fn cron_preview(
    ValidatedQuery(params): ValidatedQuery<CronPreviewQuery>,
) -> Result<ApiResponse<CronPreview>, StatusCode> {
    const DEFAULT_COUNT: u32 = 5;
    const MAX_COUNT: u32 = 20;

    let cron = match croner::Cron::from_str(params.expr.trim()) {
        Ok(cron) => cron,
        Err(e) => {
            return Ok(ApiResponse::error(
                StatusCode::BAD_REQUEST,
                "invalid_cron",
                format!("{}", e),
            ));
        }
    };

    let count = params.count.unwrap_or(DEFAULT_COUNT).min(MAX_COUNT) as usize;
    // Start from a whole second: the iterator carries the start's sub-second part into every
    // result, and the scheduler plans runs on whole seconds.
    let now = Utc::now();
    let start = now.with_nanosecond(0).unwrap_or(now);
    let next = cron.iter_after(start).take(count).collect();

    Ok(ApiResponse::ok(
        CronPreview {
            description: cron.describe(),
            next,
        },
        StatusCode::OK,
    ))
}

#[axum::debug_handler]
pub async fn api_not_found() -> impl IntoResponse {
    ApiResponse::<()>::error(StatusCode::NOT_FOUND, "not_found", "resource not found")
}
