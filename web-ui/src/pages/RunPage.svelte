<script lang="ts">
  import { onMount } from 'svelte'
  import type { JobRun, LogChunk } from '$types'
  import ConfigRows from '../components/ConfigRows.svelte'
  import LogViewer from '../components/LogViewer.svelte'
  import StateMark from '../components/StateMark.svelte'
  import When from '../components/When.svelte'
  import { ApiError, cancelRun, errorMessage, getRun, runJobNow, streams } from '../lib/api'
  import { formatDuration, isActive, runDurationMs } from '../lib/format'
  import { jobName as lookUpJobName, refreshNames, workerName } from '../lib/names.svelte'
  import { navigate } from '../lib/router.svelte'
  import { canWrite } from '../lib/session.svelte'
  import { runnerRows } from '../lib/runner'
  import { RunLog } from '../lib/runlog.svelte'

  // The parent recreates this component when the id changes, so id is fixed for its lifetime.
  let { id }: { id: string } = $props()

  const RETRY_MS = 5000 // wait before trying again after a failed load or a dropped stream

  let run = $state<JobRun | null>(null)
  let missing = $state(false)
  let loadError = $state<string | null>(null)
  let actionError = $state<string | null>(null)
  let busy = $state(false)
  let now = $state(Date.now())

  // svelte-ignore state_referenced_locally
  const log = new RunLog(id)

  let stopped = false
  let timer: ReturnType<typeof setTimeout> | undefined
  let source: EventSource | undefined

  // Loads the run and its output, then follows it live if it has not finished.
  async function load() {
    clearTimeout(timer)
    source?.close()
    try {
      const next = await getRun(id)
      if (stopped) return
      run = next
      loadError = null
      await log.load()
      if (!stopped && isActive(next.state)) follow()
    } catch (error) {
      if (stopped) return
      if (error instanceof ApiError && error.status === 404) {
        missing = true
        return
      }
      loadError = errorMessage(error)
      timer = setTimeout(load, RETRY_MS)
    }
  }

  // The stream sends the run whenever it changes and each new piece of output once. The
  // server ends it when the run finishes. EventSource treats any end as an error and would
  // reconnect by itself, so it is closed here, and reopened only if the run is still going.
  function follow() {
    source = new EventSource(streams.run(id, log.lastSeq), { withCredentials: true })

    source.addEventListener('state', (event) => {
      const next = JSON.parse((event as MessageEvent).data) as JobRun
      // A retry starts a new attempt, whose output starts again from nothing.
      if (run && next.attempt !== run.attempt) log.reset()
      run = next
    })

    source.addEventListener('log', (event) => {
      log.append(JSON.parse((event as MessageEvent).data) as LogChunk[])
    })

    source.onerror = () => {
      source?.close()
      if (!stopped && run && isActive(run.state)) timer = setTimeout(load, RETRY_MS)
    }
  }

  onMount(() => {
    refreshNames()
    load()
    return () => {
      stopped = true
      clearTimeout(timer)
      source?.close()
    }
  })

  const active = $derived(run !== null && isActive(run.state))

  // Ticks once a second while the run is active, so the running duration counts up.
  $effect(() => {
    if (!active) return
    const interval = setInterval(() => (now = Date.now()), 1000)
    return () => clearInterval(interval)
  })

  const durationMs = $derived(run ? runDurationMs(run, now) : null)
  const jobName = $derived(run ? lookUpJobName(run) : '')

  const emptyText = $derived.by(() => {
    if (run?.state === 'queued') return 'Waiting for a worker to pick this run up'
    if (run?.state === 'armed') return 'A worker has this run ready and starts it at its time'
    if (run?.state === 'running') return 'No output yet'
    return 'This run wrote no output'
  })

  // A structured result is shown as given, except that JSON is indented for reading.
  function readable(text: string, mediaType: string | null): string {
    if (!mediaType?.includes('json')) return text
    try {
      return JSON.stringify(JSON.parse(text), null, 2)
    } catch {
      return text
    }
  }

  const outcomes = { success: 'Success', failed: 'Failed', retryable: 'Failed, can be retried' }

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

  const runAgain = () =>
    act(async () => {
      if (!run) return
      const created = await runJobNow(run.jobId)
      navigate(`/runs/${created.id}`)
    })

  const cancel = () =>
    act(async () => {
      await cancelRun(id)
      await load()
    })
