# Implemented surface (reverse roadmap)

What arbiter actually does today, by area. This is the inverse of a roadmap: instead of what
is planned, it inventories what is built and reachable. Forward-looking work lives in
[FOLLOWUPS.md](FOLLOWUPS.md); deep design rationale in
[BACKEND_ARCHITECTURE.md](BACKEND_ARCHITECTURE.md), [SECRETS.md](SECRETS.md),
[TENANCY.md](TENANCY.md), [RUNNER_RESULT_PROTOCOL.md](RUNNER_RESULT_PROTOCOL.md), and the
rotation walkthrough in [KEK_ROTATION.md](KEK_ROTATION.md).

Keep this current: any change that adds or removes a user-visible surface (an endpoint, a
runner, a store method, a UI page, a config knob) updates this file in the same commit.

## Topology

- **One role-composed binary** `arbiter-node`. A node is a cluster member with its own
  crypto identity that runs any subset of `api` / `scheduler` / `worker` roles, toggled by
  `[roles]` config (env `ARBITER_ROLES_API/SCHEDULER/WORKER`, default all on). The api crate
  is a library (`arbiter_api::run_http_api`); there is no separate api binary.
- **Workspace crates:** `core` (model + traits), `crypto`, `secrets`, `store-pg`,
  `store-sqlite`, `store-tests` (shared conformance suite), `scheduler`, `worker`, `api`,
  `config`, `node`, `cli`.
- Docker image ships only `arbiter-node`; compose has api-only and worker-only examples.

## Storage backends

- **`Store` supertrait** = `ApiStore + JobStore + RunStore + WorkerStore + SettingsStore +
  SecretStore + TenantStore + ConfigStore`. Two implementations, behind one capability-gated
  conformance suite (`arbiter-store-tests`, **216 cases**, run per `backend::group::case`):
  - **Postgres** (`store-pg`): `LISTEN`/`NOTIFY`, advisory-lock-free leader lease,
    claim under a `SKIP LOCKED` lock on the job row.
  - **SQLite** (`store-sqlite`): embedded, in-process `tokio::sync::Notify`, Uuid stored as
    16-byte blob.
- Compile-time `sqlx::query!` with committed `.sqlx` offline caches per crate.
- **Schema migrations**: numbered files per backend (`store-pg/migrations`,
  `store-sqlite/migrations`), compiled into the binary and applied when a store connects,
  each in one transaction. A node creates the schema in an empty database and upgrades an
  existing one at start; PostgreSQL's first migration also takes over databases made by
  the earlier init script. A database from a newer build is refused.
- **Upgrades with older nodes still running:** every node reports to a registry (`nodes`
  table) with the newest migration its build knows. Each migration is marked as one
  older nodes can live with or not. A starting node applies the first kind at once and
  holds the second kind back while a node that lacks it is running: it waits, on record
  and in its log, and goes ahead when those nodes have stopped or the platform owner
  allows it. The nodes in its way show a notice on every page and log a warning.

## Jobs and scheduling

