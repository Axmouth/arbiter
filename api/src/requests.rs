use arbiter_core::{DbEngine, MisfirePolicy, RetryConfig, RunnerConfig};
use serde::{Deserialize, Deserializer};
use std::collections::HashMap;
use ts_rs::TS;
use utoipa::ToSchema;

#[derive(Deserialize, TS, ToSchema)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct SetSettingRequest {
    pub value: String,
}

/// Create a tenant (system admin only).
#[derive(Deserialize, TS, ToSchema)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct CreateTenantRequest {
    pub name: String,
}

/// Create or replace a secret. The value is write-only: it is encrypted on the way in
/// and never returned by any endpoint.
#[derive(Deserialize, TS, ToSchema)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct CreateSecretRequest {
    pub name: String,
    pub value: String,
}

/// Create a shared DB connection config. `passwordSecret` is a `secret:<name>` reference,
/// not a plaintext password.
#[derive(Deserialize, TS, ToSchema)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct CreateDbConfigRequest {
    pub engine: DbEngine,
    pub name: String,
    pub host: String,
    pub port: u16,
    pub username: String,
    pub password_secret: String,
    pub database: String,
}

/// Update a shared DB connection config. Absent fields are left unchanged. The engine is
/// fixed at create time and not editable.
#[derive(Deserialize, TS, ToSchema)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct UpdateDbConfigRequest {
    pub name: Option<String>,
    pub host: Option<String>,
    pub port: Option<u16>,
    pub username: Option<String>,
    pub password_secret: Option<String>,
    pub database: Option<String>,
}

/// Replace a job's environment variables (replace-all).
#[derive(Deserialize, TS, ToSchema)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct SetJobEnvRequest {
    pub env: HashMap<String, String>,
}

fn some_option<'de, T, D>(deserializer: D) -> Result<Option<Option<T>>, D::Error>
where
    T: Deserialize<'de>,
    D: Deserializer<'de>,
{
    Option::<T>::deserialize(deserializer).map(Some)
}

#[derive(Deserialize, TS, ToSchema)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct CreateJobRequest {
    pub name: String,
    pub schedule_cron: Option<String>,
    pub runner_config: RunnerConfig,
    pub max_concurrency: Option<u32>,
    pub misfire_policy: Option<MisfirePolicy>,
    /// Optional retry policy (defaults to no retry).
    pub retry: Option<RetryConfig>,
    /// Seconds before its time that a run may be claimed and prepared (default 0: when
    /// due). See `JobSpec::prearm_secs`.
    pub prearm_secs: Option<u32>,
    /// Optional initial environment variables for the job's runner.
    pub env: Option<HashMap<String, String>>,
}

#[derive(Deserialize, TS, ToSchema)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct UpdateJobRequest {
    pub name: Option<String>,
    #[serde(default, deserialize_with = "some_option")]
    pub schedule_cron: Option<Option<String>>, // Missing is None, Null is Some(None), Value is Some(Some(value))
    pub runner_config: Option<RunnerConfig>,
    pub max_concurrency: Option<u32>,
    pub misfire_policy: Option<MisfirePolicy>,
    /// If present, replace the job's retry policy.
    pub retry: Option<RetryConfig>,
    /// If present, replace how far ahead of its time a run may be claimed and prepared.
    pub prearm_secs: Option<u32>,
    /// If present, replace the job's environment variables (replace-all).
    pub env: Option<HashMap<String, String>>,
}

/// A new notification rule: where to send word when a run of the tenant fails.
#[derive(Deserialize, TS, ToSchema)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct CreateNotificationRuleRequest {
    pub name: String,
    /// An http or https URL, or `secret:<name>` when the address itself is kept in a
    /// secret (many receivers put a token in it).
    pub url: String,
    /// The one job the rule is about. Absent or null: every job of the tenant.
    pub job_id: Option<uuid::Uuid>,
    /// `secret:<name>`: the key requests are signed with. Absent or null: unsigned.
    pub signing_secret: Option<String>,
}

/// An edit to a notification rule. Absent fields are left unchanged. `jobId` and
/// `signingSecret` can be cleared by sending null.
#[derive(Deserialize, TS, ToSchema)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct UpdateNotificationRuleRequest {
    pub name: Option<String>,
    pub enabled: Option<bool>,
    pub url: Option<String>,
    #[serde(default, deserialize_with = "some_option")]
    pub job_id: Option<Option<uuid::Uuid>>,
    #[serde(default, deserialize_with = "some_option")]
    pub signing_secret: Option<Option<String>>,
}
