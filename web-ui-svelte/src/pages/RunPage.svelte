<script lang="ts">
  import { onMount } from 'svelte'
  import type { JobRun } from '$types'
  import ConfigRows from '../components/ConfigRows.svelte'
  import LogViewer from '../components/LogViewer.svelte'
  import StateMark from '../components/StateMark.svelte'
  import When from '../components/When.svelte'
  import { ApiError, cancelRun, errorMessage, getRun, runJobNow } from '../lib/api'
  import { formatCount, formatDuration, isActive, runDurationMs } from '../lib/format'
  import { jobName as lookUpJobName, refreshNames, workerName } from '../lib/names.svelte'
  import { navigate } from '../lib/router.svelte'
  import { runnerRows } from '../lib/runner'

  // The parent recreates this component when the id changes, so id is fixed for its lifetime.
  let { id }: { id: string } = $props()

  const POLL_MS = 1000 // refresh interval while the run is queued or running
  const RETRY_MS = 5000 // wait before retrying after a failed refresh

  type Stream = 'out' | 'err'

  // The run without its output. Output is kept apart because it arrives in pieces: each
  // refresh asks only for the text after what is already here.
  let run = $state<JobRun | null>(null)
  let outText = $state('')
  let errText = $state('')
  // How much of each stream has been received, in characters as the server counts them
  // (Unicode code points). A JavaScript string length counts UTF-16 units and would drift.
  let outChars = 0
  let errChars = 0
  let missing = $state(false)
  let loadError = $state<string | null>(null)
  let actionError = $state<string | null>(null)
  let busy = $state(false)
  let now = $state(Date.now())
  // Null until the reader picks a tab; until then the tab follows the run's outcome.
  let chosenStream = $state<Stream | null>(null)

  let stopped = false
  let timer: ReturnType<typeof setTimeout> | undefined

  async function load() {
    clearTimeout(timer)
    try {
      const next = await getRun(id, { outputFrom: outChars, errorOutputFrom: errChars })
      if (stopped) return
      if (next.output) {
        outText += next.output
        outChars += codePoints(next.output)
      }
      if (next.errorOutput) {
        errText += next.errorOutput
        errChars += codePoints(next.errorOutput)
      }
      run = { ...next, output: null, errorOutput: null }
      loadError = null
      if (isActive(next.state)) timer = setTimeout(load, POLL_MS)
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

  function codePoints(text: string): number {
    let count = 0
    for (const _ of text) count++
    return count
  }

  onMount(() => {
    refreshNames()
    load()
    return () => {
      stopped = true
      clearTimeout(timer)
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

  // A failed run opens on its error output, since that is the first thing to read.
  const stream = $derived<Stream>(
    chosenStream ?? (run?.state === 'failed' && errText !== '' ? 'err' : 'out'),
  )

  const emptyText = $derived.by(() => {
    if (run?.state === 'queued') return 'Waiting for a worker to pick this run up'
    if (run?.state === 'running') return 'No output yet'
    return stream === 'err' ? 'This run wrote no error output' : 'This run wrote no output'
  })

  function lineCount(text: string): number {
    return text === '' ? 0 : text.replace(/\r?\n$/, '').split(/\r?\n/).length
  }

  function lineLabel(text: string): string {
    const n = lineCount(text)
    return `${formatCount(n)} ${n === 1 ? 'line' : 'lines'}`
  }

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

  function onTabKey(event: KeyboardEvent) {
    if (event.key !== 'ArrowLeft' && event.key !== 'ArrowRight') return
    chosenStream = stream === 'err' ? 'out' : 'err'
    const tabs = (event.currentTarget as HTMLElement).querySelectorAll<HTMLElement>('[role="tab"]')
    tabs[chosenStream === 'err' ? 0 : 1]?.focus()
  }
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
        {#if run.state === 'queued'}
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
    </dl>
    {#if actionError}<p class="notice" role="alert">{actionError}</p>{/if}
    {#if loadError}<p class="notice" role="alert">Could not refresh: {loadError}. Retrying.</p>{/if}
  </section>

  <section class="fg panel">
    <!-- svelte-ignore a11y_interactive_supports_focus -->
    <div class="tabs" role="tablist" aria-label="Run output" onkeydown={onTabKey}>
      <button
        class="tab"
        class:sel={stream === 'err'}
        type="button"
        role="tab"
        aria-selected={stream === 'err'}
        tabindex={stream === 'err' ? 0 : -1}
        onclick={() => (chosenStream = 'err')}
      >
        {#if errText !== ''}<i class="nd bad"></i>{/if}
        Error output <span class="m dim">{lineLabel(errText)}</span>
      </button>
      <button
        class="tab"
        class:sel={stream === 'out'}
        type="button"
        role="tab"
        aria-selected={stream === 'out'}
        tabindex={stream === 'out' ? 0 : -1}
        onclick={() => (chosenStream = 'out')}
      >
        Output <span class="m dim">{lineLabel(outText)}</span>
      </button>
    </div>
    <!-- Keyed so each stream starts with its own scroll position and collapsed state. -->
    {#key stream}
      <LogViewer
        text={stream === 'err' ? errText : outText}
        live={run.state === 'running'}
        label={stream === 'err' ? 'Error output' : 'Output'}
        filename="{jobName}-{run.id.slice(0, 8)}-{stream === 'err' ? 'error' : 'output'}.log"
        {emptyText}
      />
    {/key}
  </section>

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
