mod auth;
mod configs;
mod extractors;
mod cluster;
mod nodes;
mod notifications;
mod queries;
mod requests;
mod responses;
mod routes;
mod secrets;
mod sse;
mod state;
mod tenants;
mod users;

#[cfg(test)]
mod permission_tests;

use axum::extract::ConnectInfo;
use axum::extract::rejection::JsonRejection;
use axum::http::{StatusCode, header};
use axum::middleware;
use axum::routing::get_service;
use arbiter_config::ApiConfig;
use arbiter_core::{SecretAdmin, Store};
use configs::*;
use cluster::*;
use notifications::*;
use nodes::*;
use routes::*;
use secrets::*;
use state::AppState;
use tenants::*;
use tower_http::services::ServeFile;
use std::net::SocketAddr;
use std::sync::Arc;
use tower_cookies::CookieManagerLayer;
use tower_http::{
    compression::CompressionLayer, cors::CorsLayer, services::ServeDir,
    set_header::SetResponseHeaderLayer, trace::TraceLayer,
};
use users::routes::*;
use utoipa::OpenApi;
use utoipa_axum::router::OpenApiRouter;
use utoipa_axum::routes;
use utoipa_swagger_ui::SwaggerUi;
use uuid::Uuid;

use crate::auth::jwt::JwtKeys;
use crate::auth::middleware::require_auth;
use crate::responses::ApiResponse;

pub use crate::users::seed_admin;

impl From<JsonRejection> for ApiResponse<()> {
    fn from(rejection: JsonRejection) -> Self {
        Self::error(StatusCode::BAD_REQUEST, "Invalid JSON", format!("Invalid JSON: {}", rejection))
    }
}

#[derive(OpenApi)]
#[openapi()]
struct ApiDoc;

// TODO: Node management endpoints (Change per node config through admin ui, make a node preferred for a role, add/remove? Should there be a protocol to config a node to join the cluster?)
pub fn api_router_v1(keys: JwtKeys) -> OpenApiRouter<AppState> {
    OpenApiRouter::new()
        .routes(routes!(create_job,))
        .routes(routes!(list_jobs))
        .route("/jobs/stream", axum::routing::get(jobs_stream))
        .routes(routes!(get_job))
        .routes(routes!(get_job_env))
        .routes(routes!(set_job_env))
        .routes(routes!(update_job))
        .routes(routes!(delete_job))
        .routes(routes!(enable_job))
        .routes(routes!(disable_job))
        .routes(routes!(run_job_now))
        .routes(routes!(list_runs))
        .routes(routes!(count_runs))
        .route("/runs/stream", axum::routing::get(runs_stream))
        .routes(routes!(get_run))
        .routes(routes!(get_run_logs))
        .route("/runs/{id}/stream", axum::routing::get(run_stream))
        .routes(routes!(cancel_run))
        .routes(routes!(prune_runs))
        .routes(routes!(list_settings))
        .routes(routes!(set_setting))
        .routes(routes!(list_workers))
        .route("/workers/stream", axum::routing::get(workers_stream))
        .routes(routes!(cron_preview))
        .routes(routes!(create_secret))
        .routes(routes!(list_secrets))
        .routes(routes!(rotate_kek))
        .routes(routes!(rotation_status))
        .route("/secrets/rotation/stream", axum::routing::get(rotation_stream))
        .routes(routes!(delete_secret))
        .routes(routes!(create_tenant))
        .routes(routes!(list_tenants))
        .routes(routes!(create_db_config))
        .routes(routes!(list_db_configs))
        .routes(routes!(get_db_config))
        .routes(routes!(update_db_config))
        .routes(routes!(delete_db_config))
        .routes(routes!(list_nodes))
        .routes(routes!(allow_upgrade))
        .routes(routes!(create_notification_rule))
        .routes(routes!(list_notification_rules))
        .routes(routes!(update_notification_rule))
        .routes(routes!(delete_notification_rule))
        .routes(routes!(test_notification_rule))
        .routes(routes!(list_notification_deliveries))
        .routes(routes!(list_node_keys))
        .routes(routes!(approve_node))
        .routes(routes!(revoke_node))
        .routes(routes!(evict_node))
        .route_layer(middleware::from_fn_with_state(keys.clone(), require_auth))
        .fallback(api_not_found)
}

pub fn auth_router(keys: JwtKeys) -> OpenApiRouter<AppState> {
    let gated_router = OpenApiRouter::new()
        .routes(routes!(logout,))
        .routes(routes!(get_me,))
        .routes(routes!(list_users,))
        .routes(routes!(get_user,))
        .routes(routes!(create_user,))
        .routes(routes!(update_user,))
        .routes(routes!(delete_user,))
        .route_layer(middleware::from_fn_with_state(keys.clone(), require_auth));
    OpenApiRouter::new()
        .routes(routes!(login,))
        .merge(gated_router)
        .fallback(api_not_found)
}

