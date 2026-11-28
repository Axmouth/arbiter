import type {
  ApiResponse,
  CreateJobRequest,
  CronPreview,
  GetRunQuery,
  JobRun,
  JobSpec,
  ListRunsQuery,
  RunCounts,
  RunCountsQuery,
  UpdateJobRequest,
  User,
  WorkerRecord,
} from '$types'
import { navigate } from './router.svelte'

// Client for the Arbiter HTTP API. All calls are same-origin: in production the API server
// also serves this app, and in development Vite proxies or mocks /api (see vite.config.ts).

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
export const listLastRuns = () => request<JobRun[]>('GET', '/api/v1/jobs/last-runs')

// Only the fields present in the body are changed. scheduleCron: null removes the schedule.
export const updateJob = (jobId: string, changes: Partial<UpdateJobRequest>) =>
  request<JobSpec>('PATCH', `/api/v1/jobs/${id(jobId)}`, { body: changes })

export const setJobEnabled = (jobId: string, enabled: boolean) =>
  request<void>('POST', `/api/v1/jobs/${id(jobId)}/${enabled ? 'enable' : 'disable'}`)

// Runs. Lists never ask for output: it can be large, and only the run page shows it.
export const listRuns = (query: ListRunsQuery = {}) =>
  request<JobRun[]>('GET', '/api/v1/runs', { query: { ...query, includeOutput: false } })

export const countRuns = (query: RunCountsQuery = {}) =>
  request<RunCounts>('GET', '/api/v1/runs/counts', { query })

export const getRun = (runId: string, query: GetRunQuery = {}) =>
  request<JobRun>('GET', `/api/v1/runs/${id(runId)}`, { query })

export const cancelRun = (runId: string) => request<void>('POST', `/api/v1/runs/${id(runId)}/cancel`)

// Workers
export const listWorkers = () => request<WorkerRecord[]>('GET', '/api/v1/workers')

// Schedules
export const cronPreview = (expr: string, count?: number) =>
  request<CronPreview>('GET', '/api/v1/cron/preview', { query: { expr, count } })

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
