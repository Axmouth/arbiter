//! Shared, backend-agnostic conformance suite for the arbiter `Store` trait.
//!
//! The suite is a registry of [`Case`]s (data); a runner crosses every backend
//! with every applicable case. The runner and the per-backend [`BackendFactory`]
//! implementations live in `tests/conformance.rs` (that is where, for example,
//! Postgres is set up). Nothing here knows about a concrete backend.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

// `Store` brings its supertrait methods (ApiStore/JobStore/RunStore/WorkerStore)
// into scope for `dyn Store`, so only the trait and the data types are imported.
use arbiter_core::{
    DeliveryOutcome, DeliveryState, EventKind, NotificationRuleUpdate,
};
use arbiter_core::{
    ArbiterError, DbEngine, DEFAULT_TENANT_ID, ExecutableConfigSnapshotMeta, JobRunState, LogStream,
    MisfirePolicy, ResultStatus, RetryConfig, RunFilter, RunOutcome, RunnerConfig, Store,
    UserRole, WorkerRecord,
};
use arbiter_core::{JobRun, MAX_PREARM_SECS};
use chrono::{DateTime, Duration, Utc};
use futures::future::BoxFuture;
use uuid::Uuid;

/// An isolated store handle the suite exercises through the trait only.
pub type StoreRef = Arc<dyn Store + Send + Sync>;

/// One orthogonal property a backend may or may not provide. "Clustering" is two
/// axes on purpose: `MultiWorker` (concurrency correctness against one instance)
/// is independent of `MultiNode` (replication and failover across instances), so
/// single-node SQLite can run the bulk of the suite.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Capability {
    Durable,
    NativeUnique,
    MultiWorker,
    LeaderElection,
    MultiNode,
    Fencing,
    Retention,
}

/// What a backend promises to support. Drives which cases run vs are skipped.
#[derive(Debug, Clone, Copy)]
pub struct Capabilities {
    pub durable: bool,
    pub native_unique: bool,
    pub multi_worker: bool,
    pub leader_election: bool,
    pub multi_node: bool,
    pub fencing: bool,
    pub retention: bool,
}

impl Capabilities {
    pub fn has(&self, c: Capability) -> bool {
        match c {
            Capability::Durable => self.durable,
            Capability::NativeUnique => self.native_unique,
            Capability::MultiWorker => self.multi_worker,
            Capability::LeaderElection => self.leader_election,
            Capability::MultiNode => self.multi_node,
            Capability::Fencing => self.fencing,
            Capability::Retention => self.retention,
        }
    }

    pub fn satisfies(&self, needs: &[Capability]) -> bool {
        needs.iter().all(|c| self.has(*c))
    }
}

/// A handle to persistent storage that can be opened more than once, so durability
/// cases can write, drop the handle, reopen the same storage, and re-read.
#[async_trait::async_trait]
pub trait DurableHandle: Send + Sync {
    async fn open(&self) -> StoreRef;
}

/// A backend the suite can grade. Implemented once per store, in the test wiring,
/// where it also owns its resource lifecycle (container, temp dir, ...).
#[async_trait::async_trait]
pub trait BackendFactory: Send + Sync {
    fn name(&self) -> &'static str;
    fn capabilities(&self) -> Capabilities;

    /// A fresh, empty, isolated store.
    async fn fresh(&self) -> StoreRef;

    /// A reopenable handle to this backend's storage (durability group). Default:
    /// not durable, so durability cases are skipped.
    async fn durable_handle(&self) -> Option<Box<dyn DurableHandle>> {
        None
    }

    /// Two independent store handles onto the *same* backend instance (leadership
    /// group). Default: not available, so leadership cases are skipped.
    async fn paired(&self) -> Option<(StoreRef, StoreRef)> {
        None
    }
}

/// One behavioral case, expressed as data so the runner can cross it with backends.
pub struct Case {
    pub group: &'static str,
    pub name: &'static str,
    pub needs: &'static [Capability],
    pub run: fn(StoreRef) -> BoxFuture<'static, ()>,
}

/// The behavioral contract, as data. Add a case here and every capable backend
/// is graded against it automatically.
pub fn cases() -> Vec<Case> {
    vec![
        Case {
            group: "crud",
            name: "job_create_get",
            needs: &[],
            run: |s| Box::pin(crud_job_create_get(s)),
        },
        Case {
            group: "crud",
            name: "job_enable_disable_lists",
            needs: &[],
            run: |s| Box::pin(crud_job_enable_disable_lists(s)),
        },
        Case {
            group: "crud",
            name: "user_create_count",
            needs: &[],
            run: |s| Box::pin(crud_user_create_count(s)),
        },
        Case {
            group: "materialization",
            name: "insert_idempotent",
            needs: &[],
            run: |s| Box::pin(mat_insert_idempotent(s)),
        },
        Case {
            group: "materialization",
            name: "concurrent_insert_dedup",
            needs: &[Capability::MultiWorker],
            run: |s| Box::pin(mat_concurrent_dedup(s)),
        },
        Case {
            group: "claim",
            name: "only_due_runs_claimed",
            needs: &[],
            run: |s| Box::pin(claim_only_due(s)),
        },
        Case {
            group: "claim",
            name: "each_run_claimed_once",
            needs: &[Capability::MultiWorker],
            run: |s| Box::pin(claim_each_once(s)),
        },
        Case {
            group: "claim",
            name: "job_limit_holds_back_extra_runs",
            needs: &[],
            run: |s| Box::pin(claim_job_limit_holds_back_extra_runs(s)),
        },
        Case {
            group: "claim",
            name: "job_limit_above_one",
            needs: &[],
            run: |s| Box::pin(claim_job_limit_above_one(s)),
        },
        Case {
            group: "claim",
            name: "full_job_does_not_hold_up_others",
            needs: &[],
            run: |s| Box::pin(claim_full_job_does_not_hold_up_others(s)),
        },
        Case {
            group: "claim",
            name: "job_limit_slot_returns_on_retry_and_reclaim",
            needs: &[],
            run: |s| Box::pin(claim_job_limit_slot_returns(s)),
        },
        Case {
            group: "claim",
            name: "raised_job_limit_applies_to_waiting_runs",
            needs: &[],
            run: |s| Box::pin(claim_raised_job_limit(s)),
        },
        Case {
            group: "claim",
            name: "job_limit_holds_under_racing_workers",
            needs: &[Capability::MultiWorker],
            run: |s| Box::pin(claim_job_limit_under_race(s)),
        },
        Case {
            group: "state",
            name: "transition_to_succeeded",
            needs: &[],
            run: |s| Box::pin(state_transition(s)),
        },
        Case {
            group: "listing",
            name: "recent_runs_desc_and_filter",
            needs: &[],
            run: |s| Box::pin(listing_recent(s)),
        },
        Case {
            group: "listing",
            name: "get_run_by_id",
            needs: &[],
            run: |s| Box::pin(listing_get_run(s)),
        },
        Case {
            group: "listing",
            name: "filter_by_worker",
            needs: &[],
            run: |s| Box::pin(listing_filter_by_worker(s)),
        },
        Case {
            group: "listing",
            name: "before_cursor_direction",
            needs: &[],
            run: |s| Box::pin(listing_before_cursor(s)),
        },
        Case {
            group: "claim",
            name: "respects_limit",
            needs: &[],
            run: |s| Box::pin(claim_respects_limit(s)),
        },
        Case {
            group: "claim",
            name: "sets_worker_and_running",
            needs: &[],
            run: |s| Box::pin(claim_sets_worker_and_running(s)),
        },
        Case {
            group: "claim",
            name: "skips_disabled_job_runs",
            needs: &[],
            run: |s| Box::pin(claim_skips_disabled(s)),
        },
        Case {
            group: "reaper",
            name: "requeues_dead_worker_runs",
            needs: &[],
            run: |s| Box::pin(reaper_requeues_dead(s)),
        },
        Case {
            group: "reaper",
            name: "spares_live_worker_runs",
            needs: &[],
            run: |s| Box::pin(reaper_spares_live(s)),
        },
        Case {
            group: "state",
            name: "cancel_prevents_claim",
            needs: &[],
            run: |s| Box::pin(state_cancel_prevents_claim(s)),
        },
        Case {
            group: "state",
            name: "cancel_takes_only_queued_runs",
            needs: &[],
            run: |s| Box::pin(state_cancel_takes_only_queued(s)),
        },
        Case {
            group: "state",
            name: "adhoc_run_claimable",
            needs: &[],
            run: |s| Box::pin(state_adhoc_claimable(s)),
        },
        Case {
            group: "claim",
            name: "skips_deleted_job_runs",
            needs: &[],
            run: |s| Box::pin(claim_skips_deleted(s)),
        },
        Case {
            group: "claim",
            name: "orders_oldest_first",
            needs: &[],
            run: |s| Box::pin(claim_orders_oldest_first(s)),
        },
        Case {
            group: "claim",
            name: "next_claimable_at_earliest_enabled",
            needs: &[],
            run: |s| Box::pin(claim_next_claimable_at(s)),
        },
        Case {
            group: "reaper",
            name: "is_idempotent",
            needs: &[],
            run: |s| Box::pin(reaper_idempotent(s)),
        },
        Case {
            group: "reaper",
            name: "requeued_run_starts_with_clean_output",
            needs: &[],
            run: |s| Box::pin(reaper_requeued_run_clean_output(s)),
        },
        Case {
            group: "release",
            name: "hands_back_only_that_workers_runs",
            needs: &[],
            run: |s| Box::pin(release_only_that_worker(s)),
        },
        Case {
            group: "release",
            name: "released_run_starts_again_clean",
            needs: &[],
            run: |s| Box::pin(release_run_starts_again_clean(s)),
        },
        Case {
            group: "nodes",
            name: "a_reporting_node_is_on_record_as_running",
            needs: &[],
            run: |s| Box::pin(nodes_reporting_is_running(s)),
        },
        Case {
            group: "nodes",
            name: "a_stopped_node_is_out_at_once_and_back_when_it_reports",
            needs: &[],
            run: |s| Box::pin(nodes_stop_and_return(s)),
        },
        Case {
            group: "prearm",
            name: "run_within_its_lead_is_armed",
            needs: &[],
            run: |s| Box::pin(prearm_run_within_lead_is_armed(s)),
        },
        Case {
            group: "prearm",
            name: "due_run_of_a_job_with_a_lead_starts_running",
            needs: &[],
            run: |s| Box::pin(prearm_due_run_starts_running(s)),
        },
        Case {
            group: "prearm",
            name: "armed_run_starts_for_its_worker_only",
            needs: &[],
            run: |s| Box::pin(prearm_starts_for_its_worker_only(s)),
        },
        Case {
            group: "prearm",
            name: "armed_run_counts_against_the_job_limit",
            needs: &[],
            run: |s| Box::pin(prearm_counts_against_job_limit(s)),
        },
        Case {
            group: "prearm",
            name: "unarm_puts_the_run_back",
            needs: &[],
            run: |s| Box::pin(prearm_unarm_puts_run_back(s)),
        },
        Case {
            group: "prearm",
            name: "cancelled_armed_run_does_not_start",
            needs: &[],
            run: |s| Box::pin(prearm_cancelled_does_not_start(s)),
        },
        Case {
            group: "prearm",
            name: "armed_run_of_a_disabled_job_is_not_started",
            needs: &[],
            run: |s| Box::pin(prearm_disabled_job_not_started(s)),
        },
        Case {
            group: "prearm",
            name: "armed_run_of_a_deleted_job_is_not_started",
            needs: &[],
            run: |s| Box::pin(prearm_deleted_job_not_started(s)),
        },
        Case {
            group: "prearm",
            name: "armed_run_of_a_dead_worker_is_requeued",
            needs: &[],
            run: |s| Box::pin(prearm_dead_worker_requeued(s)),
        },
        Case {
            group: "prearm",
            name: "release_hands_back_armed_runs",
            needs: &[],
            run: |s| Box::pin(prearm_release_hands_back(s)),
        },
        Case {
            group: "prearm",
            name: "next_claimable_is_ahead_by_the_lead",
            needs: &[],
            run: |s| Box::pin(prearm_next_claimable_ahead(s)),
        },
        Case {
            group: "prearm",
            name: "lead_is_bounded",
            needs: &[],
            run: |s| Box::pin(prearm_lead_is_bounded(s)),
        },
        Case {
            group: "listing",
            name: "after_cursor_direction",
            needs: &[],
            run: |s| Box::pin(listing_after_cursor(s)),
        },
        Case {
            group: "listing",
            name: "filter_by_state",
            needs: &[],
            run: |s| Box::pin(listing_filter_by_state(s)),
        },
        Case {
            group: "listing",
            name: "count_by_state",
            needs: &[],
            run: |s| Box::pin(listing_count_by_state(s)),
        },
        Case {
            group: "worker",
            name: "lookup_after_insert",
            needs: &[],
            run: |s| Box::pin(worker_lookup_after_insert(s)),
        },
        Case {
            group: "worker",
            name: "incr_restart_count",
            needs: &[],
            run: |s| Box::pin(worker_incr_restart_count(s)),
        },
        Case {
            group: "worker",
            name: "list_registered",
            needs: &[],
            run: |s| Box::pin(worker_list_registered(s)),
        },
        Case {
            group: "state",
            name: "failed_records_exit_and_error",
            needs: &[],
            run: |s| Box::pin(state_failed_records_exit_and_error(s)),
        },
        Case {
            group: "claim",
            name: "claimed_run_not_double_claimed",
            needs: &[],
            run: |s| Box::pin(claim_claimed_run_not_double_claimed(s)),
        },
        Case {
            group: "reaper",
            name: "ignores_queued_runs",
            needs: &[],
            run: |s| Box::pin(reaper_ignores_queued_runs(s)),
        },
        Case {
            group: "materialization",
            name: "distinct_jobs_independent",
            needs: &[],
            run: |s| Box::pin(mat_distinct_jobs_independent(s)),
        },
        Case {
            group: "crud",
            name: "update_job",
            needs: &[],
            run: |s| Box::pin(crud_update_job(s)),
        },
        Case {
            group: "crud",
            name: "update_user",
            needs: &[],
            run: |s| Box::pin(crud_update_user(s)),
        },
        Case {
            group: "notify",
            name: "failed_run_queues_one_delivery_per_matching_rule",
            needs: &[],
            run: |s| Box::pin(notify_failed_run_queues(s)),
        },
        Case {
            group: "notify",
            name: "only_a_final_failure_is_an_event",
            needs: &[],
            run: |s| Box::pin(notify_only_final_failure(s)),
        },
        Case {
            group: "notify",
            name: "claim_counts_the_try_and_hides_it_for_the_lease",
            needs: &[],
            run: |s| Box::pin(notify_claim_and_lease(s)),
        },
        Case {
            group: "notify",
            name: "outcomes_retry_deliver_and_give_up",
            needs: &[],
            run: |s| Box::pin(notify_outcomes(s)),
        },
        Case {
            group: "notify",
            name: "rules_are_scoped_and_editable",
            needs: &[],
            run: |s| Box::pin(notify_rules_crud(s)),
        },
        Case {
            group: "notify",
            name: "deleting_a_rule_closes_what_was_waiting",
            needs: &[],
            run: |s| Box::pin(notify_delete_closes_pending(s)),
        },
        Case {
            group: "notify",
            name: "test_goes_to_one_rule_even_when_disabled",
            needs: &[],
            run: |s| Box::pin(notify_test_delivery(s)),
        },
        Case {
            group: "notify",
            name: "racing_claims_take_each_delivery_once",
            needs: &[Capability::MultiWorker],
            run: |s| Box::pin(notify_racing_claims(s)),
        },
        Case {
            group: "notify",
            name: "events_are_pruned_with_their_deliveries",
            needs: &[Capability::Retention],
            run: |s| Box::pin(notify_pruned(s)),
        },
        Case {
            group: "retention",
            name: "prunes_old_terminal_runs",
            needs: &[Capability::Retention],
            run: |s| Box::pin(retention_prunes_old_terminal(s)),
        },
        Case {
            group: "retention",
            name: "spares_active_runs",
            needs: &[Capability::Retention],
            run: |s| Box::pin(retention_spares_active(s)),
        },
        Case {
            group: "settings",
            name: "set_get_roundtrip",
            needs: &[],
            run: |s| Box::pin(settings_set_get(s)),
        },
        Case {
            group: "settings",
            name: "set_overwrites",
            needs: &[],
            run: |s| Box::pin(settings_overwrite(s)),
        },
        Case {
            group: "settings",
            name: "list_returns_all",
            needs: &[],
            run: |s| Box::pin(settings_list(s)),
        },
        Case {
            group: "claim",
            name: "carries_shell_snapshot",
            needs: &[],
            run: |s| Box::pin(claim_carries_shell_snapshot(s)),
        },
        Case {
            group: "claim",
            name: "shell_timeout_reaches_the_run",
            needs: &[],
            run: |s| Box::pin(claim_shell_timeout_reaches_the_run(s)),
        },
        Case {
            group: "claim",
            name: "carries_http_snapshot",
            needs: &[],
            run: |s| Box::pin(claim_carries_http_snapshot(s)),
        },
        Case {
            group: "claim",
            name: "carries_python_snapshot",
            needs: &[],
            run: |s| Box::pin(claim_carries_python_snapshot(s)),
        },
        Case {
            group: "claim",
            name: "carries_node_snapshot",
            needs: &[],
            run: |s| Box::pin(claim_carries_node_snapshot(s)),
        },
        Case {
            group: "env",
            name: "set_get_roundtrip",
            needs: &[],
            run: |s| Box::pin(env_set_get_roundtrip(s)),
        },
        Case {
            group: "env",
            name: "set_replaces_all",
            needs: &[],
            run: |s| Box::pin(env_set_replaces_all(s)),
        },
        Case {
            group: "claim",
            name: "carries_env_snapshot",
            needs: &[],
            run: |s| Box::pin(claim_carries_env_snapshot(s)),
        },
        Case {
            group: "outcome",
            name: "records_result_and_status",
            needs: &[],
            run: |s| Box::pin(outcome_records_result(s)),
        },
        Case {
            group: "outcome",
            name: "records_structured_error",
            needs: &[],
            run: |s| Box::pin(outcome_records_error(s)),
        },
        Case {
            group: "retry",
            name: "reschedule_requeues_with_attempt",
            needs: &[],
            run: |s| Box::pin(retry_reschedule_requeues(s)),
        },
        Case {
            group: "secrets",
            name: "upsert_get_roundtrip",
            needs: &[],
            run: |s| Box::pin(secrets_roundtrip(s)),
        },
        Case {
            group: "secrets",
            name: "upsert_replaces_by_name",
            needs: &[],
            run: |s| Box::pin(secrets_replace(s)),
        },
        Case {
            group: "secrets",
            name: "delete_removes",
            needs: &[],
            run: |s| Box::pin(secrets_delete(s)),
        },
        Case {
            group: "secrets",
            name: "kek_version_and_share_roundtrip",
            needs: &[],
            run: |s| Box::pin(secrets_kek_roundtrip(s)),
        },
        Case {
            group: "secrets",
            name: "node_key_roundtrip",
            needs: &[],
            run: |s| Box::pin(secrets_node_key(s)),
        },
        Case {
            group: "secrets",
            name: "rewrap_and_retire",
            needs: &[],
            run: |s| Box::pin(secrets_rewrap_and_retire(s)),
        },
        Case {
            group: "secrets",
            name: "ack_and_delete_shares",
            needs: &[],
            run: |s| Box::pin(secrets_ack_and_delete_shares(s)),
        },
        Case {
            group: "logs",
            name: "append_read_size",
            needs: &[],
            run: |s| Box::pin(logs_append_read_size(s)),
        },
        Case {
            group: "logs",
            name: "pruned_with_run",
            needs: &[],
            run: |s| Box::pin(logs_pruned_with_run(s)),
        },
        Case {
            group: "secrets",
            name: "isolated_per_tenant",
            needs: &[],
            run: |s| Box::pin(secrets_tenant_isolation(s)),
        },
        Case {
            group: "tenant",
            name: "create_get_list",
            needs: &[],
            run: |s| Box::pin(tenant_create_get_list(s)),
        },
        Case {
            group: "tenant",
            name: "user_carries_tenant_scope",
            needs: &[],
            run: |s| Box::pin(tenant_user_scope(s)),
        },
        Case {
            group: "tenant",
            name: "jobs_and_runs_scoped",
            needs: &[],
            run: |s| Box::pin(tenant_job_scoping(s)),
        },
        Case {
            group: "config",
            name: "create_get_list",
            needs: &[],
            run: |s| Box::pin(config_create_get_list(s)),
        },
        Case {
            group: "config",
            name: "list_ordered_by_name",
            needs: &[],
            run: |s| Box::pin(config_list_ordered(s)),
        },
        Case {
            group: "config",
            name: "partial_update_preserves_others",
            needs: &[],
            run: |s| Box::pin(config_partial_update(s)),
        },
        Case {
            group: "config",
            name: "delete_soft_removes",
            needs: &[],
            run: |s| Box::pin(config_delete_soft_removes(s)),
        },
        Case {
            group: "config",
            name: "scoped_by_tenant",
            needs: &[],
            run: |s| Box::pin(config_scoped_by_tenant(s)),
        },
        Case {
            group: "config",
            name: "target_unique_within_a_tenant",
            needs: &[],
            run: |s| Box::pin(config_target_unique_within_a_tenant(s)),
        },
        Case {
            group: "config",
            name: "deleted_target_can_be_added_again",
            needs: &[],
            run: |s| Box::pin(config_deleted_target_can_be_added_again(s)),
        },
    ]
}

