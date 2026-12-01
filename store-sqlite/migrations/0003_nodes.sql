-- The registry of nodes, as in the PostgreSQL migration of the same name. The embedded
-- backend serves one node, which records itself here so that the registry reads the same
-- on both backends; nothing waits on it.
CREATE TABLE nodes (
    id TEXT PRIMARY KEY,
    display_name TEXT NOT NULL,
    hostname TEXT NOT NULL,
    roles TEXT NOT NULL,
    build TEXT NOT NULL,
    schema_version INTEGER NOT NULL,
    started_at TEXT NOT NULL,
    last_seen TEXT NOT NULL,
    stopped_at TEXT,
    waiting_migration INTEGER
);
