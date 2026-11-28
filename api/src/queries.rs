use arbiter_core::JobRunState;
use chrono::{DateTime, Utc};
use serde::Deserialize;
use ts_rs::TS;
use utoipa::{IntoParams, ToSchema};

#[derive(Deserialize, TS, ToSchema)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct ListRunsQuery {
    #[ts(optional)]
    pub before: Option<DateTime<Utc>>,
    #[ts(optional)]
    pub after: Option<DateTime<Utc>>,
    #[ts(optional)]
    pub by_job_id: Option<uuid::Uuid>,
    #[ts(optional)]
    pub by_worker_id: Option<uuid::Uuid>,
    /// Only runs in this state.
    #[ts(optional)]
    pub state: Option<JobRunState>,
    #[ts(optional)]
    pub limit: Option<u32>,
}

/// Which runs to count. The same filters as `ListRunsQuery`, without `state` and `limit`:
/// the answer holds a figure for every state.
#[derive(Deserialize, TS, ToSchema, IntoParams)]
#[serde(rename_all = "camelCase")]
#[into_params(parameter_in = Query)]
#[ts(export)]
pub struct RunCountsQuery {
    /// Only runs scheduled before this time.
    #[ts(optional)]
    pub before: Option<DateTime<Utc>>,
    /// Only runs scheduled after this time.
    #[ts(optional)]
    pub after: Option<DateTime<Utc>>,
    /// Only runs of this job.
    #[ts(optional)]
    pub by_job_id: Option<uuid::Uuid>,
    /// Only runs executed by this worker.
    #[ts(optional)]
    pub by_worker_id: Option<uuid::Uuid>,
}

/// Paginated read of a run's log chunks. `after` reads forward from a cursor (catch up to
/// live), `before` reads the newest chunks below a seq (tail, then page earlier). With
/// neither, the latest `limit` chunks are returned (the tail).
#[derive(Deserialize, TS, ToSchema)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct RunLogQuery {
    #[ts(optional)]
    pub after: Option<i64>,
    #[ts(optional)]
    pub before: Option<i64>,
    #[ts(optional)]
    pub limit: Option<u32>,
}

#[derive(Deserialize, TS, ToSchema)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct PruneRunsQuery {
    /// Delete terminal runs older than this many days (default 30).
    #[ts(optional)]
    pub older_than_days: Option<u32>,
}

#[derive(Deserialize, TS, ToSchema, IntoParams)]
#[serde(rename_all = "camelCase")]
#[into_params(parameter_in = Query)]
#[ts(export)]
pub struct CronPreviewQuery {
    /// Cron expression: five fields, or six with a leading seconds field.
    pub expr: String,
    /// How many upcoming times to return. Defaults to 5, at most 20.
    #[ts(optional)]
    pub count: Option<u32>,
}