/// A durability case: receives a reopenable handle instead of a single store.
pub struct DurableCase {
    pub group: &'static str,
    pub name: &'static str,
    pub run: fn(Box<dyn DurableHandle>) -> BoxFuture<'static, ()>,
}

/// Cases that require reopening storage. Run only for backends whose
/// `durable_handle()` is `Some`.
pub fn durable_cases() -> Vec<DurableCase> {
    vec![
        DurableCase {
            group: "durability",
            name: "definitions_survive_reopen",
            run: |h| Box::pin(durability_definitions_survive(h)),
        },
        DurableCase {
            group: "durability",
            name: "inflight_run_recoverable",
            run: |h| Box::pin(durability_inflight_run_recoverable(h)),
        },
    ]
}

/// A leadership case: receives two handles to the same backend instance.
pub struct LeadershipCase {
    pub group: &'static str,
    pub name: &'static str,
    pub run: fn((StoreRef, StoreRef)) -> BoxFuture<'static, ()>,
}

/// Cases that need two nodes against one backend. Run only when `paired()` is `Some`.
pub fn leadership_cases() -> Vec<LeadershipCase> {
    vec![
        LeadershipCase {
            group: "leadership",
            name: "single_leader_among_two",
            run: |p| Box::pin(leadership_single_leader(p)),
        },
        LeadershipCase {
            group: "leadership",
            name: "stable_across_calls",
            run: |p| Box::pin(leadership_stable_across_calls(p)),
        },
    ]
}

// --- helpers ---

fn shell() -> RunnerConfig {
    RunnerConfig::Shell {
        command: "echo hi".to_string(),
        working_dir: None,
        timeout_sec: None,
    }
}

/// The concurrency limit of [`seed_job`].
const SEED_JOB_CONCURRENCY: u32 = 1000;

/// An enabled job that allows `max` of its runs in progress at once, with `runs` due runs
/// one second apart. Returns the job and the run times, oldest first. Times are whole
/// seconds so that they compare equal after a round trip through either backend.
async fn seed_limited_job(
    store: &StoreRef,
    name: &str,
    max: u32,
    runs: usize,
    oldest_secs_ago: i64,
) -> (Uuid, Vec<DateTime<Utc>>) {
    let job = store
        .create_job(
            DEFAULT_TENANT_ID,
            name,
            Some("* * * * *".to_string()),
            shell(),
            max,
            MisfirePolicy::RunImmediately,
            RetryConfig::default(),
        )
        .await
        .expect("create_job");
    store.enable_job(job.id).await.expect("enable_job");
    let first = DateTime::from_timestamp(Utc::now().timestamp() - oldest_secs_ago, 0)
        .expect("timestamp in range");
    let mut times = Vec::with_capacity(runs);
    for i in 0..runs {
        let ts = first + Duration::seconds(i as i64);
        assert!(ts < Utc::now(), "seeded runs must be due");
        store
            .insert_job_run_if_missing(job.id, ts)
            .await
            .expect("insert run");
        times.push(ts);
    }
    (job.id, times)
}

async fn finish(store: &StoreRef, run: Uuid) {
    store
        .finalize_run(
            run,
            JobRunState::Succeeded,
            RunOutcome {
                status: Some(ResultStatus::Success),
                exit_code: Some(0),
                ..Default::default()
            },
        )
        .await
        .expect("finalize_run");
}

async fn running_count(store: &StoreRef, job: Uuid) -> usize {
    store
        .list_recent_runs(None, None, None, Some(job), None, None)
        .await
        .expect("list_recent_runs")
        .iter()
        .filter(|r| matches!(r.state, JobRunState::Running))
        .count()
}

// ---- nodes: the registry every node reports to ----

fn node_info(name: &str) -> arbiter_core::NodeInfo {
    arbiter_core::NodeInfo {
        id: Uuid::new_v4(),
        display_name: name.to_string(),
        hostname: "host-1".to_string(),
        roles: "api,scheduler".to_string(),
        build: "test".to_string(),
    }
}

async fn node_on_record(store: &StoreRef, id: Uuid) -> arbiter_core::NodeRecord {
    store
        .list_nodes()
        .await
        .expect("list_nodes")
        .into_iter()
        .find(|n| n.id == id)
        .expect("the node is on record")
}

// A node is on record from its first report, whatever its roles, with the newest
// migration its build knows. Reporting again changes what it says about itself and not
// when it started.
async fn nodes_reporting_is_running(store: StoreRef) {
    let mut me = node_info("first");
    store.report_node(&me).await.expect("report_node");
    let first = node_on_record(&store, me.id).await;
    assert_eq!((first.display_name.as_str(), first.roles.as_str()), ("first", "api,scheduler"));
    assert!(first.live);
    assert!(first.schema_version >= 3, "the migration that added the registry, at least");
    assert_eq!((first.stopped_at, first.waiting_migration), (None, None));

    me.roles = "api".to_string();
    store.report_node(&me).await.expect("report_node");
    let again = node_on_record(&store, me.id).await;
    assert_eq!(again.roles, "api");
    assert_eq!(again.started_at, first.started_at);
    assert!(again.last_seen >= first.last_seen);

    let other = node_info("second");
    store.report_node(&other).await.expect("report_node");
    assert_eq!(store.list_nodes().await.expect("list_nodes").len(), 2);
}

async fn nodes_stop_and_return(store: StoreRef) {
    let me = node_info("comes-and-goes");
    store.report_node(&me).await.expect("report_node");
    let started = node_on_record(&store, me.id).await.started_at;

    store.mark_node_stopped(me.id).await.expect("mark_node_stopped");
    let stopped = node_on_record(&store, me.id).await;
    assert!(!stopped.live, "out of the way without waiting for its last report to age");
    assert!(stopped.stopped_at.is_some());

    store.report_node(&me).await.expect("report_node");
    let back = node_on_record(&store, me.id).await;
    assert!(back.live);
    assert_eq!(back.stopped_at, None);
    assert!(back.started_at >= started, "a node that comes back has started anew");

    // Stopping a node nobody knows is not an error: there is nothing to take out.
    store.mark_node_stopped(Uuid::new_v4()).await.expect("mark_node_stopped");
}

// ---- prearm: runs claimed ahead of their time ----

/// A whole-second time `secs` from now (negative = ago), so that it compares equal after
/// a round trip through either backend.
fn at_secs(secs: i64) -> DateTime<Utc> {
    DateTime::from_timestamp(Utc::now().timestamp() + secs, 0).expect("timestamp in range")
}

/// An enabled job whose runs may be claimed `lead` seconds ahead, `max` at a time.
async fn seed_prearm_job(store: &StoreRef, name: &str, max: u32, lead: u32) -> Uuid {
    let job = store
        .create_job(
            DEFAULT_TENANT_ID,
            name,
            Some("* * * * *".to_string()),
            shell(),
            max,
            MisfirePolicy::RunImmediately,
            RetryConfig::default(),
        )
        .await
        .expect("create_job");
    store.enable_job(job.id).await.expect("enable_job");
    store.set_job_prearm(job.id, lead).await.expect("set_job_prearm");
    job.id
}

async fn add_run(store: &StoreRef, job: Uuid, at: DateTime<Utc>) {
    store.insert_job_run_if_missing(job, at).await.expect("insert run");
}

async fn run_now(store: &StoreRef, id: Uuid) -> JobRun {
    store.get_run(id, None).await.expect("get_run").expect("run exists")
}

/// Seeds a job with a lead and one run inside it, has a new worker claim it, and returns
/// the job, the worker and the armed run.
async fn seed_armed(store: &StoreRef, name: &str) -> (Uuid, Uuid, JobRun) {
    let job = seed_prearm_job(store, name, SEED_JOB_CONCURRENCY, 25).await;
    add_run(store, job, at_secs(12)).await;
    let worker = seed_worker(store).await;
    let mut claimed = store.claim_job_runs(worker, 10).await.expect("claim");
    assert_eq!(claimed.len(), 1, "the run inside the lead is claimed");
    let run = claimed.remove(0);
    assert!(matches!(run.state, JobRunState::Armed), "claimed ahead, so armed: {:?}", run.state);
    (job, worker, run)
}

// A run inside its job's lead is handed out ahead of its time, armed and not started. One
// further ahead, and one of a job without a lead, stay where they are.
async fn prearm_run_within_lead_is_armed(store: StoreRef) {
    let job = seed_prearm_job(&store, "with-lead", SEED_JOB_CONCURRENCY, 20).await;
    assert_eq!(store.get_job(job, None).await.expect("get_job").prearm_secs, 20);
    let inside = at_secs(10);
    add_run(&store, job, inside).await;
    add_run(&store, job, at_secs(50)).await;
    let plain = seed_job(&store, Some("* * * * *"), true).await;
    assert_eq!(store.get_job(plain, None).await.expect("get_job").prearm_secs, 0);
    add_run(&store, plain, at_secs(10)).await;

    let worker = seed_worker(&store).await;
    let claimed = store.claim_job_runs(worker, 10).await.expect("claim");
    assert_eq!(claimed.len(), 1, "only the run inside its job's lead");
    let run = &claimed[0];
    assert_eq!((run.job_id, run.scheduled_for), (job, inside));
    assert!(matches!(run.state, JobRunState::Armed));
    assert_eq!(run.worker_id, Some(worker));
    assert!(run.started_at.is_none(), "an armed run has not started");
    assert!(run.snapshot.is_some(), "it comes with what the worker needs to prepare");

    let stored = run_now(&store, run.id).await;
    assert!(matches!(stored.state, JobRunState::Armed));
    assert!(stored.started_at.is_none());

    let counts = store
        .count_runs(&RunFilter { by_job_id: Some(job), ..Default::default() })
        .await
        .expect("count_runs");
    assert_eq!((counts.queued, counts.armed, counts.running), (1, 1, 0));

    assert!(store.claim_job_runs(worker, 10).await.expect("claim").is_empty(), "claimed once");
}

// The lead only matters to runs that are not due yet.
async fn prearm_due_run_starts_running(store: StoreRef) {
    let job = seed_prearm_job(&store, "late", SEED_JOB_CONCURRENCY, 20).await;
    add_run(&store, job, at_secs(-5)).await;
    let worker = seed_worker(&store).await;
    let claimed = store.claim_job_runs(worker, 10).await.expect("claim");
    assert_eq!(claimed.len(), 1);
    assert!(matches!(claimed[0].state, JobRunState::Running));
    assert!(claimed[0].started_at.is_some());
    assert!(
        !store.start_armed_run(claimed[0].id, worker).await.expect("start"),
        "there is nothing armed to start"
    );
}

async fn prearm_starts_for_its_worker_only(store: StoreRef) {
    let (_job, worker, run) = seed_armed(&store, "start").await;
    let other = seed_worker(&store).await;
    assert!(!store.start_armed_run(run.id, other).await.expect("start"), "not the other worker's");
    assert!(matches!(run_now(&store, run.id).await.state, JobRunState::Armed));

    assert!(store.start_armed_run(run.id, worker).await.expect("start"));
    let started = run_now(&store, run.id).await;
    assert!(matches!(started.state, JobRunState::Running));
    assert!(started.started_at.is_some());
    assert_eq!(started.worker_id, Some(worker));

    assert!(!store.start_armed_run(run.id, worker).await.expect("start"), "started once");
    assert!(!store.unarm_run(run.id, worker).await.expect("unarm"), "a started run is not given back");
}

// An armed run holds a place of its job from the moment it is claimed, and a running one
// keeps the next from being armed.
async fn prearm_counts_against_job_limit(store: StoreRef) {
    let job = seed_prearm_job(&store, "one-at-a-time-ahead", 1, 25).await;
    let late = at_secs(-5);
    let soon = at_secs(10);
    add_run(&store, job, late).await;
    add_run(&store, job, soon).await;
    let worker = seed_worker(&store).await;

    let first = store.claim_job_runs(worker, 10).await.expect("claim");
    assert_eq!(first.len(), 1, "the due run; the next waits for it");
    assert_eq!(first[0].scheduled_for, late);
    assert!(store.claim_job_runs(worker, 10).await.expect("claim").is_empty());

    finish(&store, first[0].id).await;
    let second = store.claim_job_runs(worker, 10).await.expect("claim");
    assert_eq!(second.len(), 1);
    assert_eq!(second[0].scheduled_for, soon);
    assert!(matches!(second[0].state, JobRunState::Armed));

    add_run(&store, job, at_secs(12)).await;
    let other = seed_worker(&store).await;
    assert!(
        store.claim_job_runs(other, 10).await.expect("claim").is_empty(),
        "the armed run holds the job's one place"
    );
}

async fn prearm_unarm_puts_run_back(store: StoreRef) {
    let (_job, worker, run) = seed_armed(&store, "give-back").await;
    let other = seed_worker(&store).await;
    assert!(!store.unarm_run(run.id, other).await.expect("unarm"), "not the other worker's");

    assert!(store.unarm_run(run.id, worker).await.expect("unarm"));
    let back = run_now(&store, run.id).await;
    assert!(matches!(back.state, JobRunState::Queued));
    assert_eq!(back.worker_id, None);
    assert_eq!(back.attempt, run.attempt, "giving back is not an attempt");
    assert!(!store.unarm_run(run.id, worker).await.expect("unarm"), "given back once");
    assert!(!store.start_armed_run(run.id, worker).await.expect("start"), "no longer this worker's");

    let again = store.claim_job_runs(other, 10).await.expect("claim");
    assert_eq!(again.len(), 1, "another worker can take it");
    assert_eq!(again[0].id, run.id);
    assert_eq!(again[0].worker_id, Some(other));
}

async fn prearm_cancelled_does_not_start(store: StoreRef) {
    let (_job, worker, run) = seed_armed(&store, "cancel").await;
    store.cancel_run(run.id).await.expect("an armed run can be cancelled");
    assert!(!store.start_armed_run(run.id, worker).await.expect("start"));
    assert!(!store.unarm_run(run.id, worker).await.expect("unarm"));
    assert!(matches!(run_now(&store, run.id).await.state, JobRunState::Cancelled));
}

// A job disabled while one of its runs is armed: the run is not started. What becomes of
// it differs as it does for queued runs: store-pg removes the upcoming runs of a job when
// it is disabled, store-sqlite keeps them. Where the run is kept it stays armed until the
// worker gives it back, and then waits in the queue like any run of a disabled job.
async fn prearm_disabled_job_not_started(store: StoreRef) {
    let (job, worker, run) = seed_armed(&store, "disabled").await;
    store.disable_job(job).await.expect("disable_job");
    assert!(!store.start_armed_run(run.id, worker).await.expect("start"));
    if let Some(kept) = store.get_run(run.id, None).await.expect("get_run") {
        assert!(matches!(kept.state, JobRunState::Armed));
        assert!(store.unarm_run(run.id, worker).await.expect("unarm"));
        assert!(matches!(run_now(&store, run.id).await.state, JobRunState::Queued));
    }
    assert!(store.claim_job_runs(worker, 10).await.expect("claim").is_empty());
}

