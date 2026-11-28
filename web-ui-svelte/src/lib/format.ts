import type { JobRun, JobRunState, MisfirePolicy, WorkerRecord } from '$types'

const clock = new Intl.DateTimeFormat(undefined, {
  hour: '2-digit',
  minute: '2-digit',
  second: '2-digit',
  hourCycle: 'h23',
})

const dayAndClock = new Intl.DateTimeFormat(undefined, {
  month: 'short',
  day: 'numeric',
  hour: '2-digit',
  minute: '2-digit',
  second: '2-digit',
  hourCycle: 'h23',
})

const dayOnly = new Intl.DateTimeFormat(undefined, { weekday: 'short', month: 'short', day: 'numeric' })

const full = new Intl.DateTimeFormat(undefined, { dateStyle: 'full', timeStyle: 'long' })

// Time of day for today's timestamps; the date is added for any other day.
export function formatTime(iso: string): string {
  const at = new Date(iso)
  const sameDay = at.toDateString() === new Date().toDateString()
  return (sameDay ? clock : dayAndClock).format(at)
}

export function formatClock(iso: string): string {
  return clock.format(new Date(iso))
}

export function formatDay(iso: string): string {
  return dayOnly.format(new Date(iso))
}

export function formatFullTime(iso: string): string {
  return full.format(new Date(iso))
}

export function formatDuration(ms: number): string {
  if (ms < 1000) return `${Math.max(0, Math.round(ms))}ms`
  if (ms < 60_000) return `${(ms / 1000).toFixed(1)}s`
  const totalSeconds = Math.floor(ms / 1000)
  const hours = Math.floor(totalSeconds / 3600)
  const minutes = Math.floor((totalSeconds % 3600) / 60)
  const seconds = totalSeconds % 60
  return hours > 0 ? `${hours}h ${minutes}m` : `${minutes}m ${seconds}s`
}

// A rough span such as "4s", "12m", "3h" or "5d", for "seen 4s ago" and "in 12m".
export function formatSpan(ms: number): string {
  const seconds = Math.max(0, Math.round(ms / 1000))
  if (seconds < 60) return `${seconds}s`
  if (seconds < 3600) return `${Math.floor(seconds / 60)}m`
  if (seconds < 86_400) return `${Math.floor(seconds / 3600)}h`
  return `${Math.floor(seconds / 86_400)}d`
}

export function formatCount(n: number): string {
  return n.toLocaleString()
}

export function plural(n: number, one: string, many = `${one}s`): string {
  return `${formatCount(n)} ${n === 1 ? one : many}`
}

// Label and status-mark class for each run state.
export const runStates: Record<JobRunState, { label: string; mark: string }> = {
  queued: { label: 'Queued', mark: 'q' },
  running: { label: 'Running', mark: 'run' },
  succeeded: { label: 'Succeeded', mark: 'ok' },
  failed: { label: 'Failed', mark: 'bad' },
  cancelled: { label: 'Cancelled', mark: 'off' },
}

export const runStateOrder: JobRunState[] = ['queued', 'running', 'succeeded', 'failed', 'cancelled']

export function isActive(state: JobRunState): boolean {
  return state === 'queued' || state === 'running'
}

// Time a run took, or has taken so far when it is still running. Null before it starts.
export function runDurationMs(run: JobRun, now = Date.now()): number | null {
  if (!run.startedAt) return null
  const end = run.finishedAt ? Date.parse(run.finishedAt) : run.state === 'running' ? now : null
  return end === null ? null : Math.max(0, end - Date.parse(run.startedAt))
}

// The policy travels as a bare name, except "run if late within", which carries its window
// as [seconds, nanoseconds].
export type MisfireKind = 'skip' | 'runImmediately' | 'coalesce' | 'runAll' | 'runIfLateWithin'

export const misfireKinds: { value: MisfireKind; label: string; help: string }[] = [
  { value: 'skip', label: 'Skip', help: 'A run that was missed is dropped.' },
  {
    value: 'runImmediately',
    label: 'Run immediately',
    help: 'A run that was missed starts as soon as the scheduler catches up.',
  },
  {
    value: 'coalesce',
    label: 'Coalesce',
    help: 'If several runs were missed, one run starts when the scheduler catches up.',
  },
  { value: 'runAll', label: 'Run all', help: 'Every run that was missed is started, one after another.' },
  {
    value: 'runIfLateWithin',
    label: 'Run if late within',
    help: 'A missed run still starts if it is late by no more than the given time. Otherwise it is dropped.',
  },
]

export function misfireKind(policy: MisfirePolicy): MisfireKind {
  return typeof policy === 'string' ? policy : 'runIfLateWithin'
}

export function misfireLateSeconds(policy: MisfirePolicy): number | null {
  return typeof policy === 'string' ? null : policy.runIfLateWithin[0]
}

export function misfireLabel(policy: MisfirePolicy): string {
  if (typeof policy !== 'string') return `Late within ${formatSpan(policy.runIfLateWithin[0] * 1000)}`
  return misfireKinds.find((kind) => kind.value === policy)?.label ?? policy
}

// Workers report in every couple of seconds. One that has been quiet this long is shown as
// offline; it matches the time after which other workers take over its runs.
export const WORKER_OFFLINE_AFTER_MS = 30_000

export function isOnline(worker: WorkerRecord, now = Date.now()): boolean {
  return now - Date.parse(worker.lastSeen) < WORKER_OFFLINE_AFTER_MS
}
