-- The schema as of the first versioned migration.
--
-- Applied to an empty database it creates everything. Databases also exist that were
-- created from the init script used before migrations (docker/init/000_schema.sql, at
-- any state from the first release on) and have no record of what was applied. This
-- file is written to complete those as well: every statement either creates what is
-- missing or changes nothing, so both kinds of database end in the same schema and
-- later migrations can assume it.
--
-- A migration is identified by a checksum of this file's bytes once it has been applied
-- anywhere. It is not edited afterwards, comments included; a change to the schema is a
-- new file.

-- A database older than the first release cannot be completed by the statements below:
-- its tables exist under the same names with other columns, and IF NOT EXISTS would
-- leave them as they are. Recognised by the run output, which moved from columns of
-- job_runs to the run_log_chunks table just before that release.
DO $$
BEGIN
    IF to_regclass('jobs') IS NOT NULL AND (
        to_regclass('run_log_chunks') IS NULL
        OR EXISTS (
            SELECT 1 FROM information_schema.columns
            WHERE table_schema = current_schema()
              AND table_name = 'job_runs' AND column_name = 'stdout'
        )
    ) THEN
        RAISE EXCEPTION 'this database predates the first released Arbiter schema and cannot be upgraded in place';
    END IF;
END
$$;

CREATE EXTENSION IF NOT EXISTS "uuid-ossp";

----------------------------
-- Tenancy (see TENANCY.md)
----------------------------
CREATE TABLE IF NOT EXISTS tenants (
    id UUID PRIMARY KEY DEFAULT uuid_generate_v4(),
    name TEXT UNIQUE NOT NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now()
);

-- The default tenant owns rows created without an explicit one.
INSERT INTO tenants (id, name, created_at)
VALUES ('00000000-0000-0000-0000-000000000001', 'default', now())
ON CONFLICT (id) DO NOTHING;

----------------------------
-- Runner Types
----------------------------
CREATE TABLE IF NOT EXISTS runner_types (
    name TEXT PRIMARY KEY
);

INSERT INTO runner_types (name) VALUES
    ('shell'), ('http'), ('pgsql'), ('mysql'), ('python'), ('node')
ON CONFLICT (name) DO NOTHING;

----------------------------
-- Core Tables
----------------------------
CREATE TABLE IF NOT EXISTS workers (
    id UUID PRIMARY KEY,
    display_name TEXT NOT NULL,
    hostname TEXT NOT NULL,
    last_seen TIMESTAMPTZ NOT NULL,
    capacity INT NOT NULL,
    active BOOLEAN NOT NULL DEFAULT true,
    restart_count INT NOT NULL DEFAULT 0,
    version TEXT NOT NULL
);

-- Jobs are scheduler-level metadata + which runner they use

-- TODO: Separate scheduled and template jobs to run on demand with different values? retry techniques, acceptance config that it succeeded

-- TODO: Name uniqueness? Or warning at least
-- TODO: Secondary tables to match jobs with run configs? Might need field per config type though, but at least uniqueness can be enforced with constaint easily
-- TODO: Authentication step for HTTP runner. itself having optional retreival step(request + way to retrieve token. cookie? header? json?). Then how to use(header, cookie, etc)
-- TODO: SSH optional prepare step. To run commands on another host. SHould always run first. Like SSH, connect to db, run command query, etc. Or SSH, then run shell command
-- TODO: Add timeout(opt in?)
-- TODO: But how to handle rerun when config for job changed?
CREATE TABLE IF NOT EXISTS jobs (
    id UUID PRIMARY KEY DEFAULT uuid_generate_v4(),
    name TEXT NOT NULL,
    schedule_cron TEXT,
    enabled BOOLEAN NOT NULL DEFAULT FALSE,
    runner_type TEXT NOT NULL REFERENCES runner_types(name),
    max_concurrency INT NOT NULL DEFAULT 1,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    misfire_policy TEXT NOT NULL DEFAULT 'run_immediately',
    max_attempts INT NOT NULL DEFAULT 1,
    backoff_strategy TEXT NOT NULL DEFAULT 'exponential',
    backoff_base_secs INT NOT NULL DEFAULT 30,
    backoff_cap_secs INT NOT NULL DEFAULT 3600,
    tenant_id UUID NOT NULL DEFAULT '00000000-0000-0000-0000-000000000001' REFERENCES tenants(id),
    -- TODO: Make use of for smaller indexes/efficiency on some queries?
    deleted_at TIMESTAMPTZ DEFAULT NULL
);

-- TODO: Rework constraint and/or policy storage
-- ALTER TABLE jobs
-- ADD CONSTRAINT misfire_policy_check CHECK (
--     misfire_policy IN ('run_immediately', 'skip', 'queue_once')
-- );