async fn prearm_deleted_job_not_started(store: StoreRef) {
    let (job, worker, run) = seed_armed(&store, "deleted").await;
    store.delete_job(job).await.expect("delete_job");
    assert!(!store.start_armed_run(run.id, worker).await.expect("start"));
}

async fn prearm_dead_worker_requeued(store: StoreRef) {
    let (_job, worker, run) = seed_armed(&store, "dead-worker").await;
    set_last_seen(&store, worker, Utc::now() - Duration::seconds(3600)).await;
    assert_eq!(store.reclaim_dead_workers_jobs(1).await.expect("reclaim"), 1);
    let back = run_now(&store, run.id).await;
    assert!(matches!(back.state, JobRunState::Queued));
    assert_eq!(back.worker_id, None);
    assert!(
        !store.start_armed_run(run.id, worker).await.expect("start"),
        "the worker it was taken from cannot start it"
    );
}

async fn prearm_release_hands_back(store: StoreRef) {
    let (_job, worker, run) = seed_armed(&store, "release").await;
    assert_eq!(store.release_worker_runs(worker).await.expect("release"), 1);
    assert!(matches!(run_now(&store, run.id).await.state, JobRunState::Queued));
}

// A worker sleeping until the next run has to wake when the run can be claimed, not when
// it is due.
async fn prearm_next_claimable_ahead(store: StoreRef) {
    let job = seed_prearm_job(&store, "wake-early", SEED_JOB_CONCURRENCY, 20).await;
    let due = at_secs(45);
    add_run(&store, job, due).await;
    let plain = seed_job(&store, Some("* * * * *"), true).await;
    add_run(&store, plain, at_secs(30)).await;
    assert_eq!(
        store.next_claimable_at().await.expect("next_claimable_at"),
        Some(due - Duration::seconds(20)),
        "the run with a lead comes first, though it is due later"
    );
}

async fn prearm_lead_is_bounded(store: StoreRef) {
    let job = seed_job(&store, Some("* * * * *"), true).await;
    store.set_job_prearm(job, MAX_PREARM_SECS).await.expect("the longest lead");
    assert!(store.set_job_prearm(job, MAX_PREARM_SECS + 1).await.is_err(), "beyond it");
    assert_eq!(store.get_job(job, None).await.expect("get_job").prearm_secs, MAX_PREARM_SECS);
    assert!(
        matches!(store.set_job_prearm(Uuid::new_v4(), 5).await, Err(ArbiterError::NotFound(_))),
        "an unknown job"
    );
}

/// Create a job and (optionally) enable it. Materialization requires an enabled
/// job, so cases that insert runs seed with `enabled = true`.
async fn seed_job(store: &StoreRef, cron: Option<&str>, enabled: bool) -> Uuid {
    let job = store
        .create_job(DEFAULT_TENANT_ID, 
            "seed-job",
            cron.map(|c| c.to_string()),
            shell(),
            // High enough that the limit never decides a case that is about something
            // else. The `job_limit_*` cases set their own.
            SEED_JOB_CONCURRENCY,
            MisfirePolicy::RunImmediately,
            RetryConfig::default(),
        )
        .await
        .expect("create_job");
    if enabled {
        store.enable_job(job.id).await.expect("enable_job");
    }
    job.id
}

/// Register a worker so claims (which set `job_runs.worker_id`, an FK to `workers`)
/// have a valid owner.
async fn seed_worker(store: &StoreRef) -> Uuid {
    let id = Uuid::new_v4();
    store
        .insert_worker(id, "test-worker", "localhost", "test", 0)
        .await
        .expect("insert_worker");
    id
}

/// Drive a worker's `last_seen` directly (heartbeat writes the supplied value), so
/// liveness/reaper cases control time through data instead of sleeping.
async fn set_last_seen(store: &StoreRef, id: Uuid, last_seen: DateTime<Utc>) {
    let rec = WorkerRecord {
        id,
        display_name: "test-worker".to_string(),
        hostname: "localhost".to_string(),
        last_seen,
        capacity: 1,
        restart_count: 0,
        version: "test".to_string(),
    };
    store.heartbeat(&rec).await.expect("heartbeat");
}

// --- cases ---

async fn crud_job_create_get(store: StoreRef) {
    let job = store
        .create_job(DEFAULT_TENANT_ID, "alpha", None, shell(), 3, MisfirePolicy::RunImmediately, RetryConfig::default())
        .await
        .expect("create_job");
    let got = store.get_job(job.id, None).await.expect("get_job");
    assert_eq!(got.id, job.id);
    assert_eq!(got.name, "alpha");
    assert_eq!(got.max_concurrency, 3);
}

async fn crud_job_enable_disable_lists(store: StoreRef) {
    let job = store
        .create_job(DEFAULT_TENANT_ID, 
            "beta",
            Some("* * * * *".to_string()),
            shell(),
            1,
            MisfirePolicy::RunImmediately,
            RetryConfig::default(),
        )
        .await
        .expect("create_job");

    store.enable_job(job.id).await.expect("enable_job");
    let enabled = store
        .list_enabled_cron_jobs()
        .await
        .expect("list_enabled_cron_jobs");
    assert!(
        enabled.iter().any(|j| j.id == job.id),
        "enabled cron job should be listed"
    );

    store.disable_job(job.id).await.expect("disable_job");
    let enabled = store
        .list_enabled_cron_jobs()
        .await
        .expect("list_enabled_cron_jobs");
    assert!(
        !enabled.iter().any(|j| j.id == job.id),
        "disabled job should not be listed as enabled"
    );

    let all = store.list_jobs(None).await.expect("list_jobs");
    assert!(
        all.iter().any(|j| j.id == job.id),
        "job should still exist in the full listing"
    );
}

async fn crud_user_create_count(store: StoreRef) {
    assert_eq!(
        store.count_users().await.expect("count_users"),
        0,
        "a fresh store has no users"
    );
    store
        .create_user("admin", "hash", UserRole::Admin, None)
        .await
        .expect("create_user");
    assert_eq!(store.count_users().await.expect("count_users"), 1);

    let user = store
        .get_user_by_username("admin")
        .await
        .expect("get_user_by_username");
    assert_eq!(user.username, "admin");
    assert!(matches!(user.role, UserRole::Admin));
}

async fn mat_insert_idempotent(store: StoreRef) {
    let job = seed_job(&store, Some("* * * * *"), true).await;
    let ts = Utc::now() - Duration::seconds(10);

    assert!(
        store
            .insert_job_run_if_missing(job, ts)
            .await
            .expect("insert_job_run_if_missing"),
        "first insert should create the run"
    );
    assert!(
        !store
            .insert_job_run_if_missing(job, ts)
            .await
            .expect("insert_job_run_if_missing"),
        "duplicate (job, scheduled_for) should be a no-op"
    );

    let runs = store
        .list_recent_runs(None, None, None, Some(job), None, None)
        .await
        .expect("list_recent_runs");
    assert_eq!(runs.len(), 1);
}

async fn mat_concurrent_dedup(store: StoreRef) {
    let job = seed_job(&store, Some("* * * * *"), true).await;
    let ts = Utc::now() - Duration::seconds(10);

    let mut handles = Vec::new();
    for _ in 0..8 {
        let s = store.clone();
        handles.push(tokio::spawn(async move {
            s.insert_job_run_if_missing(job, ts)
                .await
                .expect("insert_job_run_if_missing")
        }));
    }

    let mut inserted = 0;
    for h in handles {
        if h.await.expect("join") {
            inserted += 1;
        }
    }
    assert_eq!(inserted, 1, "exactly one concurrent insert should win");

    let runs = store
        .list_recent_runs(None, None, None, Some(job), None, None)
        .await
        .expect("list_recent_runs");
    assert_eq!(runs.len(), 1, "only one run row should exist");
}

async fn claim_next_claimable_at(store: StoreRef) {
    // Nothing queued.
    assert!(
        store
            .next_claimable_at()
            .await
            .expect("next_claimable_at")
            .is_none(),
        "no queued runs -> None"
    );

    let job = seed_job(&store, Some("* * * * *"), true).await;
    let earlier = Utc::now() + Duration::seconds(30);
    let later = Utc::now() + Duration::seconds(600);
    store
        .insert_job_run_if_missing(job, later)
        .await
        .expect("insert later");
    store
        .insert_job_run_if_missing(job, earlier)
        .await
        .expect("insert earlier");

    let next = store
        .next_claimable_at()
        .await
        .expect("next_claimable_at")
        .expect("present");
    assert!(
        (next - earlier).num_seconds().abs() <= 1,
        "returns the earliest queued run time"
    );

    // A disabled job's runs are not claimable, so they do not move the floor earlier.
    let disabled = seed_job(&store, Some("* * * * *"), false).await;
    store
        .insert_job_run_if_missing(disabled, Utc::now() - Duration::seconds(5))
        .await
        .expect("insert disabled");
    let next2 = store
        .next_claimable_at()
        .await
        .expect("next_claimable_at")
        .expect("present");
    assert!(
        (next2 - earlier).num_seconds().abs() <= 1,
        "a disabled job's run is excluded"
    );
}

async fn claim_only_due(store: StoreRef) {
    let job = seed_job(&store, Some("* * * * *"), true).await;
    let due = Utc::now() - Duration::seconds(60);
    let not_yet = Utc::now() + Duration::seconds(3600);
    store
        .insert_job_run_if_missing(job, due)
        .await
        .expect("insert due run");
    store
        .insert_job_run_if_missing(job, not_yet)
        .await
        .expect("insert future run");

    let worker = seed_worker(&store).await;
    let claimed = store
        .claim_job_runs(worker, 10)
        .await
        .expect("claim_job_runs");
    assert_eq!(claimed.len(), 1, "only the due run should be claimable");
    assert!(
        claimed[0].scheduled_for <= Utc::now(),
        "claimed run must be due"
    );
}

async fn claim_each_once(store: StoreRef) {
    let job = seed_job(&store, Some("* * * * *"), true).await;
    let n = 50usize;
    for i in 0..n {
        let ts = Utc::now() - Duration::seconds((i + 1) as i64);
        store
            .insert_job_run_if_missing(job, ts)
            .await
            .expect("insert run");
    }

    // Many workers race to claim the same pool of due runs.
    let mut handles = Vec::new();
    for _ in 0..8 {
        let s = store.clone();
        let wid = seed_worker(&store).await;
        handles.push(tokio::spawn(async move {
            s.claim_job_runs(wid, n as u32)
                .await
                .expect("claim_job_runs")
        }));
    }

    let mut claimed = Vec::new();
    for h in handles {
        claimed.extend(h.await.expect("join"));
    }

    let ids: HashSet<Uuid> = claimed.iter().map(|r| r.id).collect();
    assert_eq!(ids.len(), claimed.len(), "a run was claimed by two workers");
    assert_eq!(
        claimed.len(),
        n,
        "every due run should be claimed exactly once"
    );
}

// A job set to one run at a time: of three due runs only the oldest starts, the others
// wait, and each finished run lets the next oldest start.
async fn claim_job_limit_holds_back_extra_runs(store: StoreRef) {
    let (job, times) = seed_limited_job(&store, "one-at-a-time", 1, 3, 100).await;
    let worker = seed_worker(&store).await;

    let first = store.claim_job_runs(worker, 10).await.expect("claim");
    assert_eq!(first.len(), 1, "one run starts, two wait");
    assert_eq!(first[0].scheduled_for, times[0], "the oldest run goes first");

    let none = store.claim_job_runs(worker, 10).await.expect("claim");
    assert!(none.is_empty(), "nothing more while that run is in progress");
    // A second worker is held to the same limit.
    let other_worker = seed_worker(&store).await;
    let none = store.claim_job_runs(other_worker, 10).await.expect("claim");
    assert!(none.is_empty(), "the limit is the job's, not the worker's");

    finish(&store, first[0].id).await;
    let second = store.claim_job_runs(other_worker, 10).await.expect("claim");
    assert_eq!(second.len(), 1, "a finished run frees the slot for one more");
    assert_eq!(second[0].scheduled_for, times[1], "waiting runs keep their order");
    assert_eq!(running_count(&store, job).await, 1);
}

// A limit above one admits that many and no more, counting runs already in progress.
async fn claim_job_limit_above_one(store: StoreRef) {
    let (job, times) = seed_limited_job(&store, "two-at-a-time", 2, 5, 100).await;
    let worker = seed_worker(&store).await;

    let first = store.claim_job_runs(worker, 10).await.expect("claim");
    let mut got: Vec<_> = first.iter().map(|r| r.scheduled_for).collect();
    got.sort();
    assert_eq!(got, times[..2], "the two oldest runs start");

    finish(&store, first[0].id).await;
    let next = store.claim_job_runs(worker, 10).await.expect("claim");
    assert_eq!(next.len(), 1, "one slot was free, so one more starts");
    assert_eq!(next[0].scheduled_for, times[2]);
    assert_eq!(running_count(&store, job).await, 2);
}

// Runs that wait for their own job's limit must not use up the caller's claim limit:
// another job's run that is due later still starts.
async fn claim_full_job_does_not_hold_up_others(store: StoreRef) {
    let (busy, busy_times) = seed_limited_job(&store, "backlog", 1, 4, 100).await;
    let (other, other_times) = seed_limited_job(&store, "newer", 1, 1, 10).await;
    let worker = seed_worker(&store).await;

    // A claim limit of two, with four older runs of the first job ahead of the other job.
    let claimed = store.claim_job_runs(worker, 2).await.expect("claim");
    assert_eq!(claimed.len(), 2, "one run of each job");
    let of = |job: Uuid| claimed.iter().find(|r| r.job_id == job).map(|r| r.scheduled_for);
    assert_eq!(of(busy), Some(busy_times[0]));
    assert_eq!(of(other), Some(other_times[0]));

    // With the first job full, a later run of a third job is still the next one taken.
    let (third, third_times) = seed_limited_job(&store, "third", 1, 1, 5).await;
    let claimed = store.claim_job_runs(worker, 1).await.expect("claim");
    assert_eq!(claimed.len(), 1);
    assert_eq!(claimed[0].job_id, third);
    assert_eq!(claimed[0].scheduled_for, third_times[0]);
}

// A run that leaves the running state without finishing gives its slot back: one put off
// for a retry, and one taken back from a worker that stopped reporting.
async fn claim_job_limit_slot_returns(store: StoreRef) {
    let (job, times) = seed_limited_job(&store, "slot-returns", 1, 2, 100).await;
    let worker = seed_worker(&store).await;

    let first = store.claim_job_runs(worker, 10).await.expect("claim");
    assert_eq!(first.len(), 1);
    store
        .reschedule_for_retry(
            first[0].id,
            2,
            Utc::now() + Duration::seconds(3600),
            RunOutcome {
                status: Some(ResultStatus::Retryable),
                error: Some("transient".into()),
                error_media_type: Some("text/plain".into()),
                ..Default::default()
            },
        )
        .await
        .expect("reschedule_for_retry");
    let second = store.claim_job_runs(worker, 10).await.expect("claim");
    assert_eq!(second.len(), 1, "a run waiting for its retry does not hold the slot");
    assert_eq!(second[0].scheduled_for, times[1]);

    // The worker stops reporting. Its run goes back to the queue and may start elsewhere.
    set_last_seen(&store, worker, Utc::now() - Duration::seconds(3600)).await;
    let requeued = store.reclaim_dead_workers_jobs(60).await.expect("reclaim");
    assert_eq!(requeued, 1);
    assert_eq!(running_count(&store, job).await, 0);
    let other_worker = seed_worker(&store).await;
    let third = store.claim_job_runs(other_worker, 10).await.expect("claim");
    assert_eq!(third.len(), 1, "the reclaimed run starts again, alone");
    assert_eq!(third[0].id, second[0].id);
}

// The limit is read at claim time, so raising it lets waiting runs start at once.
async fn claim_raised_job_limit(store: StoreRef) {
    let (job, _) = seed_limited_job(&store, "raised", 1, 4, 100).await;
    let worker = seed_worker(&store).await;
    assert_eq!(store.claim_job_runs(worker, 10).await.expect("claim").len(), 1);

    store
        .update_job(job, None, None, None, Some(3), None, None)
        .await
        .expect("update_job");
    let more = store.claim_job_runs(worker, 10).await.expect("claim");
    assert_eq!(more.len(), 2, "two more fit under a limit of three");
    assert_eq!(running_count(&store, job).await, 3);

    // Lowering it stops nothing that is in progress, and admits nothing until enough
    // runs have finished.
    store
        .update_job(job, None, None, None, Some(1), None, None)
        .await
        .expect("update_job");
    finish(&store, more[0].id).await;
    assert!(store.claim_job_runs(worker, 10).await.expect("claim").is_empty());
    assert_eq!(running_count(&store, job).await, 2);
}

