//! Who may do what over HTTP: the access table in TENANCY.md, checked against the real
//! routers on a fresh SQLite store.
//!
//! Requests go through the same routers and auth middleware a node serves. Users are
//! written straight to the store and their session tokens minted here, which skips
//! password hashing and keeps the cases fast.

use std::sync::Arc;

use arbiter_core::{Store, UserRole};
use arbiter_store_sqlite::SqliteStore;
use axum::{
    Router,
    body::Body,
    http::{Method, Request, StatusCode, header},
};
use serde_json::{Value, json};
use tower::ServiceExt;
use tower_cookies::CookieManagerLayer;
use utoipa_axum::router::OpenApiRouter;
use uuid::Uuid;

use crate::auth::jwt::{JwtKeys, encode_jwt};
use crate::state::AppState;
use crate::{api_router_v1, auth_router};

/// One signed-in user: its id and the session cookie value that identifies it.
struct Actor {
    id: Uuid,
    token: String,
}

/// A node's API over an empty store, with one user per row of the access table and a
/// second tenant to stand for "someone else's".
struct World {
    app: Router,
    tenant: Uuid,
    system_admin: Actor,
    system_operator: Actor,
    system_viewer: Actor,
    tenant_admin: Actor,
    tenant_operator: Actor,
    tenant_viewer: Actor,
    other_tenant_admin: Actor,
}

async fn world() -> World {
    let path = std::env::temp_dir().join(format!("arbiter_api_{}.db", Uuid::new_v4().simple()));
    let store: Arc<dyn Store + Send + Sync> = Arc::new(
        SqliteStore::connect(path.to_str().expect("utf-8 temp path"))
            .await
            .expect("SqliteStore::connect"),
    );
    let keys = JwtKeys::from_secret("test-secret");
    let tenant = store.create_tenant("acme").await.expect("tenant").id;
    let other = store.create_tenant("globex").await.expect("tenant").id;

    let mut made = Vec::new();
    for (name, role, scope) in [
        ("sys-admin", UserRole::Admin, None),
        ("sys-operator", UserRole::Operator, None),
        ("sys-viewer", UserRole::Viewer, None),
        ("acme-admin", UserRole::Admin, Some(tenant)),
        ("acme-operator", UserRole::Operator, Some(tenant)),
        ("acme-viewer", UserRole::Viewer, Some(tenant)),
        ("globex-admin", UserRole::Admin, Some(other)),
    ] {
        let user = store
            .create_user(name, "not-a-real-hash", role, scope)
            .await
            .expect("user");
        made.push(Actor {
            id: user.id,
            token: encode_jwt(user.id, &role.to_string(), scope, &keys),
        });
    }
    let mut made = made.into_iter();
    let mut next = || made.next().expect("actor");

    // No secret writer: creating a secret answers 503 once the caller is let through,
    // which is enough to tell "allowed" from "refused".
    let state = AppState {
        store,
        jwt_keys: keys.clone(),
        secrets: None,
    };
    let (app, _doc) = OpenApiRouter::new()
        .nest("/api/v1", api_router_v1(keys.clone()))
        .nest("/api", auth_router(keys))
        .layer(CookieManagerLayer::new())
        .with_state(state)
        .split_for_parts();

    World {
        app,
        tenant,
        system_admin: next(),
        system_operator: next(),
        system_viewer: next(),
        tenant_admin: next(),
        tenant_operator: next(),
        tenant_viewer: next(),
        other_tenant_admin: next(),
    }
}

