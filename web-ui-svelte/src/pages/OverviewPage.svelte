<script lang="ts">
  import type { JobRun } from '$types'
  import StateMark from '../components/StateMark.svelte'
  import When from '../components/When.svelte'
  import { listJobs, listRuns, listWorkers, streams } from '../lib/api'
  import { formatClock, formatDuration, formatSpan, isOnline, plural, runDurationMs, runStateOrder } from '../lib/format'
  import { jobName, refreshNames, workerName } from '../lib/names.svelte'
  import { polled } from '../lib/poll.svelte'
  import '../theme/overview.css'

  const WINDOW_MS = 60 * 60_000 // the overview looks at the last hour of runs
  const RUN_LIMIT = 1000 // most runs read for that hour; the counts say so when it is reached
  const RECENT_ROWS = 6
  const NAMED_CHART_ROWS = 3 // busiest jobs get their own chart row; the rest share one

  // Each list reloads when the server reports a change of that kind.
  const jobs = polled(listJobs, { stream: streams.jobs })
  const workers = polled(listWorkers, { stream: streams.workers })
  const activity = polled(
    async () => {
      refreshNames()
      const after = new Date(Date.now() - WINDOW_MS).toISOString()
      const runs = await listRuns({ after, limit: RUN_LIMIT })
      return { runs, at: Date.now() }
    },
    { stream: streams.runs },
  )

  const jobList = $derived(jobs.data ?? [])
  const enabledJobs = $derived(jobList.filter((job) => job.enabled).length)
  const cronByJob = $derived(new Map(jobList.map((job) => [job.id, job.scheduleCron])))

  const workerList = $derived(workers.data ?? [])
  // Ticks so "seen 4s ago" keeps moving between reloads, and a worker that stops reporting
  // turns offline without waiting for one.
  let workersAt = $state(Date.now())
  $effect(() => {
    const interval = setInterval(() => (workersAt = Date.now()), 1000)
    return () => clearInterval(interval)
  })
  const onlineWorkers = $derived(workerList.filter((worker) => isOnline(worker, workersAt)).length)

  const runs = $derived(activity.data?.runs ?? [])
  // Counted here from the runs read for the chart. If the hour holds more runs than were
  // read, the total is shown as "1,000+".
  const counts = $derived.by(() => {
    if (!activity.data) return undefined
    const byState = Object.fromEntries(runStateOrder.map((state) => [state, 0])) as Record<
      (typeof runStateOrder)[number],
      number
    >
    for (const run of runs) byState[run.state]++
    return byState
  })
  // The headline counts runs that have come due. The scheduler queues runs a little ahead of
  // time, and those are not runs of the last hour yet; they show under "queued".
  const totalRuns = $derived(runs.filter((run) => Date.parse(run.scheduledFor) <= at).length)
  const totalCapped = $derived(runs.length >= RUN_LIMIT)
  const at = $derived(activity.data?.at ?? Date.now())
  // The scheduler queues runs a little ahead of time. Those appear in the chart, right of
  // "now", but a run that is not due yet is not a recent run.
  const recentRuns = $derived(runs.filter((run) => Date.parse(run.scheduledFor) <= at).slice(0, RECENT_ROWS))

  // Chart geometry, in the svg's own units.
  const CHART = { width: 1200, left: 200, right: 1170, firstRow: 30, rowGap: 36 }

  const chart = $derived.by(() => {
    const byJob = new Map<string, JobRun[]>()
    for (const run of runs) {
      const list = byJob.get(run.jobId)
      if (list) list.push(run)
      else byJob.set(run.jobId, [run])
    }
    const groups = [...byJob.values()].sort((a, b) => b.length - a.length)

    // Up to four jobs each get a row. With more, the three busiest do and the rest share one.
    const named = groups.length <= NAMED_CHART_ROWS + 1 ? groups : groups.slice(0, NAMED_CHART_ROWS)
    const rest = groups.slice(named.length).flat()
    const rows = named.map((group) => ({ label: jobName(group[0]), runs: group }))
    if (rest.length > 0) rows.push({ label: 'other jobs', runs: rest })

    const start = at - WINDOW_MS
    const x = (run: JobRun) => {
      const t = (Date.parse(run.scheduledFor) - start) / WINDOW_MS
      // Runs queued for the next few seconds sit just right of the "now" line.
      return Math.min(CHART.width - 8, CHART.left + Math.max(0, t) * (CHART.right - CHART.left))
    }
    const lastRowY = CHART.firstRow + Math.max(0, rows.length - 1) * CHART.rowGap
    return {
      rows: rows.map((row, i) => ({
        label: row.label.length > 22 ? `${row.label.slice(0, 21)}...` : row.label,
        y: CHART.firstRow + i * CHART.rowGap,
        marks: row.runs.map((run) => ({ id: run.id, state: run.state, x: x(run) })),
      })),
      axisY: lastRowY + 32,
      height: lastRowY + 38,
    }
  })

  const chartSummary = $derived(
    counts
      ? `Runs in the last 60 minutes by job: ${counts.succeeded} succeeded, ${counts.failed} failed, ` +
          `${counts.running} running, ${counts.queued} queued, ${counts.cancelled} cancelled`
      : 'Run activity',
  )

  const ticks = [
    { label: '-60m', t: 0 },
    { label: '-45m', t: 0.25 },
    { label: '-30m', t: 0.5 },
    { label: '-15m', t: 0.75 },
    { label: 'now', t: 1 },
  ]