// Many workers claim at the same moment, while older runs of the same jobs keep arriving
// (as a misfire backfill or a retry coming due would add them). Two claims that read the
// queue at different moments then see different oldest runs for a job, which is the case
// a check of the run's state alone does not cover: each would start its own run under a
// count of zero. Several jobs at once keep each claim open long enough for that to happen
// in practice. However the claims interleave, no job has more runs in progress than its
// limit.
async fn claim_job_limit_under_race(store: StoreRef) {
    let mut jobs = Vec::new();
    for i in 0..12 {
        let (job, times) = seed_limited_job(&store, &format!("raced-{i}"), 1, 2, 100).await;
        jobs.push((job, times[0]));
    }
    let mut workers = Vec::new();
    for _ in 0..8 {
        workers.push(seed_worker(&store).await);
    }

    for round in 0..4 {
        let mut handles = Vec::new();
        for (i, wid) in workers.iter().copied().enumerate() {
            let s = store.clone();
            handles.push(tokio::spawn(async move {
                // Staggered starts: workers in step all read the same queue and pick the
                // same runs, which hides the case this is after.
                tokio::time::sleep(std::time::Duration::from_millis(2 * i as u64)).await;
                let mut mine = Vec::new();
                for _ in 0..5 {
                    mine.extend(s.claim_job_runs(wid, 30).await.expect("claim_job_runs"));
                    tokio::task::yield_now().await;
                }
                mine
            }));
        }
        // One run per job per pass, each older than everything that job has queued.
        let arrivals = {
            let s = store.clone();
            let jobs = jobs.clone();
            tokio::spawn(async move {
                for pass in 1..=2 {
                    for (job, oldest) in &jobs {
                        let ts = *oldest - Duration::seconds(round * 2 + pass);
                        s.insert_job_run_if_missing(*job, ts).await.expect("insert run");
                    }
                }
            })
        };

        let mut claimed = Vec::new();
        for h in handles {
            claimed.extend(h.await.expect("join"));
        }
        arrivals.await.expect("join");
        // Nothing finished during the round, so the runs in progress now are every run
        // started in it: a count above the limit means the limit was passed at some point.
        for (job, _) in &jobs {
            assert!(
                running_count(&store, *job).await <= 1,
                "round {round}: a job set to one run at a time has more in progress"
            );
        }
        // Workers that find a job taken by another claim skip it, so a round may leave
        // some jobs idle. One uncontended claim starts the rest.
        claimed.extend(store.claim_job_runs(workers[0], 30).await.expect("claim"));
        for (job, _) in &jobs {
            assert_eq!(running_count(&store, *job).await, 1, "round {round}");
        }
        assert_eq!(claimed.len(), jobs.len(), "round {round}: one run started per job");
        for run in claimed {
            finish(&store, run.id).await;
        }
    }
}

async fn state_transition(store: StoreRef) {
    let job = seed_job(&store, Some("* * * * *"), true).await;
    let ts = Utc::now() - Duration::seconds(30);
    store
        .insert_job_run_if_missing(job, ts)
        .await
        .expect("insert run");

    let worker = seed_worker(&store).await;
    let claimed = store
        .claim_job_runs(worker, 1)
        .await
        .expect("claim_job_runs");
    assert_eq!(claimed.len(), 1);
    let run = claimed[0].clone();
    assert!(
        matches!(run.state, JobRunState::Running),
        "claiming should move the run to running"
    );

    store
        .finalize_run(
            run.id,
            JobRunState::Succeeded,
            RunOutcome {
                status: Some(ResultStatus::Success),
                exit_code: Some(0),
                result: Some("out".into()),
                result_media_type: Some("text/plain".into()),
                ..Default::default()
            },
        )
        .await
        .expect("finalize_run");

    let runs = store
        .list_recent_runs(None, None, None, Some(job), None, None)
        .await
        .expect("list_recent_runs");
    let updated = runs.iter().find(|r| r.id == run.id).expect("run present");
    assert!(matches!(updated.state, JobRunState::Succeeded));
    assert_eq!(updated.exit_code, Some(0));
}

async fn listing_recent(store: StoreRef) {
    let job = seed_job(&store, Some("* * * * *"), true).await;
    for i in 0..3 {
        let ts = Utc::now() - Duration::seconds((i + 1) as i64);
        store
            .insert_job_run_if_missing(job, ts)
            .await
            .expect("insert run");
    }

    let all = store
        .list_recent_runs(None, None, None, Some(job), None, None)
        .await
        .expect("list_recent_runs");
    assert_eq!(all.len(), 3);
    for w in all.windows(2) {
        assert!(
            w[0].scheduled_for >= w[1].scheduled_for,
            "runs should be newest-first"
        );
    }

    let limited = store
        .list_recent_runs(Some(2), None, None, Some(job), None, None)
        .await
        .expect("list_recent_runs");
    assert_eq!(limited.len(), 2, "limit should cap the result count");
}

async fn listing_get_run(store: StoreRef) {
    let job = seed_job(&store, Some("* * * * *"), true).await;
    store
        .insert_job_run_if_missing(job, Utc::now() - Duration::seconds(1))
        .await
        .expect("insert run");
    let run = store
        .list_recent_runs(None, None, None, Some(job), None, None)
        .await
        .expect("list")
        .pop()
        .expect("one run");

    // System scope reads it back by id.
    let got = store
        .get_run(run.id, None)
        .await
        .expect("get_run")
        .expect("present");
    assert_eq!(got.id, run.id);
    assert_eq!(got.job_id, job);

    // A foreign tenant scope cannot see it; a missing id is None.
    assert!(
        store
            .get_run(run.id, Some(Uuid::new_v4()))
            .await
            .expect("get_run scoped")
            .is_none(),
        "another tenant cannot read the run"
    );
    assert!(
        store
            .get_run(Uuid::new_v4(), None)
            .await
            .expect("get_run missing")
            .is_none(),
        "missing run is None"
    );
}

async fn listing_filter_by_worker(store: StoreRef) {
    let job = seed_job(&store, Some("* * * * *"), true).await;
    for i in 0..3 {
        store
            .insert_job_run_if_missing(job, Utc::now() - Duration::seconds((i + 1) as i64))
            .await
            .expect("insert run");
    }
    let worker = seed_worker(&store).await;
    let claimed = store
        .claim_job_runs(worker, 2)
        .await
        .expect("claim_job_runs");
    assert_eq!(claimed.len(), 2);

    let by_worker = store
        .list_recent_runs(None, None, None, None, Some(worker), None)
        .await
        .expect("list_recent_runs");
    assert_eq!(by_worker.len(), 2, "should list only this worker's runs");
    assert!(by_worker.iter().all(|r| r.worker_id == Some(worker)));
}

async fn listing_before_cursor(store: StoreRef) {
    let job = seed_job(&store, Some("* * * * *"), true).await;
    for i in 0..3 {
        store
            .insert_job_run_if_missing(job, Utc::now() - Duration::seconds((i + 1) as i64))
            .await
            .expect("insert run");
    }

    let before_future = store
        .list_recent_runs(
            Some(100),
            Some(Utc::now() + Duration::seconds(3600)),
            None,
            Some(job),
            None,
            None,
        )
        .await
        .expect("list_recent_runs");
    assert_eq!(
        before_future.len(),
        3,
        "before=future should return all runs"
    );

    let before_past = store
        .list_recent_runs(
            Some(100),
            Some(Utc::now() - Duration::seconds(3600)),
            None,
            Some(job),
            None,
            None,
        )
        .await
        .expect("list_recent_runs");
    assert!(
        before_past.is_empty(),
        "before=past should exclude newer runs"
    );
}

async fn claim_respects_limit(store: StoreRef) {
    let job = seed_job(&store, Some("* * * * *"), true).await;
    for i in 0..10 {
        store
            .insert_job_run_if_missing(job, Utc::now() - Duration::seconds((i + 1) as i64))
            .await
            .expect("insert run");
    }
    let worker = seed_worker(&store).await;
    let claimed = store
        .claim_job_runs(worker, 3)
        .await
        .expect("claim_job_runs");
    assert_eq!(
        claimed.len(),
        3,
        "claim must not exceed the requested limit"
    );
}

async fn claim_sets_worker_and_running(store: StoreRef) {
    let job = seed_job(&store, Some("* * * * *"), true).await;
    store
        .insert_job_run_if_missing(job, Utc::now() - Duration::seconds(10))
        .await
        .expect("insert run");
    let worker = seed_worker(&store).await;
    let claimed = store
        .claim_job_runs(worker, 1)
        .await
        .expect("claim_job_runs");
    assert_eq!(claimed.len(), 1);
    assert_eq!(
        claimed[0].worker_id,
        Some(worker),
        "claim must stamp the owner"
    );
    assert!(matches!(claimed[0].state, JobRunState::Running));
}

async fn claim_skips_disabled(store: StoreRef) {
    // The enabled gate lives at claim time, not at insert: a run can exist for a
    // job that is later disabled, but it must not be handed to a worker.
    let job = seed_job(&store, Some("* * * * *"), true).await;
    store
        .insert_job_run_if_missing(job, Utc::now() - Duration::seconds(10))
        .await
        .expect("insert run");
    store.disable_job(job).await.expect("disable_job");

    let worker = seed_worker(&store).await;
    let claimed = store
        .claim_job_runs(worker, 10)
        .await
        .expect("claim_job_runs");
    assert!(
        claimed.is_empty(),
        "runs of a disabled job must not be claimed"
    );
}

async fn reaper_requeues_dead(store: StoreRef) {
    let job = seed_job(&store, Some("* * * * *"), true).await;
    store
        .insert_job_run_if_missing(job, Utc::now() - Duration::seconds(30))
        .await
        .expect("insert run");

    let worker = seed_worker(&store).await;
    let claimed = store
        .claim_job_runs(worker, 1)
        .await
        .expect("claim_job_runs");
    assert_eq!(claimed.len(), 1);

    // The worker goes silent: backdate its heartbeat instead of waiting.
    set_last_seen(&store, worker, Utc::now() - Duration::seconds(3600)).await;
    let requeued = store
        .reclaim_dead_workers_jobs(1)
        .await
        .expect("reclaim_dead_workers_jobs");
    assert_eq!(
        requeued, 1,
        "a dead worker's running run should be requeued"
    );

    // And it must be claimable again by a live worker.
    let worker2 = seed_worker(&store).await;
    let again = store
        .claim_job_runs(worker2, 1)
        .await
        .expect("claim_job_runs");
    assert_eq!(again.len(), 1, "requeued run should be claimable again");
}

// A requeued run executes again under the same attempt number, and its output is keyed by
// run, attempt and sequence. Output left from the execution that was cut short would sit
// under the same keys, and the new execution's first chunks would be dropped as duplicates.
async fn reaper_requeued_run_clean_output(store: StoreRef) {
    let job = seed_job(&store, Some("* * * * *"), true).await;
    store
        .insert_job_run_if_missing(job, Utc::now() - Duration::seconds(30))
        .await
        .expect("insert run");
    let worker = seed_worker(&store).await;
    let first = store.claim_job_runs(worker, 1).await.expect("claim");
    let run = first[0].id;
    store.append_run_log(run, 1, 0, LogStream::Stdout, "first try, line 1").await.expect("append");
    store.append_run_log(run, 1, 1, LogStream::Stdout, "first try, line 2").await.expect("append");

    set_last_seen(&store, worker, Utc::now() - Duration::seconds(3600)).await;
    assert_eq!(store.reclaim_dead_workers_jobs(60).await.expect("reclaim"), 1);
    assert!(
        store.read_run_log(run, 1, None, 10).await.expect("read").is_empty(),
        "the cut-short execution leaves no output behind"
    );

    let other = seed_worker(&store).await;
    let again = store.claim_job_runs(other, 1).await.expect("claim");
    assert_eq!(again[0].id, run);
    assert_eq!(again[0].attempt, 1, "a requeue is not a retry");
    store.append_run_log(run, 1, 0, LogStream::Stdout, "second try").await.expect("append");
    let log = store.read_run_log(run, 1, None, 10).await.expect("read");
    assert_eq!(log.len(), 1);
    assert_eq!(log[0].content, "second try", "the new execution's output is what is kept");
}

// A stopping worker hands back its own running runs and nothing else: not another
// worker's, not finished ones, not ones still queued.
async fn release_only_that_worker(store: StoreRef) {
    let job = seed_job(&store, Some("* * * * *"), true).await;
    for i in 1..=4 {
        store
            .insert_job_run_if_missing(job, Utc::now() - Duration::seconds(i * 10))
            .await
            .expect("insert run");
    }
    let stopping = seed_worker(&store).await;
    let staying = seed_worker(&store).await;
    let mine = store.claim_job_runs(stopping, 2).await.expect("claim");
    let theirs = store.claim_job_runs(staying, 1).await.expect("claim");
    assert_eq!((mine.len(), theirs.len()), (2, 1));
    finish(&store, mine[0].id).await;

    assert_eq!(
        store.release_worker_runs(stopping).await.expect("release"),
        1,
        "one run of the stopping worker was still in progress"
    );
    assert_eq!(store.release_worker_runs(stopping).await.expect("release"), 0, "nothing left");

    let state_of = |id: Uuid| {
        let store = store.clone();
        async move { store.get_run(id, None).await.expect("get_run").expect("run exists") }
    };
    let finished = state_of(mine[0].id).await;
    assert!(matches!(finished.state, JobRunState::Succeeded), "a finished run stays finished");
    let released = state_of(mine[1].id).await;
    assert!(matches!(released.state, JobRunState::Queued));
    assert!(released.worker_id.is_none(), "a released run belongs to no worker");
    assert!(released.started_at.is_none());
    let other = state_of(theirs[0].id).await;
    assert!(matches!(other.state, JobRunState::Running), "another worker's run is untouched");
    assert_eq!(other.worker_id, Some(staying));
}

// A released run is due at once, frees its job's slot, and starts again from nothing.
async fn release_run_starts_again_clean(store: StoreRef) {
    let (job, times) = seed_limited_job(&store, "handed-back", 1, 2, 100).await;
    let stopping = seed_worker(&store).await;
    let first = store.claim_job_runs(stopping, 10).await.expect("claim");
    assert_eq!(first.len(), 1);
    let run = first[0].id;
    store.append_run_log(run, 1, 0, LogStream::Stdout, "before the stop").await.expect("append");

    assert_eq!(store.release_worker_runs(stopping).await.expect("release"), 1);
    assert_eq!(running_count(&store, job).await, 0);
    assert!(store.read_run_log(run, 1, None, 10).await.expect("read").is_empty());

    let next = seed_worker(&store).await;
    let again = store.claim_job_runs(next, 10).await.expect("claim");
    assert_eq!(again.len(), 1, "the job's one slot is free again");
    assert_eq!(again[0].id, run, "the released run is the oldest, so it goes first");
    assert_eq!(again[0].scheduled_for, times[0]);
    assert_eq!(again[0].attempt, 1, "being handed back is not a retry");
}

async fn reaper_spares_live(store: StoreRef) {
    let job = seed_job(&store, Some("* * * * *"), true).await;
    store
        .insert_job_run_if_missing(job, Utc::now() - Duration::seconds(30))
        .await
        .expect("insert run");

    let worker = seed_worker(&store).await; // last_seen = now (fresh)
    let claimed = store
        .claim_job_runs(worker, 1)
        .await
        .expect("claim_job_runs");
    assert_eq!(claimed.len(), 1);

    let requeued = store
        .reclaim_dead_workers_jobs(3600)
        .await
        .expect("reclaim_dead_workers_jobs");
    assert_eq!(requeued, 0, "a live worker's run must not be reclaimed");
}

async fn state_cancel_prevents_claim(store: StoreRef) {
    let job = seed_job(&store, Some("* * * * *"), true).await;
    store
        .insert_job_run_if_missing(job, Utc::now() - Duration::seconds(10))
        .await
        .expect("insert run");

    let runs = store
        .list_recent_runs(None, None, None, Some(job), None, None)
        .await
        .expect("list_recent_runs");
    assert_eq!(runs.len(), 1);
    store.cancel_run(runs[0].id).await.expect("cancel_run");

    let worker = seed_worker(&store).await;
    let claimed = store
        .claim_job_runs(worker, 10)
        .await
        .expect("claim_job_runs");
    assert!(claimed.is_empty(), "a cancelled run must not be claimable");
}

async fn state_cancel_takes_only_queued(store: StoreRef) {
    let job = seed_job(&store, Some("* * * * *"), true).await;
    store
        .insert_job_run_if_missing(job, Utc::now() - Duration::seconds(10))
        .await
        .expect("insert run");
    let worker = seed_worker(&store).await;
    let claimed = store
        .claim_job_runs(worker, 10)
        .await
        .expect("claim_job_runs");
    assert_eq!(claimed.len(), 1, "the run is claimed, so it is running");
    let run = claimed[0].id;

    assert!(
        store.cancel_run(run).await.is_err(),
        "a running run cannot be cancelled"
    );
    let after = store
        .get_run(run, None)
        .await
        .expect("get_run")
        .expect("the run exists");
    assert!(
        matches!(after.state, JobRunState::Running),
        "the refused cancel left the run running"
    );
    assert!(
        store.cancel_run(Uuid::new_v4()).await.is_err(),
        "cancelling a run that does not exist is an error"
    );
}

// The shell runner's timeout is stored with the job, survives an edit, and is in the
// snapshot a worker executes from. A timeout that is lost anywhere on that path is a
// command that runs without limit.
async fn claim_shell_timeout_reaches_the_run(store: StoreRef) {
    let with_timeout = |secs: u32| RunnerConfig::Shell {
        command: "echo hi".to_string(),
        working_dir: None,
        timeout_sec: Some(secs),
    };
    let timeout_of = |cfg: &RunnerConfig| match cfg {
        RunnerConfig::Shell { timeout_sec, .. } => *timeout_sec,
        other => panic!("expected a shell runner, got {}", other.type_of_str()),
    };

    let job = store
        .create_job(
            DEFAULT_TENANT_ID,
            "limited",
            Some("* * * * *".to_string()),
            with_timeout(7),
            1,
            MisfirePolicy::RunImmediately,
            RetryConfig::default(),
        )
        .await
        .expect("create_job");
    assert_eq!(timeout_of(&job.runner_cfg), Some(7), "returned by create");
    let got = store.get_job(job.id, None).await.expect("get_job");
    assert_eq!(timeout_of(&got.runner_cfg), Some(7), "read back");

    let updated = store
        .update_job(job.id, None, None, Some(with_timeout(9)), None, None, None)
        .await
        .expect("update_job");
    assert_eq!(timeout_of(&updated.runner_cfg), Some(9), "after an edit");
    let listed = store.list_jobs(None).await.expect("list_jobs");
    let in_list = listed.iter().find(|j| j.id == job.id).expect("listed");
    assert_eq!(timeout_of(&in_list.runner_cfg), Some(9), "in the job list");

    store.enable_job(job.id).await.expect("enable_job");
    store
        .insert_job_run_if_missing(job.id, Utc::now() - Duration::seconds(10))
        .await
        .expect("insert run");
    let worker = seed_worker(&store).await;
    let claimed = store.claim_job_runs(worker, 10).await.expect("claim_job_runs");
    assert_eq!(claimed.len(), 1);
    match &claimed[0].snapshot.as_ref().expect("snapshot").meta {
        ExecutableConfigSnapshotMeta::Shell { timeout_sec, .. } => {
            assert_eq!(*timeout_sec, Some(9), "in the snapshot the worker runs from")
        }
        other => panic!("expected a Shell snapshot, got {}", other.type_of_str()),
    }
}

