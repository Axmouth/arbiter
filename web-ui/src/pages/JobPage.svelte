<script lang="ts">
  import ConfigRows from '../components/ConfigRows.svelte'
  import ConfirmDialog from '../components/ConfirmDialog.svelte'
  import StateMark from '../components/StateMark.svelte'
  import When from '../components/When.svelte'
  import {
    ApiError,
    cronPreview,
    deleteJob,
    errorMessage,
    getJob,
    getJobEnv,
    listRuns,
    runJobNow,
    setJobEnabled,
    streams,
  } from '../lib/api'
  import { tidy } from '../lib/cron.svelte'
  import { formatDuration, formatSpan, misfireLabel, plural, retryLabel, runDurationMs } from '../lib/format'
  import { refreshNames, workerName } from '../lib/names.svelte'
  import { polled } from '../lib/poll.svelte'
  import { navigate } from '../lib/router.svelte'
  import { canWrite } from '../lib/session.svelte'
  import { runnerRows } from '../lib/runner'

  // The parent recreates this component when the id changes, so id is fixed for its lifetime.
  let { id }: { id: string } = $props()

  const RECENT_RUNS = 8

  // Null means the server has no such job, or none this account may see.
  const job = polled(
    async () => {
      try {
        return await getJob(id)
      } catch (error) {
        if (error instanceof ApiError && error.status === 404) return null
        throw error
      }
    },
    { stream: streams.jobs },
  )

  // Environment variables are stored beside the job. A value is either plain text or a
  // reference to a stored secret ("secret:<name>"), which shows the reference, not the secret.
  const env = polled(() => getJobEnv(id).catch(() => ({}) as Record<string, string>), { stream: streams.jobs })
  const envEntries = $derived(Object.entries(env.data ?? {}).sort(([a], [b]) => a.localeCompare(b)))

  const runs = polled(
    () => {
      refreshNames()
      return listRuns({ byJobId: id, limit: RECENT_RUNS })
    },
    { stream: streams.runs },
  )

  const cron = $derived(job.data?.scheduleCron ?? null)

  // Reloads when the schedule changes, and on an interval so "next run" stays ahead of now.
  const preview = polled(async () => (cron ? cronPreview(cron, 5) : null), { everyMs: 15_000 })

  // Ticks so "in 48s" counts down between refreshes.
  let now = $state(Date.now())
  $effect(() => {
    const interval = setInterval(() => (now = Date.now()), 1000)
    return () => clearInterval(interval)
  })

  const nextRun = $derived(preview.data?.next.find((at) => Date.parse(at) > now) ?? null)

  // A schedule that fires every few seconds uses up the times it was given before the next
  // timed reload. When none of them is still ahead, new ones are fetched at once.
  $effect(() => {
    if (preview.data && preview.data.next.length > 0 && nextRun === null) void preview.refresh()
  })

  let busy = $state(false)
  let actionError = $state<string | null>(null)
  let confirmingDelete = $state(false)

  async function act(action: () => Promise<void>) {
    busy = true
    actionError = null
    try {
      await action()
    } catch (error) {
      actionError = errorMessage(error)
    } finally {
      busy = false
    }
  }

  const runNow = () =>
    act(async () => {
      const run = await runJobNow(id)
      navigate(`/runs/${run.id}`)
    })

  const toggleEnabled = () =>
    act(async () => {
      if (!job.data) return
      await setJobEnabled(id, !job.data.enabled)
      await job.refresh()
    })

  const remove = () =>
    act(async () => {
      await deleteJob(id)
      confirmingDelete = false
      navigate('/jobs')
    })
</script>