pub async fn run_http_api(
    store: Arc<dyn Store + Send + Sync>,
    secrets: Option<Arc<dyn SecretAdmin>>,
    cfg: &ApiConfig,
    stop: impl std::future::Future<Output = ()> + Send + 'static,
) -> anyhow::Result<()> {
    let jwt_keys = JwtKeys::from_secret(&cfg.jwt_secret);
    let state = AppState {
        store,
        jwt_keys: jwt_keys.clone(),
        secrets,
    };

    let trace_layer = TraceLayer::new_for_http()
        .make_span_with(|req: &axum::http::Request<_>| {
            tracing::info_span!(
                "http_request",
                request_id = %Uuid::new_v4(),
                method = %req.method(),
                uri = %req.uri().path(),
                user_agent = req.headers().get(header::USER_AGENT).and_then(|v| v.to_str().ok()),
                remote_ip = extract_client_ip(req),
            )
        })
        .on_request(|_request: &axum::http::Request<_>, _span: &tracing::Span| {
            tracing::info!("request started");
        })
        .on_response(
            |response: &axum::http::Response<_>,
             latency: std::time::Duration,
             span: &tracing::Span| {
                tracing::info!(
                    parent: span,
                    status = %response.status(),
                    latency = ?latency,
                    "request completed"
                );
            },
        );

    let api_v1 = api_router_v1(jwt_keys.clone()).layer(trace_layer.clone());

    let auth_api = auth_router(jwt_keys).layer(trace_layer);

    let addr = std::net::SocketAddr::from(([0, 0, 0, 0], cfg.port));

    let (router, api) = OpenApiRouter::with_openapi(ApiDoc::openapi())
        .nest("/api/v1", api_v1)
        .nest("/api", auth_api)
        .routes(routes!(health_check))
        .layer(CookieManagerLayer::new())
        .with_state(state)
        .split_for_parts();
    let router = router
        .merge(SwaggerUi::new("/swagger-ui").url("/apidoc/openapi.json", api))
        .layer((CompressionLayer::new(), CorsLayer::permissive()));

    // `no-cache` forces the browser to revalidate every static response. index.html points at
    // content-hashed asset filenames, so caching it would pin clients to a previous build's
    // assets after a deploy; revalidation keeps it current while hashed assets still 304.
    let static_dir = ServeDir::new("ui_dist")
        .fallback(ServeFile::new("ui_dist/index.html"));

    // 1) Serve static files normally
    let router = router
        .fallback_service(
            get_service(static_dir)
                .handle_error(|_| async { StatusCode::INTERNAL_SERVER_ERROR })
                .layer(SetResponseHeaderLayer::overriding(
                    axum::http::header::CACHE_CONTROL,
                    axum::http::HeaderValue::from_static("no-cache"),
                )),
        )
        .layer((CompressionLayer::new(), CorsLayer::permissive()));
    let app = router.into_make_service_with_connect_info::<SocketAddr>();

    let listener = tokio::net::TcpListener::bind(addr).await?;
    // When `stop` resolves the server takes no new connections and returns once the open
    // ones have ended. Event streams stay open for as long as their client does, so the
    // caller should not wait for this without a limit of its own.
    axum::serve(listener, app).with_graceful_shutdown(stop).await?;

    Ok(())
}

fn extract_client_ip<B>(req: &axum::http::Request<B>) -> Option<String> {
    // RFC 7239 Forwarded: for=1.2.3.4
    if let Some(forwarded) = req.headers().get("forwarded")
        && let Ok(forwarded) = forwarded.to_str()
    {
        // crude parse: look for "for="
        if let Some(for_part) = forwarded
            .split(';')
            .find(|s| s.trim_start().starts_with("for="))
        {
            return Some(
                for_part
                    .trim()
                    .trim_start_matches("for=")
                    .trim_matches('"')
                    .to_string(),
            );
        }
    }

    // X-Forwarded-For: client, proxy1, proxy2,...
    if let Some(xff) = req.headers().get("x-forwarded-for")
        && let Ok(xff) = xff.to_str()
    {
        return Some(xff.split(',').next().unwrap().trim().to_string());
    }

    // last resort: TCP peer
    req.extensions()
        .get::<ConnectInfo<std::net::SocketAddr>>()
        .map(|ci| ci.0.ip().to_string())
}