impl World {
    async fn send(
        &self,
        actor: Option<&Actor>,
        method: Method,
        path: &str,
        body: Option<Value>,
    ) -> (StatusCode, Value) {
        let mut req = Request::builder().method(method).uri(path);
        if let Some(actor) = actor {
            req = req.header(header::COOKIE, format!("arbiter_session={}", actor.token));
        }
        let req = match body {
            Some(json) => req
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(json.to_string())),
            None => req.body(Body::empty()),
        }
        .expect("request");
        let res = self.app.clone().oneshot(req).await.expect("response");
        let status = res.status();
        let bytes = axum::body::to_bytes(res.into_body(), usize::MAX)
            .await
            .expect("body");
        let json = serde_json::from_slice::<Value>(&bytes).unwrap_or(Value::Null);
        (status, json.get("data").cloned().unwrap_or(Value::Null))
    }

    async fn status(
        &self,
        actor: &Actor,
        method: Method,
        path: &str,
        body: Option<Value>,
    ) -> StatusCode {
        self.send(Some(actor), method, path, body).await.0
    }

    /// Creates a job as `actor` and returns its id. The job lands in the actor's tenant,
    /// or in the default tenant for a system user.
    async fn job(&self, actor: &Actor, name: &str) -> String {
        let (status, data) = self
            .send(
                Some(actor),
                Method::POST,
                "/api/v1/jobs",
                Some(job_body(name)),
            )
            .await;
        assert_eq!(status, StatusCode::OK, "create job as setup");
        data["id"].as_str().expect("job id").to_string()
    }

    /// Queues a run of `job` by hand and returns the run's id. Nothing claims it, since no
    /// worker runs in these tests.
    async fn queued_run(&self, actor: &Actor, job: &str) -> String {
        let (status, data) = self
            .send(
                Some(actor),
                Method::POST,
                &format!("/api/v1/jobs/{job}/run"),
                None,
            )
            .await;
        assert_eq!(status, StatusCode::OK, "run now as setup");
        data["id"].as_str().expect("run id").to_string()
    }
}

fn job_body(name: &str) -> Value {
    json!({
        "name": name,
        "scheduleCron": null,
        "runnerConfig": { "type": "shell", "command": "echo hi", "workingDir": null },
        "maxConcurrency": 1,
        "misfirePolicy": null,
        "retry": null,
        "env": null,
    })
}

/// A connection with a host of its own. A tenant may hold one connection per host, port,
/// user and database, and several of these tests add connections inside one tenant.
fn connection_body(name: &str) -> Value {
    let host = format!("{}.example", Uuid::new_v4().simple());
    json!({
        "engine": "pgSql",
        "name": name,
        "host": host,
        "port": 5432,
        "username": "u",
        "passwordSecret": "secret:none",
        "database": "d",
    })
}

/// Every request that changes a job, a run, a secret or a connection, against things that
/// exist in the caller's own scope.
async fn write_attempts(
    w: &World,
    actor: &Actor,
    job: &str,
    run: &str,
    connection: &str,
) -> Vec<(String, StatusCode)> {
    let secret = Uuid::new_v4();
    let requests = [
        (
            Method::POST,
            "/api/v1/jobs".to_string(),
            Some(job_body("made-by-probe")),
        ),
        (
            Method::PATCH,
            format!("/api/v1/jobs/{job}"),
            Some(json!({ "name": "renamed" })),
        ),
        (
            Method::PUT,
            format!("/api/v1/jobs/{job}/env"),
            Some(json!({ "env": { "A": "1" } })),
        ),
        (Method::POST, format!("/api/v1/jobs/{job}/enable"), None),
        (Method::POST, format!("/api/v1/jobs/{job}/disable"), None),
        (Method::POST, format!("/api/v1/jobs/{job}/run"), None),
        (Method::POST, format!("/api/v1/runs/{run}/cancel"), None),
        (
            Method::POST,
            "/api/v1/secrets".to_string(),
            Some(json!({ "name": "s", "value": "v" })),
        ),
        (Method::DELETE, format!("/api/v1/secrets/{secret}"), None),
        (
            Method::POST,
            "/api/v1/db-configs".to_string(),
            Some(connection_body("made-by-probe")),
        ),
        (
            Method::PATCH,
            format!("/api/v1/db-configs/{connection}"),
            Some(json!({ "name": "renamed" })),
        ),
        (
            Method::DELETE,
            format!("/api/v1/db-configs/{connection}"),
            None,
        ),
        (Method::DELETE, format!("/api/v1/jobs/{job}"), None),
    ];
    let mut seen = Vec::new();
    for (method, path, body) in requests {
        let label = format!("{method} {path}");
        seen.push((label, w.status(actor, method, &path, body).await));
    }
    seen
}

