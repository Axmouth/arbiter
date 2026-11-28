use arbiter_core::JobRunState;
use chrono::{DateTime, Utc};
use serde::Deserialize;
use ts_rs::TS;
use utoipa::{IntoParams, ToSchema};

#[derive(Deserialize, TS, ToSchema, IntoParams)]
#[serde(rename_all = "camelCase")]
#[into_params(parameter_in = Query)]
#[ts(export)]
pub struct ListRunsQuery {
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
    /// Only runs in this state.
    #[ts(optional)]
    pub state: Option<JobRunState>,
    /// Most runs to return.
    #[ts(optional)]
    pub limit: Option<u32>,
    /// Whether each run carries its output. Defaults to true. Lists that only show a
    /// summary per run should pass false, since output can be large.
    #[ts(optional)]
    pub include_output: Option<bool>,
}

#[derive(Deserialize, TS, ToSchema, IntoParams)]
#[serde(rename_all = "camelCase")]
#[into_params(parameter_in = Query)]
#[ts(export)]
pub struct GetRunQuery {
    /// Return `output` from this character offset on. A client following a run in progress
    /// passes the number of characters it already has, and receives only what is new.
    #[ts(optional)]
    pub output_from: Option<u32>,
    /// Same as `outputFrom`, for `errorOutput`.
    #[ts(optional)]
    pub error_output_from: Option<u32>,
}

#[derive(Deserialize, TS, ToSchema, IntoParams)]
#[serde(rename_all = "camelCase")]
#[into_params(parameter_in = Query)]
#[ts(export)]
pub struct RunCountsQuery {
    /// Only runs scheduled after this time.
    #[ts(optional)]
    pub after: Option<DateTime<Utc>>,
    /// Only runs of this job.
    #[ts(optional)]
    pub by_job_id: Option<uuid::Uuid>,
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
