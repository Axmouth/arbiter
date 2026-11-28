import type { IncomingMessage, ServerResponse } from 'node:http'
import { randomUUID } from 'node:crypto'
import { readFileSync } from 'node:fs'
import type { Plugin } from 'vite'
import type {
  CreateJobRequest,
  JobRun,
  JobRunState,
  JobSpec,
  RunCounts,
  RunnerConfig,
  UpdateJobRequest,
  User,
  WorkerRecord,
} from '$types'

// Development stand-in for the Arbiter HTTP API, enabled by "vite --mode mock". It lets the
// interface be worked on with no API server, database or worker running.
//
// It answers the same paths with the same JSON envelope as the real API and keeps its data in
// memory, so changes last until the dev server restarts. Simplifications, compared with the
// real thing:
//   - any username and password sign in
//   - cron descriptions are placeholders, and cron support is limited to numbers, "*", lists,
//     ranges and steps
//   - scheduled runs are made up from a fixed interval per job, not from the job's cron text

type Snapshot = NonNullable<JobRun['snapshot']>

interface Job {
  spec: JobSpec
  // Minutes between made-up scheduled runs. Null for a job that has none.
  everyMin: number | null
  // Every Nth made-up run fails. Zero for never.
  failEvery: number
  durationMs: number
  // The time up to which scheduled runs have been made up.
  plannedUntil: number
}

// A run whose state is computed from the clock on each request, so it needs no timers.
interface LiveScript {
  createdAt: number
  queuedMs: number
  lineEveryMs: number
  lineCount: number
  makeLine: (index: number, at: Date) => string
  exitCode: number
  errorOutput: string | null
  cancelledAt: number | null
}

interface Entry {
  run: JobRun
  live: LiveScript | null
}

const pad = (n: number, width = 2) => String(n).padStart(width, '0')
const iso = (ms: number) => new Date(ms).toISOString()

function stamp(at: Date): string {
  return `[${pad(at.getHours())}:${pad(at.getMinutes())}:${pad(at.getSeconds())}.${pad(at.getMilliseconds(), 3)}]`
}

const bootedAt = Date.now()
const HISTORY_MS = 3 * 3_600_000 // how far back made-up scheduled runs go

const workers = [
  { id: 'a0000000-0000-4000-8000-000000000001', displayName: 'worker-a', hostname: 'arb-node-01', capacity: 4, seenAgoMs: 2000 },
  { id: 'b0000000-0000-4000-8000-000000000002', displayName: 'worker-b', hostname: 'arb-node-02', capacity: 4, seenAgoMs: 4000 },
  { id: 'c0000000-0000-4000-8000-000000000003', displayName: 'worker-c', hostname: 'arb-node-03', capacity: 8, seenAgoMs: 1000 },
  { id: 'd0000000-0000-4000-8000-000000000004', displayName: 'worker-d', hostname: 'arb-node-04', capacity: 4, seenAgoMs: 14 * 60_000 },
]

function job(
  id: string,
  name: string,
  scheduleCron: string | null,
  runnerCfg: RunnerConfig,
  options: Partial<Pick<Job, 'everyMin' | 'failEvery' | 'durationMs'>> & Partial<JobSpec> = {},
): Job {
  const { everyMin = null, failEvery = 0, durationMs = 300, ...spec } = options
  return {
    spec: { id, name, scheduleCron, enabled: true, runnerCfg, maxConcurrency: 1, misfirePolicy: 'skip', ...spec },
    everyMin,
    failEvery,
    durationMs,
    plannedUntil: bootedAt - HISTORY_MS,
  }
}

