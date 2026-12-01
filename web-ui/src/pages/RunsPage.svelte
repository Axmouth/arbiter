<script lang="ts">
  import type { JobRunState } from '$types'
  import Dropdown from '../components/Dropdown.svelte'
  import StateMark from '../components/StateMark.svelte'
  import When from '../components/When.svelte'
  import { countRuns, listJobs, listRuns, streams } from '../lib/api'
  import { formatDuration, plural, runDurationMs, runStateOrder, runStates } from '../lib/format'
  import { jobName, refreshNames, workerName } from '../lib/names.svelte'
  import { polled } from '../lib/poll.svelte'
  import { queryParam, setQueryParams } from '../lib/router.svelte'

  const PAGE_SIZE = 50

  type Range = '1h' | '24h' | '7d' | 'all'
  const ranges: { value: Range; label: string; phrase: string; ms: number | null }[] = [
    { value: '1h', label: 'Last hour', phrase: 'in the last hour', ms: 3_600_000 },
    { value: '24h', label: 'Last 24 hours', phrase: 'in the last 24 hours', ms: 86_400_000 },
    { value: '7d', label: 'Last 7 days', phrase: 'in the last 7 days', ms: 604_800_000 },
    { value: 'all', label: 'All time', phrase: 'in total', ms: null },
  ]
  const DEFAULT_RANGE: Range = '1h'

  // Filters live in the address (?job=...&range=...&state=...), so a filtered view can be
  // linked to, and survives a reload and the back button.
  const jobFilter = $derived(queryParam('job') ?? '')
  const range = $derived(ranges.find((r) => r.value === queryParam('range')) ?? ranges[0])
  const stateFilter = $derived(runStateOrder.find((state) => state === queryParam('state')) ?? null)
  const filtered = $derived(jobFilter !== '' || stateFilter !== null || range.value !== DEFAULT_RANGE)

  let limit = $state(PAGE_SIZE)

  const jobs = polled(listJobs, { stream: streams.jobs })
  const jobOptions = $derived([
    { value: '', label: 'All jobs' },
    ...(jobs.data ?? []).map((job) => ({ value: job.id, label: job.name })),
  ])

  // The window of newest runs grows with "Load more" and is reloaded whole on each change,
  // so the state of every run shown stays current. The counts cover the job and time range
  // but not the state filter, so each state button shows how many runs it would give.
  const result = polled(
    async () => {
      refreshNames()
      // Read before the first await, so a change to any of them reloads the list.
      const byJobId = jobFilter || undefined
      const state = stateFilter ?? undefined
      const after = range.ms === null ? undefined : new Date(Date.now() - range.ms).toISOString()
      const pageLimit = limit
      const [counts, runs] = await Promise.all([
        countRuns({ after, byJobId }),
        listRuns({ after, byJobId, state, limit: pageLimit }),
      ])
      return { counts, runs, at: Date.now() }
    },
    { stream: streams.runs },
  )

  const counts = $derived(result.data?.counts)
  const runs = $derived(result.data?.runs ?? [])
  const at = $derived(result.data?.at ?? Date.now())
  const totalAll = $derived(
    counts ? counts.queued + counts.armed + counts.running + counts.succeeded + counts.failed + counts.cancelled : 0,
  )
  const totalShown = $derived(counts ? (stateFilter ? counts[stateFilter] : totalAll) : 0)

  function setFilter(changes: Record<string, string | null>) {
    limit = PAGE_SIZE
    setQueryParams(changes)
  }

  const setJob = (value: string) => setFilter({ job: value || null })
  const setRange = (value: Range) => setFilter({ range: value === DEFAULT_RANGE ? null : value })
  const setState = (value: JobRunState | null) => setFilter({ state: value })
  const clearFilters = () => setFilter({ job: null, range: null, state: null })
</script>

<section class="fg">
  <div class="pagehd">
    <div>
      <h1>Runs</h1>
      {#if counts}<div class="sub">{plural(totalAll, 'run')} {range.phrase}</div>{/if}
    </div>
    <div class="tools">
      <Dropdown options={jobOptions} value={jobFilter} label="Filter by job" width="220px" onchange={setJob} />
      <Dropdown options={ranges} value={range.value} label="Time range" width="170px" onchange={setRange} />
    </div>
  </div>

  <div class="filters" role="group" aria-label="Filter by state">
    <button class="fbtn" class:sel={stateFilter === null} type="button" aria-pressed={stateFilter === null} onclick={() => setState(null)}>
      All <span class="m">{counts ? totalAll.toLocaleString() : '-'}</span>
    </button>
    {#each runStateOrder as state (state)}
      <button class="fbtn" class:sel={stateFilter === state} type="button" aria-pressed={stateFilter === state} onclick={() => setState(state)}>
        <i class="nd {runStates[state].mark}"></i>{runStates[state].label}
        <span class="m">{counts ? counts[state].toLocaleString() : '-'}</span>
      </button>
    {/each}
  </div>

  {#if result.error}<p class="notice" role="alert" style="border-top: 0">Could not load runs: {result.error}</p>{/if}

  {#if runs.length > 0}
    <div class="scroll">
      <div class="t-runs" role="table" aria-label="Runs">
        <div class="tr head" role="row">
          <span role="columnheader">Job</span>
          <span role="columnheader">State</span>
          <span role="columnheader">Scheduled</span>
          <span role="columnheader">Started</span>
          <span role="columnheader">Duration</span>
          <span role="columnheader">Worker</span>
          <span role="columnheader">Exit</span>
        </div>
        {#each runs as run (run.id)}
          {@const duration = runDurationMs(run, at)}
          <a class="tr" role="row" href="/runs/{run.id}">
            <b role="cell">{jobName(run)}</b>
            <span role="cell"><StateMark state={run.state} /></span>
            <span class="m" role="cell"><When at={run.scheduledFor} /></span>
            <span class="m" role="cell"><When at={run.startedAt} /></span>
            <span class="m" role="cell">{duration === null ? '-' : formatDuration(duration)}</span>
            <span class="clip" role="cell" title={workerName(run.workerId)}>{workerName(run.workerId)}</span>
            <span class="m" role="cell">{run.exitCode ?? '-'}</span>
          </a>
        {/each}
      </div>
    </div>
    <div class="tfoot">
      <span>Showing {runs.length.toLocaleString()} of {totalShown.toLocaleString()}</span>
      {#if runs.length < totalShown}
        <button class="btn" type="button" onclick={() => (limit += PAGE_SIZE)}>Load more</button>
      {/if}
    </div>
  {:else if !result.loaded}
    <div class="empty"><p>Loading runs</p></div>
  {:else if !result.error}
    <div class="empty">
      {#if filtered}
        <h2>No runs match these filters</h2>
        <p>
          {stateFilter ? `No ${runStates[stateFilter].label.toLowerCase()} runs` : 'No runs'}
          {jobFilter ? 'for this job' : ''}
          {range.phrase}.
        </p>
        <button class="btn" type="button" style="margin-top: 14px" onclick={clearFilters}>Clear filters</button>
      {:else}
        <h2>No runs in the last hour</h2>
        <p>Runs appear here when a job is due or is started by hand. Pick a longer time range to see older runs.</p>
      {/if}
    </div>
  {/if}
</section>