----------------------------
-- Environment Variables
----------------------------
CREATE TABLE IF NOT EXISTS job_env_vars (
    id UUID PRIMARY KEY DEFAULT uuid_generate_v4(),
    job_id UUID NOT NULL REFERENCES jobs(id) ON DELETE CASCADE,
    key TEXT NOT NULL,
    value TEXT NOT NULL,
    UNIQUE(job_id, key)
);

-- TODO: SSH configs

----------------------------
-- Shared DB Configs (per engine)
----------------------------

-- PostgreSQL connection configs (shared)
CREATE TABLE IF NOT EXISTS pgsql_configs (
    id UUID PRIMARY KEY DEFAULT uuid_generate_v4(),
    name TEXT NOT NULL,
    host TEXT NOT NULL,
    port INT NOT NULL DEFAULT 5432,
    username TEXT NOT NULL,
    password_secret TEXT NOT NULL,     -- eventually a reference to secrets
    database TEXT NOT NULL,
    tenant_id UUID NOT NULL DEFAULT '00000000-0000-0000-0000-000000000001' REFERENCES tenants(id),
    deleted_at TIMESTAMPTZ DEFAULT NULL
);

-- MySQL connection configs (shared)
CREATE TABLE IF NOT EXISTS mysql_configs (
    id UUID PRIMARY KEY DEFAULT uuid_generate_v4(),
    name TEXT NOT NULL,
    host TEXT NOT NULL,
    port INT NOT NULL DEFAULT 3306,
    username TEXT NOT NULL,
    password_secret TEXT NOT NULL,
    database TEXT NOT NULL,
    tenant_id UUID NOT NULL DEFAULT '00000000-0000-0000-0000-000000000001' REFERENCES tenants(id),
    deleted_at TIMESTAMPTZ DEFAULT NULL
);

-- A tenant may hold one live connection per target (host, port, user, database).
-- Partial indexes, so that deleted connections do not count and the same target can be
-- added again, and keyed by tenant, so that one tenant's connections neither block nor
-- reveal another's. A plain UNIQUE on the target did both; the first release had one,
-- under these names.
ALTER TABLE pgsql_configs DROP CONSTRAINT IF EXISTS pgsql_configs_host_port_username_database_key;
ALTER TABLE mysql_configs DROP CONSTRAINT IF EXISTS mysql_configs_host_port_username_database_key;
CREATE UNIQUE INDEX IF NOT EXISTS pgsql_configs_target_per_tenant
    ON pgsql_configs (tenant_id, host, port, username, database)
    WHERE deleted_at IS NULL;
CREATE UNIQUE INDEX IF NOT EXISTS mysql_configs_target_per_tenant
    ON mysql_configs (tenant_id, host, port, username, database)
    WHERE deleted_at IS NULL;

----------------------------
-- Runner Config Tables
----------------------------

-- TODO: Unique constraints.

CREATE TABLE IF NOT EXISTS job_runner_shell (
    job_id UUID PRIMARY KEY REFERENCES jobs(id) ON DELETE CASCADE,
    command TEXT NOT NULL,
    working_dir TEXT,
    shell_user TEXT,
    timeout_sec INT
);

-- The first release had no timeout for shell commands.
ALTER TABLE job_runner_shell ADD COLUMN IF NOT EXISTS timeout_sec INT;

CREATE TABLE IF NOT EXISTS job_runner_http (
    job_id UUID PRIMARY KEY REFERENCES jobs(id) ON DELETE CASCADE,
    method TEXT NOT NULL,
    url TEXT NOT NULL,
    headers JSONB,         -- TODO: maybe investigate normalized headers table
    body TEXT,
    timeout_sec INT
);

CREATE TABLE IF NOT EXISTS job_runner_pgsql (
    job_id UUID PRIMARY KEY REFERENCES jobs(id) ON DELETE CASCADE,
    config_id UUID NOT NULL REFERENCES pgsql_configs(id) ON DELETE RESTRICT,
    query TEXT NOT NULL,
    timeout_sec INT
);

CREATE TABLE IF NOT EXISTS job_runner_mysql (
    job_id UUID PRIMARY KEY REFERENCES jobs(id) ON DELETE CASCADE,
    config_id UUID NOT NULL REFERENCES mysql_configs(id) ON DELETE RESTRICT,
    query TEXT NOT NULL,
    timeout_sec INT
);

CREATE TABLE IF NOT EXISTS job_runner_python (
    job_id UUID PRIMARY KEY REFERENCES jobs(id) ON DELETE CASCADE,
    module TEXT NOT NULL,
    class_name TEXT NOT NULL,
    timeout_sec INT
);

CREATE TABLE IF NOT EXISTS job_runner_node (
    job_id UUID PRIMARY KEY REFERENCES jobs(id) ON DELETE CASCADE,
    module TEXT NOT NULL,
    function_name TEXT NOT NULL,
    timeout_sec INT
);