{#snippet backLink()}
  <a class="crumb" href="/jobs">
    <svg width="14" height="14" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="M15 6l-6 6 6 6" /></svg>
    Jobs
  </a>
{/snippet}

{#if job.data === null}
  <section class="fg">
    <div class="pagehd"><div>{@render backLink()}<h1>Job not found</h1></div></div>
    <div class="empty">
      <p>No job has the id <span class="m">{id}</span>. It may have been deleted.</p>
      <a class="btn" href="/jobs">Back to jobs</a>
    </div>
  </section>
{:else if !job.data}
  <section class="fg">
    <div class="pagehd"><div>{@render backLink()}<h1>Job</h1></div></div>
    <div class="empty"><p>{job.error ?? 'Loading job'}</p></div>
  </section>
{:else}
  {@const spec = job.data}
  <section class="fg">
    <div class="pagehd">
      <div>
        {@render backLink()}
        <div class="titleline">
          <h1>{spec.name}</h1>
          <span class="st" style="font-size: 14px">
            <i class="nd {spec.enabled ? 'ok' : 'off'}"></i>{spec.enabled ? 'Enabled' : 'Disabled'}
          </span>
        </div>
      </div>
      <!-- A viewer gets no controls: the server refuses every one of these to that role. -->
      {#if canWrite()}
      <div class="tools">
        <button class="btn solid" type="button" onclick={runNow} disabled={busy || !spec.enabled}>
          <svg width="14" height="14" viewBox="0 0 24 24" fill="currentColor" aria-hidden="true"><path d="M7 4.5v15l13-7.5z" /></svg>
          Run now
        </button>
        <a class="btn" href="/jobs/{id}/edit">Edit</a>
        <button class="btn" type="button" onclick={toggleEnabled} disabled={busy}>
          {spec.enabled ? 'Disable' : 'Enable'}
        </button>
        <button class="btn danger" type="button" onclick={() => (confirmingDelete = true)} disabled={busy}>
          Delete
        </button>
      </div>
      {/if}
    </div>
    {#if !spec.enabled}
      <!-- Workers only pick up runs of enabled jobs, so a run started now would wait forever. -->
      <p class="hint" style="margin: 0; padding: 0 20px 16px">
        This job is disabled. Enable it to let its schedule run, or to start a run by hand.
      </p>
    {/if}
    {#if actionError}<p class="notice" role="alert" style="border-top: 0">{actionError}</p>{/if}
    {#if job.error}<p class="notice" role="alert" style="border-top: 0">Could not refresh: {job.error}</p>{/if}
  </section>

  <div class="cols">
    <section class="fg" style="flex: 1 1 380px; min-width: 0; align-self: flex-start">
      <div class="gh"><h2>Configuration</h2></div>
      <div class="pbody">
        <dl class="dl">
          <dt>Schedule</dt>
          <dd>
            {#if spec.scheduleCron}
              <div class="m">{spec.scheduleCron}</div>
              {#if preview.data}
                <div class="dim" style="font-size: 14px">{tidy(preview.data.description)} (UTC)</div>
              {/if}
            {:else}
              <span class="dim">None. This job only runs when started by hand.</span>
            {/if}
          </dd>
          {#if spec.scheduleCron}
            <dt>Next run</dt>
            <dd>
              {#if !spec.enabled}
                <span class="dim">Not scheduled while the job is disabled</span>
              {:else if nextRun}
                <span class="m"><When at={nextRun} /></span>
                <span class="dim">in {formatSpan(Date.parse(nextRun) - now)}</span>
              {:else}
                <span class="dim">-</span>
              {/if}
            </dd>
          {/if}
          <ConfigRows rows={runnerRows(spec.runnerCfg)} />
          {#if envEntries.length > 0}
            <dt>Environment</dt>
            <dd><pre class="code">{envEntries.map(([key, value]) => `${key}=${value}`).join('\n')}</pre></dd>
          {/if}
          <dt>Concurrency</dt>
          <dd class="m">{spec.maxConcurrency}</dd>
          {#if spec.prearmSecs > 0}
            <dt>Prepared ahead</dt>
            <dd>{plural(spec.prearmSecs, 'second')} before each run</dd>
          {/if}
          <dt>Misfire policy</dt>
          <dd>{misfireLabel(spec.misfirePolicy)}</dd>
          <dt>If a run fails</dt>
          <dd>{retryLabel(spec)}</dd>
        </dl>
      </div>
    </section>

    <section class="fg" style="flex: 999 1 560px; min-width: 0; align-self: flex-start">
      <div class="gh">
        <h2>Recent runs</h2>
        <a class="more" href="/runs?job={id}&range=all">All runs for this job</a>
      </div>
      {#if runs.data && runs.data.length > 0}
        <div class="scroll">
          <div class="t-jobruns" role="table" aria-label="Recent runs of this job">
            <div class="tr head" role="row">
              <span role="columnheader">State</span>
              <span role="columnheader">Scheduled</span>
              <span role="columnheader">Started</span>
              <span role="columnheader">Duration</span>
              <span role="columnheader">Worker</span>
              <span role="columnheader">Exit</span>
            </div>
            {#each runs.data as run (run.id)}
              {@const duration = runDurationMs(run, now)}
              <a class="tr" role="row" href="/runs/{run.id}">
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
      {:else}
        <div class="empty" style="padding: 40px 24px 48px">
          <p>{runs.error ?? (runs.loaded ? 'This job has not run yet.' : 'Loading runs')}</p>
        </div>
      {/if}
    </section>
  </div>

  <ConfirmDialog
    bind:open={confirmingDelete}
    title="Delete {spec.name}?"
    message="The job stops being scheduled and is removed from the list. This cannot be undone."
    confirmLabel="Delete job"
    {busy}
    onconfirm={remove}
  />
{/if}
