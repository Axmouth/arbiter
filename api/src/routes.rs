use crate::extractors::ValidatedJson;
use crate::extractors::ValidatedPath;
use crate::extractors::ValidatedQuery;
use crate::queries::*;
use crate::requests::*;
use crate::responses::ApiResponse;
use crate::responses::CronPreview;
use crate::responses::HealthCheckResponse;
use crate::state::AppState;
use axum::extract::State;
use axum::http::StatusCode;
use axum::response::IntoResponse;
use chrono::Duration;
use chrono::Timelike;
use chrono::Utc;
use arbiter_core::ArbiterError;
use arbiter_core::MisfirePolicy;
use arbiter_core::RunCounts;
use arbiter_core::WorkerRecord;
use arbiter_core::{JobRun, JobSpec};
use std::str::FromStr;
use uuid::Uuid;

// TODO: Add tenant filter for jons, runs, etc.
// TODO: Tenant users also have a system tag, enforce the related filter on them
// TODO: Perhaps fetch user in the auth filter to keep things safe and reliable

// TODO: Dashboard endpoint? Perhaps reenforce a sane-ish limit for listing runs too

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

    match state
        .store
        .create_job(
            &req.name,
            req.schedule_cron.clone(),
            req.runner_config.clone(),
            req.max_concurrency.unwrap_or(1),
            req.misfire_policy.unwrap_or(MisfirePolicy::RunImmediately),
        )
        .await
    {
        Ok(job) => Ok(ApiResponse::ok(job, StatusCode::CREATED)),
        Err(e) => Ok(ApiResponse::error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "db_error",
            e.to_string(),
        )),
    }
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
) -> Result<ApiResponse<Vec<JobSpec>>, StatusCode> {
    match state.store.list_jobs().await {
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
    params(ListRunsQuery),
    responses(
        (status = 200, body = ApiResponse<Vec<JobRun>>)
    )
)]
#[axum::debug_handler]
pub async fn list_runs(
    State(state): State<AppState>,
    ValidatedQuery(params): ValidatedQuery<ListRunsQuery>,
) -> Result<ApiResponse<Vec<JobRun>>, StatusCode> {
    match state
        .store
        .list_recent_runs(
            params.limit,
            params.before,
            params.after,
            params.by_job_id,
            params.by_worker_id,
            params.state,
            params.include_output.unwrap_or(true),
        )
        .await
    {
        Ok(runs) => Ok(ApiResponse::ok(runs, StatusCode::OK)),
        Err(e) => Ok(ApiResponse::error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "db_error",
            e.to_string(),
        )),
    }
}

/// Number of runs in each state, for the runs matching the filters.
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
    ValidatedQuery(params): ValidatedQuery<RunCountsQuery>,
) -> Result<ApiResponse<RunCounts>, StatusCode> {
    match state.store.count_runs(params.after, params.by_job_id).await {
        Ok(counts) => Ok(ApiResponse::ok(counts, StatusCode::OK)),
        Err(e) => Ok(ApiResponse::error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "db_error",
            e.to_string(),
        )),
    }
}

/// One run. While the run is in progress its output grows; `outputFrom` and
/// `errorOutputFrom` let a client fetch only the part it does not have yet.
#[utoipa::path(
    get,
    path = "/runs/{id}",
    params(
        ("id" = Uuid, Path, description = "Run id"),
        GetRunQuery,
    ),
    responses(
        (status = 200, body = ApiResponse<JobRun>),
        (status = 404, description = "Run not found")
    )
)]
#[axum::debug_handler]
pub async fn get_run(
    State(state): State<AppState>,
    ValidatedPath(run_id): ValidatedPath<Uuid>,
    ValidatedQuery(params): ValidatedQuery<GetRunQuery>,
) -> Result<ApiResponse<JobRun>, StatusCode> {
    match state
        .store
        .get_run(
            run_id,
            params.output_from.unwrap_or(0),
            params.error_output_from.unwrap_or(0),
        )
        .await
    {
        Ok(run) => Ok(ApiResponse::ok(run, StatusCode::OK)),
        Err(ArbiterError::NotFound(_)) => Ok(ApiResponse::error(
            StatusCode::NOT_FOUND,
            "not_found",
            format!("run {} not found", run_id),
        )),
        Err(e) => Ok(ApiResponse::error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "db_error",
            e.to_string(),
        )),
    }
}

/// The most recent run of each job, without output. Jobs that never ran are absent.
#[utoipa::path(
    get,
    path = "/jobs/last-runs",
    responses(
        (status = 200, body = ApiResponse<Vec<JobRun>>)
    )
)]
#[axum::debug_handler]
pub async fn list_last_runs(
    State(state): State<AppState>,
) -> Result<ApiResponse<Vec<JobRun>>, StatusCode> {
    match state.store.list_last_runs().await {
        Ok(runs) => Ok(ApiResponse::ok(runs, StatusCode::OK)),
        Err(e) => Ok(ApiResponse::error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "db_error",
            e.to_string(),
        )),
    }
}

/// Describes a cron expression and lists its next fire times, so a form can show what a
/// schedule means before it is saved. Uses the same parser as the scheduler.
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
    ValidatedPath(job_id): ValidatedPath<Uuid>,
) -> Result<ApiResponse<JobSpec>, StatusCode> {
    match state.store.get_job(job_id).await {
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
    ValidatedPath(job_id): ValidatedPath<Uuid>,
    ValidatedJson(req): ValidatedJson<UpdateJobRequest>,
) -> Result<ApiResponse<JobSpec>, StatusCode> {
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

    match state
        .store
        .update_job(
            job_id,
            req.name,
            req.schedule_cron,
            req.runner_config,
            req.max_concurrency,
            req.misfire_policy,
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
    ValidatedPath(job_id): ValidatedPath<Uuid>,
) -> Result<ApiResponse<()>, StatusCode> {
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
    ValidatedPath(job_id): ValidatedPath<Uuid>,
) -> Result<ApiResponse<()>, StatusCode> {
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
    ValidatedPath(job_id): ValidatedPath<Uuid>,
) -> Result<ApiResponse<()>, StatusCode> {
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
    ValidatedPath(job_id): ValidatedPath<Uuid>,
) -> Result<ApiResponse<JobRun>, StatusCode> {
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

#[utoipa::path(
    post,
    path = "/runs/{id}/cancel",
    responses(
        (status = 204, description = "Run cancelled"),
        (status = 404, description = "Run not found")
    )
)]
#[axum::debug_handler]
pub async fn cancel_run(
    State(state): State<AppState>,
    ValidatedPath(run_id): ValidatedPath<Uuid>,
) -> Result<ApiResponse<()>, StatusCode> {
    match state.store.cancel_run(run_id).await {
        Ok(()) => Ok(ApiResponse::ok((), StatusCode::NO_CONTENT)),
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

#[axum::debug_handler]
pub async fn api_not_found() -> impl IntoResponse {
    ApiResponse::<()>::error(StatusCode::NOT_FOUND, "not_found", "resource not found")
}
