import { listJobs, listWorkers } from './api'

// Display names for the ids that runs carry.
//
// A run refers to its job and worker by id. The job name is also in the run's config
// snapshot, but only once a worker has picked the run up, so queued runs have none. This
// module keeps id-to-name maps that any page can read; they are shared and refreshed at most
// once per MAX_AGE_MS, however many pages or rows ask.

const MAX_AGE_MS = 30_000

const names = $state({
  jobs: {} as Record<string, string>,
  workers: {} as Record<string, string>,
})

let fetchedAt = 0

// Refreshes the maps if they are stale. A failure is not reported: names are a nicety, and
// the callers fall back to ids. It does clear the timestamp, so the next call tries again
// instead of waiting out MAX_AGE_MS (which matters right after signing in).
export function refreshNames() {
  if (Date.now() - fetchedAt < MAX_AGE_MS) return
  fetchedAt = Date.now()
  const retry = () => {
    fetchedAt = 0
  }
  listJobs()
    .then((jobs) => {
      names.jobs = Object.fromEntries(jobs.map((job) => [job.id, job.name]))
    })
    .catch(retry)
  listWorkers()
    .then((workers) => {
      names.workers = Object.fromEntries(workers.map((w) => [w.id, w.displayName]))
    })
    .catch(retry)
}

export function jobName(run: { jobId: string; snapshot: { jobName: string } | null }): string {
  return run.snapshot?.jobName ?? names.jobs[run.jobId] ?? 'Unknown job'
}

// Workers not seen recently are missing from the API's list, so an old run can name a worker
// that is no longer known. The start of its id is shown then.
export function workerName(workerId: string | null): string {
  if (workerId === null) return '-'
  return names.workers[workerId] ?? workerId.slice(0, 8)
}
