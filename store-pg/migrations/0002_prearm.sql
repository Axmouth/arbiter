-- Prearming: a run may be claimed ahead of its time, prepared, and started on time.
--
-- Safe for nodes of the build before it. Nothing here changes what they read or write:
-- the column has a default, the wider check still admits every state they use, and the
-- index serves the count they take (state = 'running') as well as the one it replaces.
-- A run only becomes armed once a job is given a lead, which those nodes cannot do; they
-- do not know the armed state, so a job should get a lead only after every node has been
-- upgraded.

-- Seconds before its time that a run of the job may be claimed. 0 = when due.
ALTER TABLE jobs ADD COLUMN prearm_secs INT NOT NULL DEFAULT 0;

-- armed: claimed by a worker ahead of its time and not started yet.
ALTER TABLE job_runs DROP CONSTRAINT job_run_state_check;
ALTER TABLE job_runs ADD CONSTRAINT job_run_state_check CHECK (
    state IN ('queued', 'armed', 'running', 'succeeded', 'failed', 'cancelled')
);

-- The count behind the per-job concurrency limit now includes armed runs, which hold a
-- place from the moment they are claimed.
CREATE INDEX job_runs_active_job_idx
    ON job_runs(job_id)
    WHERE state IN ('running', 'armed');
DROP INDEX job_runs_running_job_idx;