----------------------------
-- Job Runs
----------------------------
-- TODO: Add a type to be compatible with future multiple runners?
-- TODO: Constraint to ensure config_snapshot is not NULL if not queued?
CREATE TABLE IF NOT EXISTS job_runs (
    id UUID PRIMARY KEY DEFAULT uuid_generate_v4(),
    job_id UUID NOT NULL REFERENCES jobs(id),
    scheduled_for TIMESTAMPTZ NOT NULL,
    state TEXT NOT NULL,
    queue TEXT,                                             -- Optional logical queue, different lanes (based on capability? priority? Like for slower background work, gpu, io, or just high prio)
    worker_id UUID REFERENCES workers(id),
    attempt INT NOT NULL DEFAULT 1,
    queued_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    started_at TIMESTAMPTZ,
    finished_at TIMESTAMPTZ,
    exit_code INT,
    result_status TEXT,
    result TEXT,
    result_media_type TEXT,
    error TEXT,
    error_media_type TEXT,
    log TEXT,
    config_snapshot JSONB,
    -- Keep DB state in sync with Rust enum
    -- TODO: add 'lost' later if/when added in Rust
    CONSTRAINT job_run_state_check CHECK (
        state IN ('queued', 'running', 'succeeded', 'failed', 'cancelled')
    )
);

CREATE TABLE IF NOT EXISTS users (
    id UUID PRIMARY KEY DEFAULT uuid_generate_v4(),
    username TEXT UNIQUE NOT NULL,
    password_hash TEXT NOT NULL,
    role TEXT NOT NULL CHECK (role IN ('admin', 'operator', 'viewer')),
    tenant_id UUID REFERENCES tenants(id),
    created_at TIMESTAMPTZ NOT NULL DEFAULT now()
);

-- Single-row leader lease for scheduler election (stable per node, TTL failover).
CREATE TABLE IF NOT EXISTS leader_lease (
    id INTEGER PRIMARY KEY CHECK (id = 1),
    holder UUID,
    expires_at TIMESTAMPTZ
);

-- Runtime, admin-settable settings (read live; override static config defaults).
CREATE TABLE IF NOT EXISTS settings (
    key TEXT PRIMARY KEY,
    value TEXT NOT NULL,
    updated_at TIMESTAMPTZ NOT NULL DEFAULT now()
);

-- Secrets subsystem (see SECRETS.md). Only ciphertext, sealed key blobs, and public
-- keys live here. The KEK plaintext never touches the DB.
CREATE TABLE IF NOT EXISTS secrets (
    id UUID PRIMARY KEY DEFAULT uuid_generate_v4(),
    name TEXT NOT NULL,
    value_ct BYTEA NOT NULL,
    value_nonce BYTEA NOT NULL,
    aead_algo TEXT NOT NULL,
    dek_wrapped BYTEA NOT NULL,
    kek_version INT NOT NULL,
    tenant_id UUID NOT NULL DEFAULT '00000000-0000-0000-0000-000000000001' REFERENCES tenants(id),
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    UNIQUE (tenant_id, name)
);

CREATE TABLE IF NOT EXISTS kek_versions (
    version INT PRIMARY KEY,
    state TEXT NOT NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    retired_at TIMESTAMPTZ
);

CREATE TABLE IF NOT EXISTS node_keys (
    node_id UUID NOT NULL,
    key_version INT NOT NULL,
    public_key BYTEA NOT NULL,
    status TEXT NOT NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    approved_at TIMESTAMPTZ,
    PRIMARY KEY (node_id, key_version)
);

CREATE TABLE IF NOT EXISTS kek_shares (
    version INT NOT NULL,
    node_id UUID NOT NULL,
    wrapped_kek BYTEA NOT NULL,
    acked_at TIMESTAMPTZ,
    PRIMARY KEY (version, node_id)
);

-- Append-only run output, one chunk per flush per stream. Source of truth for a run's
-- output (the job_runs row carries no stdout/stderr blob). Pruned with the run.
CREATE TABLE IF NOT EXISTS run_log_chunks (
    run_id UUID NOT NULL,
    attempt INT NOT NULL,
    seq BIGINT NOT NULL,
    stream TEXT NOT NULL,
    content TEXT NOT NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    PRIMARY KEY (run_id, attempt, seq)
);

----------------------------
-- Events and notifications (see NOTIFICATIONS.md)
----------------------------