const jobs: Job[] = [
  job('9c1e5b7a-6f30-4d2c-8b19-4a7d2e6f0c33', 'heartbeat-ping', '*/5 * * * *',
    { type: 'http', method: 'GET', url: 'https://status.internal.example/ping', headers: null, body: null, timeoutSec: 10 },
    { everyMin: 5, durationMs: 240 }),
  job('1f6a2c8d-4b73-4e19-a5d0-3c8e7b2f9a55', 'refresh-search-index', '*/10 * * * *',
    { type: 'shell', command: '/opt/arbiter/bin/reindex --target search --since 10m', workingDir: '/opt/arbiter' },
    { everyMin: 10, durationMs: 12_400, misfirePolicy: 'coalesce' }),
  job('0b6f4c1e-8a52-4f0d-9d0b-5f1f3c7a2e11', 'export-metrics', '*/15 * * * *',
    { type: 'python', module: 'jobs.metrics.export', className: 'ExportMetrics', timeoutSec: 60 },
    { everyMin: 15, failEvery: 4, durationMs: 3100 }),
  job('3d9a7e20-1c44-4b8e-a6f2-7e0c9b5d4a22', 'compact-audit-log', '15 1 * * *',
    { type: 'shell', command: '/opt/arbiter/bin/compact-audit --older-than 30d', workingDir: '/opt/arbiter' },
    { misfirePolicy: { runIfLateWithin: [600, 0] } }),
  job('5e2d8f4b-7a61-4c3e-b0d5-1f9a6c3e8d44', 'reindex-search', null,
    { type: 'shell', command: '/opt/search/bin/reindex --all --verbose', workingDir: null },
    { misfirePolicy: 'runImmediately' }),
  job('7a4c9e1b-2d85-4f36-9b07-6e1d5a8c3f66', 'legacy-ftp-sync', '0 * * * *',
    { type: 'shell', command: '/opt/legacy/ftp-sync.sh', workingDir: null },
    { enabled: false }),
]

function snapshotOf(spec: JobSpec): Snapshot {
  const cfg = spec.runnerCfg
  const base = { name: null, jobName: spec.name }
  switch (cfg.type) {
    case 'shell':
      return { ...base, meta: { ...cfg, env: {} } }
    case 'http':
      return { ...base, meta: { ...cfg, headers: cfg.headers ?? {} } }
    case 'python':
    case 'node':
      return { ...base, meta: { ...cfg, env: {} } }
    case 'pgSql':
    case 'mySql':
      return {
        ...base,
        meta: {
          type: cfg.type,
          host: 'db.internal.example',
          port: cfg.type === 'pgSql' ? 5432 : 3306,
          username: 'arbiter',
          passwordSecret: 'stored-secret',
          database: 'app',
          query: cfg.query,
          timeoutSec: cfg.timeoutSec,
        },
      }
  }
}

const entries: Entry[] = []

// Adds made-up scheduled runs for every enabled job, from where the last call stopped up to
// now, plus the next one as a queued run.
function planScheduledRuns(now: number) {
  for (const j of jobs) {
    if (j.everyMin === null || !j.spec.enabled) continue
    const step = j.everyMin * 60_000
    let at = Math.ceil(j.plannedUntil / step) * step
    for (; at <= now + step; at += step) {
      if (at <= j.plannedUntil) continue
      const index = Math.round(at / step)
      const failed = j.failEvery > 0 && index % j.failEvery === 0
      const due = at <= now
      const finished = due && at + j.durationMs <= now
      const state: JobRunState = !due ? 'queued' : !finished ? 'running' : failed ? 'failed' : 'succeeded'
      const worker = workers[index % 3]
      // A run that is not finished is replaced on a later call, so it is not recorded as planned.
      if (!finished) {
        entries.push({ live: null, run: transient(j, at, state, due ? worker.id : null) })
        continue
      }
      entries.push({
        live: null,
        run: {
          id: randomUUID(),
          jobId: j.spec.id,
          scheduledFor: iso(at),
          state,
          workerId: worker.id,
          exitCode: failed ? 1 : 0,
          startedAt: iso(at + 40),
          finishedAt: iso(at + 40 + j.durationMs),
          snapshot: snapshotOf(j.spec),
          output: `${stamp(new Date(at + 40))} ${j.spec.name} started\n${stamp(new Date(at + 40 + j.durationMs))} ${failed ? 'failed' : 'done'}`,
          errorOutput: failed ? `${j.spec.name}: upstream returned 503` : null,
        },
      })
      j.plannedUntil = at
    }
  }
}

// Queued and running scheduled runs are rebuilt on each request until they finish.
const transientIds = new Map<string, string>()
function transient(j: Job, at: number, state: JobRunState, workerId: string | null): JobRun {
  const key = `${j.spec.id}:${at}`
  let id = transientIds.get(key)
  if (!id) transientIds.set(key, (id = randomUUID()))
  return {
    id,
    jobId: j.spec.id,
    scheduledFor: iso(at),
    state,
    workerId,
    exitCode: null,
    startedAt: state === 'running' ? iso(at + 40) : null,
    finishedAt: null,
    snapshot: state === 'running' ? snapshotOf(j.spec) : null,
    output: null,
    errorOutput: null,
  }
}