async fn state_adhoc_claimable(store: StoreRef) {
    let job = seed_job(&store, None, true).await;
    let run = store.create_adhoc_run(job).await.expect("create_adhoc_run");
    assert!(matches!(run.state, JobRunState::Queued));

    let worker = seed_worker(&store).await;
    let claimed = store
        .claim_job_runs(worker, 10)
        .await
        .expect("claim_job_runs");
    assert!(
        claimed.iter().any(|r| r.id == run.id),
        "an ad-hoc run should be claimable"
    );
}

async fn claim_skips_deleted(store: StoreRef) {
    let job = seed_job(&store, Some("* * * * *"), true).await;
    store
        .insert_job_run_if_missing(job, Utc::now() - Duration::seconds(10))
        .await
        .expect("insert run");
    store.delete_job(job).await.expect("delete_job");

    let worker = seed_worker(&store).await;
    let claimed = store
        .claim_job_runs(worker, 10)
        .await
        .expect("claim_job_runs");
    assert!(
        claimed.is_empty(),
        "runs of a soft-deleted job must not be claimed"
    );
}

async fn claim_orders_oldest_first(store: StoreRef) {
    let job = seed_job(&store, Some("* * * * *"), true).await;
    let old = Utc::now() - Duration::seconds(100);
    let newer = Utc::now() - Duration::seconds(10);
    store
        .insert_job_run_if_missing(job, newer)
        .await
        .expect("insert newer");
    store
        .insert_job_run_if_missing(job, old)
        .await
        .expect("insert old");

    let worker = seed_worker(&store).await;
    let claimed = store
        .claim_job_runs(worker, 1)
        .await
        .expect("claim_job_runs");
    assert_eq!(claimed.len(), 1);
    assert!(
        claimed[0].scheduled_for < Utc::now() - Duration::seconds(50),
        "claim should take the oldest due run first"
    );
}

async fn reaper_idempotent(store: StoreRef) {
    let job = seed_job(&store, Some("* * * * *"), true).await;
    store
        .insert_job_run_if_missing(job, Utc::now() - Duration::seconds(30))
        .await
        .expect("insert run");
    let worker = seed_worker(&store).await;
    store
        .claim_job_runs(worker, 1)
        .await
        .expect("claim_job_runs");
    set_last_seen(&store, worker, Utc::now() - Duration::seconds(3600)).await;

    assert_eq!(
        store
            .reclaim_dead_workers_jobs(1)
            .await
            .expect("reclaim_dead_workers_jobs"),
        1
    );
    assert_eq!(
        store
            .reclaim_dead_workers_jobs(1)
            .await
            .expect("reclaim_dead_workers_jobs"),
        0,
        "a second reclaim should be a no-op"
    );
}

/// Seeds one job with four due runs and drives them to one succeeded, one failed, one
/// running and one queued. Returns the job id.
async fn seed_runs_in_each_state(store: &StoreRef) -> Uuid {
    let job = seed_job(store, Some("* * * * *"), true).await;
    for i in 0..4 {
        store
            .insert_job_run_if_missing(job, Utc::now() - Duration::seconds((i + 1) as i64))
            .await
            .expect("insert run");
    }
    let worker = seed_worker(store).await;
    let claimed = store.claim_job_runs(worker, 3).await.expect("claim_job_runs");
    assert_eq!(claimed.len(), 3);
    store
        .finalize_run(
            claimed[0].id,
            JobRunState::Succeeded,
            RunOutcome { status: Some(ResultStatus::Success), ..Default::default() },
        )
        .await
        .expect("finalize succeeded");
    store
        .finalize_run(
            claimed[1].id,
            JobRunState::Failed,
            RunOutcome { status: Some(ResultStatus::Failed), ..Default::default() },
        )
        .await
        .expect("finalize failed");
    job
}

async fn listing_filter_by_state(store: StoreRef) {
    let job = seed_runs_in_each_state(&store).await;

    for state in [
        JobRunState::Queued,
        JobRunState::Running,
        JobRunState::Succeeded,
        JobRunState::Failed,
    ] {
        let filter = RunFilter { by_job_id: Some(job), state: Some(state), ..Default::default() };
        let runs = store.list_runs(&filter, None).await.expect("list_runs");
        assert_eq!(runs.len(), 1, "exactly one run is {state}");
        assert_eq!(runs[0].state.to_string(), state.to_string());
    }

    let cancelled =
        RunFilter { by_job_id: Some(job), state: Some(JobRunState::Cancelled), ..Default::default() };
    assert!(
        store.list_runs(&cancelled, None).await.expect("list_runs").is_empty(),
        "no run is cancelled"
    );

    // Without a state the filter covers every run, the same as list_recent_runs.
    let all = RunFilter { by_job_id: Some(job), ..Default::default() };
    assert_eq!(store.list_runs(&all, None).await.expect("list_runs").len(), 4);
    assert_eq!(
        store
            .list_recent_runs(None, None, None, Some(job), None, None)
            .await
            .expect("list_recent_runs")
            .len(),
        4
    );
}

async fn listing_count_by_state(store: StoreRef) {
    let job = seed_runs_in_each_state(&store).await;
    // A second job, so the job filter has something to leave out.
    let other = seed_job(&store, Some("* * * * *"), true).await;
    store
        .insert_job_run_if_missing(other, Utc::now() - Duration::seconds(1))
        .await
        .expect("insert run");

    let of_job = RunFilter { by_job_id: Some(job), ..Default::default() };
    let counts = store.count_runs(&of_job).await.expect("count_runs");
    assert_eq!(
        (counts.queued, counts.running, counts.succeeded, counts.failed, counts.cancelled),
        (1, 1, 1, 1, 0)
    );
    assert_eq!(counts.total(), 4);

    // The filter's own state is ignored: the answer always holds every state.
    let with_state =
        RunFilter { by_job_id: Some(job), state: Some(JobRunState::Failed), ..Default::default() };
    assert_eq!(store.count_runs(&with_state).await.expect("count_runs"), counts);

    // Time bounds apply as they do when listing.
    let future = RunFilter {
        by_job_id: Some(job),
        after: Some(Utc::now() + Duration::seconds(3600)),
        ..Default::default()
    };
    assert_eq!(store.count_runs(&future).await.expect("count_runs").total(), 0);

    // Both jobs belong to the default tenant: its scope sees them, another tenant's does not.
    let mine = RunFilter { scope: Some(DEFAULT_TENANT_ID), ..Default::default() };
    assert!(store.count_runs(&mine).await.expect("count_runs").total() >= 5);
    let foreign = RunFilter { scope: Some(Uuid::new_v4()), ..Default::default() };
    assert_eq!(store.count_runs(&foreign).await.expect("count_runs").total(), 0);
}

async fn listing_after_cursor(store: StoreRef) {
    let job = seed_job(&store, Some("* * * * *"), true).await;
    for i in 0..3 {
        store
            .insert_job_run_if_missing(job, Utc::now() - Duration::seconds((i + 1) as i64))
            .await
            .expect("insert run");
    }

    let after_past = store
        .list_recent_runs(
            Some(100),
            None,
            Some(Utc::now() - Duration::seconds(3600)),
            Some(job),
            None,
            None,
        )
        .await
        .expect("list_recent_runs");
    assert_eq!(after_past.len(), 3, "after=past should return all runs");

    let after_future = store
        .list_recent_runs(
            Some(100),
            None,
            Some(Utc::now() + Duration::seconds(3600)),
            Some(job),
            None,
            None,
        )
        .await
        .expect("list_recent_runs");
    assert!(
        after_future.is_empty(),
        "after=future should exclude older runs"
    );
}

async fn worker_lookup_after_insert(store: StoreRef) {
    let id = Uuid::new_v4();
    store
        .insert_worker(id, "alice", "host-1", "v1", 0)
        .await
        .expect("insert_worker");
    let found = store.lookup_by_id(id).await.expect("lookup_by_id");
    let (name, _capacity) = found.expect("worker should be found by id");
    assert_eq!(name, "alice");
    assert!(
        store
            .lookup_by_id(Uuid::new_v4())
            .await
            .expect("lookup_by_id")
            .is_none(),
        "an unknown id returns None"
    );
}

async fn worker_incr_restart_count(store: StoreRef) {
    let id = Uuid::new_v4();
    store
        .insert_worker(id, "bob", "host-1", "v1", 0)
        .await
        .expect("insert_worker");
    let first = store
        .incr_restart_count(id, "v2")
        .await
        .expect("incr_restart_count");
    let second = store
        .incr_restart_count(id, "v3")
        .await
        .expect("incr_restart_count");
    assert_eq!(
        second,
        first + 1,
        "restart count should increment by one each call"
    );
}

async fn worker_list_registered(store: StoreRef) {
    store
        .insert_worker(Uuid::new_v4(), "w1", "host-1", "v1", 0)
        .await
        .expect("insert_worker");
    store
        .insert_worker(Uuid::new_v4(), "w2", "host-2", "v1", 0)
        .await
        .expect("insert_worker");
    let workers = store.list_workers().await.expect("list_workers");
    assert_eq!(workers.len(), 2, "both registered workers should be listed");
}

async fn state_failed_records_exit_and_error(store: StoreRef) {
    let job = seed_job(&store, Some("* * * * *"), true).await;
    store
        .insert_job_run_if_missing(job, Utc::now() - Duration::seconds(10))
        .await
        .expect("insert run");
    let worker = seed_worker(&store).await;
    let claimed = store
        .claim_job_runs(worker, 1)
        .await
        .expect("claim_job_runs");
    assert_eq!(claimed.len(), 1);

    store
        .finalize_run(
            claimed[0].id,
            JobRunState::Failed,
            RunOutcome {
                status: Some(ResultStatus::Failed),
                exit_code: Some(1),
                error: Some("boom".to_string()),
                error_media_type: Some("text/plain".into()),
                ..Default::default()
            },
        )
        .await
        .expect("finalize_run");

    let runs = store
        .list_recent_runs(None, None, None, Some(job), None, None)
        .await
        .expect("list_recent_runs");
    let run = runs
        .iter()
        .find(|r| r.id == claimed[0].id)
        .expect("run present");
    assert!(matches!(run.state, JobRunState::Failed));
    assert_eq!(run.exit_code, Some(1));
    assert_eq!(run.error.as_deref(), Some("boom"));
}

async fn claim_claimed_run_not_double_claimed(store: StoreRef) {
    let job = seed_job(&store, Some("* * * * *"), true).await;
    store
        .insert_job_run_if_missing(job, Utc::now() - Duration::seconds(10))
        .await
        .expect("insert run");
    let w1 = seed_worker(&store).await;
    let first = store.claim_job_runs(w1, 10).await.expect("claim_job_runs");
    assert_eq!(first.len(), 1);

    let w2 = seed_worker(&store).await;
    let second = store.claim_job_runs(w2, 10).await.expect("claim_job_runs");
    assert!(
        second.is_empty(),
        "an already-running run must not be claimed again"
    );
}

async fn reaper_ignores_queued_runs(store: StoreRef) {
    let job = seed_job(&store, Some("* * * * *"), true).await;
    store
        .insert_job_run_if_missing(job, Utc::now() - Duration::seconds(10))
        .await
        .expect("insert run");
    // A dead worker exists, but the run was never claimed (still queued).
    let worker = seed_worker(&store).await;
    set_last_seen(&store, worker, Utc::now() - Duration::seconds(3600)).await;

    let requeued = store
        .reclaim_dead_workers_jobs(1)
        .await
        .expect("reclaim_dead_workers_jobs");
    assert_eq!(
        requeued, 0,
        "reaper must only touch running runs, not queued ones"
    );
}

async fn mat_distinct_jobs_independent(store: StoreRef) {
    let job_a = seed_job(&store, Some("* * * * *"), true).await;
    let job_b = seed_job(&store, Some("* * * * *"), true).await;
    let ts = Utc::now() - Duration::seconds(10);

    assert!(
        store
            .insert_job_run_if_missing(job_a, ts)
            .await
            .expect("insert a")
    );
    assert!(
        store
            .insert_job_run_if_missing(job_b, ts)
            .await
            .expect("insert b"),
        "the same timestamp on a different job is a distinct run"
    );
    assert_eq!(
        store
            .list_recent_runs(None, None, None, Some(job_a), None, None)
            .await
            .expect("list a")
            .len(),
        1
    );
    assert_eq!(
        store
            .list_recent_runs(None, None, None, Some(job_b), None, None)
            .await
            .expect("list b")
            .len(),
        1
    );
}

async fn crud_update_job(store: StoreRef) {
    let job = store
        .create_job(DEFAULT_TENANT_ID, 
            "orig",
            Some("0 0 * * *".to_string()),
            shell(),
            1,
            MisfirePolicy::RunImmediately,
            RetryConfig::default(),
        )
        .await
        .expect("create_job");

    store
        .update_job(
            job.id,
            Some("renamed".to_string()),
            Some(Some("* * * * *".to_string())),
            None,
            Some(5),
            None,
            None,
        )
        .await
        .expect("update_job");

    let got = store.get_job(job.id, None).await.expect("get_job");
    assert_eq!(got.name, "renamed");
    assert_eq!(got.max_concurrency, 5);
    assert_eq!(got.schedule_cron.as_deref(), Some("* * * * *"));
}

async fn crud_update_user(store: StoreRef) {
    let user = store
        .create_user("carol", "h1", UserRole::Viewer, None)
        .await
        .expect("create_user");

    store
        .update_user(user.id, None, Some("h2"), Some(UserRole::Admin))
        .await
        .expect("update_user");

    let got = store.get_user_by_id(user.id).await.expect("get_user_by_id");
    assert_eq!(got.username, "carol", "username should be unchanged when None");
    assert!(matches!(got.role, UserRole::Admin), "role should be updated");
}

async fn retention_prunes_old_terminal(store: StoreRef) {
    let job = seed_job(&store, Some("* * * * *"), true).await;
    let old = Utc::now() - Duration::days(30);
    let recent = Utc::now() - Duration::seconds(10);
    store.insert_job_run_if_missing(job, old).await.expect("insert old");
    store
        .insert_job_run_if_missing(job, recent)
        .await
        .expect("insert recent");

    // Both runs reach a terminal state.
    let runs = store
        .list_recent_runs(None, None, None, Some(job), None, None)
        .await
        .expect("list_recent_runs");
    for r in &runs {
        store
            .finalize_run(
                r.id,
                JobRunState::Succeeded,
                RunOutcome {
                    status: Some(ResultStatus::Success),
                    exit_code: Some(0),
                    ..Default::default()
                },
            )
            .await
            .expect("finalize_run");
    }

    let deleted = store
        .prune_runs(Utc::now() - Duration::days(1))
        .await
        .expect("prune_runs");
    assert_eq!(deleted, 1, "only the old terminal run should be pruned");

    let remaining = store
        .list_recent_runs(None, None, None, Some(job), None, None)
        .await
        .expect("list_recent_runs");
    assert_eq!(remaining.len(), 1);
    assert!(
        remaining[0].scheduled_for > Utc::now() - Duration::days(1),
        "the recent run should survive"
    );
}

async fn retention_spares_active(store: StoreRef) {
    let job = seed_job(&store, Some("* * * * *"), true).await;
    // An old run that is still queued (active), never completed.
    store
        .insert_job_run_if_missing(job, Utc::now() - Duration::days(30))
        .await
        .expect("insert run");

    let deleted = store
        .prune_runs(Utc::now() - Duration::days(1))
        .await
        .expect("prune_runs");
    assert_eq!(
        deleted, 0,
        "active (non-terminal) runs must not be pruned, even when old"
    );
    assert_eq!(
        store
            .list_recent_runs(None, None, None, Some(job), None, None)
            .await
            .expect("list_recent_runs")
            .len(),
        1
    );
}

async fn settings_set_get(store: StoreRef) {
    assert!(
        store
            .get_setting("scheduler.misfire_catchup_secs")
            .await
            .expect("get_setting")
            .is_none(),
        "unknown key returns None"
    );
    store
        .set_setting("scheduler.misfire_catchup_secs", "600")
        .await
        .expect("set_setting");
    assert_eq!(
        store
            .get_setting("scheduler.misfire_catchup_secs")
            .await
            .expect("get_setting"),
        Some("600".to_string())
    );
}

async fn settings_overwrite(store: StoreRef) {
    store.set_setting("k", "1").await.expect("set_setting");
    store.set_setting("k", "2").await.expect("set_setting");
    assert_eq!(
        store.get_setting("k").await.expect("get_setting"),
        Some("2".to_string()),
        "set overwrites the previous value"
    );
}

async fn settings_list(store: StoreRef) {
    store.set_setting("a", "1").await.expect("set_setting");
    store.set_setting("b", "2").await.expect("set_setting");
    let all = store.list_settings().await.expect("list_settings");
    assert_eq!(all.len(), 2);
    assert!(all.iter().any(|s| s.key == "a" && s.value == "1"));
    assert!(all.iter().any(|s| s.key == "b" && s.value == "2"));
}

// Enforces that a claim returns a usable config snapshot -- the gap that let SQLite
// pass every other case while being unable to execute anything.
async fn claim_carries_shell_snapshot(store: StoreRef) {
    let job = seed_job(&store, Some("* * * * *"), true).await;
    store
        .insert_job_run_if_missing(job, Utc::now() - Duration::seconds(10))
        .await
        .expect("insert run");
    let worker = seed_worker(&store).await;
    let claimed = store.claim_job_runs(worker, 1).await.expect("claim_job_runs");
    assert_eq!(claimed.len(), 1);
    let snap = claimed[0]
        .snapshot
        .as_ref()
        .expect("claim must return a usable config snapshot");
    match &snap.meta {
        ExecutableConfigSnapshotMeta::Shell { command, .. } => assert_eq!(command, "echo hi"),
        other => panic!("expected a Shell snapshot, got {}", other.type_of_str()),
    }
}