#[tokio::test]
async fn no_session_is_unauthorized() {
    let w = world().await;
    let (status, _) = w
        .send(None, Method::POST, "/api/v1/jobs", Some(job_body("x")))
        .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let (status, _) = w.send(None, Method::GET, "/api/users", None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn viewers_read_but_never_write() {
    let w = world().await;
    for (viewer, owner) in [
        (&w.tenant_viewer, &w.tenant_operator),
        (&w.system_viewer, &w.system_operator),
    ] {
        let job = w.job(owner, "nightly").await;
        let run = w.queued_run(owner, &job).await;
        let (_, connection) = w
            .send(
                Some(owner),
                Method::POST,
                "/api/v1/db-configs",
                Some(connection_body("warehouse")),
            )
            .await;
        let connection = connection["id"]
            .as_str()
            .expect("connection id")
            .to_string();

        for path in [
            "/api/v1/jobs".to_string(),
            format!("/api/v1/jobs/{job}"),
            format!("/api/v1/jobs/{job}/env"),
            "/api/v1/runs".to_string(),
            "/api/v1/runs/counts".to_string(),
            format!("/api/v1/runs/{run}"),
            "/api/v1/workers".to_string(),
            "/api/v1/secrets".to_string(),
            "/api/v1/db-configs".to_string(),
        ] {
            assert_eq!(
                w.status(viewer, Method::GET, &path, None).await,
                StatusCode::OK,
                "GET {path}"
            );
        }

        for (request, status) in write_attempts(&w, viewer, &job, &run, &connection).await {
            assert_eq!(status, StatusCode::FORBIDDEN, "{request}");
        }
        // Nothing above took effect.
        let (_, job_now) = w
            .send(
                Some(viewer),
                Method::GET,
                &format!("/api/v1/jobs/{job}"),
                None,
            )
            .await;
        assert_eq!(job_now["name"], "nightly");
        let (_, run_now) = w
            .send(
                Some(viewer),
                Method::GET,
                &format!("/api/v1/runs/{run}"),
                None,
            )
            .await;
        assert_eq!(run_now["state"], "queued");
    }
}

#[tokio::test]
async fn operators_and_admins_write_inside_their_scope() {
    let w = world().await;
    for actor in [
        &w.tenant_operator,
        &w.tenant_admin,
        &w.system_operator,
        &w.system_admin,
    ] {
        let job = w.job(actor, "nightly").await;
        let run = w.queued_run(actor, &job).await;
        let (_, connection) = w
            .send(
                Some(actor),
                Method::POST,
                "/api/v1/db-configs",
                Some(connection_body("warehouse")),
            )
            .await;
        let connection = connection["id"]
            .as_str()
            .expect("connection id")
            .to_string();

        for (request, status) in write_attempts(&w, actor, &job, &run, &connection).await {
            if request == "POST /api/v1/secrets" {
                // Let through, then stopped by the missing key in this test setup.
                assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{request}");
            } else if request.starts_with("DELETE /api/v1/secrets/") {
                assert_eq!(status, StatusCode::NOT_FOUND, "{request}");
            } else {
                assert!(status.is_success(), "{request}: {status}");
            }
        }
    }
}

#[tokio::test]
async fn a_tenant_cannot_change_what_another_tenant_owns() {
    let w = world().await;
    // The default tenant's job and run, made by a system user.
    let job = w.job(&w.system_admin, "theirs").await;
    let run = w.queued_run(&w.system_admin, &job).await;
    let (_, connection) = w
        .send(
            Some(&w.system_admin),
            Method::POST,
            "/api/v1/db-configs",
            Some(connection_body("theirs")),
        )
        .await;
    let connection = connection["id"]
        .as_str()
        .expect("connection id")
        .to_string();

    let outsider = &w.tenant_admin;
    for (method, path, body) in [
        (Method::GET, format!("/api/v1/jobs/{job}"), None),
        (
            Method::PATCH,
            format!("/api/v1/jobs/{job}"),
            Some(json!({ "name": "taken" })),
        ),
        (Method::POST, format!("/api/v1/jobs/{job}/run"), None),
        (Method::DELETE, format!("/api/v1/jobs/{job}"), None),
        (Method::GET, format!("/api/v1/runs/{run}"), None),
        (Method::POST, format!("/api/v1/runs/{run}/cancel"), None),
        (
            Method::DELETE,
            format!("/api/v1/db-configs/{connection}"),
            None,
        ),
    ] {
        let status = w.status(outsider, method.clone(), &path, body).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{method} {path}");
    }
    let (_, run_now) = w
        .send(
            Some(&w.system_admin),
            Method::GET,
            &format!("/api/v1/runs/{run}"),
            None,
        )
        .await;
    assert_eq!(
        run_now["state"], "queued",
        "the other tenant's run was left alone"
    );
}

#[tokio::test]
async fn cancel_takes_a_queued_run_once() {
    let w = world().await;
    let job = w.job(&w.tenant_operator, "nightly").await;
    let run = w.queued_run(&w.tenant_operator, &job).await;
    let cancel = format!("/api/v1/runs/{run}/cancel");
    assert!(
        w.status(&w.tenant_operator, Method::POST, &cancel, None)
            .await
            .is_success()
    );
    // Already cancelled: a conflict, not a server error.
    assert_eq!(
        w.status(&w.tenant_operator, Method::POST, &cancel, None)
            .await,
        StatusCode::CONFLICT
    );
    let missing = format!("/api/v1/runs/{}/cancel", Uuid::new_v4());
    assert_eq!(
        w.status(&w.tenant_operator, Method::POST, &missing, None)
            .await,
        StatusCode::NOT_FOUND
    );
}

#[tokio::test]
async fn platform_actions_need_the_system_admin() {
    let w = world().await;
    let prune = "/api/v1/runs/prune?older_than_days=36500";
    let setting = "/api/v1/settings/run_retention_days";
    let value = Some(json!({ "value": "30" }));
    for refused in [
        &w.system_operator,
        &w.system_viewer,
        &w.tenant_admin,
        &w.tenant_operator,
        &w.tenant_viewer,
    ] {
        assert_eq!(
            w.status(refused, Method::POST, prune, None).await,
            StatusCode::FORBIDDEN
        );
        assert_eq!(
            w.status(refused, Method::PUT, setting, value.clone()).await,
            StatusCode::FORBIDDEN
        );
    }
    assert_eq!(
        w.status(&w.system_admin, Method::POST, prune, None).await,
        StatusCode::OK
    );
    assert_eq!(
        w.status(&w.system_admin, Method::PUT, setting, value).await,
        StatusCode::OK
    );

    // Settings are readable by system users of any level, and by no tenant user.
    for allowed in [&w.system_admin, &w.system_operator, &w.system_viewer] {
        assert_eq!(
            w.status(allowed, Method::GET, "/api/v1/settings", None)
                .await,
            StatusCode::OK
        );
    }
    for refused in [&w.tenant_admin, &w.tenant_viewer] {
        assert_eq!(
            w.status(refused, Method::GET, "/api/v1/settings", None)
                .await,
            StatusCode::FORBIDDEN
        );
    }
}

#[tokio::test]
async fn only_admins_reach_user_management() {
    let w = world().await;
    for refused in [
        &w.system_operator,
        &w.system_viewer,
        &w.tenant_operator,
        &w.tenant_viewer,
    ] {
        assert_eq!(
            w.status(refused, Method::GET, "/api/users", None).await,
            StatusCode::FORBIDDEN
        );
        let path = format!("/api/users/{}", w.tenant_viewer.id);
        assert_eq!(
            w.status(refused, Method::DELETE, &path, None).await,
            StatusCode::FORBIDDEN
        );
    }
}

#[tokio::test]
async fn a_tenant_admin_manages_only_its_own_users() {
    let w = world().await;
    let admin = &w.tenant_admin;

    let (status, listed) = w.send(Some(admin), Method::GET, "/api/users", None).await;
    assert_eq!(status, StatusCode::OK);
    let listed = listed.as_array().expect("users");
    assert_eq!(
        listed.len(),
        3,
        "its own tenant's three users and nobody else"
    );
    assert!(listed.iter().all(|u| u["tenantId"] == w.tenant.to_string()));

    // System users and another tenant's users look missing, for reads and for writes.
    for outside in [&w.system_admin, &w.system_viewer, &w.other_tenant_admin] {
        let path = format!("/api/users/{}", outside.id);
        assert_eq!(
            w.status(admin, Method::GET, &path, None).await,
            StatusCode::NOT_FOUND
        );
        let takeover =
            Some(json!({ "username": "owned", "password": "new-password", "role": "viewer" }));
        assert_eq!(
            w.status(admin, Method::PATCH, &path, takeover).await,
            StatusCode::NOT_FOUND
        );
        assert_eq!(
            w.status(admin, Method::DELETE, &path, None).await,
            StatusCode::NOT_FOUND
        );
    }
    // Still there, unchanged, as the system admin sees them.
    let (_, all) = w
        .send(Some(&w.system_admin), Method::GET, "/api/users", None)
        .await;
    let all = all.as_array().expect("users");
    assert_eq!(all.len(), 7);
    let owner = all
        .iter()
        .find(|u| u["id"] == w.system_admin.id.to_string())
        .expect("system admin");
    assert_eq!(owner["username"], "sys-admin");
    assert_eq!(owner["role"], "admin");

    // Inside its tenant it has full control.
    let path = format!("/api/users/{}", w.tenant_viewer.id);
    let promote = Some(json!({ "username": null, "password": null, "role": "operator" }));
    let (status, changed) = w.send(Some(admin), Method::PATCH, &path, promote).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(changed["role"], "operator");
    assert!(
        w.status(admin, Method::DELETE, &path, None)
            .await
            .is_success()
    );

    // A user it creates lands in its own tenant, whatever tenant it asks for.
    let wanted =
        Some(json!({ "username": "new", "password": "pw", "role": "admin", "tenantId": null }));
    let (status, created) = w
        .send(Some(admin), Method::POST, "/api/users", wanted)
        .await;
    assert!(status.is_success());
    assert_eq!(created["tenantId"], w.tenant.to_string());
}

#[tokio::test]
async fn an_account_cannot_delete_itself() {
    let w = world().await;
    for admin in [&w.system_admin, &w.tenant_admin] {
        let path = format!("/api/users/{}", admin.id);
        assert_eq!(
            w.status(admin, Method::DELETE, &path, None).await,
            StatusCode::CONFLICT
        );
        assert_eq!(
            w.status(admin, Method::GET, &path, None).await,
            StatusCode::OK
        );
    }
}

#[tokio::test]
async fn a_taken_connection_target_is_a_conflict() {
    let w = world().await;
    let body = json!({
        "engine": "pgSql",
        "name": "warehouse",
        "host": "db.shared",
        "port": 5432,
        "username": "app",
        "passwordSecret": "secret:none",
        "database": "main",
    });
    let create = |actor| w.status(actor, Method::POST, "/api/v1/db-configs", Some(body.clone()));
    assert_eq!(create(&w.tenant_operator).await, StatusCode::OK);
    // Twice in one tenant: a conflict the caller can read, not a server error.
    assert_eq!(create(&w.tenant_admin).await, StatusCode::CONFLICT);
    // Another tenant, and the default tenant, may point at the same database.
    assert_eq!(create(&w.other_tenant_admin).await, StatusCode::OK);
    assert_eq!(create(&w.system_admin).await, StatusCode::OK);
}

#[tokio::test]
async fn a_job_limit_below_one_is_refused() {
    // A job limited to zero runs at once would be accepted and then never run.
    let w = world().await;
    let mut body = job_body("never-runs");
    body["maxConcurrency"] = json!(0);
    let create = w.status(&w.system_admin, Method::POST, "/api/v1/jobs", Some(body));
    assert_eq!(create.await, StatusCode::BAD_REQUEST);

    let job = w.job(&w.system_admin, "runs").await;
    let path = format!("/api/v1/jobs/{job}");
    let set = |limit: u32| w.status(&w.system_admin, Method::PATCH, &path, Some(json!({ "maxConcurrency": limit })));
    assert_eq!(set(0).await, StatusCode::BAD_REQUEST);
    assert_eq!(set(3).await, StatusCode::OK);
}

#[tokio::test]
async fn a_lead_is_stored_and_one_beyond_the_longest_is_refused() {
    let w = world().await;
    let longest = arbiter_core::MAX_PREARM_SECS;
    let mut body = job_body("too-far-ahead");
    body["prearmSecs"] = json!(longest + 1);
    let create = w.status(&w.system_admin, Method::POST, "/api/v1/jobs", Some(body));
    assert_eq!(create.await, StatusCode::BAD_REQUEST);

    let mut body = job_body("ahead");
    body["prearmSecs"] = json!(5);
    let (status, created) = w.send(Some(&w.system_admin), Method::POST, "/api/v1/jobs", Some(body)).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(created["prearmSecs"], 5, "the answer to creating it already says so");
    let path = format!("/api/v1/jobs/{}", created["id"].as_str().expect("job id"));

    let set = |secs: u32| w.send(Some(&w.system_admin), Method::PATCH, &path, Some(json!({ "prearmSecs": secs })));
    assert_eq!(set(longest + 1).await.0, StatusCode::BAD_REQUEST);
    let (status, updated) = set(longest).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(updated["prearmSecs"], longest);

    // A change that does not mention the lead leaves it alone.
    let (_, renamed) = w.send(Some(&w.system_admin), Method::PATCH, &path, Some(json!({ "name": "still-ahead" }))).await;
    assert_eq!(renamed["prearmSecs"], longest);
    let (_, off) = set(0).await;
    assert_eq!(off["prearmSecs"], 0);
}

#[tokio::test]
async fn the_nodes_are_for_everyone_to_see_and_an_upgrade_is_the_platform_owner_s_to_allow() {
    let w = world().await;
    let (status, view) = w.send(Some(&w.tenant_viewer), Method::GET, "/api/v1/nodes", None).await;
    assert_eq!(status, StatusCode::OK);
    assert!(view["upgrades"].as_array().expect("a list").is_empty(), "nothing waits");
    assert_eq!(w.send(None, Method::GET, "/api/v1/nodes", None).await.0, StatusCode::UNAUTHORIZED);

    let allow = |actor| w.status(actor, Method::POST, "/api/v1/nodes/upgrade/allow", Some(json!({ "migration": 9 })));
    assert_eq!(allow(&w.tenant_admin).await, StatusCode::FORBIDDEN);
    assert_eq!(allow(&w.tenant_operator).await, StatusCode::FORBIDDEN);
    // Nothing is waiting for migration 9, so there is nothing to allow.
    assert_eq!(allow(&w.system_admin).await, StatusCode::BAD_REQUEST);
    let take_back = w.status(&w.system_admin, Method::POST, "/api/v1/nodes/upgrade/allow", Some(json!({ "migration": null })));
    assert_eq!(take_back.await, StatusCode::OK);
}

fn rule_body(name: &str) -> Value {
    json!({ "name": name, "url": "https://hooks.example/arbiter", "jobId": null, "signingSecret": null })
}

impl World {
    /// Creates a notification rule as `actor` and returns its id.
    async fn rule(&self, actor: &Actor, name: &str) -> String {
        let (status, data) = self
            .send(Some(actor), Method::POST, "/api/v1/notification-rules", Some(rule_body(name)))
            .await;
        assert_eq!(status, StatusCode::OK, "create rule as setup");
        data["id"].as_str().expect("rule id").to_string()
    }
}

#[tokio::test]
async fn notification_rules_follow_roles_and_tenants() {
    let w = world().await;
    let rule = w.rule(&w.tenant_operator, "ops").await;
    let path = format!("/api/v1/notification-rules/{rule}");

    // Reading is for every role of the tenant.
    let (status, list) =
        w.send(Some(&w.tenant_viewer), Method::GET, "/api/v1/notification-rules", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(list.as_array().expect("a list").len(), 1);
    assert_eq!(
        w.status(&w.tenant_viewer, Method::GET, &format!("{path}/deliveries"), None).await,
        StatusCode::OK
    );

    // Changing a rule, deleting it and asking for a test are not for viewers.
    for (method, target, body) in [
        (Method::POST, "/api/v1/notification-rules".to_string(), Some(rule_body("mine"))),
        (Method::PATCH, path.clone(), Some(json!({ "enabled": false }))),
        (Method::POST, format!("{path}/test"), None),
        (Method::DELETE, path.clone(), None),
    ] {
        assert_eq!(
            w.status(&w.tenant_viewer, method.clone(), &target, body).await,
            StatusCode::FORBIDDEN,
            "{method} {target} as a viewer"
        );
    }

    // Another tenant neither sees the rule nor can act on it, and cannot tell it exists.
    let (_, theirs) = w
        .send(Some(&w.other_tenant_admin), Method::GET, "/api/v1/notification-rules", None)
        .await;
    assert!(theirs.as_array().expect("a list").is_empty());
    for (method, target, body) in [
        (Method::PATCH, path.clone(), Some(json!({ "enabled": false }))),
        (Method::POST, format!("{path}/test"), None),
        (Method::GET, format!("{path}/deliveries"), None),
        (Method::DELETE, path.clone(), None),
    ] {
        assert_eq!(
            w.status(&w.other_tenant_admin, method.clone(), &target, body).await,
            StatusCode::NOT_FOUND,
            "{method} {target} from another tenant"
        );
    }

    // A system user sees every tenant's rules.
    let (_, all) =
        w.send(Some(&w.system_viewer), Method::GET, "/api/v1/notification-rules", None).await;
    assert_eq!(all.as_array().expect("a list").len(), 1);

    // The operator who made it can test, edit and delete it.
    let (status, queued) =
        w.send(Some(&w.tenant_operator), Method::POST, &format!("{path}/test"), None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(queued["event"]["kind"], "test");
    assert_eq!(queued["state"], "pending");
    let (_, deliveries) =
        w.send(Some(&w.tenant_viewer), Method::GET, &format!("{path}/deliveries"), None).await;
    assert_eq!(deliveries.as_array().expect("a list").len(), 1);
    let (status, edited) = w
        .send(
            Some(&w.tenant_admin),
            Method::PATCH,
            &path,
            Some(json!({ "enabled": false, "signingSecret": "secret:hook" })),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(edited["enabled"], false);
    assert_eq!(edited["signingSecret"], "secret:hook");
    assert_eq!(edited["name"], "ops", "untouched");
    let (_, cleared) = w
        .send(Some(&w.tenant_admin), Method::PATCH, &path, Some(json!({ "signingSecret": null })))
        .await;
    assert_eq!(cleared["signingSecret"], Value::Null, "null clears, absent leaves");
    assert_eq!(cleared["enabled"], false);
    assert_eq!(w.status(&w.tenant_operator, Method::DELETE, &path, None).await, StatusCode::OK);
    assert_eq!(
        w.status(&w.tenant_operator, Method::DELETE, &path, None).await,
        StatusCode::NOT_FOUND
    );
}

#[tokio::test]
async fn a_notification_rule_is_checked_before_it_is_stored() {
    let w = world().await;
    let create = |body: Value| {
        w.status(&w.tenant_operator, Method::POST, "/api/v1/notification-rules", Some(body))
    };
    let with = |field: &str, value: Value| {
        let mut body = rule_body("checked");
        body[field] = value;
        body
    };

    assert_eq!(create(with("name", json!("  "))).await, StatusCode::BAD_REQUEST);
    for address in ["not a url", "ftp://files.example/x", "hooks.example/arbiter", "secret:"] {
        assert_eq!(create(with("url", json!(address))).await, StatusCode::BAD_REQUEST, "{address}");
    }
    // An address kept in a secret is named, not written out.
    assert_eq!(create(with("url", json!("secret:slack-hook"))).await, StatusCode::OK);
    // The signing key is never taken as plain text.
    assert_eq!(create(with("signingSecret", json!("hunter2"))).await, StatusCode::BAD_REQUEST);
    assert_eq!(create(with("signingSecret", json!("secret:hook-key"))).await, StatusCode::OK);

    // A rule can single out a job of its own tenant only.
    let own_job = w.job(&w.tenant_operator, "mine").await;
    let foreign_job = w.job(&w.other_tenant_admin, "theirs").await;
    assert_eq!(create(with("jobId", json!(own_job))).await, StatusCode::OK);
    assert_eq!(create(with("jobId", json!(foreign_job))).await, StatusCode::BAD_REQUEST);
    assert_eq!(create(with("jobId", json!(Uuid::new_v4()))).await, StatusCode::BAD_REQUEST);

    let rule = w.rule(&w.tenant_operator, "edited").await;
    let path = format!("/api/v1/notification-rules/{rule}");
    let edit = |body: Value| w.status(&w.tenant_operator, Method::PATCH, &path, Some(body));
    assert_eq!(edit(json!({ "url": "nope" })).await, StatusCode::BAD_REQUEST);
    assert_eq!(edit(json!({ "jobId": foreign_job })).await, StatusCode::BAD_REQUEST);
    assert_eq!(edit(json!({ "jobId": own_job })).await, StatusCode::OK);
    assert_eq!(edit(json!({ "jobId": null })).await, StatusCode::OK);
}