function finishedRun(
  id: string,
  jobName: string,
  startedMsAgo: number,
  durationMs: number,
  exitCode: number,
  output: string | null,
  errorOutput: string | null,
): Entry {
  const j = jobs.find((candidate) => candidate.spec.name === jobName)!
  const started = bootedAt - startedMsAgo
  return {
    live: null,
    run: {
      id,
      jobId: j.spec.id,
      scheduledFor: iso(started - 40),
      state: exitCode === 0 ? 'succeeded' : 'failed',
      workerId: workers[2].id,
      exitCode,
      startedAt: iso(started),
      finishedAt: iso(started + durationMs),
      snapshot: snapshotOf(j.spec),
      output,
      errorOutput,
    },
  }
}

// 2,418 lines: a short start, a long run of series lines, and the failure at the end.
function exportMetricsOutput(started: number): string {
  const at = (offsetMs: number) => stamp(new Date(started + offsetMs))
  const head = [
    `${at(12)} export-metrics starting`,
    `${at(14)} loading config /opt/arbiter/jobs/metrics/config.toml`,
    `${at(31)} discovered 6 sources`,
    `${at(33)} source db-primary: collecting`,
    `${at(118)} source db-primary: 61 series`,
    `${at(119)} source db-replica: collecting`,
  ]
  const tail = [
    `${at(2204)} series queue_depth{queue="default"} 14`,
    `${at(2204)} series queue_depth{queue="bulk"} 3`,
    `${at(2205)} collected 318 series from 6 sources`,
    `${at(2207)} built 4 batches (max 100 series each)`,
    `${at(2208)} connecting to metrics gateway 10.0.4.17:9091`,
    `${at(2911)} connect attempt 1 failed, retrying in 250ms`,
    `${at(3164)} connect attempt 2 failed, retrying in 500ms`,
    `${at(3667)} connect attempt 3 failed, giving up`,
    `${at(3668)} pushing batch 1/4`,
    `${at(3669)} fatal: see error output`,
  ]
  const middleCount = 2418 - head.length - tail.length
  const middle = Array.from({ length: middleCount }, (_, i) => {
    const offset = 120 + Math.floor((i / middleCount) * 2080)
    return `${at(offset)} series http_request_seconds{route="/api/v1/r${i % 97}",le="${(i % 9) + 1}"} ${(i * 37) % 1000}`
  })
  return [...head, ...middle, ...tail].join('\n')
}

const exportMetricsErrors = [
  'Traceback (most recent call last):',
  '  File "/opt/arbiter/jobs/metrics/export.py", line 88, in run',
  '    gateway.push(batch)',
  '  File "/opt/arbiter/jobs/metrics/gateway.py", line 41, in push',
  '    raise GatewayUnreachable(self.address)',
  'GatewayUnreachable: 10.0.4.17:9091',
].join('\n')

// 30,000 lines, to exercise the log viewer on a log too long to show in full at once.
function reindexOutput(started: number): string {
  return Array.from({ length: 30000 }, (_, i) => {
    const at = stamp(new Date(started + i * 9))
    return `${at} indexed document ${pad(i + 1, 5)} of 30000 (shard ${i % 12})`
  }).join('\n')
}

// A run started by hand: queued briefly, then running and producing a line at a time.
function liveRun(j: Job, options: Partial<LiveScript> = {}): Entry {
  const createdAt = options.createdAt ?? Date.now()
  return {
    run: {
      id: randomUUID(),
      jobId: j.spec.id,
      scheduledFor: iso(createdAt),
      state: 'queued',
      workerId: null,
      exitCode: null,
      startedAt: null,
      finishedAt: null,
      snapshot: snapshotOf(j.spec),
      output: null,
      errorOutput: null,
    },
    live: {
      createdAt,
      queuedMs: 2000,
      lineEveryMs: 250,
      lineCount: 240,
      makeLine: (i, at) => `${stamp(at)} ${j.spec.name}: step ${i + 1} ok (${((i * 7919) % 400) + 20} rows)`,
      exitCode: 0,
      errorOutput: null,
      cancelledAt: null,
      ...options,
    },
  }
}

const byName = (name: string) => jobs.find((j) => j.spec.name === name)!