-- Something that happened to a tenant's jobs, written in the same transaction as the
-- change it describes. payload is the whole event as it is sent (core::EventPayload):
-- copies, not references, so it still reads right after the job is renamed or the run is
-- pruned. That is also why job_id and run_id carry no foreign key.
CREATE TABLE IF NOT EXISTS events (
    id UUID PRIMARY KEY,
    tenant_id UUID NOT NULL REFERENCES tenants(id),
    kind TEXT NOT NULL,
    job_id UUID,
    run_id UUID,
    payload JSONB NOT NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now()
);

-- Where to send word of a tenant's failed runs. job_id NULL = every job of the tenant.
-- signing_secret is a secret reference (secret:<name>), never the key itself.
CREATE TABLE IF NOT EXISTS notification_rules (
    id UUID PRIMARY KEY,
    tenant_id UUID NOT NULL REFERENCES tenants(id),
    name TEXT NOT NULL,
    enabled BOOLEAN NOT NULL DEFAULT TRUE,
    job_id UUID REFERENCES jobs(id),
    url TEXT NOT NULL,
    signing_secret TEXT,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    deleted_at TIMESTAMPTZ DEFAULT NULL
);

-- One event on its way to one rule's address. Written with the event (the outbox), then
-- claimed and sent by nodes. state: pending | delivered | failed. A pending row is due
-- when next_attempt_at has passed; a claim pushes that forward by a lease, so a node that
-- dies mid-send delays the delivery instead of losing it.
CREATE TABLE IF NOT EXISTS notification_deliveries (
    id UUID PRIMARY KEY,
    rule_id UUID NOT NULL REFERENCES notification_rules(id),
    event_id UUID NOT NULL REFERENCES events(id) ON DELETE CASCADE,
    state TEXT NOT NULL DEFAULT 'pending',
    attempts INT NOT NULL DEFAULT 0,
    next_attempt_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    response_status INT,
    last_error TEXT,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    finished_at TIMESTAMPTZ,
    UNIQUE (rule_id, event_id)
);

----------------------------
-- Indexes
----------------------------

-- Ensures we never create two job_runs for the same job at the same timestamp.
-- Supports INSERT ... ON CONFLICT(job_id, scheduled_for).
CREATE UNIQUE INDEX IF NOT EXISTS job_runs_unique_run
    ON job_runs(job_id, scheduled_for);


-- Optimizes the job-claiming query:
--   SELECT ... FROM job_runs
--   WHERE state='queued' AND scheduled_for <= now()
--   ORDER BY scheduled_for
--   FOR UPDATE SKIP LOCKED
-- This partial index is small and covers exactly the rows involved in queue polling.
CREATE INDEX IF NOT EXISTS job_runs_queued_sched_idx
    ON job_runs(state, scheduled_for)
    WHERE state = 'queued';


-- Serves the count behind the per-job concurrency limit, taken on every claim:
--   SELECT COUNT(*) FROM job_runs WHERE job_id = $1 AND state = 'running'
-- Partial, so it holds only the runs in progress and not a job's whole history.
CREATE INDEX IF NOT EXISTS job_runs_running_job_idx
    ON job_runs(job_id)
    WHERE state = 'running';


-- The queue of deliveries waiting to be sent, in the order they come due. Partial: rows
-- leave it as soon as they are delivered or given up on.
CREATE INDEX IF NOT EXISTS notification_deliveries_due_idx
    ON notification_deliveries(next_attempt_at)
    WHERE state = 'pending';

-- A rule's recent deliveries, newest first, for its page.
CREATE INDEX IF NOT EXISTS notification_deliveries_rule_idx
    ON notification_deliveries(rule_id, created_at DESC);

-- Rules to match when an event is recorded: the live ones of a tenant.
CREATE INDEX IF NOT EXISTS notification_rules_tenant_idx
    ON notification_rules(tenant_id)
    WHERE deleted_at IS NULL;

-- Pruning events by age.
CREATE INDEX IF NOT EXISTS events_created_idx
    ON events(created_at);


-- Speeds up listing recent runs:
--   SELECT ... FROM job_runs
--   ORDER BY scheduled_for DESC
--   LIMIT N
-- Also accelerates before/after cursor filters on scheduled_for.
CREATE INDEX IF NOT EXISTS job_runs_sched_desc_idx
    ON job_runs(scheduled_for DESC);


-- Optimizes dead-worker reclamation:
--   SELECT id FROM workers WHERE last_seen < now() - interval ...
-- Useful only if workers table is non-trivial in size.
CREATE INDEX IF NOT EXISTS workers_last_seen_idx
    ON workers(last_seen);


-- Filters enabled cron jobs quickly:
--   SELECT ... FROM jobs WHERE enabled = TRUE AND schedule_cron IS NOT NULL
-- Partial index keeps it small and avoids scanning disabled jobs.
CREATE INDEX IF NOT EXISTS jobs_enabled_idx
    ON jobs(enabled)
    WHERE enabled = TRUE AND schedule_cron IS NOT NULL;
