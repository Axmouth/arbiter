# Arbiter Follow-ups

A single tracked home for deferred work, so it is not scattered across code TODOs.
Order roughly reflects intent: lock in a reliable scheduler first, then wire up the
partial features, then differentiate.

## Status legend

Every item below starts with exactly one bracketed stage tag, so the file stays
greppable / mechanically accessible (e.g. `grep '\[PLANNED\]' FOLLOWUPS.md`).

- `[DONE]` — complete and verified.
- `[WIP]` — actively in progress.
- `[PLANNED]` — committed, not started.
- `[IDEA]` — under consideration / future direction, not yet committed.
- `[BLOCKED]` — cannot proceed until a dependency is resolved.
- `[BUG]` — a known defect to fix, reproducible but not yet root-caused or resolved.

These are the only valid stages. If none of them sufficiently describes an item's
state, add a new stage to this list before using it — never invent an ad-hoc status
inline. Keeping the vocabulary closed is what makes the file greppable.

## 1. Finish the reliable core (lock-in + wire the partials)

Mostly "modeled but not enforced" — the credibility gap between demo and production.

- `[DONE]` Worker capacity. The worker tracks in-flight run tasks (an RAII counter) and
  claims only up to `cfg.capacity`, instead of over-spawning (the old
  `count_local_running_tasks()` stub returned 0).
- `[IDEA]` Calibrate worker capacity and per-job "work weights" over time (a job's cost is
  not 1 slot uniformly). Ties into load-aware routing. Needs the benchmark harness (§6) to
  measure against.
- `[DONE]` Per-job `max_concurrency` is enforced at claim, on both stores: a job never has
  more runs in the running state than its limit, further due runs wait in the queue in
  order, and runs held back by their job's limit do not use up a worker's claim limit
  (conformance `claim::job_limit_*`, `claim::full_job_does_not_hold_up_others`,
  `claim::raised_job_limit_*`). store-pg locks the job row for the length of a claim, so
  that workers claiming at once cannot each start a run under the same count; store-sqlite
  claims in one statement. The API refuses a limit below 1. A slot is held from claim
  until the run is finalized, put off for a retry, or reclaimed, so a dead worker's runs
  hold theirs until the reaper takes them back. Left open:
  - `[PLANNED]` Say so where a run waits: an overdue queued run of a job at its limit
    looks stuck on the run page and in the lists.
  - `[IDEA]` A per-job choice for a run that comes due while the job is at its limit:
    wait (today), or skip it. A job that takes longer than its schedule's interval
    otherwise builds a queue that never drains. Related to the misfire policies, but a
    different question: those are about runs the scheduler missed, this is about runs
    that arrive on time and find the job busy.
  - `[PLANNED]` While a run waits on its job's limit the worker rechecks every tick
    (200 ms): `next_claimable_at` reports the waiting run as due. Harmless, since the
    finish of a run wakes the claim loop anyway, but `next_claimable_at` could leave such
    runs out and rely on that wake-up and the backstop.
- `[DONE]` Misfire policies. The scheduler scans a bounded look-back window
  (`[scheduler] misfire_catchup_secs`, `0` = disabled) and applies each job's
  `MisfirePolicy` to missed fires: Skip / RunAll / Coalesce / RunImmediately (collapse
  to the latest missed) / RunIfLateWithin(d). Decision logic is pure and unit-tested in
  the scheduler crate; backfill goes through the idempotent insert. `misfire_catchup_secs`
  caps the unbounded family (RunAll / Coalesce / RunImmediately); self-windowed policies
  (RunIfLateWithin(d)) use their own window regardless of the cap, so a per-job policy
  works without an operator enabling global catch-up.
- `[IDEA]` Richer misfire variants: windowed/count-based policies, e.g. "run all missed
  in the last N min" (`RunAllWithin(d)`), "run only if fewer than K were missed",
  or decisions relative to the next upcoming fire (skip a stale run if the next one is
  imminent). Each is a new arm on the per-job `MisfirePolicy` enum + `select_misfire_fires`
  match (+ a unit test); self-windowed, so still bounded by the cap. No loop/storage
  changes needed.
- `[DONE]` Retries. Per-job retry policy (`max_attempts` + fixed/exponential/fibonacci
  backoff with mandatory jitter); `retryable` outcomes requeue with backoff (§3a).
- `[DONE]` Timeouts for every runner (`timeout_sec`), the shell runner included. A timed-out
  subprocess is killed together with everything it started (its process group on Unix,
  `taskkill /T` on Windows), since killing only `sh -c "a; b"` leaves `a` running with the
  output pipes open. The timeout is reported as the run's error. Both kill paths have
  been run: Windows on a developer machine, Unix in the Linux image.
- `[PLANNED]` Reaper placement. Run the reaper only on the leader/reaper node, not every
  worker (`worker/src/lib.rs:40`). (Retention pruning is already leader-gated; fold the
  reaper into the same pattern.)

## 2. Prearming (priority feature)

Prepare slow per-run ceremony (SSH handshake, DB connect, HTTP auth token, docker pull)
*ahead* of the scheduled instant, then fire precisely on time with no setup latency.
Differentiator vs Cronicle, which sets up inline.

- `[DONE]` First stage: the mechanism. A job has a lead (`jobs.prearm_secs`, 0 to 30,
  default 0; `prearmSecs` in the API, "Prepare ahead" on the job form). `claim_job_runs`
  hands out runs that are due (running, as before) and runs within their job's lead of
  being due (`armed`: owned by the worker, no start time). The worker resolves the run's
  secret references, waits for the time on a local timer, asks the store to make the run
  running (`start_armed_run`) and starts it only on a yes.
  - The run lifecycle has the extra phase: `queued -> armed -> running -> terminal`.
    `armed` counts against the job's concurrency limit, takes one of the worker's places,
    can be cancelled, and is removed with the job's other upcoming runs.
  - Reaper and stop: an armed run is requeued with the running ones when its worker is
    declared dead or hands its runs back. A worker that is told to stop gives an armed
    run back at once (`unarm_run`) instead of starting it, so another worker can.
  - A lookup that fails ahead of time is made again at the run's time and only then
    decides the run. Claiming early never fails a run that would have worked.
  - Conformance group `prearm` (12 cases, both backends), `worker/tests/prearm.rs`.
  - Migration `0002_prearm` on both backends, additive: nodes of the previous build keep
    working against it as long as no job has a lead, which only a new node can set.
  - Measured locally (shell job, database on the same machine): prepared runs started 3
    to 14 ms after their time, unprepared ones 12 ms on average. With nothing to prepare
    there is nothing to gain; the second stage is where the time is.