entries.push(
  liveRun(byName('compact-audit-log'), {
    createdAt: bootedAt - 2000,
    lineEveryMs: 350,
    lineCount: 900,
    makeLine: (i, at) =>
      `${stamp(at)} compacted segment ${pad(i + 1, 4)}/0900, ${((i * 131) % 900) + 100} entries, ${((i * 53) % 70) + 10} KB freed`,
  }),
  finishedRun(
    '7f3a91c2-5d1e-4b7a-9c3f-2a6e8d4b1f05',
    'export-metrics',
    12 * 60_000 + 20_000,
    3100,
    1,
    exportMetricsOutput(bootedAt - 12 * 60_000 - 20_000),
    exportMetricsErrors,
  ),
  finishedRun(
    'c85e2f6a-9d14-4a7b-b3c0-8e5d7a1f4b27',
    'reindex-search',
    95 * 60_000,
    270_000,
    0,
    reindexOutput(bootedAt - 95 * 60_000),
    null,
  ),
)

// Resolves a run to its state at the given moment.
function materialize(entry: Entry, now: number): JobRun {
  const { run, live } = entry
  if (!live) return run

  const startsAt = live.createdAt + live.queuedMs
  if (live.cancelledAt !== null) return { ...run, state: 'cancelled', finishedAt: iso(live.cancelledAt) }
  if (now < startsAt) return run

  const emitted = Math.min(live.lineCount, Math.floor((now - startsAt) / live.lineEveryMs))
  const lines: string[] = []
  for (let i = 0; i < emitted; i++) {
    lines.push(live.makeLine(i, new Date(startsAt + (i + 1) * live.lineEveryMs)))
  }
  const output = lines.length > 0 ? lines.join('\n') + '\n' : null
  const base = { ...run, workerId: workers[0].id, startedAt: iso(startsAt), output }

  if (emitted < live.lineCount) return { ...base, state: 'running' }
  return {
    ...base,
    state: live.exitCode === 0 ? 'succeeded' : 'failed',
    exitCode: live.exitCode,
    finishedAt: iso(startsAt + live.lineCount * live.lineEveryMs),
    errorOutput: live.errorOutput,
  }
}

function allRuns(now: number): JobRun[] {
  planScheduledRuns(now)
  // Drop rebuilt queued and running scheduled runs from earlier calls; keep the newest state.
  const latest = new Map<string, JobRun>()
  for (const entry of entries) {
    const run = materialize(entry, now)
    latest.set(run.id, run)
  }
  for (let i = entries.length - 1; i >= 0; i--) {
    const { run, live } = entries[i]
    if (!live && (run.state === 'queued' || run.state === 'running')) entries.splice(i, 1)
  }
  // Runs of a job that has since been deleted are left out, as the real API does not list them.
  const existing = new Set(jobs.map((j) => j.spec.id))
  return [...latest.values()]
    .filter((run) => existing.has(run.jobId))
    .sort((a, b) => b.scheduledFor.localeCompare(a.scheduledFor))
}

// --- cron preview ------------------------------------------------------------------------

function cronField(text: string, min: number, max: number): Set<number> {
  const values = new Set<number>()
  for (const part of text.split(',')) {
    const [range, stepText] = part.split('/')
    const step = stepText === undefined ? 1 : Number(stepText)
    let from = min
    let to = max
    if (range !== '*') {
      const [a, b] = range.split('-').map(Number)
      from = a
      to = b ?? (stepText === undefined ? a : max)
    }
    if (![from, to, step].every(Number.isInteger) || step < 1 || from < min || to > max || from > to) {
      throw new Error(`Invalid pattern: cannot read "${part}"`)
    }
    for (let v = from; v <= to; v += step) values.add(v)
  }
  return values
}