async fn claim_carries_http_snapshot(store: StoreRef) {
    let job = store
        .create_job(DEFAULT_TENANT_ID, 
            "http-job",
            Some("* * * * *".to_string()),
            RunnerConfig::Http {
                method: "POST".to_string(),
                url: "http://example.test/hook".to_string(),
                headers: None,
                body: Some("hi".to_string()),
                timeout_sec: Some(3),
            },
            1,
            MisfirePolicy::RunImmediately,
            RetryConfig::default(),
        )
        .await
        .expect("create_job");
    store.enable_job(job.id).await.expect("enable_job");
    store
        .insert_job_run_if_missing(job.id, Utc::now() - Duration::seconds(10))
        .await
        .expect("insert run");
    let worker = seed_worker(&store).await;
    let claimed = store.claim_job_runs(worker, 1).await.expect("claim_job_runs");
    assert_eq!(claimed.len(), 1);
    let snap = claimed[0]
        .snapshot
        .as_ref()
        .expect("claim must return a usable config snapshot");
    match &snap.meta {
        ExecutableConfigSnapshotMeta::Http {
            method, url, body, ..
        } => {
            assert_eq!(method, "POST");
            assert!(url.contains("example.test"));
            assert_eq!(body.as_deref(), Some("hi"));
        }
        other => panic!("expected an Http snapshot, got {}", other.type_of_str()),
    }
}

async fn claim_carries_python_snapshot(store: StoreRef) {
    let job = store
        .create_job(DEFAULT_TENANT_ID, 
            "py-job",
            Some("* * * * *".to_string()),
            RunnerConfig::Python {
                module: "mymod".to_string(),
                class_name: "MyTask".to_string(),
                timeout_sec: Some(10),
            },
            1,
            MisfirePolicy::RunImmediately,
            RetryConfig::default(),
        )
        .await
        .expect("create_job");
    store.enable_job(job.id).await.expect("enable_job");
    store
        .insert_job_run_if_missing(job.id, Utc::now() - Duration::seconds(10))
        .await
        .expect("insert run");
    let worker = seed_worker(&store).await;
    let claimed = store.claim_job_runs(worker, 1).await.expect("claim_job_runs");
    assert_eq!(claimed.len(), 1);
    let snap = claimed[0]
        .snapshot
        .as_ref()
        .expect("claim must return a usable config snapshot");
    match &snap.meta {
        ExecutableConfigSnapshotMeta::Python {
            module, class_name, ..
        } => {
            assert_eq!(module, "mymod");
            assert_eq!(class_name, "MyTask");
        }
        other => panic!("expected a Python snapshot, got {}", other.type_of_str()),
    }
}

async fn claim_carries_node_snapshot(store: StoreRef) {
    let job = store
        .create_job(DEFAULT_TENANT_ID, 
            "node-job",
            Some("* * * * *".to_string()),
            RunnerConfig::Node {
                module: "mymod".to_string(),
                function_name: "run".to_string(),
                timeout_sec: Some(10),
            },
            1,
            MisfirePolicy::RunImmediately,
            RetryConfig::default(),
        )
        .await
        .expect("create_job");
    store.enable_job(job.id).await.expect("enable_job");
    store
        .insert_job_run_if_missing(job.id, Utc::now() - Duration::seconds(10))
        .await
        .expect("insert run");
    let worker = seed_worker(&store).await;
    let claimed = store.claim_job_runs(worker, 1).await.expect("claim_job_runs");
    assert_eq!(claimed.len(), 1);
    let snap = claimed[0]
        .snapshot
        .as_ref()
        .expect("claim must return a usable config snapshot");
    match &snap.meta {
        ExecutableConfigSnapshotMeta::Node {
            module,
            function_name,
            ..
        } => {
            assert_eq!(module, "mymod");
            assert_eq!(function_name, "run");
        }
        other => panic!("expected a Node snapshot, got {}", other.type_of_str()),
    }
}

async fn env_set_get_roundtrip(store: StoreRef) {
    let job = seed_job(&store, None, false).await;
    assert!(
        store.get_job_env(job).await.expect("get_job_env").is_empty(),
        "a fresh job has no env"
    );

    let mut env = HashMap::new();
    env.insert("FOO".to_string(), "bar".to_string());
    env.insert("BAZ".to_string(), "qux".to_string());
    store.set_job_env(job, env).await.expect("set_job_env");

    let got = store.get_job_env(job).await.expect("get_job_env");
    assert_eq!(got.len(), 2);
    assert_eq!(got.get("FOO").map(String::as_str), Some("bar"));
    assert_eq!(got.get("BAZ").map(String::as_str), Some("qux"));
}

async fn env_set_replaces_all(store: StoreRef) {
    let job = seed_job(&store, None, false).await;

    let mut first = HashMap::new();
    first.insert("A".to_string(), "1".to_string());
    store.set_job_env(job, first).await.expect("set_job_env");

    let mut second = HashMap::new();
    second.insert("B".to_string(), "2".to_string());
    store.set_job_env(job, second).await.expect("set_job_env");

    let got = store.get_job_env(job).await.expect("get_job_env");
    assert_eq!(got.len(), 1, "set should replace the full env, not merge");
    assert!(got.contains_key("B") && !got.contains_key("A"));
}

// Enforces that env set on a job reaches the claimed run's snapshot (both backends),
// so subprocess runners actually receive PYTHONPATH/NODE_PATH/etc.
async fn claim_carries_env_snapshot(store: StoreRef) {
    let job = seed_job(&store, Some("* * * * *"), true).await;
    let mut env = HashMap::new();
    env.insert("FOO".to_string(), "bar".to_string());
    store.set_job_env(job, env).await.expect("set_job_env");
    store
        .insert_job_run_if_missing(job, Utc::now() - Duration::seconds(10))
        .await
        .expect("insert run");
    let worker = seed_worker(&store).await;
    let claimed = store.claim_job_runs(worker, 1).await.expect("claim_job_runs");
    assert_eq!(claimed.len(), 1);
    let snap = claimed[0]
        .snapshot
        .as_ref()
        .expect("claim must return a usable config snapshot");
    match &snap.meta {
        ExecutableConfigSnapshotMeta::Shell { env, .. } => {
            assert_eq!(env.get("FOO").map(String::as_str), Some("bar"));
        }
        other => panic!("expected a Shell snapshot, got {}", other.type_of_str()),
    }
}

async fn outcome_records_result(store: StoreRef) {
    let job = seed_job(&store, Some("* * * * *"), true).await;
    store
        .insert_job_run_if_missing(job, Utc::now() - Duration::seconds(10))
        .await
        .expect("insert run");
    let worker = seed_worker(&store).await;
    let claimed = store.claim_job_runs(worker, 1).await.expect("claim_job_runs");
    assert_eq!(claimed.len(), 1);

    store
        .finalize_run(
            claimed[0].id,
            JobRunState::Succeeded,
            RunOutcome {
                status: Some(ResultStatus::Success),
                exit_code: Some(0),
                stdout: Some("log line".into()),
                result: Some("{\"rows\":42}".into()),
                result_media_type: Some("application/json".into()),
                ..Default::default()
            },
        )
        .await
        .expect("finalize_run");

    let runs = store
        .list_recent_runs(None, None, None, Some(job), None, None)
        .await
        .expect("list_recent_runs");
    let r = runs.iter().find(|r| r.id == claimed[0].id).expect("present");
    assert!(matches!(r.state, JobRunState::Succeeded));
    assert!(matches!(r.result_status, Some(ResultStatus::Success)));
    assert_eq!(r.result.as_deref(), Some("{\"rows\":42}"));
    assert_eq!(r.result_media_type.as_deref(), Some("application/json"));
    // Output (stdout/stderr) is captured into run_log_chunks, not the run row, so it is not
    // asserted on the JobRun here (see the logs::* cases for chunk storage).
    assert!(r.finished_at.is_some());
}

async fn outcome_records_error(store: StoreRef) {
    let job = seed_job(&store, Some("* * * * *"), true).await;
    store
        .insert_job_run_if_missing(job, Utc::now() - Duration::seconds(10))
        .await
        .expect("insert run");
    let worker = seed_worker(&store).await;
    let claimed = store.claim_job_runs(worker, 1).await.expect("claim_job_runs");

    store
        .finalize_run(
            claimed[0].id,
            JobRunState::Failed,
            RunOutcome {
                status: Some(ResultStatus::Failed),
                exit_code: Some(1),
                error: Some("{\"type\":\"ValueError\",\"message\":\"boom\"}".into()),
                error_media_type: Some("application/json".into()),
                ..Default::default()
            },
        )
        .await
        .expect("finalize_run");

    let runs = store
        .list_recent_runs(None, None, None, Some(job), None, None)
        .await
        .expect("list_recent_runs");
    let r = runs.iter().find(|r| r.id == claimed[0].id).expect("present");
    assert!(matches!(r.result_status, Some(ResultStatus::Failed)));
    assert!(r.error.as_deref().unwrap_or_default().contains("boom"));
    assert_eq!(r.error_media_type.as_deref(), Some("application/json"));
}

async fn retry_reschedule_requeues(store: StoreRef) {
    let job = seed_job(&store, Some("* * * * *"), true).await;
    store
        .insert_job_run_if_missing(job, Utc::now() - Duration::seconds(10))
        .await
        .expect("insert run");
    let worker = seed_worker(&store).await;
    let claimed = store.claim_job_runs(worker, 1).await.expect("claim_job_runs");
    assert_eq!(claimed.len(), 1);
    assert_eq!(claimed[0].attempt, 1, "first claim is attempt 1");

    let future = Utc::now() + Duration::seconds(3600);
    store
        .reschedule_for_retry(
            claimed[0].id,
            2,
            future,
            RunOutcome {
                status: Some(ResultStatus::Retryable),
                error: Some("transient".into()),
                error_media_type: Some("text/plain".into()),
                ..Default::default()
            },
        )
        .await
        .expect("reschedule_for_retry");

    let runs = store
        .list_recent_runs(None, None, None, Some(job), None, None)
        .await
        .expect("list_recent_runs");
    let r = runs.iter().find(|r| r.id == claimed[0].id).expect("present");
    assert!(
        matches!(r.state, JobRunState::Queued),
        "a rescheduled run returns to queued"
    );
    assert_eq!(r.attempt, 2, "attempt is bumped");
    assert!(r.worker_id.is_none(), "owner is cleared on requeue");

    // Scheduled in the future, so it is not yet claimable.
    let w2 = seed_worker(&store).await;
    let again = store.claim_job_runs(w2, 10).await.expect("claim_job_runs");
    assert!(
        again.is_empty(),
        "a future-scheduled retry is not claimable yet"
    );
}

async fn secrets_roundtrip(store: StoreRef) {
    let id = store
        .upsert_secret(DEFAULT_TENANT_ID, "db-pass", b"CT", b"NONCE", "xchacha20poly1305", b"WRAPPED", 1)
        .await
        .expect("upsert_secret");

    let by_name = store
        .get_secret_by_name(DEFAULT_TENANT_ID, "db-pass")
        .await
        .expect("get_secret_by_name")
        .expect("present");
    assert_eq!(by_name.id, id);
    assert_eq!(by_name.value_ct, b"CT".to_vec());
    assert_eq!(by_name.value_nonce, b"NONCE".to_vec());
    assert_eq!(by_name.dek_wrapped, b"WRAPPED".to_vec());
    assert_eq!(by_name.aead_algo, "xchacha20poly1305");
    assert_eq!(by_name.kek_version, 1);

    let by_id = store.get_secret(id, None).await.expect("get_secret").expect("present");
    assert_eq!(by_id.name, "db-pass");

    // Listing exposes metadata only; SecretMeta has no ciphertext field.
    let names = store.list_secret_names(None).await.expect("list_secret_names");
    assert!(names.iter().any(|m| m.name == "db-pass" && m.id == id));
}

async fn secrets_replace(store: StoreRef) {
    let id1 = store
        .upsert_secret(DEFAULT_TENANT_ID, "k", b"v1", b"n1", "a", b"w1", 1)
        .await
        .expect("upsert");
    let id2 = store
        .upsert_secret(DEFAULT_TENANT_ID, "k", b"v2", b"n2", "a", b"w2", 2)
        .await
        .expect("upsert");
    assert_eq!(id1, id2, "upsert by name keeps the same id");

    let s = store
        .get_secret_by_name(DEFAULT_TENANT_ID, "k")
        .await
        .expect("get")
        .expect("present");
    assert_eq!(s.value_ct, b"v2".to_vec());
    assert_eq!(s.kek_version, 2);
}

async fn secrets_delete(store: StoreRef) {
    let id = store
        .upsert_secret(DEFAULT_TENANT_ID, "d", b"x", b"n", "a", b"w", 1)
        .await
        .expect("upsert");
    store.delete_secret(id).await.expect("delete_secret");
    assert!(store.get_secret(id, None).await.expect("get").is_none());
}

async fn secrets_rewrap_and_retire(store: StoreRef) {
    // Two KEK versions; a secret wrapped under v1.
    store.insert_kek_version(1, "active").await.expect("insert v1");
    store.insert_kek_version(2, "active").await.expect("insert v2");
    let id = store
        .upsert_secret(DEFAULT_TENANT_ID, "rot", b"CT", b"NONCE", "xchacha20poly1305", b"WRAP1", 1)
        .await
        .expect("upsert_secret");

    // Re-wrap the DEK under v2: value ciphertext unchanged, wrapped DEK + version updated.
    store.rewrap_secret(id, b"WRAP2", 2).await.expect("rewrap_secret");
    let s = store.get_secret(id, None).await.expect("get").expect("present");
    assert_eq!(s.kek_version, 2, "rewrapped to v2");
    assert_eq!(s.dek_wrapped, b"WRAP2".to_vec(), "new wrapped DEK");
    assert_eq!(s.value_ct, b"CT".to_vec(), "value ciphertext is untouched");

    // Retire v1; it is marked retired with a timestamp, v2 stays active.
    store.set_kek_version_state(1, "retired").await.expect("retire v1");
    let versions = store.list_kek_versions().await.expect("list");
    let v1 = versions.iter().find(|v| v.version == 1).expect("v1");
    let v2 = versions.iter().find(|v| v.version == 2).expect("v2");
    assert_eq!(v1.state, "retired");
    assert!(v1.retired_at.is_some(), "retire stamps retired_at");
    assert_eq!(v2.state, "active");
}

async fn secrets_kek_roundtrip(store: StoreRef) {
    store
        .insert_kek_version(1, "active")
        .await
        .expect("insert_kek_version");
    let versions = store.list_kek_versions().await.expect("list_kek_versions");
    assert!(versions.iter().any(|v| v.version == 1 && v.state == "active"));

    let node = Uuid::new_v4();
    store
        .put_kek_share(1, node, b"SEALED")
        .await
        .expect("put_kek_share");
    let share = store
        .get_kek_share(1, node)
        .await
        .expect("get_kek_share")
        .expect("present");
    assert_eq!(share.wrapped_kek, b"SEALED".to_vec());
    assert!(share.acked_at.is_none(), "fresh share is not acked");
}

async fn secrets_ack_and_delete_shares(store: StoreRef) {
    store.insert_kek_version(1, "active").await.expect("insert v1");
    let node = Uuid::new_v4();
    store.put_kek_share(1, node, b"SEALED").await.expect("put share");

    // Ack stamps acked_at, and is idempotent (a second ack does not move the timestamp).
    store.ack_kek_share(1, node).await.expect("ack");
    let first = store
        .get_kek_share(1, node)
        .await
        .expect("get")
        .expect("present")
        .acked_at
        .expect("acked");
    store.ack_kek_share(1, node).await.expect("ack again");
    let second = store
        .get_kek_share(1, node)
        .await
        .expect("get")
        .expect("present")
        .acked_at
        .expect("still acked");
    assert_eq!(first, second, "ack is idempotent");

    // Deleting a version's shares removes them (no key hoarding after retirement).
    store.delete_kek_shares(1).await.expect("delete shares");
    assert!(
        store.get_kek_share(1, node).await.expect("get").is_none(),
        "shares are gone after delete_kek_shares"
    );
}

async fn logs_append_read_size(store: StoreRef) {
    let run = Uuid::new_v4();
    store.append_run_log(run, 1, 1, LogStream::Stdout, "a").await.expect("append 1");
    store.append_run_log(run, 1, 2, LogStream::Stderr, "b").await.expect("append 2");
    store.append_run_log(run, 1, 3, LogStream::Stdout, "cc").await.expect("append 3");

    // Forward read from the start, ascending, with the right stream tags.
    let all = store.read_run_log(run, 1, None, 10).await.expect("read all");
    assert_eq!(all.iter().map(|c| c.seq).collect::<Vec<_>>(), vec![1, 2, 3]);
    assert_eq!(all[0].stream, LogStream::Stdout);
    assert_eq!(all[1].stream, LogStream::Stderr);

    // Cursor read returns only newer chunks.
    let after = store.read_run_log(run, 1, Some(1), 10).await.expect("read after");
    assert_eq!(after.iter().map(|c| c.seq).collect::<Vec<_>>(), vec![2, 3]);

    // Tail read returns the newest, still ascending.
    let tail = store.read_run_log_tail(run, 1, None, 2).await.expect("read tail");
    assert_eq!(tail.iter().map(|c| c.seq).collect::<Vec<_>>(), vec![2, 3]);

    // A different attempt is isolated.
    assert!(store.read_run_log(run, 2, None, 10).await.expect("attempt 2").is_empty());

    let size = store.run_log_size(run, 1).await.expect("size");
    assert_eq!(size.total_bytes, 4); // "a" + "b" + "cc"
    assert_eq!(size.chunk_count, 3);
    assert_eq!(size.max_seq, Some(3));
}

