-- The registry of nodes: every running node reports here, whatever its roles. The
-- workers table only has nodes with the worker role, and says nothing about the schema a
-- node's build expects. With this a node that carries a newer schema can see whether
-- nodes of an older build are still running before it changes the schema under them.
--
-- Nodes read and write this table before they have applied their own migrations: a node
-- that holds a migration back says so here while it waits. Its columns are therefore not
-- changed or removed by later migrations. A later migration may add a column, with a
-- default.
--
-- Safe for nodes of the build before it: it only adds a table they do not use.
CREATE TABLE nodes (
    id UUID PRIMARY KEY,
    display_name TEXT NOT NULL,
    hostname TEXT NOT NULL,
    -- Comma separated: api, scheduler, worker.
    roles TEXT NOT NULL,
    build TEXT NOT NULL,
    -- The newest migration the node's build knows.
    schema_version BIGINT NOT NULL,
    started_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    last_seen TIMESTAMPTZ NOT NULL DEFAULT now(),
    -- Set by a node that stops in an orderly way.
    stopped_at TIMESTAMPTZ,
    -- The migration a node holds back while older nodes are running. NULL once it is up.
    waiting_migration BIGINT
);
