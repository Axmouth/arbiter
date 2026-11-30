//! Notification rules: where word of a tenant's failed runs is sent, and what became of
//! each sending. Reading is open to every role of the tenant; changing a rule and asking
//! for a test need the operator level, like jobs and connections.

use axum::extract::State;
use axum::http::StatusCode;
use arbiter_core::{
    ArbiterError, NotificationDelivery, NotificationRule, NotificationRuleUpdate,
};
use uuid::Uuid;

use crate::auth::jwt::{AuthClaims, WriterRequired};
use crate::extractors::{ValidatedJson, ValidatedPath};
use crate::requests::{CreateNotificationRuleRequest, UpdateNotificationRuleRequest};
use crate::responses::ApiResponse;
use crate::state::AppState;

/// How many deliveries the list of a rule's recent deliveries returns.
const RECENT_DELIVERIES: u32 = 20;

/// Prefix of a reference to a stored secret, as used for connection passwords.
const SECRET_PREFIX: &str = "secret:";

fn invalid<T: serde::Serialize>(code: &'static str, message: impl Into<String>) -> ApiResponse<T> {
    ApiResponse::error(StatusCode::BAD_REQUEST, code, message.into())
}

fn db_error<T: serde::Serialize>(e: ArbiterError) -> ApiResponse<T> {
    ApiResponse::error(StatusCode::INTERNAL_SERVER_ERROR, "db_error", e.to_string())
}

fn is_secret_ref(value: &str) -> bool {
    value.strip_prefix(SECRET_PREFIX).is_some_and(|name| !name.trim().is_empty())
}

fn check_name(name: &str) -> Result<(), &'static str> {
    if name.trim().is_empty() { Err("A rule needs a name") } else { Ok(()) }
}

/// The address is either written out, as an http or https URL, or kept in a secret and
/// named by reference. Many receivers put a token in the address itself, which makes the
/// address a credential that every role able to read the rule would otherwise see.
fn check_address(value: &str) -> Result<(), &'static str> {
    if is_secret_ref(value) {
        return Ok(());
    }
    match url::Url::parse(value) {
        Ok(u) if matches!(u.scheme(), "http" | "https") && u.host_str().is_some() => Ok(()),
        _ => Err("The address must be an http or https URL, or secret:<name> for one kept in a secret"),
    }
}

fn check_signing_secret(value: &str) -> Result<(), &'static str> {
    if is_secret_ref(value) {
        Ok(())
    } else {
        Err("The signing key must be given as secret:<name>, never as the key itself")
    }
}

/// A rule may single out a job only from its own tenant. Checked through a scoped read,
/// so a job of another tenant is indistinguishable from one that does not exist.
async fn check_job<T: serde::Serialize>(
    state: &AppState,
    tenant: Uuid,
    job_id: Uuid,
) -> Result<(), ApiResponse<T>> {
    match state.store.get_job(job_id, Some(tenant)).await {
        Ok(_) => Ok(()),
        Err(ArbiterError::NotFound(_)) => Err(invalid("unknown_job", format!("job {job_id} not found"))),
        Err(e) => Err(db_error(e)),
    }
}

/// The rule, if the caller may see it. Outside the caller's scope it is not found.
async fn rule_in_scope<T: serde::Serialize>(
    state: &AppState,
    id: Uuid,
    scope: Option<Uuid>,
) -> Result<NotificationRule, ApiResponse<T>> {
    match state.store.get_notification_rule(id, scope).await {
        Ok(Some(rule)) => Ok(rule),
        Ok(None) => Err(ApiResponse::error(
            StatusCode::NOT_FOUND,
            "not_found",
            format!("notification rule {id} not found"),
        )),
        Err(e) => Err(db_error(e)),
    }
}

#[utoipa::path(
    post,
    path = "/notification-rules",
    request_body = CreateNotificationRuleRequest,
    responses(
        (status = 201, body = ApiResponse<NotificationRule>),
        (status = 400, description = "Invalid name, address, signing key or job")
    )
)]
#[axum::debug_handler]
pub async fn create_notification_rule(
    State(state): State<AppState>,
    WriterRequired(claims): WriterRequired,
    ValidatedJson(req): ValidatedJson<CreateNotificationRuleRequest>,
) -> Result<ApiResponse<NotificationRule>, StatusCode> {
    let tenant = claims.create_tenant();
    if let Err(m) = check_name(&req.name) {
        return Ok(invalid("invalid_name", m));
    }
    if let Err(m) = check_address(&req.url) {
        return Ok(invalid("invalid_address", m));
    }
    if let Some(Err(m)) = req.signing_secret.as_deref().map(check_signing_secret) {
        return Ok(invalid("invalid_secret_ref", m));
    }
    if let Some(job_id) = req.job_id
        && let Err(resp) = check_job(&state, tenant, job_id).await
    {
        return Ok(resp);
    }
    match state
        .store
        .create_notification_rule(
            tenant,
            req.name.trim(),
            req.job_id,
            &req.url,
            req.signing_secret.as_deref(),
        )
        .await
    {
        Ok(rule) => Ok(ApiResponse::ok(rule, StatusCode::CREATED)),
        Err(e) => Ok(db_error(e)),
    }
}