async fn logs_pruned_with_run(store: StoreRef) {
    let job = seed_job(&store, Some("* * * * *"), true).await;
    let old = Utc::now() - Duration::days(2);
    store.insert_job_run_if_missing(job, old).await.expect("insert run");
    let run = store
        .list_recent_runs(None, None, None, Some(job), None, None)
        .await
        .expect("list")
        .pop()
        .expect("one run");
    store
        .finalize_run(
            run.id,
            JobRunState::Succeeded,
            RunOutcome { status: Some(ResultStatus::Success), ..Default::default() },
        )
        .await
        .expect("finalize");
    store.append_run_log(run.id, 1, 1, LogStream::Stdout, "hello").await.expect("append");
    assert_eq!(store.run_log_size(run.id, 1).await.expect("size").chunk_count, 1);

    // Pruning the run drops its chunks too (chunks are the run's output, pruned with it).
    store.prune_runs(Utc::now()).await.expect("prune");
    assert_eq!(store.run_log_size(run.id, 1).await.expect("size after").chunk_count, 0);
}

async fn secrets_node_key(store: StoreRef) {
    let node = Uuid::new_v4();
    store
        .upsert_node_key(node, 1, b"PUBKEY", "approved")
        .await
        .expect("upsert_node_key");
    let keys = store.list_node_keys().await.expect("list_node_keys");
    let k = keys
        .iter()
        .find(|k| k.node_id == node)
        .expect("node key present");
    assert_eq!(k.public_key, b"PUBKEY".to_vec());
    assert_eq!(k.status, "approved");
    assert_eq!(k.key_version, 1);
}

async fn secrets_tenant_isolation(store: StoreRef) {
    let other = store
        .create_tenant("other-co")
        .await
        .expect("create_tenant")
        .id;
    let id = store
        .upsert_secret(DEFAULT_TENANT_ID, "api-key", b"ct", b"n", "a", b"w", 1)
        .await
        .expect("upsert");

    assert!(
        store
            .get_secret_by_name(other, "api-key")
            .await
            .expect("get")
            .is_none(),
        "another tenant cannot resolve it by name"
    );
    assert!(
        store
            .get_secret(id, Some(other))
            .await
            .expect("get")
            .is_none(),
        "another tenant cannot read it by id"
    );
    assert!(
        store
            .get_secret(id, Some(DEFAULT_TENANT_ID))
            .await
            .expect("get")
            .is_some(),
        "the owning tenant can read it"
    );
    let names = store
        .list_secret_names(Some(other))
        .await
        .expect("list_secret_names");
    assert!(!names.iter().any(|m| m.name == "api-key"));

    // The same name in a different tenant is a distinct secret (per-tenant uniqueness).
    let id2 = store
        .upsert_secret(other, "api-key", b"ct2", b"n2", "a", b"w2", 1)
        .await
        .expect("upsert other");
    assert_ne!(id, id2);
}

async fn tenant_job_scoping(store: StoreRef) {
    let a = store.create_tenant("tenant-a").await.expect("create_tenant").id;
    let b = store.create_tenant("tenant-b").await.expect("create_tenant").id;
    let job = store
        .create_job(
            a,
            "scoped-job",
            Some("* * * * *".to_string()),
            shell(),
            1,
            MisfirePolicy::RunImmediately,
            RetryConfig::default(),
        )
        .await
        .expect("create_job");

    // The owning tenant and a system caller see it; the other tenant does not.
    assert!(store.get_job(job.id, Some(a)).await.is_ok());
    assert!(store.get_job(job.id, None).await.is_ok());
    assert!(
        store.get_job(job.id, Some(b)).await.is_err(),
        "another tenant cannot read the job"
    );
    assert!(
        store
            .list_jobs(Some(a))
            .await
            .expect("list")
            .iter()
            .any(|j| j.id == job.id)
    );
    assert!(
        !store
            .list_jobs(Some(b))
            .await
            .expect("list")
            .iter()
            .any(|j| j.id == job.id)
    );

    // Runs are scoped by their job's tenant.
    store.enable_job(job.id).await.expect("enable_job");
    store
        .insert_job_run_if_missing(job.id, Utc::now() - Duration::seconds(10))
        .await
        .expect("insert run");
    assert_eq!(
        store
            .list_recent_runs(None, None, None, Some(job.id), None, Some(a))
            .await
            .expect("runs")
            .len(),
        1
    );
    assert!(
        store
            .list_recent_runs(None, None, None, Some(job.id), None, Some(b))
            .await
            .expect("runs")
            .is_empty(),
        "another tenant sees no runs of this job"
    );
}

async fn tenant_create_get_list(store: StoreRef) {
    let created = store.create_tenant("acme").await.expect("create_tenant");
    assert_eq!(created.name, "acme");

    let got = store
        .get_tenant(created.id)
        .await
        .expect("get_tenant")
        .expect("present");
    assert_eq!(got.id, created.id);
    assert_eq!(got.name, "acme");

    let all = store.list_tenants().await.expect("list_tenants");
    assert!(all.iter().any(|t| t.name == "acme"));
    assert!(
        all.iter().any(|t| t.name == "default"),
        "the seeded default tenant is always present"
    );
}

async fn tenant_user_scope(store: StoreRef) {
    let tenant = store.create_tenant("scoped").await.expect("create_tenant");

    let system = store
        .create_user("sysadmin", "h", UserRole::Admin, None)
        .await
        .expect("create_user");
    assert!(system.tenant_id.is_none(), "a system user has no tenant");

    let scoped = store
        .create_user("tenantadmin", "h", UserRole::Admin, Some(tenant.id))
        .await
        .expect("create_user");
    assert_eq!(scoped.tenant_id, Some(tenant.id));

    let fetched = store
        .get_user_by_username("tenantadmin")
        .await
        .expect("get_user_by_username");
    assert_eq!(
        fetched.tenant_id,
        Some(tenant.id),
        "tenant scope survives a read"
    );
}

async fn config_create_get_list(store: StoreRef) {
    let pg = store
        .create_db_config(
            DEFAULT_TENANT_ID,
            DbEngine::PgSql,
            "primary-pg",
            "pg.example.com",
            5432,
            "appuser",
            "secret:pg-pass",
            "appdb",
        )
        .await
        .expect("create pgsql config");
    assert_eq!(pg.engine, DbEngine::PgSql);
    assert_eq!(pg.port, 5432);
    assert_eq!(pg.password_secret, "secret:pg-pass");

    let my = store
        .create_db_config(
            DEFAULT_TENANT_ID,
            DbEngine::MySql,
            "primary-my",
            "my.example.com",
            3306,
            "root",
            "secret:my-pass",
            "shop",
        )
        .await
        .expect("create mysql config");

    let got = store
        .get_db_config(pg.id, None)
        .await
        .expect("get_db_config")
        .expect("present");
    assert_eq!(got.id, pg.id);
    assert_eq!(got.engine, DbEngine::PgSql);
    assert_eq!(got.host, "pg.example.com");
    assert_eq!(got.username, "appuser");
    assert_eq!(got.database, "appdb");

    let got_my = store
        .get_db_config(my.id, None)
        .await
        .expect("get_db_config")
        .expect("present");
    assert_eq!(got_my.engine, DbEngine::MySql, "engine is read back per table");
    assert_eq!(got_my.port, 3306);

    let all = store.list_db_configs(None).await.expect("list_db_configs");
    assert!(all.iter().any(|c| c.id == pg.id && c.engine == DbEngine::PgSql));
    assert!(all.iter().any(|c| c.id == my.id && c.engine == DbEngine::MySql));
}

// Guards the cross-table UNION ordering (`ORDER BY 3`, the name column): both engines'
// rows come back interleaved by name, not grouped by table.
async fn config_list_ordered(store: StoreRef) {
    let mk = |name: &'static str, engine: DbEngine, host: &'static str| {
        let store = store.clone();
        async move {
            store
                .create_db_config(DEFAULT_TENANT_ID, engine, name, host, 5432, "u", "secret:p", "d")
                .await
                .expect("create");
        }
    };
    // Insert deliberately out of alphabetical order and alternating engines.
    mk("delta", DbEngine::MySql, "h-delta").await;
    mk("alpha", DbEngine::PgSql, "h-alpha").await;
    mk("charlie", DbEngine::PgSql, "h-charlie").await;
    mk("bravo", DbEngine::MySql, "h-bravo").await;

    let names: Vec<String> = store
        .list_db_configs(None)
        .await
        .expect("list_db_configs")
        .into_iter()
        .map(|c| c.name)
        .collect();
    let mut sorted = names.clone();
    sorted.sort();
    assert_eq!(names, sorted, "configs are ordered by name across both engine tables");
}

// The COALESCE update is easy to get wrong: a `None` field must leave the existing value
// untouched, a `Some` field must replace it, and the engine/table must stay correct.
async fn config_partial_update(store: StoreRef) {
    let cfg = store
        .create_db_config(
            DEFAULT_TENANT_ID,
            DbEngine::PgSql,
            "to-edit",
            "old-host",
            5432,
            "olduser",
            "secret:old",
            "olddb",
        )
        .await
        .expect("create");

    // Change only host and port; everything else must be preserved.
    let updated = store
        .update_db_config(cfg.id, None, Some("new-host"), Some(6543), None, None, None)
        .await
        .expect("update_db_config");
    assert_eq!(updated.host, "new-host", "host changed");
    assert_eq!(updated.port, 6543, "port changed");
    assert_eq!(updated.name, "to-edit", "name preserved");
    assert_eq!(updated.username, "olduser", "username preserved");
    assert_eq!(updated.password_secret, "secret:old", "password ref preserved");
    assert_eq!(updated.database, "olddb", "database preserved");
    assert_eq!(updated.engine, DbEngine::PgSql, "engine unchanged");

    // Change only the password reference and name.
    let updated = store
        .update_db_config(
            cfg.id,
            Some("renamed"),
            None,
            None,
            None,
            Some("secret:new"),
            None,
        )
        .await
        .expect("update_db_config");
    assert_eq!(updated.name, "renamed");
    assert_eq!(updated.password_secret, "secret:new");
    assert_eq!(updated.host, "new-host", "earlier host edit persists");
    assert_eq!(updated.port, 6543, "earlier port edit persists");

    // The persisted row matches the returned value.
    let reread = store
        .get_db_config(cfg.id, None)
        .await
        .expect("get")
        .expect("present");
    assert_eq!(reread.name, "renamed");
    assert_eq!(reread.password_secret, "secret:new");
    assert_eq!(reread.host, "new-host");
}

async fn config_delete_soft_removes(store: StoreRef) {
    let cfg = store
        .create_db_config(
            DEFAULT_TENANT_ID,
            DbEngine::MySql,
            "doomed",
            "h",
            3306,
            "u",
            "secret:p",
            "d",
        )
        .await
        .expect("create");

    store.delete_db_config(cfg.id).await.expect("delete_db_config");

    assert!(
        store.get_db_config(cfg.id, None).await.expect("get").is_none(),
        "a deleted config is not returned by get"
    );
    assert!(
        !store
            .list_db_configs(None)
            .await
            .expect("list")
            .iter()
            .any(|c| c.id == cfg.id),
        "a deleted config is not listed"
    );
}

async fn config_scoped_by_tenant(store: StoreRef) {
    let t1 = store.create_tenant("cfg-t1").await.expect("create_tenant");
    let t2 = store.create_tenant("cfg-t2").await.expect("create_tenant");

    let c1 = store
        .create_db_config(t1.id, DbEngine::PgSql, "t1-cfg", "h1", 5432, "u", "secret:p", "d")
        .await
        .expect("create");
    let c2 = store
        .create_db_config(t2.id, DbEngine::PgSql, "t2-cfg", "h2", 5432, "u", "secret:p", "d")
        .await
        .expect("create");

    // A tenant-scoped list sees only its own configs.
    let t1_list = store.list_db_configs(Some(t1.id)).await.expect("list");
    assert!(t1_list.iter().any(|c| c.id == c1.id));
    assert!(!t1_list.iter().any(|c| c.id == c2.id), "t1 does not see t2's config");

    // A scoped get of another tenant's config is not found; a system get sees it.
    assert!(
        store.get_db_config(c2.id, Some(t1.id)).await.expect("get").is_none(),
        "cannot get another tenant's config in scope"
    );
    assert!(
        store.get_db_config(c2.id, None).await.expect("get").is_some(),
        "a system caller sees all tenants"
    );
}

// One live connection per target (host, port, user, database) inside a tenant. Another
// tenant may point at the same database, and neither learns of the other.
async fn config_target_unique_within_a_tenant(store: StoreRef) {
    let t1 = store.create_tenant("uniq-t1").await.expect("create_tenant");
    let t2 = store.create_tenant("uniq-t2").await.expect("create_tenant");
    let mk = |tenant: Uuid, name: &'static str, engine: DbEngine| {
        let store = store.clone();
        async move {
            store
                .create_db_config(tenant, engine, name, "db.shared", 5432, "app", "secret:p", "main")
                .await
        }
    };

    mk(t1.id, "first", DbEngine::PgSql).await.expect("first connection");
    let again = mk(t1.id, "second", DbEngine::PgSql).await;
    assert!(
        matches!(again, Err(ArbiterError::Conflict(_))),
        "the same target twice in one tenant is a conflict, got {again:?}"
    );
    mk(t2.id, "theirs", DbEngine::PgSql)
        .await
        .expect("another tenant may use the same target");
    // The two engines keep separate books.
    mk(t1.id, "as-mysql", DbEngine::MySql)
        .await
        .expect("the same target under the other engine");

    // Moving an existing connection onto a taken target is refused the same way.
    let other = store
        .create_db_config(t1.id, DbEngine::PgSql, "other", "db.other", 5432, "app", "secret:p", "main")
        .await
        .expect("a different target");
    let moved = store
        .update_db_config(other.id, None, Some("db.shared"), None, None, None, None)
        .await;
    assert!(
        matches!(moved, Err(ArbiterError::Conflict(_))),
        "an update onto a taken target is a conflict, got {moved:?}"
    );
}

// A deleted connection is only marked deleted. It must not keep its target reserved.
async fn config_deleted_target_can_be_added_again(store: StoreRef) {
    let mk = || {
        let store = store.clone();
        async move {
            store
                .create_db_config(
                    DEFAULT_TENANT_ID,
                    DbEngine::PgSql,
                    "warehouse",
                    "db.reused",
                    5432,
                    "app",
                    "secret:p",
                    "main",
                )
                .await
        }
    };
    let first = mk().await.expect("create");
    store.delete_db_config(first.id).await.expect("delete");
    let second = mk().await.expect("the target of a deleted connection is free again");
    assert_ne!(first.id, second.id);
    let listed = store.list_db_configs(None).await.expect("list");
    assert_eq!(listed.iter().filter(|c| c.host == "db.reused").count(), 1);
}

async fn durability_definitions_survive(handle: Box<dyn DurableHandle>) {
    let job_id = {
        let store = handle.open().await;
        let job = store
            .create_job(DEFAULT_TENANT_ID, 
                "persistent",
                Some("* * * * *".to_string()),
                shell(),
                2,
                MisfirePolicy::RunImmediately,
                RetryConfig::default(),
            )
            .await
            .expect("create_job");
        store.enable_job(job.id).await.expect("enable_job");
        job.id
    }; // first handle dropped -> simulated restart

    let store = handle.open().await;
    let got = store
        .get_job(job_id, None)
        .await
        .expect("job definition should survive a reopen");
    assert_eq!(got.name, "persistent");
    assert!(got.enabled, "enabled flag should survive a reopen");
    assert_eq!(got.max_concurrency, 2);
}

async fn durability_inflight_run_recoverable(handle: Box<dyn DurableHandle>) {
    let (job, run_id, worker) = {
        let store = handle.open().await;
        let job = seed_job(&store, Some("* * * * *"), true).await;
        store
            .insert_job_run_if_missing(job, Utc::now() - Duration::seconds(10))
            .await
            .expect("insert run");
        let worker = seed_worker(&store).await;
        let claimed = store
            .claim_job_runs(worker, 1)
            .await
            .expect("claim_job_runs");
        assert_eq!(claimed.len(), 1);
        (job, claimed[0].id, worker)
    }; // restart while the run is in flight

    let store = handle.open().await;
    let runs = store
        .list_recent_runs(None, None, None, Some(job), None, None)
        .await
        .expect("list_recent_runs");
    let run = runs
        .iter()
        .find(|r| r.id == run_id)
        .expect("in-flight run should survive a reopen");
    assert!(
        matches!(run.state, JobRunState::Running),
        "the claimed run persists as running across a reopen"
    );

    // The owner did not come back: the reaper recovers the run after the restart.
    set_last_seen(&store, worker, Utc::now() - Duration::seconds(3600)).await;
    let requeued = store
        .reclaim_dead_workers_jobs(1)
        .await
        .expect("reclaim_dead_workers_jobs");
    assert_eq!(
        requeued, 1,
        "an in-flight run is recoverable after a restart"
    );
}

async fn leadership_single_leader(pair: (StoreRef, StoreRef)) {
    let (a, b) = pair;
    // Two nodes against one backend: at most one may consider itself leader, so a
    // single scheduler materializes. First caller wins; the other is fenced out.
    let a_leader = a.am_i_leader().await.expect("am_i_leader");
    let b_leader = b.am_i_leader().await.expect("am_i_leader");
    let leaders = [a_leader, b_leader].into_iter().filter(|x| *x).count();
    assert_eq!(leaders, 1, "exactly one of two nodes should win leadership");
}

async fn leadership_stable_across_calls(pair: (StoreRef, StoreRef)) {
    let (a, _b) = pair;
    // A node that won leadership must stay leader across repeated calls (renew),
    // never flip -- this catches a pooled/session-scoped lock routing inconsistently.
    for _ in 0..5 {
        assert!(
            a.am_i_leader().await.expect("am_i_leader"),
            "a node that won leadership should stay leader across repeated calls"
        );
    }
}

// --- notifications ---

