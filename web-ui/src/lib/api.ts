import type {
  ApiResponse,
  CreateDbConfigRequest,
  CreateJobRequest,
  CreateNotificationRuleRequest,
  CreateSecretRequest,
  CreateTenantRequest,
  CreateUserRequest,
  CronPreview,
  JobRun,
  JobSpec,
  ListRunsQuery,
  NodeKeyResponse,
  NodesOverview,
  NotificationDelivery,
  NotificationRule,
  RotateKekResponse,
  RunCounts,
  RunCountsQuery,
  RunLogPage,
  SecretMetaResponse,
  SharedDbConfig,
  Tenant,
  UpdateDbConfigRequest,
  UpdateJobRequest,
  UpdateNotificationRuleRequest,
  UpdateUserRequest,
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

// Every node, whatever its roles, and any upgrade that is waiting for older nodes to stop.
export const getNodes = () => request<NodesOverview>('GET', '/api/v1/nodes')
// Lets a waiting node change the database although older nodes are running; null takes
// that back. For the platform owner.
export const allowUpgrade = (migration: number | null) =>
  request<NodesOverview>('POST', '/api/v1/nodes/upgrade/allow', { body: { migration } })

// Stored database connections, which pgSql and mySql jobs refer to by id. The password is
// not stored with one: it names a secret, as "secret:<name>".
export const listDbConfigs = () => request<SharedDbConfig[]>('GET', '/api/v1/db-configs')
export const createDbConfig = (config: CreateDbConfigRequest) =>
  request<SharedDbConfig>('POST', '/api/v1/db-configs', { body: config })
export const updateDbConfig = (configId: string, changes: Partial<UpdateDbConfigRequest>) =>
  request<SharedDbConfig>('PATCH', `/api/v1/db-configs/${id(configId)}`, { body: changes })
export const deleteDbConfig = (configId: string) => request<void>('DELETE', `/api/v1/db-configs/${id(configId)}`)

// Alerts, which the server calls notification rules: where a failed run is reported. A test
// is queued and sent from a worker node, so its outcome shows up in the rule's deliveries.
export const listNotificationRules = () => request<NotificationRule[]>('GET', '/api/v1/notification-rules')
export const createNotificationRule = (rule: CreateNotificationRuleRequest) =>
  request<NotificationRule>('POST', '/api/v1/notification-rules', { body: rule })
export const updateNotificationRule = (ruleId: string, changes: Partial<UpdateNotificationRuleRequest>) =>
  request<NotificationRule>('PATCH', `/api/v1/notification-rules/${id(ruleId)}`, { body: changes })
export const deleteNotificationRule = (ruleId: string) =>
  request<void>('DELETE', `/api/v1/notification-rules/${id(ruleId)}`)
export const testNotificationRule = (ruleId: string) =>
  request<NotificationDelivery>('POST', `/api/v1/notification-rules/${id(ruleId)}/test`)
export const listNotificationDeliveries = (ruleId: string) =>
  request<NotificationDelivery[]>('GET', `/api/v1/notification-rules/${id(ruleId)}/deliveries`)

// Secrets. Values are write-only: the server encrypts them and no call returns one.
// Creating a secret under an existing name replaces its value.
export const listSecrets = () => request<SecretMetaResponse[]>('GET', '/api/v1/secrets')
export const createSecret = (secret: CreateSecretRequest) =>
  request<SecretMetaResponse>('POST', '/api/v1/secrets', { body: secret })
export const deleteSecret = (secretId: string) => request<void>('DELETE', `/api/v1/secrets/${id(secretId)}`)

// Tenants
export const listTenants = () => request<Tenant[]>('GET', '/api/v1/tenants')
export const createTenant = (tenant: CreateTenantRequest) =>
  request<Tenant>('POST', '/api/v1/tenants', { body: tenant })

// Users. These live beside sign-in under /api, not under /api/v1.
export const listUsers = () => request<User[]>('GET', '/api/users')
export const createUser = (user: CreateUserRequest) => request<User>('POST', '/api/users', { body: user })
export const updateUser = (userId: string, changes: Partial<UpdateUserRequest>) =>
  request<User>('PATCH', `/api/users/${id(userId)}`, { body: changes })
export const deleteUser = (userId: string) => request<void>('DELETE', `/api/users/${id(userId)}`)

// Keyholders: the nodes that may hold the key secrets are encrypted under. Revoking returns
// a node to pending; evicting drops a node that is gone for good.
export const listNodeKeys = () => request<NodeKeyResponse[]>('GET', '/api/v1/node-keys')
export const approveNode = (nodeId: string) => request<void>('POST', `/api/v1/node-keys/${id(nodeId)}/approve`)
export const revokeNode = (nodeId: string) => request<void>('POST', `/api/v1/node-keys/${id(nodeId)}/revoke`)
export const evictNode = (nodeId: string) => request<void>('DELETE', `/api/v1/node-keys/${id(nodeId)}`)

// Replaces the encryption key and re-encrypts every secret under the new one.
export const rotateKey = () => request<RotateKekResponse>('POST', '/api/v1/secrets/rotate')
// Where a rotation stands, and which key version is in use. The phase is "idle" when none
// is under way.
export const getRotation = () => request<RotateKekResponse>('GET', '/api/v1/secrets/rotation')

// Schedules
export const cronPreview = (expr: string, count?: number) =>
  request<CronPreview>('GET', '/api/v1/cron/preview', { query: { expr, count } })

// Server-sent event streams. The browser sends the session cookie with them.
export const streams = {
  // These three send a "change" event whenever something of that kind changes.
  jobs: '/api/v1/jobs/stream',
  runs: '/api/v1/runs/stream',
  workers: '/api/v1/workers/stream',
  // Unnamed messages, each the rotation's current status. The server ends the stream once no
  // rotation is under way.
  rotation: '/api/v1/secrets/rotation/stream',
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