#[utoipa::path(
    get,
    path = "/notification-rules",
    responses(
        (status = 200, body = ApiResponse<Vec<NotificationRule>>)
    )
)]
#[axum::debug_handler]
pub async fn list_notification_rules(
    State(state): State<AppState>,
    AuthClaims(claims): AuthClaims,
) -> Result<ApiResponse<Vec<NotificationRule>>, StatusCode> {
    match state.store.list_notification_rules(claims.scope()).await {
        Ok(rules) => Ok(ApiResponse::ok(rules, StatusCode::OK)),
        Err(e) => Ok(db_error(e)),
    }
}

#[utoipa::path(
    patch,
    path = "/notification-rules/{id}",
    request_body = UpdateNotificationRuleRequest,
    responses(
        (status = 200, body = ApiResponse<NotificationRule>),
        (status = 404, description = "No such rule in the caller's scope")
    )
)]
#[axum::debug_handler]
pub async fn update_notification_rule(
    State(state): State<AppState>,
    WriterRequired(claims): WriterRequired,
    ValidatedPath(id): ValidatedPath<Uuid>,
    ValidatedJson(req): ValidatedJson<UpdateNotificationRuleRequest>,
) -> Result<ApiResponse<NotificationRule>, StatusCode> {
    let rule = match rule_in_scope(&state, id, claims.scope()).await {
        Ok(rule) => rule,
        Err(resp) => return Ok(resp),
    };
    if let Some(Err(m)) = req.name.as_deref().map(check_name) {
        return Ok(invalid("invalid_name", m));
    }
    if let Some(Err(m)) = req.url.as_deref().map(check_address) {
        return Ok(invalid("invalid_address", m));
    }
    if let Some(Some(Err(m))) =
        req.signing_secret.as_ref().map(|s| s.as_deref().map(check_signing_secret))
    {
        return Ok(invalid("invalid_secret_ref", m));
    }
    if let Some(Some(job_id)) = req.job_id
        && let Err(resp) = check_job(&state, rule.tenant_id, job_id).await
    {
        return Ok(resp);
    }
    let changes = NotificationRuleUpdate {
        name: req.name.map(|n| n.trim().to_string()),
        enabled: req.enabled,
        job_id: req.job_id,
        url: req.url,
        signing_secret: req.signing_secret,
    };
    match state.store.update_notification_rule(id, changes).await {
        Ok(rule) => Ok(ApiResponse::ok(rule, StatusCode::OK)),
        Err(e) => Ok(db_error(e)),
    }
}

#[utoipa::path(
    delete,
    path = "/notification-rules/{id}",
    responses(
        (status = 204, description = "Deleted"),
        (status = 404, description = "No such rule in the caller's scope")
    )
)]
#[axum::debug_handler]
pub async fn delete_notification_rule(
    State(state): State<AppState>,
    WriterRequired(claims): WriterRequired,
    ValidatedPath(id): ValidatedPath<Uuid>,
) -> Result<ApiResponse<()>, StatusCode> {
    if let Err(resp) = rule_in_scope(&state, id, claims.scope()).await {
        return Ok(resp);
    }
    match state.store.delete_notification_rule(id).await {
        Ok(()) => Ok(ApiResponse::ok((), StatusCode::NO_CONTENT)),
        Err(e) => Ok(db_error(e)),
    }
}

/// Queues a test event for the rule. The answer is the queued delivery, not its result:
/// sending happens on a worker node, and the list of deliveries shows how it went.
#[utoipa::path(
    post,
    path = "/notification-rules/{id}/test",
    responses(
        (status = 202, body = ApiResponse<NotificationDelivery>),
        (status = 404, description = "No such rule in the caller's scope")
    )
)]
#[axum::debug_handler]
pub async fn test_notification_rule(
    State(state): State<AppState>,
    WriterRequired(claims): WriterRequired,
    ValidatedPath(id): ValidatedPath<Uuid>,
) -> Result<ApiResponse<NotificationDelivery>, StatusCode> {
    if let Err(resp) = rule_in_scope(&state, id, claims.scope()).await {
        return Ok(resp);
    }
    match state.store.queue_test_delivery(id).await {
        Ok(delivery) => Ok(ApiResponse::ok(delivery, StatusCode::ACCEPTED)),
        Err(e) => Ok(db_error(e)),
    }
}

#[utoipa::path(
    get,
    path = "/notification-rules/{id}/deliveries",
    responses(
        (status = 200, body = ApiResponse<Vec<NotificationDelivery>>),
        (status = 404, description = "No such rule in the caller's scope")
    )
)]
#[axum::debug_handler]
pub async fn list_notification_deliveries(
    State(state): State<AppState>,
    AuthClaims(claims): AuthClaims,
    ValidatedPath(id): ValidatedPath<Uuid>,
) -> Result<ApiResponse<Vec<NotificationDelivery>>, StatusCode> {
    if let Err(resp) = rule_in_scope(&state, id, claims.scope()).await {
        return Ok(resp);
    }
    match state.store.list_notification_deliveries(id, RECENT_DELIVERIES).await {
        Ok(deliveries) => Ok(ApiResponse::ok(deliveries, StatusCode::OK)),
        Err(e) => Ok(db_error(e)),
    }
}