- `[DONE]` Second stage: warm what is slow, while the run is armed.
  - Python and Node: the interpreter is started ahead with `--hold stdin`. It imports
    the module, runs `prepare()`, resolves the entrypoint and waits for the line "go"
    on standard input, which the worker writes once the store has made the run running.
    The timeout counts from there. Output written while it waits reaches the store only
    once the run has started, so a held process leaves no trace on a run that is not
    started here; it is stopped, with everything it started, when the run is cancelled,
    given back or taken away.
  - PostgreSQL and MySQL: the connection is opened ahead, and only the query is left
    for the run's time.
  - Setting up is given no longer than the wait, and its failure decides nothing. A
    connection that could not be opened, or a held process that ended early (a
    `prepare()` that raised), sends the run down the unprepared path at its time, where
    it gets the try it would have had anyway. A `prepare()` with side effects can
    therefore run twice in that case.
  - Measured locally with a Node job whose `prepare()` takes 800 ms: with a 20 second
    lead the entrypoint was called 10 and 23 ms after the run's time, without a lead
    887 and 893 ms after it.
  - `worker/tests/prearm.rs`: Node and Python prepared ahead and called on time, the
    second try after a failed `prepare()`, a held process stopped on cancel, and a
    query that finds its connection opened ahead (needs `ARBITER_TEST_DATABASE_URL`).
  - `[PLANNED]` Left open. HTTP jobs (name lookup and connection). Per-config pools once
    shared runner configs exist: prearm becomes "ensure the pooled connection is ready"
    rather than a fresh open each time. A worker learns that an armed run was cancelled
    only at the run's time, so a held process lives until then. A connection opened
    ahead that has gone bad by the run's time fails the query as a retryable error; it
    is not checked first, which would cost the round trip this saves.
- `[PLANNED]` Use the window: a setup failure found ahead of the time could apply the
  misfire or retry policy instead of firing into failure. Today the failure is only
  retried at the time.
- Known limits of the first stage:
  - The lead is at most 30 seconds because the scheduler creates runs 60 seconds ahead.
  - The run starts by the worker's clock, and one store round trip after the timer fires.
  - A worker that crashes while it holds an armed run delays that run until the worker
    is declared dead. Unprepared, another worker would have taken it on time. `[IDEA]`
    let other workers take over an armed run that is overdue by more than a moment.
  - The configuration is fixed when the run is armed: an edit to the job inside the lead
    reaches the next run.
  - `[IDEA]` Whether new jobs should get a lead by default, and a global default that a
    job overrides. Off by default for now: it changes when runs are claimed, and holds
    a worker's place for the length of the lead.

## 3. Runners + shared configs

- `[WIP]` Runners beyond shell. HTTP runner works end to end on **both** backends
  (worker `execute_http_request`: 2xx = success, other = failure w/ code, transport
  error = failure; SQLite stores http config and builds Http snapshots).
  - `[DONE]` Python/Node execution. Worker runs them via a shared `run_subprocess`
    helper (env injection + per-run timeout + clean stdout/stderr capture, reused by
    the shell runner). Convention: Python `python3 -c "from {module} import {class};
    {class}()"`, Node `node -e "require('{module}').{fn}()"`. SQLite has
    `job_runner_python`/`job_runner_node` + `job_env_vars` tables, create_job/snapshot/
    listing parity, and loads env into shell/python/node snapshots (parity with PG).
    Enforced by conformance `claim::carries_python_snapshot`/`carries_node_snapshot`
    (both backends) and real-execution `worker/tests/full_flow.rs::{python,node}_runner_full_flow`.
  - `[PLANNED]` Richer runner contract (beyond process-level). A defined task
    shape/SDK (implement a class/function returning a structured result) so output,
    error, and logs are first-class instead of stdout-scraping. See §3a.
  - `[DONE]` Postgres/MySQL execution. Worker `execute_pgsql_query`/`execute_mysql_query`
    connect with the resolved password and run the query (success reports rows affected as
    JSON; query error = failed, connection/timeout = retryable). The password is a secret
    reference resolved at execution via `SecretResolver` (the snapshot carries a reference,
    never plaintext). pgsql live-tested against the test PG (success/failed/retryable);
    mysql implemented on the same path. SELECT result-set capture is a future enhancement.
  - `[DONE]` Secret references in env vars: a subprocess runner env value of the form
    `secret:<name>` is resolved at execution (`SecretResolver` wired through worker_tick ->
    spawn_run_task; `node` builds the `SecretManager`). Full-flow tested on SQLite.
  - `[IDEA]` Make subprocess runs (shell/python/node) a bit stateful: persist the child
    PID (+ owning worker/node id) on the run, so a restarted worker can see/clean up what
    was in flight. Caveat: a worker crash usually takes its children down (or orphans them
    to init), so this is mainly for visibility/cleanup, not reliable reattach.
- `[PLANNED]` Shared runner configs: DB credentials, HTTP auth, SSH config shared between
  jobs (`worker/src/lib.rs:168`, schema). Natural home for the warm connection pools that
  prearming uses.
  - `[PLANNED]` Config validation: a "test" action verifying a config works without running
    the job (connect to the DB / open the SSH session / auth the HTTP step), no mutations.
    Surfaced in the config UI (§9).
  - `[PLANNED]` SSH runner + config (run a command over SSH, or SSH-then-run) + UI.
  - `[PLANNED]` HTTP auth workflow: an optional pre-step that fetches a token (request +
    extraction) and applies it (header/cookie) to the run.
- `[IDEA]` Runner output-type validation: for DB runners, prepare/parse the query
  (sqlx/sqlparser) to know the result shape ahead of time. Harder for other runners (could
  learn/remember between runs). Pairs with the richer result contract (§3a).
- `[DONE]` Secrets storage/retrieval (single-node), see §13 / `SECRETS.md`. References use a
  `secret:<name>` string convention (no uuid newtype needed). The store enforces name
  uniqueness (`secrets.name UNIQUE`). When tenancy lands this becomes unique-per-tenant to
  avoid cross-tenant overlap (§14). Rotation is designed (SECRETS step 6).

## 3a. Richer runner contract (structured results, beyond process level)

Today a run yields only `exit_code` + raw stdout/stderr. That cannot separate a
structured **return value** from incidental logging, a **typed error** (class/message/
stack) from a generic non-zero exit, **retryable** vs **permanent** failure, **logs**
(a leveled stream) from **output**, or **progress/heartbeat** for long tasks. This is
Cronicle's weak spot (stdout-scraping). Design as layers, opt-in, keeping process level
as the universal floor:

Chosen design (see `RUNNER_RESULT_PROTOCOL.md`): an injected **language-side runtime**
(Layer B, written in python/node) that imports the user's callable, runs it, marshals the
return value by type, handles errors/logs, and **owns the transport** -- so file -> socket
-> ws is a Layer B/A change, user code (`run(ctx) -> X`) untouched. Vendored now: a single
stdlib-only file the worker writes to temp and invokes (zero pip/npm install).

- `[DONE]` (a) Process level. Exit code + captured streams; runs any script/binary
  (`run_subprocess`).
