<script lang="ts">
  import { untrack } from 'svelte'
  import type { JobRun } from '$types'
  import StateMark from '../components/StateMark.svelte'
  import When from '../components/When.svelte'
  import { listJobs, listRuns, streams } from '../lib/api'
  import { cronDescription } from '../lib/cron.svelte'
  import { misfireLabel, plural } from '../lib/format'
  import { polled } from '../lib/poll.svelte'
  import { canWrite } from '../lib/session.svelte'

  const RECENT_RUNS = 500 // newest runs read to find each job's last run

  const jobs = polled(listJobs, { stream: streams.jobs })

  // The API has no "last run of each job" call. The newest runs cover every job that ran
  // lately; "before now" leaves out runs the scheduler has queued for a time still ahead.
  const recent = polled(() => listRuns({ before: new Date().toISOString(), limit: RECENT_RUNS }), {
    stream: streams.runs,
  })

  // A job that has not run lately is missing from those, so its last run is looked up by
  // itself, once per visit to the page.
  let olderRuns = $state<Record<string, JobRun>>({})
  const lookedUp = new Set<string>()

  let filter = $state('')

  const all = $derived(jobs.data ?? [])
  const shown = $derived.by(() => {
    const needle = filter.trim().toLowerCase()
    const matching = needle ? all.filter((job) => job.name.toLowerCase().includes(needle)) : all
    // Enabled jobs first, then by name, so the list does not reorder between refreshes.
    return [...matching].sort((a, b) => Number(b.enabled) - Number(a.enabled) || a.name.localeCompare(b.name))
  })
  const lastRunByJob = $derived.by(() => {
    const map = new Map<string, JobRun>(Object.entries(olderRuns))
    // Runs arrive newest first, so the first one seen for a job is its last run.
    for (const run of [...(recent.data ?? [])].reverse()) map.set(run.jobId, run)
    return map
  })

  $effect(() => {
    if (!jobs.data || !recent.data) return
    const seen = new Set(recent.data.map((run) => run.jobId))
    for (const job of jobs.data) {
      if (seen.has(job.id) || lookedUp.has(job.id)) continue
      lookedUp.add(job.id)
      listRuns({ byJobId: job.id, before: new Date().toISOString(), limit: 1 })
        .then(([run]) => {
          if (run) untrack(() => (olderRuns[job.id] = run))
        })
        .catch(() => lookedUp.delete(job.id))
    }
  })
</script>

{#snippet plus()}
  <svg width="16" height="16" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2.4" stroke-linecap="round" aria-hidden="true"><path d="M12 5v14M5 12h14" /></svg>
{/snippet}

<section class="fg">
  <div class="pagehd">
    <div>
      <h1>Jobs</h1>
      {#if jobs.data}
        <div class="sub">{plural(all.length, 'job')}, {all.filter((job) => job.enabled).length} enabled</div>
      {/if}
    </div>
    {#if all.length > 0}
      <div class="tools">
        <input
          class="in"
          type="search"
          placeholder="Filter by name"
          aria-label="Filter jobs by name"
          style="width: 240px"
          bind:value={filter}
        />
        {#if canWrite()}<a class="btn solid" href="/jobs/new">{@render plus()}New job</a>{/if}
      </div>
    {/if}
  </div>
  {#if jobs.error}<p class="notice" role="alert">Could not load jobs: {jobs.error}</p>{/if}

  {#if all.length > 0}
    <div class="scroll">
      <div class="t-jobs" role="table" aria-label="Jobs">
        <div class="tr head" role="row">
          <span role="columnheader">Name</span>
          <span role="columnheader">Schedule</span>
          <span role="columnheader">Runner</span>
          <span role="columnheader">Concurrency</span>
          <span role="columnheader">Misfire</span>
          <span role="columnheader">Last run</span>
          <span role="columnheader">Status</span>
        </div>
        {#each shown as job (job.id)}
          {@const lastRun = lastRunByJob.get(job.id)}
          <a class="tr" class:dis={!job.enabled} role="row" href="/jobs/{job.id}">
            <b role="cell">{job.name}</b>
            <span class="jc" role="cell">
              {#if job.scheduleCron}
                <span class="m">{job.scheduleCron}</span>
                <span class="note">{cronDescription(job.scheduleCron) ?? ''}</span>
              {:else}
                <span class="m dim">-</span>
                <span class="note">manual only</span>
              {/if}
            </span>
            <span role="cell"><span class="tag">{job.runnerCfg.type}</span></span>
            <span class="m" role="cell">{job.maxConcurrency}</span>
            <span role="cell">{misfireLabel(job.misfirePolicy)}</span>
            <span class="st" role="cell">
              {#if lastRun}
                <StateMark state={lastRun.state} label={false} />
                <span class="m"><When at={lastRun.scheduledFor} /></span>
              {:else}
                <span class="m">-</span>
              {/if}
            </span>
            <span class="st" role="cell">
              <i class="nd {job.enabled ? 'ok' : 'off'}"></i>{job.enabled ? 'Enabled' : 'Disabled'}
            </span>
          </a>
        {:else}
          <div class="empty" style="padding: 40px 24px 48px"><p>No job name contains "{filter.trim()}".</p></div>
        {/each}
      </div>
    </div>
    <div class="tfoot"><span>Showing {shown.length} of {all.length}</span></div>
  {:else if jobs.loaded && !jobs.error}
    <div class="empty">
      <!-- An unlit module from the background board: a slot where a job would sit. -->
      <svg width="120" height="130" viewBox="-60 -108 120 136" fill="none" aria-hidden="true">
        <path fill="var(--mL)" d="M-48 -22L0 2V24L-48 0Z" /><path fill="var(--mR)" d="M48 -22L0 2V24L48 0Z" />
        <path fill="var(--mT)" stroke="var(--mTs)" stroke-width="1.5" stroke-linejoin="round" d="M0 -46L48 -22L0 2L-48 -22Z" />
        <path stroke="var(--tx3)" stroke-width="1.2" stroke-dasharray="3 3" d="M0 -38L32 -22L0 -6L-32 -22Z" />
        <path stroke="var(--tx3)" stroke-width="1.2" stroke-dasharray="3 4" d="M-32 -22V-102M0 -6V-86M32 -22V-102M-32 -102L0 -86L32 -102" />
      </svg>
      <h2>No jobs yet</h2>
      <p>A job is a command, request or query that Arbiter runs on a schedule and hands to a worker.</p>
      {#if canWrite()}
        <a class="btn solid" href="/jobs/new" style="margin-top: 14px">{@render plus()}Create your first job</a>
      {/if}
    </div>
  {:else if !jobs.loaded}
    <div class="empty"><p>Loading jobs</p></div>
  {/if}
</section>