/// A named, enabled job in `tenant` with one due run, claimed by a fresh worker. Returns
/// the job and the run.
async fn running_run_in(store: &StoreRef, tenant: Uuid, name: &str) -> (Uuid, Uuid) {
    let job = store
        .create_job(
            tenant,
            name,
            None,
            shell(),
            SEED_JOB_CONCURRENCY,
            MisfirePolicy::RunImmediately,
            RetryConfig::default(),
        )
        .await
        .expect("create_job");
    store.enable_job(job.id).await.expect("enable_job");
    (job.id, another_running_run(store, job.id, 30).await)
}

/// One more due run of `job`, claimed by a fresh worker.
async fn another_running_run(store: &StoreRef, job: Uuid, secs_ago: i64) -> Uuid {
    let ts = DateTime::from_timestamp(Utc::now().timestamp() - secs_ago, 0).expect("in range");
    store.insert_job_run_if_missing(job, ts).await.expect("insert run");
    let worker = seed_worker(store).await;
    let claimed = store.claim_job_runs(worker, 50).await.expect("claim");
    claimed
        .iter()
        .find(|r| r.job_id == job && r.scheduled_for == ts)
        .expect("the new run was claimed")
        .id
}

async fn fail(store: &StoreRef, run: Uuid, error: &str) {
    store
        .finalize_run(
            run,
            JobRunState::Failed,
            RunOutcome {
                status: Some(ResultStatus::Failed),
                exit_code: Some(3),
                error: Some(error.to_string()),
                error_media_type: Some("text/plain".into()),
                ..Default::default()
            },
        )
        .await
        .expect("finalize_run");
}

async fn rule(store: &StoreRef, tenant: Uuid, name: &str, job: Option<Uuid>) -> Uuid {
    store
        .create_notification_rule(tenant, name, job, &format!("https://hooks.example/{name}"), None)
        .await
        .expect("create_notification_rule")
        .id
}

async fn deliveries(store: &StoreRef, rule: Uuid) -> Vec<arbiter_core::NotificationDelivery> {
    store.list_notification_deliveries(rule, 50).await.expect("list_notification_deliveries")
}

// A failed run is told to every enabled rule of its tenant that covers its job, and to no
// other: not a rule for another job, a disabled rule, or another tenant's rule.
async fn notify_failed_run_queues(store: StoreRef) {
    let other_tenant = store.create_tenant("notify-other").await.expect("create_tenant").id;
    let (job, run) = running_run_in(&store, DEFAULT_TENANT_ID, "nightly-export").await;
    let (other_job, _) = running_run_in(&store, DEFAULT_TENANT_ID, "unrelated").await;

    let all_jobs = rule(&store, DEFAULT_TENANT_ID, "all", None).await;
    let this_job = rule(&store, DEFAULT_TENANT_ID, "this-job", Some(job)).await;
    let that_job = rule(&store, DEFAULT_TENANT_ID, "that-job", Some(other_job)).await;
    let disabled = rule(&store, DEFAULT_TENANT_ID, "off", None).await;
    store
        .update_notification_rule(
            disabled,
            NotificationRuleUpdate { enabled: Some(false), ..Default::default() },
        )
        .await
        .expect("disable");
    let theirs = rule(&store, other_tenant, "theirs", None).await;

    fail(&store, run, "disk full").await;

    for (id, expect) in [(all_jobs, 1), (this_job, 1), (that_job, 0), (disabled, 0), (theirs, 0)] {
        assert_eq!(deliveries(&store, id).await.len(), expect, "rule {id}");
    }
    let d = &deliveries(&store, all_jobs).await[0];
    assert_eq!(d.state, DeliveryState::Pending);
    assert_eq!(d.attempts, 0);
    assert_eq!(d.event.kind, EventKind::RunFailed);
    assert_eq!(d.event.tenant_id, DEFAULT_TENANT_ID);
    let ev_job = d.event.job.as_ref().expect("the event names the job");
    assert_eq!((ev_job.id, ev_job.name.as_str()), (job, "nightly-export"));
    let ev_run = d.event.run.as_ref().expect("the event names the run");
    assert_eq!(ev_run.id, run);
    assert_eq!(ev_run.exit_code, Some(3));
    assert_eq!(ev_run.error.as_deref(), Some("disk full"));
    assert_eq!(ev_run.attempt, 1);
    assert!(ev_run.finished_at.is_some(), "read after the run was closed");
    // Both rules got the same event.
    assert_eq!(deliveries(&store, this_job).await[0].event.id, d.event.id);
}

// Success, a retry and a cancellation tell nobody. Only the failure that ends a run does.
async fn notify_only_final_failure(store: StoreRef) {
    let (job, first) = running_run_in(&store, DEFAULT_TENANT_ID, "flaky").await;
    let all = rule(&store, DEFAULT_TENANT_ID, "all", None).await;

    finish(&store, first).await;
    assert!(deliveries(&store, all).await.is_empty(), "a run that succeeded");

    let second = another_running_run(&store, job, 20).await;
    store
        .reschedule_for_retry(
            second,
            2,
            Utc::now() - Duration::seconds(1),
            RunOutcome {
                status: Some(ResultStatus::Retryable),
                error: Some("try again".into()),
                error_media_type: Some("text/plain".into()),
                ..Default::default()
            },
        )
        .await
        .expect("reschedule_for_retry");
    assert!(deliveries(&store, all).await.is_empty(), "a run that will be tried again");

    // The retry is claimed and fails for good.
    let worker = seed_worker(&store).await;
    let claimed = store.claim_job_runs(worker, 10).await.expect("claim");
    assert_eq!(claimed[0].id, second);
    fail(&store, second, "still broken").await;
    let got = deliveries(&store, all).await;
    assert_eq!(got.len(), 1, "one event for the run, at its end");
    assert_eq!(got[0].event.run.as_ref().expect("run").attempt, 2);

    assert!(store.next_notification_delivery_at().await.expect("next").is_some());
}

// A claim hands a delivery to one caller, counts the try, and keeps it from other callers
// until the lease is over.
async fn notify_claim_and_lease(store: StoreRef) {
    assert!(store.next_notification_delivery_at().await.expect("next").is_none());
    let (_, run) = running_run_in(&store, DEFAULT_TENANT_ID, "claimed").await;
    let id = store
        .create_notification_rule(
            DEFAULT_TENANT_ID,
            "signed",
            None,
            "https://hooks.example/signed",
            Some("secret:hook-key"),
        )
        .await
        .expect("create rule")
        .id;
    fail(&store, run, "boom").await;

    let due = store.next_notification_delivery_at().await.expect("next").expect("one is due");
    assert!(due <= Utc::now(), "due at once");

    let claimed = store.claim_notification_deliveries(10, 60).await.expect("claim");
    assert_eq!(claimed.len(), 1);
    let c = &claimed[0];
    assert_eq!(c.attempt, 1);
    assert_eq!(c.tenant_id, DEFAULT_TENANT_ID);
    assert_eq!(c.url, "https://hooks.example/signed");
    assert_eq!(c.signing_secret.as_deref(), Some("secret:hook-key"));
    assert_eq!(c.event.run.as_ref().expect("run").id, run);

    assert!(
        store.claim_notification_deliveries(10, 60).await.expect("claim").is_empty(),
        "not handed out twice while the lease runs"
    );
    let next = store.next_notification_delivery_at().await.expect("next").expect("still pending");
    assert!(next > Utc::now() + Duration::seconds(30), "due again only after the lease");
    let shown = &deliveries(&store, id).await[0];
    assert_eq!((shown.state, shown.attempts), (DeliveryState::Pending, 1));

    // A lease of nothing: due again at once, as after a sender that died.
    let (_, run2) = running_run_in(&store, DEFAULT_TENANT_ID, "claimed-2").await;
    fail(&store, run2, "boom").await;
    let first = store.claim_notification_deliveries(10, 0).await.expect("claim");
    assert_eq!(first.len(), 1);
    let again = store.claim_notification_deliveries(10, 60).await.expect("claim");
    assert_eq!(again.len(), 1);
    assert_eq!(again[0].id, first[0].id);
    assert_eq!(again[0].attempt, 2, "the lost try was counted");
}

async fn notify_outcomes(store: StoreRef) {
    let (job, run) = running_run_in(&store, DEFAULT_TENANT_ID, "outcomes").await;
    let id = rule(&store, DEFAULT_TENANT_ID, "all", None).await;
    fail(&store, run, "boom").await;

    // Not delivered, to be tried again: pending, with what went wrong, due when asked.
    let c = store.claim_notification_deliveries(10, 600).await.expect("claim");
    store
        .finish_notification_delivery(
            c[0].id,
            DeliveryOutcome::Retry {
                at: Utc::now() - Duration::seconds(1),
                status: Some(503),
                error: "HTTP 503".into(),
            },
        )
        .await
        .expect("finish");
    let d = &deliveries(&store, id).await[0];
    assert_eq!(d.state, DeliveryState::Pending);
    assert_eq!((d.response_status, d.last_error.as_deref()), (Some(503), Some("HTTP 503")));
    assert!(d.finished_at.is_none());

    // Delivered on the second try.
    let c = store.claim_notification_deliveries(10, 600).await.expect("claim");
    assert_eq!(c[0].attempt, 2);
    store
        .finish_notification_delivery(c[0].id, DeliveryOutcome::Delivered { status: 204 })
        .await
        .expect("finish");
    let d = &deliveries(&store, id).await[0];
    assert_eq!((d.state, d.attempts), (DeliveryState::Delivered, 2));
    assert_eq!((d.response_status, d.last_error.as_deref()), (Some(204), None));
    assert!(d.finished_at.is_some());
    assert!(store.claim_notification_deliveries(10, 600).await.expect("claim").is_empty());
    assert!(store.next_notification_delivery_at().await.expect("next").is_none());

    // Given up on: closed, with the reason, and out of the queue.
    let run2 = another_running_run(&store, job, 10).await;
    fail(&store, run2, "boom").await;
    let c = store.claim_notification_deliveries(10, 600).await.expect("claim");
    store
        .finish_notification_delivery(
            c[0].id,
            DeliveryOutcome::Failed { status: None, error: "connection refused".into() },
        )
        .await
        .expect("finish");
    let all = deliveries(&store, id).await;
    assert_eq!(all.len(), 2);
    let gave_up = all.iter().find(|d| d.id == c[0].id).expect("listed");
    assert_eq!(gave_up.state, DeliveryState::Failed);
    assert_eq!(gave_up.last_error.as_deref(), Some("connection refused"));
    assert!(gave_up.finished_at.is_some());
    assert!(store.next_notification_delivery_at().await.expect("next").is_none());
    // Newest first.
    assert_eq!(all[0].id, c[0].id);
}

async fn notify_rules_crud(store: StoreRef) {
    let t = store.create_tenant("rules-co").await.expect("create_tenant").id;
    let (job, _) = running_run_in(&store, t, "theirs").await;
    let created = store
        .create_notification_rule(t, "ops", Some(job), "https://hooks.example/ops", None)
        .await
        .expect("create");
    assert!(created.enabled, "a new rule is on");
    rule(&store, DEFAULT_TENANT_ID, "default-tenant-rule", None).await;

    // Scope: a tenant sees its own, a system caller sees all.
    let own = store.list_notification_rules(Some(t)).await.expect("list");
    assert_eq!(own.iter().map(|r| r.name.as_str()).collect::<Vec<_>>(), ["ops"]);
    assert_eq!(store.list_notification_rules(None).await.expect("list").len(), 2);
    assert!(store.get_notification_rule(created.id, Some(t)).await.expect("get").is_some());
    assert!(
        store.get_notification_rule(created.id, Some(DEFAULT_TENANT_ID)).await.expect("get").is_none(),
        "another tenant's rule is not found"
    );

    // An edit changes what it names and leaves the rest.
    let edited = store
        .update_notification_rule(
            created.id,
            NotificationRuleUpdate {
                name: Some("ops-team".into()),
                signing_secret: Some(Some("secret:k".into())),
                ..Default::default()
            },
        )
        .await
        .expect("update");
    assert_eq!(edited.name, "ops-team");
    assert_eq!(edited.signing_secret.as_deref(), Some("secret:k"));
    assert_eq!(edited.job_id, Some(job), "untouched");
    assert_eq!(edited.url, "https://hooks.example/ops");
    assert!(edited.enabled);

    // The two fields that can be empty can be cleared.
    let cleared = store
        .update_notification_rule(
            created.id,
            NotificationRuleUpdate {
                job_id: Some(None),
                signing_secret: Some(None),
                url: Some("https://hooks.example/new".into()),
                enabled: Some(false),
                ..Default::default()
            },
        )
        .await
        .expect("update");
    assert_eq!((cleared.job_id, cleared.signing_secret.as_deref()), (None, None));
    assert_eq!(cleared.url, "https://hooks.example/new");
    assert!(!cleared.enabled);
    assert_eq!(cleared.name, "ops-team");
    let read = store.get_notification_rule(created.id, None).await.expect("get").expect("exists");
    assert_eq!((read.job_id, read.enabled), (None, false), "the edit was stored");

    store.delete_notification_rule(created.id).await.expect("delete");
    assert!(store.get_notification_rule(created.id, None).await.expect("get").is_none());
    assert!(store.list_notification_rules(Some(t)).await.expect("list").is_empty());
    assert!(
        matches!(store.delete_notification_rule(created.id).await, Err(ArbiterError::NotFound(_))),
        "deleting twice"
    );
    assert!(matches!(
        store.update_notification_rule(created.id, NotificationRuleUpdate::default()).await,
        Err(ArbiterError::NotFound(_))
    ));
}

async fn notify_delete_closes_pending(store: StoreRef) {
    let (job, run) = running_run_in(&store, DEFAULT_TENANT_ID, "closing").await;
    let gone = rule(&store, DEFAULT_TENANT_ID, "going-away", None).await;
    let kept = rule(&store, DEFAULT_TENANT_ID, "staying", None).await;
    fail(&store, run, "boom").await;

    store.delete_notification_rule(gone).await.expect("delete");
    let closed = &deliveries(&store, gone).await[0];
    assert_eq!(closed.state, DeliveryState::Failed, "nothing is left waiting for a deleted rule");
    assert!(closed.last_error.as_deref().unwrap_or("").contains("deleted"));

    let claimed = store.claim_notification_deliveries(10, 60).await.expect("claim");
    assert_eq!(claimed.len(), 1, "only the remaining rule's delivery is sent");
    assert_eq!(claimed[0].url, "https://hooks.example/staying");

    // A later failure reaches the remaining rule alone.
    let run2 = another_running_run(&store, job, 10).await;
    fail(&store, run2, "boom").await;
    assert_eq!(deliveries(&store, gone).await.len(), 1);
    assert_eq!(deliveries(&store, kept).await.len(), 2);
}

async fn notify_test_delivery(store: StoreRef) {
    let target = rule(&store, DEFAULT_TENANT_ID, "target", None).await;
    let bystander = rule(&store, DEFAULT_TENANT_ID, "bystander", None).await;
    store
        .update_notification_rule(
            target,
            NotificationRuleUpdate { enabled: Some(false), ..Default::default() },
        )
        .await
        .expect("disable");

    let queued = store.queue_test_delivery(target).await.expect("queue_test_delivery");
    assert_eq!(queued.event.kind, EventKind::Test);
    assert_eq!(queued.state, DeliveryState::Pending);
    assert!(queued.event.job.is_none() && queued.event.run.is_none());

    let listed = deliveries(&store, target).await;
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].id, queued.id);
    assert!(deliveries(&store, bystander).await.is_empty(), "a test goes to the rule it was asked for");

    let claimed = store.claim_notification_deliveries(10, 60).await.expect("claim");
    assert_eq!(claimed.len(), 1, "a disabled rule can still be tested");
    assert_eq!(claimed[0].event.kind, EventKind::Test);

    assert!(matches!(
        store.queue_test_delivery(Uuid::new_v4()).await,
        Err(ArbiterError::NotFound(_))
    ));
}

// Several senders claim at the same moment: every delivery goes to exactly one of them.
async fn notify_racing_claims(store: StoreRef) {
    let id = rule(&store, DEFAULT_TENANT_ID, "busy", None).await;
    let n = 40;
    for _ in 0..n {
        store.queue_test_delivery(id).await.expect("queue_test_delivery");
    }
    let mut handles = Vec::new();
    for i in 0..6u64 {
        let s = store.clone();
        handles.push(tokio::spawn(async move {
            tokio::time::sleep(std::time::Duration::from_millis(i)).await;
            let mut mine = Vec::new();
            for _ in 0..4 {
                mine.extend(s.claim_notification_deliveries(7, 600).await.expect("claim"));
                tokio::task::yield_now().await;
            }
            mine
        }));
    }
    let mut claimed = Vec::new();
    for h in handles {
        claimed.extend(h.await.expect("join"));
    }
    claimed.extend(store.claim_notification_deliveries(100, 600).await.expect("claim"));
    let ids: HashSet<Uuid> = claimed.iter().map(|c| c.id).collect();
    assert_eq!(ids.len(), claimed.len(), "a delivery was handed to two senders");
    assert_eq!(claimed.len(), n, "every delivery was handed out");
    assert!(claimed.iter().all(|c| c.attempt == 1));
}

async fn notify_pruned(store: StoreRef) {
    let (_, run) = running_run_in(&store, DEFAULT_TENANT_ID, "old").await;
    let id = rule(&store, DEFAULT_TENANT_ID, "all", None).await;
    fail(&store, run, "boom").await;
    assert_eq!(deliveries(&store, id).await.len(), 1);

    // Nothing is older than an hour ago.
    store.prune_runs(Utc::now() - Duration::seconds(3600)).await.expect("prune_runs");
    assert_eq!(deliveries(&store, id).await.len(), 1);

    store.prune_runs(Utc::now() + Duration::seconds(60)).await.expect("prune_runs");
    assert!(deliveries(&store, id).await.is_empty(), "the event and its delivery went with the run");
    assert!(store.next_notification_delivery_at().await.expect("next").is_none());
    assert!(store.get_notification_rule(id, None).await.expect("get").is_some(), "the rule stays");
}
