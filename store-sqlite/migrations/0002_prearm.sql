-- Prearming: a run may be claimed ahead of its time, prepared, and started on time.
-- The counterpart of the PostgreSQL migration of the same name. The run state has no
-- check constraint here, so the armed state needs no change to the table.

-- Seconds before its time that a run of the job may be claimed. 0 = when due.
ALTER TABLE jobs ADD COLUMN prearm_secs INTEGER NOT NULL DEFAULT 0;

-- The count behind the per-job concurrency limit now includes armed runs, which hold a
-- place from the moment they are claimed.
CREATE INDEX job_runs_active_job_idx ON job_runs(job_id) WHERE state IN ('running', 'armed');
DROP INDEX job_runs_running_job_idx;
