//! The nodes of the cluster, and upgrades that are waiting on some of them.
//!
//! A node of a newer build does not apply a schema migration that would break nodes of
//! an older build while those are running (see `arbiter_store_pg::migrate`). It waits,
//! and while it waits it serves nothing: it has no schema to serve from. So the word has
//! to come from the nodes it is waiting for. This is where they pass it on: who waits,
//! for what, which nodes are in the way, and, for the platform owner, the way to let the
//! upgrade go ahead without stopping them first.

use axum::extract::State;
use axum::http::StatusCode;
use arbiter_core::{ALLOW_MIGRATION_SETTING, NODE_LIVE_SECS, NodeRecord, WorkerRecord};
use chrono::{DateTime, Duration, Utc};
use serde::{Deserialize, Serialize};
use ts_rs::TS;
use utoipa::ToSchema;
use uuid::Uuid;

use crate::auth::jwt::{AuthClaims, SystemAdminRequired};
use crate::extractors::ValidatedJson;
use crate::responses::ApiResponse;
use crate::state::AppState;

/// How long a node that is neither running nor waiting stays in the list.
const SHOW_STOPPED_FOR_HOURS: i64 = 24;

#[derive(Debug, Serialize, TS, ToSchema)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct NodesOverview {
    pub nodes: Vec<NodeRecord>,
    /// Nodes that are waiting to upgrade the database. Empty in the normal case.
    pub upgrades: Vec<WaitingUpgrade>,
}

/// A node of a newer build that holds a schema migration back.
#[derive(Debug, PartialEq, Eq, Serialize, TS, ToSchema)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct WaitingUpgrade {
    pub node_id: Uuid,
    pub node_name: String,
    pub hostname: String,
    /// The migration it holds back.
    pub migration: u32,
    /// The running nodes whose build does not know that migration.
    pub held_by: Vec<NodeInTheWay>,
    /// Whether the platform owner has allowed it to go ahead regardless. It then does so
    /// on its next try, within seconds.
    pub allowed: bool,
}

#[derive(Debug, PartialEq, Eq, Serialize, TS, ToSchema)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct NodeInTheWay {
    pub name: String,
    pub hostname: String,
    /// The newest migration its build knows. `None` for a build from before nodes
    /// recorded that.
    pub schema_version: Option<u32>,
}

#[derive(Debug, Deserialize, TS, ToSchema)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct AllowUpgradeRequest {
    /// The migration to let through, or `null` to take an allowance back.
    pub migration: Option<u32>,
}

/// Who is waiting and on whom, from what the registry and the worker records hold. The
/// same reading the waiting node makes for itself (`nodes_lacking` in the store): a
/// running node whose build lacks the migration is in the way, and so is a worker that
/// reports without an entry among the nodes, which is a build from before the registry.
pub(crate) fn waiting_upgrades(
    nodes: &[NodeRecord],
    workers: &[WorkerRecord],
    allowed: Option<u32>,
    now: DateTime<Utc>,
) -> Vec<WaitingUpgrade> {
    let fresh = now - Duration::seconds(NODE_LIVE_SECS as i64);
    let unrecorded: Vec<NodeInTheWay> = workers
        .iter()
        .filter(|w| w.last_seen > fresh && !nodes.iter().any(|n| n.id == w.id))
        .map(|w| NodeInTheWay {
            name: w.display_name.clone(),
            hostname: w.hostname.clone(),
            schema_version: None,
        })
        .collect();

    nodes
        .iter()
        .filter(|n| n.live)
        .filter_map(|n| n.waiting_migration.map(|migration| (n, migration)))
        .map(|(waiting, migration)| {
            let mut held_by: Vec<NodeInTheWay> = nodes
                .iter()
                .filter(|n| n.live && n.id != waiting.id && n.schema_version < migration)
                .map(|n| NodeInTheWay {
                    name: n.display_name.clone(),
                    hostname: n.hostname.clone(),
                    schema_version: Some(n.schema_version),
                })
                .collect();
            held_by.extend(unrecorded.iter().map(|w| NodeInTheWay {
                name: w.name.clone(),
                hostname: w.hostname.clone(),
                schema_version: None,
            }));
            WaitingUpgrade {
                node_id: waiting.id,
                node_name: waiting.display_name.clone(),
                hostname: waiting.hostname.clone(),
                migration,
                held_by,
                allowed: allowed == Some(migration),
            }
        })
        .collect()
}

async fn overview(state: &AppState) -> Result<NodesOverview, arbiter_core::ArbiterError> {
    let nodes = state.store.list_nodes().await?;
    let workers = state.store.list_workers().await?;
    let allowed = state
        .store
        .get_setting(ALLOW_MIGRATION_SETTING)
        .await?
        .and_then(|v| v.trim().parse::<u32>().ok());
    let now = Utc::now();
    let upgrades = waiting_upgrades(&nodes, &workers, allowed, now);
    let recent = now - Duration::hours(SHOW_STOPPED_FOR_HOURS);
    let nodes = nodes.into_iter().filter(|n| n.live || n.last_seen > recent).collect();
    Ok(NodesOverview { nodes, upgrades })
}

fn db_error<T: Serialize>(e: arbiter_core::ArbiterError) -> ApiResponse<T> {
    ApiResponse::error(StatusCode::INTERNAL_SERVER_ERROR, "db_error", e.to_string())
}