function cronNext(expr: string, count: number, now: number): string[] {
  const fields = expr.trim().split(/\s+/)
  if (fields.length !== 5 && fields.length !== 6) {
    throw new Error('Invalid pattern: Pattern must have between 5 and 7 fields.')
  }
  const withSeconds = fields.length === 6
  const [sec, min, hour, dom, month, dow] = withSeconds ? fields : ['0', ...fields]
  const sets = {
    sec: cronField(sec, 0, 59),
    min: cronField(min, 0, 59),
    hour: cronField(hour, 0, 23),
    dom: cronField(dom, 1, 31),
    month: cronField(month, 1, 12),
    dow: cronField(dow, 0, 7),
  }
  const stepMs = withSeconds ? 1000 : 60_000
  const out: string[] = []
  // Walks forward one step at a time, for at most two years of minutes.
  for (let t = Math.floor(now / stepMs) * stepMs + stepMs, tries = 0; out.length < count && tries < 1_100_000; t += stepMs, tries++) {
    const d = new Date(t)
    const weekday = d.getUTCDay()
    if (
      sets.sec.has(d.getUTCSeconds()) &&
      sets.min.has(d.getUTCMinutes()) &&
      sets.hour.has(d.getUTCHours()) &&
      sets.dom.has(d.getUTCDate()) &&
      sets.month.has(d.getUTCMonth() + 1) &&
      (sets.dow.has(weekday) || (weekday === 0 && sets.dow.has(7)))
    ) {
      out.push(d.toISOString())
    }
  }
  return out
}

// --- HTTP ---------------------------------------------------------------------------------

const user: User = {
  id: '11111111-2222-4333-8444-555555555555',
  username: 'admin',
  role: 'admin',
  createdAt: iso(bootedAt - 90 * 24 * 3_600_000),
}

function send(res: ServerResponse, status: number, body?: unknown) {
  res.statusCode = status
  if (body === undefined) {
    res.end()
    return
  }
  res.setHeader('Content-Type', 'application/json')
  res.end(typeof body === 'string' ? body : JSON.stringify(body))
}

const ok = (res: ServerResponse, data?: unknown) => send(res, 200, { status: 'ok', data })

const fail = (res: ServerResponse, status: number, error: string, message: string) =>
  send(res, status, { status: 'error', error, message, code: status })

function readBody(req: IncomingMessage): Promise<unknown> {
  return new Promise((resolve) => {
    let text = ''
    req.on('data', (chunk) => (text += chunk))
    req.on('end', () => {
      try {
        resolve(text === '' ? null : JSON.parse(text))
      } catch {
        resolve(null)
      }
    })
  })
}

// Text after the first `from` characters, counted in code points as the real API does.
function after(text: string | null, from: number): string | null {
  if (text === null) return null
  const rest = from === 0 ? text : Array.from(text).slice(from).join('')
  return rest === '' ? null : rest
}