- `[DONE]` P1 (b) Structured result protocol via injected runtimes. `worker/runtimes/
  arbiter_runtime.{py,js}` (stdlib-only, `include_str!`'d). Worker `ensure_runtime_file`
  writes the runtime **once** to a content-addressed reused path (atomic temp+rename);
  `execute_runtime` hands the child the handshake on **argv** (`--module/--entry/
  --result-file/--run-id/--transport/--protocol`) -- env stays the job's own vars only, so
  no env pollution or grandchild leak. `file` transport: result is a `tempfile` (RAII
  `TempPath` cleanup, owned upstairs). Result doc `{protocolVersion, status, output,
  error{type,message,stack}}`; mapped onto existing `output`/`error_output`/`exit_code`
  columns (no migration yet); falls back to the raw process outcome if absent.
  `prepare`/`run` lifecycle defined (`prepare` inline in v1). Full-flow: python/node
  return-value, structured python dict output, structured node error
  (`worker/tests/full_flow.rs`).
  - `[PLANNED]` Worker-side sweep of crash-orphaned `arbiter-result-*` temp files (TempPath
    covers the normal path; a kill mid-run can orphan one). Fits the maintenance loop.
- `[DONE]` Structured outcome + retry (the data-model half of P2). `job_runs` now has
  `stdout`/`stderr` (text streams) + typed `result`/`result_media_type` and
  `error`/`error_media_type` + `result_status` (success|failed|retryable) + `attempt`;
  output is text + media type (json is just `application/json`), so shell=stdout,
  http=body+Content-Type, runtime=return value (json/text) -- streams stay separate from
  the answer. Per-job retry: `max_attempts`/`backoff_strategy` (fixed|exponential|
  fibonacci)/`backoff_base_secs`/`backoff_cap_secs`, mandatory full jitter
  (`core::next_retry_delay`, unit-tested). Worker maps each runner to a `RunOutcome` and,
  on `retryable` while attempts remain, calls `reschedule_for_retry` (requeue with backoff);
  `finalize_run` records terminal outcomes. HTTP 408/425/429/5xx + transport errors +
  shell `exit 75` (EX_TEMPFAIL) are retryable. Conformance: `outcome::*`, `retry::*` (both
  backends); full-flow: `shell_runner_retries_on_tempfail`, structured python/node
  output/error. API: optional `retry` on create/update job.
- `[PLANNED]` P2 remainder: `socket` transport + resident mode -> prearm; `ARBITER_EVENTS_FILE`
  NDJSON (logs/progress/heartbeat) + `last_heartbeat`/`progress` columns + reaper heartbeat.
- `[PLANNED]` P3: published pip/npm SDK packages; richer `ctx` (params, secrets, artifacts).

Notes: backend-agnostic (worker-side; result lands in run columns). Unifies several planned
items -- JSONB `output` (§6), log streaming (§4/§12), retry policy, progress -> reaper
heartbeat. Raw `-c`/`-e` invocation dropped in favor of the runtime; a no-runtime raw path
can return as an opt-out fallback if needed.

## 4. To surpass Cronicle (high-value UX/features)

Cronicle's foundation (Node runtime, bespoke flat-file storage) is weaker than arbiter's
(single binary, real DB); the gap is features/UX. Close the high-value 20%.

- `[DONE]` Real-time log capture + streaming: output is stored as append-only chunks while
  a run executes and the run page follows it over the per-run event stream (see section 8).
- `[DONE]` Failure notifications, webhook first: a run that fails for good is posted to
  the addresses a tenant has set up (Settings, Alerts), signed if the rule has a key,
  retried six times over about three hours, with each rule showing what became of its
  recent messages. Built as the event layer of `NOTIFICATIONS.md` (see "What is built"
  there): the event and its deliveries are written with the failed state, and worker
  nodes claim and send them. Left open:
  - `[PLANNED]` Say more in the message: a shell job that exits non-zero has no error
    text, so the receiver gets the exit code and nothing else. The end of the run's
    output, and a link to the run (needs a configured public address), would make the
    message useful without opening Arbiter.
  - `[PLANNED]` More events over the same layer: recovery after a failure, repeated
    failures, a run waiting too long, a worker going offline. Rules then need to say which
    events they want; today a rule means "failed runs".
  - `[PLANNED]` The in-app inbox: the events are stored but nothing lists them.
  - `[PLANNED]` Message formats for chat tools. The body is Arbiter's own JSON, which a
    chat webhook does not render; today that takes a small adapter on the receiving side.
  - `[IDEA]` Email as a channel.
  - `[PLANNED]` An address is as trusted as an HTTP job's: a tenant operator can make a
    worker node send a POST anywhere the node can reach, including inside its network.
- `[IDEA]` Job/event chaining — run B on success/failure of A (high value; defer if
  forced).
- `[IDEA]` Custom inbound webhooks that trigger (templated) jobs. Needs a mechanism to
  decide which node hosts the endpoint in a cluster.

## 5. Workflows

- `[IDEA]` Workflow-style features (chaining, fan-out/fan-in, conditional steps, DAGs),
  after the reliable scheduler and prearming. Keep out of the core until the single-job
  lifecycle is rock solid.
- `[IDEA]` Job templates with fillable fields, and chaining templated jobs so one job's
  output feeds the next's inputs (the data-passing layer under workflows).

## 6. Storage / backends

- `[DONE]` Retention / pruning. `RunStore::prune_runs(older_than)` on both backends
  (conformance `retention` group); leader prunes on an interval in the worker loop,
  configured via `[retention]` (`run_retention_days`, `prune_interval_secs`; `0` days
  disables); `POST /api/v1/runs/prune?older_than_days=N` triggers a manual prune.
  - `[PLANNED]` Soft-delete window for runs (needs a `job_runs.deleted_at` column) for the
    "smaller index, keep history longer" case.
  - `[PLANNED]` UI for retention — see UI section.
- `[DONE]` store-pg `am_i_leader` now uses a lease row (a `leader_lease` table, matching
  SQLite) instead of a pooled, session-scoped advisory lock, fixing single-node
  stability and giving TTL-based failover. Covered by `leadership::stable_across_calls`
  on both backends.
- `[DONE]` `output` representation mismatch resolved: unified to **TEXT** on both backends
  (PG `output` JSONB -> the new `stdout`/`result` TEXT columns; SQLite already TEXT). Output
  is text + a media type (`result_media_type`), so json is `application/json` text rather
  than a JSONB column. See §3a. (If native JSON querying is ever needed, add a typed/
  generated column then.)
- `[DONE]` SQLite execution parity. SQLite `claim` now builds + persists + attaches the
  config snapshot (Shell and Http), so the worker can execute SQLite-backed runs; added a
  `job_runner_http` table + `create_job`/listing support. Enforcing conformance cases
  (`claim::carries_shell_snapshot` / `carries_http_snapshot`) fail any backend whose
  claim lacks a usable snapshot -- closing the blind spot that let SQLite pass while
  unable to execute. Full-flow per-runner tests (`worker/tests/full_flow.rs`) run a real
  shell command, a mocked HTTP request, and real python + node runs end to end on SQLite.
- `[DONE]` SQLite env vars: added the `job_env_vars` table; SQLite loads env into
  shell/python/node snapshots (parity with PG's `load_env_for_job`). Subprocess runners
  inject it (`run_subprocess`).
- `[DONE]` Job env-vars Store API: `set_job_env` (replace-all) / `get_job_env` on `ApiStore`
  (both backends); API `GET`/`PUT /api/v1/jobs/{id}/env` + optional `env` on create/update
  (env is a sub-resource, kept out of `JobSpec`). Conformance: `env::set_get_roundtrip`,
  `env::set_replaces_all`, `claim::carries_env_snapshot` (both backends). Future: env values
  may be secret references (§13).
- `[PLANNED]` Cross-backend migration -- **omni-directional** via a canonical dump. Define
  one backend-agnostic serialization (a "grand JSON" with all data: jobs/runs/users/
  settings/env/...). Each backend implements **export -> JSON** and **import <- JSON**, so
  any direction works (SQLite <-> Postgres <-> Ganglion) with N+N impls, not N^2 pairwise
  migrations. Not urgent; first cut a CLI export/import. Define what transfers (in-flight
  runs, id stability, snapshots), and online vs offline/downtime semantics. The uniform
  `Store` trait + conformance suite make this tractable.
- `[PLANNED]` Conformance additions: fencing/HA groups are future (`multi_node` —
  Ganglion / distributed SQLite).
- `[PLANNED]` Scheduler query optimization: materialization is N queries. Aim for a constant
  few (batch the due-jobs scan + batch-insert runs) plus caching/invalidation to cut polling
  and avoid double insertions.
- `[PLANNED]` `list_jobs` N+1: PG loops `load_jobspec_full` per job. Collapse to one query
  (or batched joins).
- `[PLANNED]` Split `store-pg/src/lib.rs` into modules (jobs/runs/workers/secrets/...). It is
  one large file.
- `[IDEA]` Additional backend: MongoDB (the conformance suite makes a new backend tractable).
- `[IDEA]` Benchmark harness: runs/sec materialized + claimed + completed, to guide the
  capacity/weight algos (§1).

## 7. Model / types

- `[PLANNED]` Cron as a real type, not `String` (`core/src/lib.rs:69`).
- `[IDEA]` `JobRun` possibly as a state enum for tighter state alignment
  (`core/src/lib.rs:349`).
- `[PLANNED]` Stricter HTTP runner types (`core/src/lib.rs:206`).
- `[IDEA]` A `Lost` run state for runs whose worker vanished mid-flight (distinct from a
  clean Failed). The schema state check already anticipates adding it.

## 8. API / admin / cluster

- `[DONE]` One binary, role-composed. `arbiter-node` is the single process; it is a
  cluster member with its own identity that runs any subset of `api`/`scheduler`/`worker`
  roles, toggled by `[roles]` config (env `ARBITER_ROLES_*`), default all-on. The `api`
  crate is now a library mounted by the api role (`arbiter_api::run_http_api`), not a
  separate binary. This is what lets the api role hold a KEK (it runs in a node), so
  secret/config/tenant write endpoints can encrypt. Compose has api-only + worker-only
  example services.
- `[PLANNED]` Decouple node identity from worker-table registration: today every node
  (even api-only) goes through `load_or_register_identity`, which inserts a `workers` row
  and locks `/data/worker-id`. An api-only node should get a stable node id without
  registering as a worker. Do this when the worker-only/api-only split needs to be clean
  (multi-node), so api-only nodes do not show up as phantom workers.
- `[DONE]` Multi-node KEK distribution: `SecretManager::reconcile_shares` seals the active
  KEK to every approved node missing a share (`node_keys` -> `kek_shares`), run on a 30s
  task by any node holding the KEK (idempotent). The join side: `load_or_join_kek` in the
  node registers this node's key (via `load_or_bootstrap`) and waits for a holder to seal a
  share, then loads. So a fresh worker or api-only node on another host gets the KEK and can
  resolve/create secrets. Tested end to end in `arbiter-secrets`.
- `[DONE]` KEK approval gate: a joining node registers as `pending` (only the founder, who
  bootstraps the KEK, self-approves); a restart never downgrades an approved node. Reconcile
  seals only to `approved`, so secret access requires explicit admission. Admin API
  (system-admin only): `GET /api/v1/node-keys`, `POST /api/v1/node-keys/{id}/approve` and
  `/revoke`, plus a Keyholders UI panel. Conformance + `arbiter-secrets` cover pending ->
  no-seal -> approve -> seal -> load.
- `[DONE]` KEK rotation engine + ack barrier: rotation follows publish -> ack barrier ->
  re-wrap -> retire (lifecycle `pending -> active`, old `active -> retiring -> retired`, one
  active at a time). `SecretManager::rotate_kek` initiates + drives; `drive_rotation` is
  idempotent and resumable. The barrier holds activation/re-wrap until every approved node
  has acked the new version, so no live node is locked out mid-cutover. `refresh_keyring`
  (on every node's periodic KEK task) loads versions sealed since startup, acks them, and
  drops retired ones, so a long-running node follows rotations without a restart. Store
  primitives `ack_kek_share` + `delete_kek_shares` (no key hoarding on retire, I6) both
  backends + conformance `secrets::ack_and_delete_shares`. Reports `RotationStatus` (phase +
  nodes_acked/total + secrets_rewrapped/total). Surfaced as `SecretAdmin::rotate_kek`/
  `drive_rotation` + `POST /api/v1/secrets/rotate` (system admin) + a "Rotate KEK" button on
  the Keyholders page showing phase + counts. Completes revocation (revoke then rotate locks
  the node out). Tests: rotate-rewraps, locks-out-revoked, waits-for-all-acks.
- `[DONE]` Rotation completion + live progress: every node's KEK task also runs
  `drive_rotation` (idempotent, concurrent-safe) so a cluster rotation finishes as nodes
  ack. Evict (`DELETE /api/v1/node-keys/{id}`, status `evicted`) drops a dead node from the
  approved set so it cannot stall the barrier. `core::rotation_status` derives progress from
  stored state (no KEK), served as `GET /api/v1/secrets/rotation` and as Server-Sent Events
  at `GET /api/v1/secrets/rotation/stream` (cookie auth via the browser EventSource); the
  Keyholders page renders a live two-bar progress from the stream. First SSE use in the app
  (deps `async-stream`, `futures` on arbiter-api). `[PLANNED]` chunked transaction-backed
  re-wrap for very large secret sets; survey other SSE-worthy endpoints (run/job live status,
  worker liveness) now that the convention exists.
- `[WIP]` Broaden SSE (started). `[DONE]` reusable `change_stream` helper (api `sse.rs`) +
  `useChangeStream` hook (the React interface; `polled` in `web-ui/src/lib/poll.svelte.ts`
  does this job in the Svelte one) + dashboard runs feed: `GET /api/v1/runs/stream` pings on
  the `arbiter_runs` notify channel; RunsPage and JobDetail history invalidate `['runs']` on
  ping and dropped their fixed polls (RunsPage defaults to Live, poll selector kept as an
  optional override). Verified live (connect ping + a second ping on run-now).
  `[DONE]` live run view: `get_run` store method (both backends + conformance) +
  `GET /runs/{id}` + `GET /runs/{id}/stream` (payload `snapshot_stream` helper, closes on
  terminal). The worker streams subprocess stdout/stderr to the run row as it runs (chunk
  based, ~500ms flush via `update_run_output`; claim + finalize also fire the runs notify so
  the whole queued -> running -> done lifecycle pushes); RunDetail shows output grow live via
  `useRunStream`. Verified live (incremental no-newline output + prompt terminal +
  self-closing stream). `[DONE]` jobs list feed: `GET /api/v1/jobs/stream` (change ping on
  `arbiter_jobs`); JobsPage subscribes, useJobs dropped its 10s poll. `[DONE]` worker
  presence: new `arbiter_workers` notify channel (fired on `insert_worker` register +
  `reclaim_dead_workers_jobs`, both backends; reclaim also pings runs); `GET
  /api/v1/workers/stream` pairs that notify with a 5s backstop tick (presence offline aging
  is time-derived, so a tick is needed regardless); WorkersPage subscribes, dropped its 10s
  poll. All polling list pages are now SSE-driven.
- `[WIP]` Append-only log storage (replaces the whole-blob rewrite). `[DONE]` foundation: a
  `LogStore` capability + `run_log_chunks` table on both backends (append-only per-entry
  chunks keyed by run/attempt/seq, source of truth for output, off the hot `job_runs` table,
  pruned with the run; conformance `logs::*`). StackStorm-style chunks, all in the Store (no
  files) so it stays distributed. `[DONE]` worker appends chunks during a run (byte-accurate,
  ~500ms flush, capped by `worker.max_log_bytes` with a truncation marker) instead of the blob
  rewrite. `[DONE]` paginated `GET /runs/{id}/logs` (tail-first, before/after cursors) + the
  per-run SSE now multiplexes `event: state` and `event: log` (append-only chunk deltas after
  a cursor, resumable via `?after=`). `[DONE]` RunDetail log viewer (`useRunLog` + `RunLogView`:
  tail-first, load-earlier, stderr tinted, near-bottom autoscroll, pop-out). Verified live
  (chunks for both streams + multiplexed SSE). `[DONE]` blob removed: dropped `stdout`/`stderr`
  columns from `job_runs`, the `JobRun` struct, and `update_run_output`. Output lives only in
  `run_log_chunks` now (no double storage, off the hot table); finalize/reschedule/get/list no
  longer touch it. Conformance + full-flow updated to read chunks. `[PLANNED]` optional capped
  tail `preview` on the runs list; virtualized scroll for very large logs (the viewer renders
  the paged-in window today). LOG STORAGE TRACK COMPLETE.
- `[IDEA]` Workflows / orchestration layer (chain jobs into a graph). Full brainstorm in
  `WORKFLOWS.md`: result pointers (json/xml/regex) into prior steps, branch on success/error,
  conditional + multi branches, loop-back, fan-out over list output, shared workflow state,
  schema infer/declare/validate + drift warnings, declarative export/import (json/toml/xml),
  checkpoint/resume, and "a workflow is also a job". Not designed yet; revisit in a session.
- `[PLANNED]` Keep `IMPLEMENTED_SURFACE.md` (the reverse-roadmap inventory) current with
  every user-visible surface change, same commit (docs-currency directive).
- `[PLANNED]` Node-management endpoints + a cluster-join protocol.
- `[PLANNED]` Per-node config via the admin UI; per-node dashboard (`node/src/main.rs`).
- `[PLANNED]` The cluster of TODOs in `api/src/routes.rs` (auth/endpoints).
- `[DONE]` Role checks on every endpoint (see `TENANCY.md` section 3): writes need
  Operator or Admin, pruning and runtime settings need the system admin, user management
  is limited to the admin's own scope. `[PLANNED]` make a role change or a deleted user
  take effect at once (role and tenant are read from the 12-hour session token today).
  `[PLANNED]` keep the last system admin from being demoted (it already cannot delete
  itself).
- `[PLANNED]` API access tokens / PATs for programmatic API + Swagger UI use (alongside the
  JWT login flow).
- `[PLANNED]` Reenact-run endpoint: re-run a past run from its stored `config_snapshot`
  (distinct from ad-hoc run, which runs the job's *current* definition on demand).
- `[PLANNED]` Ad-hoc run scheduled for a future datetime (a one-off, not "run now").
- `[DONE]` Graceful shutdown. On a stop signal (Ctrl+C, SIGTERM, Ctrl+Break) the node
  stops planning and claiming, waits up to `worker.shutdown_grace_secs` (default 30) for
  its runs in progress, then stops the ones still going (a subprocess with everything it
  started) and hands them back to the queue at once, so another worker starts them
  without waiting for this one to be declared dead. A second signal ends the wait, a
  third ends the process. The API keeps serving until the worker is done. A run that is
  handed back, or reclaimed from a dead worker, keeps its attempt number and loses the
  output of the execution that was cut short (before, that output stayed and hid the
  first chunks of the next execution). Worker tests in `worker/tests/shutdown.rs`,
  conformance `release::*` and `reaper::requeued_run_starts_with_clean_output`. Checked
  live on Windows and in the Linux image. Left open:
  - `[IDEA]` Ask the job to stop before killing it: SIGTERM to its process group, a short
    wait, then the kill. Unix only; Windows has no counterpart for a console tree.
  - `[PLANNED]` A stopping node looks like any other until it is gone: `/health` answers
    as usual and the workers page shows it alive until its last heartbeat ages out
    (`dead_after_secs`). A draining state would let a load balancer and the page tell.
  - `[PLANNED]` The scheduler's leader lease is left to run out (10 s) instead of being
    given up, so planning pauses for that long when the leader stops.
  - `[PLANNED]` A run page that is open while its run is handed back has read part of
    the old output; whether it follows the next execution without a reload is unchecked.

## 9. UI (no changes yet; queued)

- `[WIP]` Svelte interface (`web-ui/`, see IMPLEMENTED_SURFACE.md). Open items:
  `[DONE]` the admin pages the React UI has, under one Settings section (Connections with
  inline secret creation, Secrets, Users, Tenants, Keyholders with rotation progress).
  Checked on a single node, as each role in a tenant and as a system viewer; rotation
  progress across several nodes has not been exercised;
  `[DONE]` filter runs by state with a count per state (`state` on `GET /runs`, plus
  `GET /runs/counts`; both stores, two conformance cases), which also gives the Overview
  exact totals;
  `[PLANNED]` a "last run per job" read for the job list, which today takes the newest 500
  runs plus one lookup per job that is not among them;
  `[DONE]` `DESIGN.md` rewritten for its design language, which replaces Calm
  Infrastructure;
  `[DONE]` it is the interface a node serves: its build goes to `ui_dist`, which is no
  longer tracked because the build carries font files;
  `[DONE]` the React app is removed. The Svelte app took over its folder, `web-ui`, and
  ts-rs exports into `web-ui/src/backend-types`;
  `[PLANNED]` a designed narrow-screen layout.
- `[DONE]` Live log streaming view + run detail (the run page).
- `[PLANNED]` Job duration graphs; per-worker run listing / worker detail.
- `[PLANNED]` Import/export of job definitions.
- `[DONE]` An armed run reads "Ready" and can be cancelled; the job form and page have
  the lead. `[PLANNED]` No filter or count of its own for the state, and the run page does
  not say which worker holds it.
- `[PLANNED]` Retention: a settings control for the window (`run_retention_days` /
  `prune_interval_secs`) and a manual "prune now" action. Backend is ready:
  `POST /api/v1/runs/prune?older_than_days=N` returns the count pruned.
- `[DONE]` Runs page: a "Group by job" toggle (collapsible per-job tables with counts) and
  a "Load more" button that grows the fetched window. Growing the window (rather than
  accumulating pages) keeps every shown run's state live under polling. `[PLANNED]` true
  incremental polling (fetch only new/changed) needs an `updated_at` cursor on runs - the
  current `scheduled_for` cursor would miss state changes to already-shown runs.
- `[DONE]` Tenant management UI (`web-ui` `/settings/tenants`, shown to admins): list tenants;
  system admins create them. `[PLANNED]` Tenant context/picker (needs a backend
  scope-override; today listings derive scope from the JWT only).
- `[DONE]` Users dashboard for the admin role (`web-ui` `/settings/users`, shown to
  admins): list,
  create (with role + tenant for system admins), edit (username/password/role), delete
  (self-delete guarded). Tenant is fixed after creation.
- `[DONE]` Shared DB-config UI (`web-ui` `/settings/connections`): create/edit/delete pgsql/mysql
  configs; the password field picks an existing secret (stored as a `secret:<name>` ref).
- `[DONE]` Inline secret creation for the DB-config password: the password field of the
  connection form (`web-ui/src/pages/settings/ConnectionsPage.svelte`) selects an
  existing `secret:<name>` ref or offers "New secret...", which reveals name/value inputs,
  creates the secret in place (one `POST /secrets`) and selects the new ref. No more
  page-hopping.
  `[PLANNED]` Extend the same inline-create affordance to job env `secret:<name>` values
  (the env key/value editor is freeform today, so a secret-aware value field is the remaining
  surface).
- `[DONE]` Job runner-config UI: the job form covers all six runner types (shell/http/pgsql/
  mysql/python/node) with per-type fields, a key/value env editor (values may be
  `secret:<name>`), retry settings, and the db runners pick a shared DB config. The job page
  renders the runner per-type and the env. `[PLANNED]` SSH configs and a "test config"
  action (§3).
- `[PLANNED]` Same-name job warning on create/edit. The React job form warned inline and
  confirmed before saving a duplicate name; the Svelte form does not.
- `[DONE]` The React interface was removed, and with it the work recorded here against
  it: its lint cleanup, and the polish pass toward the "Calm Infrastructure" design
  language. `DESIGN.md` describes the language that replaced that one.
- `[DONE]` Keyholders KEK-rotate flash (the rotation panel / table was "pushed down for a
  moment then back"). It was reported on the React Keyholders page, which is gone. On the
  Svelte page a replacement on a single node moves the layout once, when the result line
  appears, and nothing moves back (positions sampled every frame through a replacement).
  The progress bars of a replacement that spans several nodes have still not been watched.
- `[IDEA]` Notifications, webhooks, triggers, sensors: see `NOTIFICATIONS.md`. Conclusion:
  outbound webhooks are just an event-triggered HTTP run, inbound webhooks are a trigger
  source (defer to workflows), and the real feature is an event layer + per-tenant alert
  inbox. Captures the StackStorm/Cronicle gap analysis too.

## 10. CI / Docker follow-ups

- `[DONE]` Dockerfile `HEALTHCHECK` against `/health`. It passes for a node started with
  `ARBITER_ROLES_API=false`. A node whose api role is turned off in a config file is not
  detected and needs the check disabled where the container is run.
- `[PLANNED]` A tag/release workflow (publish versioned images/binaries on git tags).
- `[DONE]` The image carries the web interface: a Node stage builds `web-ui` and the result
  is copied to `/app/ui_dist`, where the api role serves it. `[PLANNED]` the Rust stage
  copies the whole repository, so a change to the interface alone still rebuilds the
  binary; copy only the workspace there to keep that layer cached.

## 11. Schema (`store-pg/migrations`, `store-sqlite/migrations`)

- `[DONE]` Schema migrations. Each backend keeps its schema as numbered files in its
  `migrations` directory, compiled into the binary (sqlx's migrator) and applied when a
  store connects: `PgStore::new` and `SqliteStore::connect`. A node therefore creates the
  schema in an empty database and, after an upgrade, applies what its database lacks
  before it does anything else; no script is run by hand and Compose no longer mounts
  one. Each migration runs in one transaction with its record (`_sqlx_migrations`).
  Nodes that start together are serialised by an advisory lock on PostgreSQL.
  - PostgreSQL's first migration is written to take over databases made by the init
    script that came before, at any state from the first release on: it creates what is
    missing and changes nothing else. Checked for each of the six states that script went
    through (same `pg_dump` as a new database, rows kept), and for the first of them by
    `store-pg/tests/migrations.rs` on every run. A database older than the first release
    is refused. This replaces `docker/upgrade_existing_database.sql`.
  - A database holding a migration the build does not know is refused: an older build
    cannot be started against a database a newer one has upgraded.
  - Applied migrations are recognised by a checksum of the file, so a file is never
    edited once it has been applied anywhere. A test in each backend holds the checksums
    and fails on an edit, on CRLF line endings (`.gitattributes` pins the files to LF),
    and on a migration that was added without being recorded.
  - SQLite files from before migrations carry no record of their schema and are refused.
    No node runs on SQLite yet, so only leftovers of tests are affected.
  - `[DONE]` Migration-aware nodes (raised 2026-12-01). A node of a newer build no longer
    changes the schema under running nodes of an older one when they could not live
    with the change.
    - Every node reports to a registry, whatever its roles (`nodes` table, migration
      `0003_nodes`; `NodeStore` on both backends): who it is, its roles, the newest
      migration its build knows, when it was last seen. A node that stops in an orderly
      way takes itself off at once; one that is killed ages out after 30 seconds.
    - Each migration states whether nodes without it can go on working (`OlderNodes`
      in the notes beside its checksum, `store-pg/src/migrate.rs`): `CanStay` or
      `MustStop`. A test refuses a migration without a note. All three so far can stay.
    - A node starts through `PgStore::start`. It applies what older nodes can live with
      at once. At a `MustStop` migration it looks for running nodes whose build lacks
      it; if there are any it applies nothing further, records in the registry that it
      is waiting and for which migration, logs who is in the way, and tries again every
      5 seconds. It goes ahead when they have stopped.
    - The nodes in its way pass the word on, since the waiting node serves nothing: a
      warning in their log, `GET /nodes` (every node, and each waiting upgrade with the
      nodes holding it), and a notice on every page of the interface naming the waiting
      node and the nodes to stop.
    - The platform owner can let it go ahead without stopping them (`POST
      /nodes/upgrade/allow`, a button on the notice behind a confirmation). The
      allowance is for one migration and is used up by it.
    - Builds from before the registry are seen through the `workers` table: a worker
      that reports without an entry among the nodes is in the way of any `MustStop`
      migration. Such a build without the worker role cannot be seen.
    - The check and the node's own entry are made under the migrator's lock, so a node
      that got through its start before the check is on record, and one that starts
      after it finds the newer schema and refuses.
    - `store-pg/tests/migrations.rs` stands a later build in with extra migrations:
      held back while an older node runs, released when it stops or goes silent or the
      upgrade is allowed, earlier migrations applied and later ones not, newer nodes not
      holding each other back. Conformance group `nodes`. Checked on the local node: the
      notice, allowing and taking back, the log line, and the stop record.
    - `[PLANNED]` Left open. Nothing proves a `CanStay` claim: it is the author's reading
      of the previous build, and a wrong one is found the hard way. A list of nodes in
      the interface (the registry is only shown when something waits). A waiting node
      has no health endpoint, so an orchestrator sees a container that is up and silent.
      The older nodes do not stop or drain themselves when the upgrade is allowed. The
      SQLite backend holds nothing back, having one node. `PgStore::new`, used by tests
      and tools, applies everything at once.
  - `[PLANNED]` Left open. No way to turn the automatic step off, to see what would be
    applied, or to apply it from the CLI ahead of a deployment. No downgrade path other
    than restoring a backup. The database user needs the right to change the schema, and
    on PostgreSQL older than 13 creating the `uuid-ossp` extension in an empty database
    needs a superuser.
- `[PLANNED]` Scheduled-vs-template jobs, retry/acceptance config, name uniqueness,
  HTTP-runner auth step, SSH prepare step, misfire-policy storage rework + constraints.
- `[PLANNED]` Unique constraint on job runner-config rows (one config per job per type).
- `[PLANNED]` Misfire storage rework: split the single `misfire_policy` string into
  `misfire_type` + `misfire_value` columns (value = the applicable time window). Track for
  now, do when it fits.

## 12. Runtime (admin-settable) settings

- `[DONE]` Settings store: a `settings` table (key/value) on both backends,
  `SettingsStore` (get/set/list) on the `Store` trait, conformance `settings` group.
  The shared DB is the cluster-replication substrate.
- `[DONE]` Typed, auto-refreshing wrapper: `core::RuntimeSettings` caches the settings
  snapshot and hands out typed accessors (`misfire_catchup_secs()`, `run_retention_secs()`,
  `prune_interval_secs()`) that fall back to static-config defaults. The scheduler and
  worker call those instead of stringly-typed `get_setting`. The cache refreshes on a
  change notification with a periodic poll backstop (no stale-until-restart, low DB load).
- `[DONE]` Change notification: `SettingsStore::await_settings_change` (default never
  fires = poll-only). Postgres uses `LISTEN`/`NOTIFY` (`set_setting` issues `pg_notify`);
  single-node SQLite uses an in-process `tokio::sync::Notify`. Best-effort by design — the
  backstop poll is the correctness guarantee, so a missed notify only adds bounded lag.
- `[PLANNED]` Migrate the remaining knobs to settings (worker `capacity`,
  tick/heartbeat intervals, `dead_after_secs`) via the same `RuntimeSettings` pattern.
- `[PLANNED]` Key validation/whitelist + typed coercion. `[DONE]` the write endpoint needs
  the system admin.
- `[PLANNED]` UI: a settings panel to view/edit (backend ready).
- `[DONE]` Worker run-claiming wakes on a notification: `RunStore::await_runs_change`
  (channel `arbiter_runs`) is fired by `insert_job_run_if_missing` (scheduler
  materialize), `create_adhoc_run` (run-now), and `reschedule_for_retry`. The worker loop
  `select!`s it against the jittered tick poll (the backstop), so a due run is claimed
  within ms instead of waiting out a tick; claiming stays race-safe across workers
  (`FOR UPDATE SKIP LOCKED`). Verified live: run-now executed end to end in ~30ms. This
  closes the scheduler->worker handoff (materialize -> wake -> claim) event-driven end to
  end.
- `[DONE]` Worker plans to the next due time instead of polling: the claim loop sleeps
  until `RunStore::next_claimable_at` (earliest queued run for an enabled job), capped by
  `worker.claim_backstop_secs` (RuntimeSettings; default 300, `0` = unbounded), and wakes
  on the runs notification. Heartbeat + dead-worker reclaim moved to their own task so the
  claim loop can idle for minutes without affecting liveness. Sleeps are floored at the
  config tick so an overdue-but-unclaimable run (job at max concurrency) cannot spin.
  Conformance `claim::next_claimable_at_earliest_enabled` (both backends).
- `[DONE]` Backstop jitter: `core::jittered_backstop_secs(base, pct)` jitters the idle
  backstop downward (within the ceiling) so independent scheduler/worker nodes do not wake
  in lockstep. Applied in both loops (15%); precise next-fire/next-due sleeps are untouched,
  so the deterministic loop tests stay stable.
- `[DONE]` Deterministic scheduler-loop tests: a `Clock` seam (`core::Clock` /
  `SystemClock`) lets the loops take an injectable clock (production passes `SystemClock`).
  `scheduler/tests/event_driven.rs` runs the real `run_scheduler_loop` against a mock store
  with a `VirtualClock` pinned to tokio's paused time, so advancing `tokio::time` moves
  "now" in lockstep - it asserts replan-on-notification and materialize-as-time-advances
  with zero real waiting.
- `[DONE]` Deterministic worker-loop tests (`worker/tests/worker_loop.rs`): the real
  `run_worker_loop` against a `Store` mock whose `claim_job_runs` reads the same
  `VirtualClock` for due-ness and returns empty (so nothing executes - it only records
  *when* a due run would be claimed). Asserts it claims right at the due time (not before -
  plan-to-next-due) and wakes on a runs notification without waiting out the backstop.
  Unused `Store` methods are `unimplemented!()` and never reached on this path.
- `[DONE]` Event-driven scheduler (replaced the fixed tick): the leader materializes
  due/imminent fires then sleeps until the next un-materialized fire approaches, capped by
  `scheduler.backstop_secs` (RuntimeSettings; default 180, `0` = unbounded). It replans
  early on a `JobStore::await_jobs_change` notification — create/update/enable/disable/
  delete fire it (PG `LISTEN`/`NOTIFY` channel `arbiter_jobs`, in-process Notify on SQLite).
  Followers keep a short fixed leadership-check cadence so failover stays fast. Wake =
  min(next_fire - lookahead, now + backstop). Verified live: enable -> run materialized in
  ~30ms. The lookahead window (60s) doubles as the materialize lead. `[PLANNED]` apply the
  same to worker run-claiming (channel `arbiter_runs`).
- `[PLANNED]` Per-node config from the DB, read live (like settings) via the same wrapper.

## 13. Secrets (plan before DB runners)

Design home: **`SECRETS.md`** (threat model + key architecture: per-node-keypair envelope,
DB-as-sealed-transport, versioned keyring; distributed KEK rotation state machine with
pseudocode; quantum note). The bullets below are the tracker; `SECRETS.md` is the spec.

DB runners carry a connection password. Today `pgsql_configs.password_secret` is
plaintext and `build_snapshot` resolves it *into* `config_snapshot` -- so a plaintext
password would be persisted in `job_runs.config_snapshot`. Plan:

- `[PLANNED]` **Define "secure" first (threat model) -- do this before any design.** Enumerate
  adversaries and, for each surface, what may be visible and in what manner that is
  *acceptable*: at-rest (DB rows, backups/dumps), in-transit, in-memory, process listing
  (`ps`/`/proc/<pid>/cmdline` -- argv) and environment (`/proc/<pid>/environ` -- env,
  inherited by grandchildren), logs/traces, persisted `config_snapshot`, and the admin API.
  Likely stance: secret *names/ids* and *metadata* may be visible to operators; plaintext
  *values* must never appear at rest, in logs, in `ps`/env, or in snapshots; the box's root
  user is out of scope (trusted). The highest-sensitivity surface -- and the focus of the
  model -- is the secrets subsystem itself: the **master key material** and the **rotation
  flow**, since that is where keys and plaintext are actually handled. The recurring
  "doesn't feel secure/easy enough" worry should be resolved against this written model,
  not ad hoc.
- `[DONE]` Resolve at execution, not at snapshot-build: the snapshot carries a secret
  *reference*, and the worker resolves the value just before use, for DB passwords and for
  job env vars (`secret:<name>`). Plaintext stays out of persisted snapshots.
- `[DONE]` Encrypt at rest: a `secrets` table and a `SecretStore`, with values encrypted
  under a key held only in node memory (see `SECRETS.md`, `KEK_ROTATION.md`). `[PLANNED]`
  pluggable external managers (Vault/KMS).
- `[DONE]` Configs reference a secret (not the value): `pgsql_configs`/`mysql_configs`
  `password_secret` holds a `secret:<name>` reference, resolved by the worker at execution.
  Shared-config CRUD is a `ConfigStore` (create/get/list/update/delete, soft-delete,
  tenant-scoped) on both backends (SQLite gained the config tables) with conformance
  `config::*`, and a tenant-scoped API: `POST`/`GET /api/v1/db-configs`,
  `GET`/`PATCH`/`DELETE /api/v1/db-configs/{id}`.
- `[DONE]` API: write-only secret endpoints — `POST /api/v1/secrets` (create, value
  encrypted via `AppState.secrets` SecretAdmin, never returned; 503 on a keyless node),
  `GET /api/v1/secrets` (metadata only), `DELETE /api/v1/secrets/{id}`. Tenant-scoped via
  the JWT. The no-plaintext rule (I4) is enforced by type: `SecretMetaResponse` has no
  value field. `[DONE]` UI: a secrets panel (`web-ui` `/secrets`) lists metadata and
  creates/deletes; values are write-only (a create form, never shown back).
  `[DONE]` Writes need Operator or Admin, like the rest of the API.
- `[PLANNED]` HTTP auth and SSH configs should reuse the same secret store when they land.
- `[DONE]` A connection (DB config) is unique on host + port + username + database inside a
  tenant, among connections that are not deleted (partial unique indexes on
  `pgsql_configs` / `mysql_configs`, both stores; conformance `config::target_unique_*`
  and `config::deleted_target_*`). A taken target answers 409. Before, the rule spanned
  all tenants and counted deleted rows, and failed as a 500.
- `[PLANNED]` Decisions to confirm: encryption crate (e.g. `chacha20poly1305`/`aes-gcm`),
  master-key source, and the enforcing conformance angle (assert resolved snapshots never
  embed plaintext secrets).
- `[PLANNED]` Key management + rotation is a **distributed** problem (not a scale one): every
  node must decrypt at execution, so use a **versioned keyring** (each secret tagged with the
  key version that encrypted it) with a **transition window** where nodes accept both old and
  new keys. Rotation = re-encrypt every secret to the new version, then retire the old key --
  but only once *every* secret is re-encrypted *and every node* has the new key (a
  coordination/barrier, natural fit for the cluster layer). The re-encrypt job must be
  batched, resumable, and idempotent -- which is exactly what makes it the ops-friendly
  "button + progress bar" experience (guiding light: easy/intuitive for ops, no weird
  rotation rituals). Envelope encryption (master key wraps per-secret/data keys) makes
  rotation cheaper (rewrap keys, not every value).

DB runner execution (`execute_pgsql_query` / `execute_mysql_query`) is done (worker), using
a secret reference resolved at execution. The secret and shared-config CRUD APIs are done
(secrets store `secret:<name>` refs end to end). What remains for the *end-to-end product*
flow is the secret + config UI.

## 14. Tenancy (see `TENANCY.md`)

Model is scope x level: scope = a user's `tenant_id` (`NULL` = system), level = role
(Admin/Operator/Viewer; the old `Tenant` role is gone).

- `[DONE]` Data model: `tenants` table + seeded default; `tenant_id` on jobs/secrets/configs
  (NOT NULL, default tenant) and users (nullable = system); `TenantStore`; `UserRole` loses
  `Tenant`.
- `[DONE]` Scoping: `create_job`/`upsert_secret` stamp the tenant; `list_jobs`/`get_job`/
  `list_recent_runs` + secret reads filter by scope; secrets unique per tenant; JWT carries
  `tenant_id`, handlers derive scope and gate job mutations. Conformance `tenant::*`,
  `secrets::isolated_per_tenant`.
- `[DONE]` Secret tenant isolation (SECRETS.md I7): the worker resolves a run's secrets in
  its job's tenant, fail closed.
- `[DONE]` `cancel_run` tenant scoping, and the create-user API setting the new user's
  tenant. `[PLANNED]` a tenant picker for system admins (needs a scope override in the
  API); per-tenant quotas later.

## Resolved (kept for the record)

- `[DONE]` store-pg `update_user` reversed `COALESCE` — `COALESCE(col, $n)` kept the old
  value, silently dropping updates. Fixed to `COALESCE($n, col)`. Caught by the
  `crud::update_user` conformance case.