/// The nodes on record, running or lately stopped, and any upgrade that is waiting.
/// Open to every signed-in user: an upgrade that waits concerns whoever looks at the
/// cluster, and the list holds names and hosts, nothing of a tenant's.
#[utoipa::path(
    get,
    path = "/nodes",
    responses(
        (status = 200, body = ApiResponse<NodesOverview>)
    )
)]
#[axum::debug_handler]
pub async fn list_nodes(
    State(state): State<AppState>,
    AuthClaims(_claims): AuthClaims,
) -> Result<ApiResponse<NodesOverview>, StatusCode> {
    match overview(&state).await {
        Ok(view) => Ok(ApiResponse::ok(view, StatusCode::OK)),
        Err(e) => Ok(db_error(e)),
    }
}

/// Lets a waiting node apply its migration although nodes of an older build are running,
/// or takes that back. The older nodes are then working against a schema they were not
/// written for, which is the thing the wait exists to prevent: for when stopping them
/// first is not possible, or they are known not to matter.
#[utoipa::path(
    post,
    path = "/nodes/upgrade/allow",
    request_body = AllowUpgradeRequest,
    responses(
        (status = 200, body = ApiResponse<NodesOverview>),
        (status = 400, description = "No running node is waiting for that migration")
    )
)]
#[axum::debug_handler]
pub async fn allow_upgrade(
    State(state): State<AppState>,
    SystemAdminRequired(_claims): SystemAdminRequired,
    ValidatedJson(req): ValidatedJson<AllowUpgradeRequest>,
) -> Result<ApiResponse<NodesOverview>, StatusCode> {
    let value = match req.migration {
        Some(migration) => {
            let waiting = match overview(&state).await {
                Ok(view) => view.upgrades.iter().any(|u| u.migration == migration),
                Err(e) => return Ok(db_error(e)),
            };
            if !waiting {
                return Ok(ApiResponse::error(
                    StatusCode::BAD_REQUEST,
                    "not_waiting",
                    format!("No running node is waiting for schema migration {migration}"),
                ));
            }
            migration.to_string()
        }
        // The setting has no way to be removed; an empty value allows nothing.
        None => String::new(),
    };
    if let Err(e) = state.store.set_setting(ALLOW_MIGRATION_SETTING, &value).await {
        return Ok(db_error(e));
    }
    match overview(&state).await {
        Ok(view) => Ok(ApiResponse::ok(view, StatusCode::OK)),
        Err(e) => Ok(db_error(e)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn node(name: &str, schema_version: u32, waiting: Option<u32>, live: bool) -> NodeRecord {
        let now = Utc::now();
        NodeRecord {
            id: Uuid::new_v4(),
            display_name: name.to_string(),
            hostname: format!("{name}-host"),
            roles: "api".to_string(),
            build: "test".to_string(),
            schema_version,
            started_at: now,
            last_seen: now,
            stopped_at: None,
            waiting_migration: waiting,
            live,
        }
    }

    fn worker(name: &str, id: Uuid, seen_secs_ago: i64) -> WorkerRecord {
        WorkerRecord {
            id,
            display_name: name.to_string(),
            hostname: format!("{name}-host"),
            last_seen: Utc::now() - Duration::seconds(seen_secs_ago),
            capacity: 4,
            restart_count: 0,
            version: "test".to_string(),
        }
    }

    fn names(upgrade: &WaitingUpgrade) -> Vec<&str> {
        upgrade.held_by.iter().map(|n| n.name.as_str()).collect()
    }

    #[test]
    fn nothing_waits_in_a_cluster_of_one_build() {
        let nodes = [node("a", 3, None, true), node("b", 3, None, true)];
        assert!(waiting_upgrades(&nodes, &[], None, Utc::now()).is_empty());
    }

    #[test]
    fn a_waiting_node_is_held_by_the_running_nodes_that_lack_its_migration() {
        let nodes = [
            node("old", 3, None, true),
            node("stopped-old", 3, None, false),
            node("new", 5, Some(5), true),
            node("other-new", 5, Some(5), true),
            node("gone-new", 5, Some(5), false),
        ];
        let upgrades = waiting_upgrades(&nodes, &[], Some(5), Utc::now());
        assert_eq!(upgrades.len(), 2, "the two that are still there");
        assert_eq!(upgrades[0].node_name, "new");
        assert_eq!(names(&upgrades[0]), ["old"], "not the stopped one, not the other waiting one");
        assert!(upgrades[0].allowed);
        assert!(!waiting_upgrades(&nodes, &[], Some(4), Utc::now())[0].allowed, "another migration's allowance");
    }

    #[test]
    fn a_worker_that_reports_without_an_entry_among_the_nodes_is_in_the_way() {
        let recorded = node("old", 3, None, true);
        let nodes = [recorded.clone(), node("new", 5, Some(5), true)];
        let workers = [
            worker("old", recorded.id, 1),
            worker("ancient", Uuid::new_v4(), 1),
            worker("ancient-and-gone", Uuid::new_v4(), 600),
        ];
        let upgrades = waiting_upgrades(&nodes, &workers, None, Utc::now());
        assert_eq!(names(&upgrades[0]), ["old", "ancient"]);
        assert_eq!(upgrades[0].held_by[1].schema_version, None);
    }
}
