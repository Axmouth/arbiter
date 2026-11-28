import type {
  ApiResponse,
  CreateJobRequest,
  CronPreview,
  JobRun,
  JobSpec,
  ListRunsQuery,
  RunCounts,
  RunCountsQuery,
  RunLogPage,
  SharedDbConfig,
  UpdateJobRequest,
  User,
  WorkerRecord,
} from '$types'
import { navigate } from './router.svelte'

// Client for the Arbiter HTTP API. All calls are same-origin: in production the API role
// also serves this app, and in development Vite proxies /api to it (see vite.config.ts).

export class ApiError extends Error {
  constructor(
    message: string,
    readonly status: number,
    readonly kind: string,
  ) {
    super(message)
    this.name = 'ApiError'
  }
}

interface RequestOptions {
  query?: Record<string, unknown>
  body?: unknown
  // A 401 normally means the session ended, so the app goes to the sign-in page. The sign-in
  // request itself turns this off: there a 401 means wrong credentials.
  redirectOnUnauthorized?: boolean
}

async function request<T>(method: string, path: string, options: RequestOptions = {}): Promise<T> {
  const params = new URLSearchParams()
  for (const [key, value] of Object.entries(options.query ?? {})) {
    if (value !== undefined && value !== null) params.set(key, String(value))
  }
  const url = params.size > 0 ? `${path}?${params}` : path

  const res = await fetch(url, {
    method,
    credentials: 'same-origin',
    headers: options.body === undefined ? undefined : { 'Content-Type': 'application/json' },
    body: options.body === undefined ? undefined : JSON.stringify(options.body),
  })

  if (res.status === 401 && options.redirectOnUnauthorized !== false) {
    navigate('/login')
    throw new ApiError('Not signed in', 401, 'unauthenticated')
  }

  // Successful calls without a result answer {"status":"ok"} or an empty body.
  const text = await res.text()
  if (text === '') {
    if (res.ok) return undefined as T
    throw new ApiError(`Request failed (HTTP ${res.status})`, res.status, 'bad_response')
  }

  let body: ApiResponse<T>
  try {
    body = JSON.parse(text)
  } catch {
    throw new ApiError(`Unexpected response from the server (HTTP ${res.status})`, res.status, 'bad_response')
  }
  if (body.status === 'error') throw new ApiError(body.message, res.status, body.error)
  return body.data
}

const id = encodeURIComponent

// Session
export const me = () => request<User>('GET', '/api/me')

export const login = (username: string, password: string) =>
  request<void>('POST', '/api/login', { body: { username, password }, redirectOnUnauthorized: false })

export async function logout(): Promise<void> {
  await fetch('/api/logout', { method: 'POST', credentials: 'same-origin' })
}

// Jobs
export const listJobs = () => request<JobSpec[]>('GET', '/api/v1/jobs')
export const getJob = (jobId: string) => request<JobSpec>('GET', `/api/v1/jobs/${id(jobId)}`)
export const createJob = (job: CreateJobRequest) => request<JobSpec>('POST', '/api/v1/jobs', { body: job })
export const deleteJob = (jobId: string) => request<void>('DELETE', `/api/v1/jobs/${id(jobId)}`)
export const runJobNow = (jobId: string) => request<JobRun>('POST', `/api/v1/jobs/${id(jobId)}/run`)

// Only the fields present in the body are changed. scheduleCron: null removes the schedule,
// and env, when given, replaces the job's whole set of environment variables.
export const updateJob = (jobId: string, changes: Partial<UpdateJobRequest>) =>
  request<JobSpec>('PATCH', `/api/v1/jobs/${id(jobId)}`, { body: changes })

export const setJobEnabled = (jobId: string, enabled: boolean) =>
  request<void>('POST', `/api/v1/jobs/${id(jobId)}/${enabled ? 'enable' : 'disable'}`)

// A job's environment variables. A value may be a reference of the form "secret:<name>".
export const getJobEnv = (jobId: string) =>
  request<Record<string, string>>('GET', `/api/v1/jobs/${id(jobId)}/env`)

// Runs. A run carries no output; that is read separately, as log chunks.
export const listRuns = (query: ListRunsQuery = {}) => request<JobRun[]>('GET', '/api/v1/runs', { query })
// How many runs are in each state, among the runs the filters cover.
export const countRuns = (query: RunCountsQuery = {}) =>
  request<RunCounts>('GET', '/api/v1/runs/counts', { query })

export const getRun = (runId: string) => request<JobRun>('GET', `/api/v1/runs/${id(runId)}`)
export const cancelRun = (runId: string) => request<void>('POST', `/api/v1/runs/${id(runId)}/cancel`)

// A page of a run's output chunks, oldest first within the page. With no cursor it is the
// newest chunks. "before" pages towards the start, "after" towards the end; both exclude the
// chunk they name.
export const getRunLogs = (runId: string, query: { after?: number; before?: number; limit?: number } = {}) =>
  request<RunLogPage>('GET', `/api/v1/runs/${id(runId)}/logs`, { query })

// Workers
export const listWorkers = () => request<WorkerRecord[]>('GET', '/api/v1/workers')

// Stored database connections, which pgSql and mySql jobs refer to by id.
export const listDbConfigs = () => request<SharedDbConfig[]>('GET', '/api/v1/db-configs')

// Schedules
export const cronPreview = (expr: string, count?: number) =>
  request<CronPreview>('GET', '/api/v1/cron/preview', { query: { expr, count } })

// Server-sent event streams. The browser sends the session cookie with them.
export const streams = {
  // These three send a "change" event whenever something of that kind changes.
  jobs: '/api/v1/jobs/stream',
  runs: '/api/v1/runs/stream',
  workers: '/api/v1/workers/stream',
  // One run: "state" events carry the run, "log" events carry new output chunks after the
  // given chunk. The server ends the stream once the run has finished.
  run: (runId: string, after: number | null) =>
    `/api/v1/runs/${id(runId)}/stream${after === null ? '' : `?after=${after}`}`,
}

// The OpenAPI description the server generates for itself. It is not wrapped in the usual
// response envelope.
export async function fetchOpenApi(): Promise<unknown> {
  const res = await fetch('/apidoc/openapi.json', { credentials: 'same-origin' })
  if (!res.ok) throw new ApiError(`Could not load the API description (HTTP ${res.status})`, res.status, 'bad_response')
  return res.json()
}

export function errorMessage(error: unknown): string {
  return error instanceof Error ? error.message : String(error)
}