</script>

{#snippet backLink()}
  <a class="crumb" href="/runs">
    <svg width="14" height="14" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="M15 6l-6 6 6 6" /></svg>
    Runs
  </a>
{/snippet}

{#if missing}
  <section class="fg">
    <div class="pagehd"><div>{@render backLink()}<h1>Run not found</h1></div></div>
    <div class="empty">
      <p>No run has the id <span class="m">{id}</span>. It may have been removed.</p>
      <a class="btn" href="/runs">Back to runs</a>
    </div>
  </section>
{:else if !run}
  <section class="fg">
    <div class="pagehd"><div>{@render backLink()}<h1>Run</h1></div></div>
    <div class="empty"><p>{loadError ?? 'Loading run'}</p></div>
  </section>
{:else}
  <section class="fg">
    <div class="pagehd">
      <div>
        {@render backLink()}
        <div class="titleline">
          <h1>{jobName}</h1>
          <span style="font-size: 14px"><StateMark state={run.state} /></span>
          <span class="m dim" title={run.id}>run {run.id.slice(0, 8)}</span>
        </div>
      </div>
      <div class="tools">
        <a class="btn" href="/jobs/{run.jobId}">View job</a>
        {#if !canWrite()}
          <!-- Viewers can neither cancel nor start runs. -->
        {:else if run.state === 'queued' || run.state === 'armed'}
          <button class="btn danger" type="button" onclick={cancel} disabled={busy}>Cancel run</button>
        {:else if run.state !== 'running'}
          <button class="btn solid" type="button" onclick={runAgain} disabled={busy}>
            <svg width="14" height="14" viewBox="0 0 24 24" fill="currentColor" aria-hidden="true"><path d="M7 4.5v15l13-7.5z" /></svg>
            Run again
          </button>
        {/if}
      </div>
    </div>
    <dl class="facts">
      <div><dt>Scheduled</dt><dd class="m"><When at={run.scheduledFor} /></dd></div>
      <div><dt>Started</dt><dd class="m"><When at={run.startedAt} /></dd></div>
      <div><dt>Finished</dt><dd class="m"><When at={run.finishedAt} /></dd></div>
      <div><dt>Duration</dt><dd class="m">{durationMs === null ? '-' : formatDuration(durationMs)}</dd></div>
      <div><dt>Worker</dt><dd class="clip" title={workerName(run.workerId)}>{workerName(run.workerId)}</dd></div>
      <div><dt>Exit code</dt><dd class="m">{run.exitCode ?? '-'}</dd></div>
      {#if run.attempt > 1}
        <div><dt>Attempt</dt><dd class="m">{run.attempt}</dd></div>
      {/if}
      {#if run.resultStatus}
        <div><dt>Outcome</dt><dd>{outcomes[run.resultStatus]}</dd></div>
      {/if}
    </dl>
    {#if actionError}<p class="notice" role="alert">{actionError}</p>{/if}
    {#if loadError}<p class="notice" role="alert">Could not refresh: {loadError}. Retrying.</p>{/if}
  </section>

  {#if run.error}
    <section class="fg panel">
      <div class="gh"><h2>Error</h2></div>
      <div class="pbody"><pre class="code err">{readable(run.error, run.errorMediaType)}</pre></div>
    </section>
  {/if}

  <section class="fg panel">
    <div class="gh"><h2>Output</h2></div>
    <LogViewer
      {log}
      live={run.state === 'running'}
      label="Output"
      filename="{jobName}-{run.id.slice(0, 8)}.log"
      {emptyText}
    />
  </section>

  {#if run.result}
    <section class="fg panel">
      <div class="gh">
        <h2>Result</h2>
        {#if run.resultMediaType}<span class="tag">{run.resultMediaType}</span>{/if}
      </div>
      <div class="pbody"><pre class="code">{readable(run.result, run.resultMediaType)}</pre></div>
    </section>
  {/if}

  <section class="fg panel">
    <div class="gh"><h2>Configuration at run time</h2></div>
    <div class="pbody">
      <dl class="dl">
        {#if run.snapshot}
          <ConfigRows rows={runnerRows(run.snapshot.meta)} />
        {:else}
          <dt>Runner</dt>
          <dd class="dim">Recorded when a worker picks the run up</dd>
        {/if}
      </dl>
    </div>
  </section>
{/if}