- Cron jobs (`croner`), per-job enable/disable, ad-hoc "run now".
- **Prearming, first stage:** a job can be given a lead of up to 30 seconds ("Prepare
  ahead" on the job form, `prearmSecs` in the API, 0 by default). A worker then claims
  each run that long before its time. The run is `armed`: it belongs to the worker, which
  looks up the values behind its secret references and starts it when the time comes,
  after the store has confirmed it is still the worker's to start. An armed run counts
  against the job's concurrency limit and takes one of the worker's places. It can be
  cancelled, is given back at once by a worker that is told to stop, and is requeued like
  a running run when its worker dies. A lookup that fails ahead of time is made again at
  the run's time, so claiming early never fails a run that would have worked. In the
  interface an armed run reads "Ready".
- **Prearming, second stage:** while a run is armed the worker sets up what is slow.
  Python and Node jobs get their interpreter started, the module imported and
  `prepare()` run, held until the run's time; PostgreSQL and MySQL jobs get their
  connection opened. A setup that fails is not the run's failure: the run then does it
  all at its time, as without a lead. Shell and HTTP jobs have nothing warmed yet.
- **Event-driven scheduler:** leader materializes due/imminent fires (60s lookahead), plans
  to the next un-materialized fire, sleeps until then capped by a configurable backstop
  (default 180s, jittered), and replans immediately on a job-change notification. Followers
  keep a short leadership-check cadence for fast failover.
- **Misfire policies** with self-bounded windows (`misfire_catchup_secs` caps only unbounded
  policies).
- Versioned `partition_count` plumbing and version-parameterized routing are present for
  forward-compatible repartitioning (fixed-at-create today).

## Runners

Six runner kinds, all end to end on both backends, executed from a config snapshot persisted
at claim time:

- **shell**: command + args + env, optional working directory and `timeout_sec`. On a
  timeout the command is killed together with the processes it started, and the run's
  error says so.
- **http**: method/url/headers/body; retryable on 408/425/429/5xx + transport.
- **pgsql** / **mysql**: execute a query via sqlx. The password is a `secret:<name>` reference
  resolved at execution; classifies success / failed / retryable (conn/timeout).
- **python** / **node**: injected stdlib-only language runtime owns the transport. User code
  is `run(ctx) -> X` (+ optional `prepare(ctx)`). Structured result protocol v1
  (`{protocolVersion, status, output, error}`) over a result file.
- Per-job **env vars** (`GET`/`PUT /jobs/{id}/env`, plus on create/update); values may be
  `secret:<name>`.

## Runs, outcomes, retry

- Worker capacity (RAII counter), heartbeat + dead-worker reclaim on a dedicated task.
- **Stopping a node** (Ctrl+C, SIGTERM as sent by `docker stop`, Ctrl+Break): it takes
  no more runs, waits up to `worker.shutdown_grace_secs` (default 30, env
  `ARBITER_WORKER_SHUTDOWN_GRACE_SECS`, `0` = no wait) for the ones in progress, then
  stops what is left and puts it back in the queue for another worker to start again. A
  second signal skips the wait. Exit code 0. Whatever stops the node has to allow the
  grace period plus a few seconds (`stop_grace_period` in Compose).
- **Failure alerts:** a run that fails for good is posted as JSON to each address its
  tenant has set up for all jobs or for that job, with an HMAC-SHA256 signature when the
  rule has a key. The event and its deliveries are written in the transaction that marks
  the run failed; nodes with the worker role send them, retrying six times over about
  three hours. The address and the key can both be kept in secrets. See
  `NOTIFICATIONS.md`, "What is built", for the request.
- **Per-job concurrency limit** (`max_concurrency`, at least 1): a job never has more runs
  in progress than its limit, across all workers. Further due runs, "run now" included,
  wait in the queue and start oldest first as runs finish; a waiting run does not keep
  other jobs' runs from being claimed. Read at claim time, so an edit applies to runs
  already waiting.
- **Plan-to-next-due** claim loop: sleeps until the earliest claimable run capped by a
  configurable worker backstop (default 300s, jittered), wakes on a run-change notification.
- Structured outcomes: `stdout`/`stderr` text streams, typed `result` + `result_media_type`,
  `error` + `error_media_type`, `result_status` (success | failed | retryable), `attempt`.
- **Live output (append-only chunks):** subprocess runners (shell/python/node) append captured
  stdout/stderr to `run_log_chunks` as they execute (chunk-based, byte-accurate so no-newline
  output is captured, flushed ~every 500ms, capped per run by `worker.max_log_bytes` with a
  truncation marker). Chunks are the source of truth for output. Read paginated via
  `GET /runs/{id}/logs` (tail-first, `before`/`after` cursors) and streamed live over the
  per-run SSE, which multiplexes `event: state` (run metadata snapshot) and `event: log`
  (append-only chunk deltas after a cursor). Claim and finalize fire the runs notify, so the
  whole queued -> running -> done lifecycle pushes. The `job_runs` row carries no output blob
  (no `stdout`/`stderr` columns) and run lists are metadata-only, so output is fetched per run.
- **Per-job retry:** `max_attempts` + `backoff_strategy` (fixed | exponential | fibonacci)
  with base/cap and mandatory full jitter.
- Run **retention** (`prune_runs` + worker prune loop + API).

## Secrets and KEK rotation

- Three-layer envelope: value -> per-secret DEK -> versioned KEK (memory only) -> sealed to
  each node's X25519 public key in the DB. Crypto: XChaCha20-Poly1305 + X25519 sealed boxes
  (`arbiter-crypto`, traits for FIPS/hybrid later). Node identity is a versioned keyring in a
  0600 file behind `NodeIdentityStore`.
- **Single-node:** auto-bootstrap on first run; set / resolve work end to end. Values are
  write-only over the API (I4, enforced by type, with no value field on any response).
- **Multi-node:** join registers a `pending` public key; admin approves; a KEK-holder's
  reconcile seals the active KEK to approved nodes; `refresh_keyring` lets a running node pick
  up newly sealed versions without a restart.
- **KEK rotation (ack-barrier, observable):** publish -> ack barrier -> re-wrap -> retire;
  version lifecycle `pending -> active`, old `active -> retiring -> retired`. Driven
  idempotently by every node's KEK task, so a cluster rotation self-completes. Revoke +
  rotate fully locks a node out. Evict drops a dead node from the barrier. Live progress via
  `core::rotation_status` over SSE. Full walkthrough: [KEK_ROTATION.md](KEK_ROTATION.md).
- Runner integration: `secret:<name>` references resolved at execution for env vars and DB
  passwords, within the run's tenant (fail closed).

## Tenancy

- Model is **scope x level**: scope = `user.tenant_id` (NULL = system, Some = tenant), level
  = role (Admin / Operator / Viewer). `tenants` table + seeded `default` tenant.
- `tenant_id` on jobs / runs / secrets / db-configs; enforced end to end (list/get/create
  filter by scope; cross-tenant get returns 404; secret isolation I7). JWT claims carry the
  tenant; system scope (None) sees all. Worker/scheduler run as system scope.
- Level is enforced in the API: viewers read only; operators and admins write inside
  their scope (jobs, runs, secrets, connections); admins manage users, a tenant admin only
  its own tenant's; runtime settings and pruning need the system admin. 403 for a missing
  level, 404 for anything outside the caller's scope. Full table in `TENANCY.md` section 3.
- Gaps: role and tenant live in the 12-hour session token, so a role change or a deleted
  user takes effect when that token runs out.

## Configuration

- **`arbiter-config`** is the sole owner of env reads; everything else takes typed config.
  Sections: admin, api, roles, node (data_dir/identity_path/allow_multi_id), retention,
  scheduler (misfire/backstop), worker (claim backstop). Existing env names still map.
- **Runtime settings:** `RuntimeSettings` is a cached typed view over `SettingsStore`, read
  live at use-time, refreshed on a change notification with a poll backstop. Surfaced as
  `GET`/`PUT /api/v1/settings`.

## Live updates / events

- **Notify-or-backstop** pattern on four channels (`arbiter_settings`, `arbiter_jobs`,
  `arbiter_runs`, `arbiter_workers`): per-store `await_*_change` + fire-on-mutation (PG
  `pg_notify`/`PgListener`, SQLite in-process `Notify`); the poll backstop is the correctness
  guarantee.
- **Server-Sent Events** (cookie-authed, the browser `EventSource` sends the session
  cookie): `GET /api/v1/secrets/rotation/stream` (live rotation progress) and
  `GET /api/v1/runs/stream` (a lightweight `change` ping on the `arbiter_runs` notify channel
  that the dashboard and job-detail history use to refetch on change instead of polling), and
  `GET /api/v1/runs/{id}/stream` (a payload stream of one run's state + live output that
  closes on terminal; output appends fire no notification, so while the run is running the
  stream checks for new chunks every second), plus change-ping feeds for jobs (`GET /api/v1/jobs/stream`) and
  workers (`GET /api/v1/workers/stream`). Two reusable helpers in api `sse.rs`:
  `change_stream` (ping, paired with the `useChangeStream` hook) and `snapshot_stream`
  (payload, paired with `useRunStream` / the rotation progress). Every list page (runs, jobs,
  workers) and the run/job detail views are now SSE-driven; their fixed polls are gone.

## HTTP API

Base `/api/v1` (cookie-authed JWT, `AuthClaims` / `AdminRequired` extractors), auth under
`/api`.

- **Nodes:** `GET /nodes` (every node on record and any upgrade that is waiting, with the
  nodes holding it; any signed-in user), `POST /nodes/upgrade/allow` (let a waiting node
  go ahead, or take that back; system admin).
- **Jobs:** `POST/GET /jobs`, `GET /jobs/stream` (SSE change pings), `GET/PUT/DELETE
  /jobs/{id}`, `GET/PUT /jobs/{id}/env`, `POST /jobs/{id}/enable|disable`, `POST
  /jobs/{id}/run`.
- **Runs:** `GET /runs` (filters `byJobId`/`byWorkerId`/`state`, camelCase), `GET
  /runs/counts` (runs per state for the same filters, tenant-scoped), `GET /runs/stream` (SSE
  change pings), `GET /runs/{id}`, `GET /runs/{id}/logs` (paginated chunk read),
  `GET /runs/{id}/stream` (SSE multiplexing run state + live log chunks, closes on terminal),
  `POST /runs/{id}/cancel`, `POST /runs/prune`.
- **Settings:** `GET/PUT /settings`.
- **Workers:** `GET /workers`, `GET /workers/stream` (SSE: register/reclaim notify + presence tick).
- **Cron:** `GET /cron/preview?expr=&count=` (a description of the expression and its next
  fire times from the scheduler's parser, or `invalid_cron`; reads no stored data).
- **Secrets:** `POST/GET /secrets`, `DELETE /secrets/{id}`, `POST /secrets/rotate`,
  `GET /secrets/rotation`, `GET /secrets/rotation/stream` (SSE).
- **Tenants:** `POST/GET /tenants`.
- **DB configs:** `POST/GET /db-configs`, `GET/PATCH/DELETE /db-configs/{id}`. One live
  connection per host, port, user and database inside a tenant; a taken target is a 409.
- **Alerts (notification rules):** `POST/GET /notification-rules`,
  `PATCH/DELETE /notification-rules/{id}`, `POST /notification-rules/{id}/test`,
  `GET /notification-rules/{id}/deliveries`. Read by every role of the tenant, changed and
  tested from the operator level up.
- **Node keys:** `GET /node-keys`, `POST /node-keys/{id}/approve|revoke`,
  `DELETE /node-keys/{id}` (evict). System-admin only.
- **Auth/users (`/api`):** `POST /login`, `POST /logout`, `GET /me`, `GET /users`,
  `GET/POST/PUT/DELETE /users/...`.
- `GET /health`, OpenAPI + Swagger UI at `/swagger-ui`.

## Web UI

Svelte 5 + Vite in `web-ui/`, with ts-rs bindings for the API types, in the design
language of `DESIGN.md` (glass panels over an isometric circuit-board background, dark and
lavender light themes). `npm run build` writes it to `ui_dist/`, which the api role serves.
`ui_dist/` is build output and is not tracked: `./dev.sh` builds it, and a node started
without it serves the API but no interface. Pages: Overview, Jobs, job page, job form (all
six runner types, env vars, retry settings, schedule preview, DB-config picker), Runs (job,
time and state filters in the address, a count per state, load-more), run page (live output
over the per-run SSE; long logs collapsed to their start and end, the middle paged in on
request), Workers, Sign in, and an
API reference rendered from `/apidoc/openapi.json`. Lists refetch on the SSE change pings.
A Settings section holds the administration pages, each a list beside the form that adds to
it: Connections (the DB configs; the password picks a secret or creates one in place),
Secrets, Alerts (where failed runs are reported, with a test button and each alert's recent
messages), Users, Tenants, and Keyholders (approve / revoke / evict, replace the encryption
key with live progress). Tabs, forms and buttons are offered by role and scope, as the
server enforces them: a viewer sees no control that changes anything. See its README.

## Testing

- `arbiter-store-tests`: 216 backend conformance cases (both backends).
- Migration tests per backend: an empty database, a second start, several starts at
  once, a database from a newer build, and for PostgreSQL a database made by the first
  released init script ending in the schema of a new one.
- `arbiter-api` permission tests: the access table of `TENANCY.md`, as every role and
  scope, through the real routers on a SQLite store.
- Deterministic scheduler + worker loop tests over mock stores with a virtual clock on tokio
  paused time.
- `secrets` unit tests (15, incl. rotation barrier + lockout), `crypto` tests, worker
  full-flow (incl. retry + secret resolution) and live PG-gated DB-runner tests.
- CI (Rust lint, tests and release build; a type-check and build of the web UI) +
  Dockerfile (ghcr). The image builds and carries the web interface, and has a health
  check against `/health`.
  The node runs under `tini`, which passes stop signals on to it and collects the
  processes a killed run leaves behind.

## Not yet (pointers)

Clustered durability/HA strategies (BACKEND_ARCHITECTURE.md), `cancel_run` tenant scoping,
chunked transaction-backed re-wrap for very large secret sets, broader SSE adoption, Go
client. See FOLLOWUPS.md for the live list.