</script>

{#snippet chevron()}
  <svg width="18" height="18" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="M9 6l6 6-6 6" /></svg>
{/snippet}

<h1 class="sr">Overview</h1>

<div class="stats">
  <a class="fg stat" href="/jobs">
    <span class="top"><span class="lbl">Jobs</span>{@render chevron()}</span>
    <span class="num">{jobs.data ? jobList.length : '-'}</span>
    <span class="chip">
      <span class="st"><i class="nd ok"></i>{enabledJobs} enabled</span>
      <span class="st"><i class="nd off"></i>{jobList.length - enabledJobs} disabled</span>
    </span>
    <span class="wire" style="left: 50%" aria-hidden="true"></span>
  </a>
  <a class="fg stat" href="/runs">
    <span class="top"><span class="lbl">Runs, last hour</span>{@render chevron()}</span>
    <span class="num">{counts ? totalRuns.toLocaleString() + (totalCapped ? '+' : '') : '-'}</span>
    <span class="chip">
      <span class="st"><i class="nd ok"></i>{counts?.succeeded ?? 0} ok</span>
      <span class="st"><i class="nd bad"></i>{counts?.failed ?? 0} failed</span>
      <span class="st"><i class="nd run"></i>{counts?.running ?? 0} running</span>
      <span class="st"><i class="nd q"></i>{counts?.queued ?? 0} queued</span>
    </span>
    <span class="wire" style="left: 50%" aria-hidden="true"></span>
  </a>
  <a class="fg stat" href="/workers">
    <span class="top"><span class="lbl">Workers</span>{@render chevron()}</span>
    <span class="num">{workers.data ? workerList.length : '-'}</span>
    <span class="chip">
      <span class="st"><i class="nd ok"></i>{onlineWorkers} online</span>
      <span class="st"><i class="nd off"></i>{workerList.length - onlineWorkers} offline</span>
    </span>
    <span class="wire" style="left: 50%" aria-hidden="true"></span>
  </a>
</div>

{#if activity.error || jobs.error || workers.error}
  <section class="fg panel">
    <p class="notice" role="alert" style="border-top: 0">
      Some figures could not be refreshed: {activity.error ?? jobs.error ?? workers.error}
    </p>
  </section>
{/if}

<section class="fg panel">
  <div class="gh">
    <h2>Run activity <span class="aside">last 60 minutes, as of {formatClock(new Date(at).toISOString())}</span></h2>
    <div class="legend">
      <span class="st"><i class="nd ok"></i>Succeeded</span>
      <span class="st"><i class="nd bad"></i>Failed</span>
      <span class="st"><i class="nd run"></i>Running</span>
      <span class="st"><i class="nd q"></i>Queued</span>
      <span class="st"><i class="nd off"></i>Cancelled</span>
    </div>
  </div>
  {#if chart.rows.length > 0}
    <div class="scroll" style="padding: 12px 10px 6px">
      <svg
        viewBox="0 0 {CHART.width} {chart.height}"
        style="display: block; width: 100%; min-width: 820px; height: auto"
        role="img"
        aria-label={chartSummary}
      >
        {#each chart.rows as row (row.y)}
          <text class="at" x="14" y={row.y + 4}>{row.label}</text>
          <path class="al" d="M{CHART.left} {row.y}H{CHART.width - 4}" />
        {/each}
        <path class="an" d="M{CHART.right} 10V{chart.axisY - 18}" />
        {#each chart.rows as row (row.y)}
          {#each row.marks as mark (mark.id)}
            {#if mark.state === 'succeeded'}
              <circle class="ao" cx={mark.x} cy={row.y} r="4.5" />
            {:else if mark.state === 'failed'}
              <rect class="ab" x="-5" y="-5" width="10" height="10" rx="1.5" transform="translate({mark.x} {row.y}) rotate(45)" />
            {:else if mark.state === 'running'}
              <circle class="ar" cx={mark.x} cy={row.y} r="5.5" /><circle class="ap" cx={mark.x} cy={row.y} r="2" />
            {:else}
              <circle class="aq" class:off={mark.state === 'cancelled'} cx={mark.x} cy={row.y} r="5" />
            {/if}
          {/each}
        {/each}
        {#each ticks as tick (tick.label)}
          <text class="at" x={CHART.left + tick.t * (CHART.right - CHART.left)} y={chart.axisY} text-anchor="middle">{tick.label}</text>
        {/each}
      </svg>
    </div>
  {:else}
    <div class="empty" style="padding: 40px 24px 48px">
      <p>{activity.loaded ? 'No runs in the last 60 minutes.' : 'Loading activity'}</p>
    </div>
  {/if}
  <span class="wire" style="left: 30%" aria-hidden="true"></span>
  <span class="wire" style="left: 86%" aria-hidden="true"></span>
</section>

<div class="cols">
  <section class="fg" style="flex: 999 1 620px; min-width: 0">
    <div class="gh"><h2>Recent runs</h2><a class="more" href="/runs">All runs</a></div>
    {#if recentRuns.length > 0}
      <div class="scroll">
        <div class="t-recentruns" role="table" aria-label="Recent runs">
          <div class="tr head" role="row">
            <span role="columnheader">Job</span>
            <span role="columnheader">State</span>
            <span role="columnheader">Scheduled</span>
            <span role="columnheader">Duration</span>
            <span role="columnheader">Worker</span>
            <span role="columnheader">Exit</span>
          </div>
          {#each recentRuns as run (run.id)}
            {@const duration = runDurationMs(run, at)}
            <a class="tr" role="row" href="/runs/{run.id}">
              <span class="jc" role="cell">
                <b>{jobName(run)}</b>
                <span class="m dim">{cronByJob.get(run.jobId) ?? 'manual only'}</span>
              </span>
              <span role="cell"><StateMark state={run.state} /></span>
              <span class="m" role="cell"><When at={run.scheduledFor} /></span>
              <span class="m" role="cell">{duration === null ? '-' : formatDuration(duration)}</span>
              <span class="clip" role="cell" title={workerName(run.workerId)}>{workerName(run.workerId)}</span>
              <span class="m" role="cell">{run.exitCode ?? '-'}</span>
            </a>
          {/each}
        </div>
      </div>
    {:else}
      <div class="empty" style="padding: 40px 24px 48px">
        <p>{activity.loaded ? 'No runs in the last 60 minutes.' : 'Loading runs'}</p>
      </div>
    {/if}
  </section>

  <section class="fg" style="flex: 1 1 300px; min-width: 0; align-self: flex-start">
    <div class="gh">
      <h2>Workers</h2>
      <span class="dim" style="font-size: 14px">{onlineWorkers} of {plural(workerList.length, 'worker')} online</span>
    </div>
    <div>
      {#each workerList as worker (worker.id)}
        {@const online = isOnline(worker, workersAt)}
        <div class="wk">
          <i class="nd {online ? 'ok' : 'off'}" role="img" aria-label={online ? 'Online' : 'Offline'}></i>
          <div class="names">
            <div class="clip" style="font-weight: 600" title={worker.displayName}>{worker.displayName}</div>
            <div class="m dim clip">{worker.hostname}</div>
          </div>
          <div class="r">
            <div>Capacity {worker.capacity}</div>
            <div class="seen">
              {online ? 'seen' : 'offline'} {formatSpan(workersAt - Date.parse(worker.lastSeen))}{online ? ' ago' : ''}
            </div>
          </div>
        </div>
      {:else}
        <div class="empty" style="padding: 32px 20px 40px">
          <p>{workers.loaded ? 'No workers seen recently.' : 'Loading workers'}</p>
        </div>
      {/each}
    </div>
  </section>
</div>