async function handle(req: IncomingMessage, res: ServerResponse) {
  const url = new URL(req.url ?? '/', 'http://localhost')
  const path = url.pathname
  const query = url.searchParams
  const method = req.method ?? 'GET'
  const now = Date.now()
  let m: RegExpMatchArray | null

  if (path === '/apidoc/openapi.json') {
    return send(res, 200, readFileSync(new URL('./openapi.snapshot.json', import.meta.url), 'utf-8'))
  }

  if (method === 'POST' && path === '/api/login') return ok(res)
  if (method === 'POST' && path === '/api/logout') return ok(res)
  if (method === 'GET' && path === '/api/me') return ok(res, user)

  if (method === 'GET' && path === '/api/v1/workers') {
    const records: WorkerRecord[] = workers.map(({ seenAgoMs, ...worker }) => ({
      ...worker,
      lastSeen: iso(now - seenAgoMs),
      restartCount: 0,
      version: '0.1.0',
    }))
    return ok(res, records)
  }

  if (method === 'GET' && path === '/api/v1/cron/preview') {
    const expr = query.get('expr') ?? ''
    try {
      const count = Math.min(20, Number(query.get('count') ?? 5))
      return ok(res, { description: `Mock description of "${expr.trim()}".`, next: cronNext(expr, count, now) })
    } catch (error) {
      return fail(res, 400, 'invalid_cron', error instanceof Error ? error.message : String(error))
    }
  }

  // Jobs
  if (method === 'GET' && path === '/api/v1/jobs') return ok(res, jobs.map((j) => j.spec))

  if (method === 'POST' && path === '/api/v1/jobs') {
    const body = (await readBody(req)) as CreateJobRequest | null
    if (!body?.name || !body.runnerConfig) return fail(res, 400, 'Invalid JSON', 'name and runnerConfig are required')
    const created = job(randomUUID(), body.name, body.scheduleCron, body.runnerConfig, {
      enabled: false,
      maxConcurrency: body.maxConcurrency ?? 1,
      misfirePolicy: body.misfirePolicy ?? 'runImmediately',
    })
    jobs.unshift(created)
    return ok(res, created.spec)
  }

  if (method === 'GET' && path === '/api/v1/jobs/last-runs') {
    const seen = new Set<string>()
    const last = allRuns(now).filter((run) => {
      if (seen.has(run.jobId) || Date.parse(run.scheduledFor) > now) return false
      seen.add(run.jobId)
      return true
    })
    return ok(res, last.map((run) => ({ ...run, output: null, errorOutput: null })))
  }

  if ((m = path.match(/^\/api\/v1\/jobs\/([^/]+)(?:\/(enable|disable|run))?$/))) {
    const found = jobs.find((j) => j.spec.id === m![1])
    if (!found) return fail(res, 404, 'not_found', `job ${m[1]} not found`)
    const action = m[2]

    if (method === 'GET' && !action) return ok(res, found.spec)
    if (method === 'DELETE' && !action) {
      jobs.splice(jobs.indexOf(found), 1)
      return ok(res)
    }
    if (method === 'PATCH' && !action) {
      const body = ((await readBody(req)) ?? {}) as Partial<UpdateJobRequest>
      if (body.name) found.spec.name = body.name
      if ('scheduleCron' in body) found.spec.scheduleCron = body.scheduleCron ?? null
      if (body.runnerConfig) found.spec.runnerCfg = body.runnerConfig
      if (body.maxConcurrency) found.spec.maxConcurrency = body.maxConcurrency
      if (body.misfirePolicy) found.spec.misfirePolicy = body.misfirePolicy
      return ok(res, found.spec)
    }
    if (method === 'POST' && (action === 'enable' || action === 'disable')) {
      found.spec.enabled = action === 'enable'
      return ok(res)
    }
    if (method === 'POST' && action === 'run') {
      const entry = liveRun(found)
      entries.push(entry)
      return ok(res, materialize(entry, now))
    }
  }

  // Runs
  if (method === 'GET' && (path === '/api/v1/runs' || path === '/api/v1/runs/counts')) {
    const afterTime = query.get('after')
    const beforeTime = query.get('before')
    const byJobId = query.get('byJobId')
    const byWorkerId = query.get('byWorkerId')
    const matching = allRuns(now).filter(
      (run) =>
        (!afterTime || run.scheduledFor > afterTime) &&
        (!beforeTime || run.scheduledFor < beforeTime) &&
        (!byJobId || run.jobId === byJobId) &&
        (!byWorkerId || run.workerId === byWorkerId),
    )

    if (path.endsWith('/counts')) {
      const counts: RunCounts = { queued: 0, running: 0, succeeded: 0, failed: 0, cancelled: 0 }
      for (const run of matching) counts[run.state]++
      return ok(res, counts)
    }

    const state = query.get('state')
    const limit = Number(query.get('limit') ?? Infinity)
    const withOutput = query.get('includeOutput') !== 'false'
    const page = matching.filter((run) => !state || run.state === state).slice(0, limit)
    return ok(res, withOutput ? page : page.map((run) => ({ ...run, output: null, errorOutput: null })))
  }

  if ((m = path.match(/^\/api\/v1\/runs\/([^/]+)(\/cancel)?$/))) {
    const run = allRuns(now).find((candidate) => candidate.id === m![1])
    if (!run) return fail(res, 404, 'not_found', `run ${m[1]} not found`)

    if (method === 'GET' && !m[2]) {
      return ok(res, {
        ...run,
        output: after(run.output, Number(query.get('outputFrom') ?? 0)),
        errorOutput: after(run.errorOutput, Number(query.get('errorOutputFrom') ?? 0)),
      })
    }
    if (method === 'POST' && m[2]) {
      const entry = entries.find((candidate) => candidate.run.id === run.id)
      if (run.state !== 'queued' || !entry?.live) {
        return fail(res, 500, 'db_error', `Run ${run.id} is not in queued state or does not exist`)
      }
      entry.live.cancelledAt = now
      return ok(res)
    }
  }

  return fail(res, 404, 'not_found', 'resource not found')
}

export function mockApi(): Plugin {
  return {
    name: 'arbiter-mock-api',
    configureServer(server) {
      server.middlewares.use((req, res, next) => {
        if (!/^\/(api|apidoc)\//.test(req.url ?? '')) return next()
        // A short delay keeps loading states visible, as they would be over a network.
        setTimeout(() => void handle(req, res), 60)
      })
    },
  }
}
