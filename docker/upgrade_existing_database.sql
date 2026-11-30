-- Brings a PostgreSQL database that was created from an earlier version of
-- init/000_schema.sql up to the current one.
--
-- The init script only runs on an empty database, and nothing yet upgrades one that
-- already holds data (see FOLLOWUPS.md, section 11, "Schema migrations"). Until that
-- exists, this file collects every change made to the schema since, written so that it
-- can be run against a database at any earlier state, and run again without harm:
--
--   psql "$ARBITER_DATABASE_URL" -v ON_ERROR_STOP=1 -f docker/upgrade_existing_database.sql
--
-- Run it before starting a newer node. A node that expects a table or column this file
-- adds fails at the first query that needs it; without the notification tables that
-- query is the one that records a failed run.
--
-- A change to init/000_schema.sql that alters an existing database needs its counterpart
-- here, in the same commit. SQLite needs none of this for new tables and indexes, which
-- its schema creates on every open.

BEGIN;

-- Shell runner timeout.
ALTER TABLE job_runner_shell ADD COLUMN IF NOT EXISTS timeout_sec INT;

-- Connections: unique per tenant among those not deleted, instead of across all tenants
-- and including deleted ones.
ALTER TABLE pgsql_configs DROP CONSTRAINT IF EXISTS pgsql_configs_host_port_username_database_key;
ALTER TABLE mysql_configs DROP CONSTRAINT IF EXISTS mysql_configs_host_port_username_database_key;
CREATE UNIQUE INDEX IF NOT EXISTS pgsql_configs_target_per_tenant
    ON pgsql_configs (tenant_id, host, port, username, database)
    WHERE deleted_at IS NULL;
CREATE UNIQUE INDEX IF NOT EXISTS mysql_configs_target_per_tenant
    ON mysql_configs (tenant_id, host, port, username, database)
    WHERE deleted_at IS NULL;

-- Per-job concurrency limit: the count of runs in progress, taken on every claim.
CREATE INDEX IF NOT EXISTS job_runs_running_job_idx
    ON job_runs(job_id)
    WHERE state = 'running';

-- Events and notifications.
CREATE TABLE IF NOT EXISTS events (
    id UUID PRIMARY KEY,
    tenant_id UUID NOT NULL REFERENCES tenants(id),
    kind TEXT NOT NULL,
    job_id UUID,
    run_id UUID,
    payload JSONB NOT NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now()
);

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

CREATE INDEX IF NOT EXISTS notification_deliveries_due_idx
    ON notification_deliveries(next_attempt_at)
    WHERE state = 'pending';
CREATE INDEX IF NOT EXISTS notification_deliveries_rule_idx
    ON notification_deliveries(rule_id, created_at DESC);
CREATE INDEX IF NOT EXISTS notification_rules_tenant_idx
    ON notification_rules(tenant_id)
    WHERE deleted_at IS NULL;
CREATE INDEX IF NOT EXISTS events_created_idx
    ON events(created_at);

COMMIT;
