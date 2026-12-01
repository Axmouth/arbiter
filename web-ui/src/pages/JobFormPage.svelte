<script lang="ts">
  import { onMount, untrack } from 'svelte'
  import type { BackoffStrategy, CronPreview, JobSpec, MisfirePolicy, RunnerConfig } from '$types'
  import Dropdown from '../components/Dropdown.svelte'
  import { createJob, cronPreview, errorMessage, getJob, getJobEnv, listDbConfigs, updateJob } from '../lib/api'
  import { tidy } from '../lib/cron.svelte'
  import {
    backoffStrategies,
    formatDay,
    formatClock,
    misfireKind,
    misfireKinds,
    misfireLateSeconds,
    type MisfireKind,
  } from '../lib/format'
  import { polled } from '../lib/poll.svelte'
  import { navigate } from '../lib/router.svelte'
  import { runnerTypes, type RunnerType } from '../lib/runner'
  import { canWrite, session } from '../lib/session.svelte'

  // Creates a job, or edits the one with the given id. The parent recreates this component
  // when the id changes.
  let { id = null }: { id?: string | null } = $props()

  const PREVIEW_DELAY_MS = 300 // pause in typing before the schedule preview is requested
  const PREVIEW_COUNT = 5
  const DEFAULT_LATE_SECONDS = 600
  // The server's limit (MAX_PREARM_SECS): runs exist about a minute before they are due.
  const MAX_PREPARE_AHEAD_SECS = 30

  let loading = $state(untrack(() => id !== null))
  let loadError = $state<string | null>(null)
  let saving = $state(false)
  let saveError = $state<string | null>(null)

  let name = $state('')
  let cron = $state('')
  let runner = $state<RunnerType>('shell')
  let maxConcurrency = $state(1)
  let prearmSecs = $state(0)
  let misfire = $state<MisfireKind>('runImmediately')
  let lateSeconds = $state(DEFAULT_LATE_SECONDS)

  // Retry settings start at the server's defaults: one attempt, which means no retries.
  let maxAttempts = $state(1)
  let backoff = $state<BackoffStrategy>('exponential')
  let backoffBaseSecs = $state(30)
  let backoffCapSecs = $state(3600)

  // Environment variables, edited as one KEY=value per line.
  let envText = $state('')

  // Every runner type keeps its own fields, so switching type and back loses nothing.
  // Optional values are held as text here and converted when the request is built.
  let shell = $state({ command: '', workingDir: '', timeoutSec: '' })
  let http = $state({ method: 'GET', url: '', headers: '', body: '', timeoutSec: '' })
  let pgSql = $state({ configId: '', query: '', timeoutSec: '' })
  let mySql = $state({ configId: '', query: '', timeoutSec: '' })
  let python = $state({ module: '', className: '', timeoutSec: '' })
  let node = $state({ module: '', functionName: '', timeoutSec: '' })

  const httpMethods = ['GET', 'POST', 'PUT', 'PATCH', 'DELETE'].map((method) => ({ value: method, label: method }))
  const misfireOptions = misfireKinds.map(({ value, label }) => ({ value, label }))
  const misfireHelp = $derived(misfireKinds.find((kind) => kind.value === misfire)?.help ?? '')
  const backoffOptions = backoffStrategies.map(({ value, label }) => ({ value, label }))
  const backoffHelp = $derived(backoffStrategies.find((s) => s.value === backoff)?.help ?? '')

  // Stored database connections, which a database job names by id.
  const dbConfigs = polled(listDbConfigs, { everyMs: 0 })
  const connectionOptions = $derived(
    (dbConfigs.data ?? [])
      .filter((config) => config.engine === runner)
      .map((config) => ({ value: config.id, label: `${config.name} (${config.host}/${config.database})` })),
  )

  const text = (value: string | null | undefined) => value ?? ''
  const numberText = (value: number | null) => (value === null ? '' : String(value))

  function fill(job: JobSpec) {
    name = job.name
    cron = text(job.scheduleCron)
    maxConcurrency = job.maxConcurrency
    prearmSecs = job.prearmSecs
    misfire = misfireKind(job.misfirePolicy)
    lateSeconds = misfireLateSeconds(job.misfirePolicy) ?? DEFAULT_LATE_SECONDS
    maxAttempts = job.maxAttempts
    backoff = job.backoffStrategy
    backoffBaseSecs = job.backoffBaseSecs
    backoffCapSecs = job.backoffCapSecs

    const cfg = job.runnerCfg
    runner = cfg.type
    switch (cfg.type) {
      case 'shell':
        shell = { command: cfg.command, workingDir: text(cfg.workingDir), timeoutSec: numberText(cfg.timeoutSec) }
        break
      case 'http':
        http = {
          method: cfg.method,
          url: cfg.url,
          headers: Object.entries(cfg.headers ?? {})
            .map(([key, value]) => `${key}: ${value}`)
            .join('\n'),
          body: text(cfg.body),
          timeoutSec: numberText(cfg.timeoutSec),
        }
        break
      case 'pgSql':
        pgSql = { configId: cfg.configId, query: cfg.query, timeoutSec: numberText(cfg.timeoutSec) }
        break
      case 'mySql':
        mySql = { configId: cfg.configId, query: cfg.query, timeoutSec: numberText(cfg.timeoutSec) }
        break
      case 'python':
        python = { module: cfg.module, className: cfg.className, timeoutSec: numberText(cfg.timeoutSec) }
        break
      case 'node':
        node = { module: cfg.module, functionName: cfg.functionName, timeoutSec: numberText(cfg.timeoutSec) }
        break
    }
  }

  onMount(() => {
    if (id === null) return
    Promise.all([getJob(id), getJobEnv(id)])
      .then(([job, env]) => {
        fill(job)
        envText = Object.entries(env)
          .sort(([a], [b]) => a.localeCompare(b))
          .map(([key, value]) => `${key}=${value}`)
          .join('\n')
      })
      .catch((error) => (loadError = errorMessage(error)))
      .finally(() => (loading = false))
  })

  const optional = (value: string) => (value.trim() === '' ? null : value.trim())
  const seconds = (value: string) => (value.trim() === '' ? null : Math.max(1, Math.floor(Number(value))))

  // "Name: value" lines to a header map. Lines without a colon are ignored.
  function parseHeaders(lines: string): Record<string, string> | null {
    const headers: Record<string, string> = {}
    for (const line of lines.split('\n')) {
      const colon = line.indexOf(':')
      if (colon > 0) headers[line.slice(0, colon).trim()] = line.slice(colon + 1).trim()
    }
    return Object.keys(headers).length > 0 ? headers : null
  }

  function runnerConfig(): RunnerConfig {
    switch (runner) {
      case 'shell':
        return {
          type: 'shell',
          command: shell.command,
          workingDir: optional(shell.workingDir),
          timeoutSec: seconds(shell.timeoutSec),
        }
      case 'http':
        return {
          type: 'http',
          method: http.method,
          url: http.url.trim(),
          headers: parseHeaders(http.headers),
          body: http.body === '' ? null : http.body,
          timeoutSec: seconds(http.timeoutSec),
        }
      case 'pgSql':
        return { type: 'pgSql', configId: pgSql.configId.trim(), query: pgSql.query, timeoutSec: seconds(pgSql.timeoutSec) }
      case 'mySql':
        return { type: 'mySql', configId: mySql.configId.trim(), query: mySql.query, timeoutSec: seconds(mySql.timeoutSec) }
      case 'python':
        return {
          type: 'python',
          module: python.module.trim(),
          className: python.className.trim(),
          timeoutSec: seconds(python.timeoutSec),
        }
      case 'node':
        return {
          type: 'node',
          module: node.module.trim(),
          functionName: node.functionName.trim(),
          timeoutSec: seconds(node.timeoutSec),
        }
    }
  }

  // "KEY=value" lines to a map. Blank lines and lines without "=" are ignored; a value may
  // itself contain "=".
  function parseEnv(lines: string): Record<string, string> {
    const env: Record<string, string> = {}
    for (const line of lines.split('\n')) {
      const equals = line.indexOf('=')
      const key = line.slice(0, equals).trim()
      if (equals > 0 && key !== '') env[key] = line.slice(equals + 1)
    }
    return env
  }

  // Every runner type except http starts a process or opens a connection that can use these.
  const usesEnv = $derived(runner === 'shell' || runner === 'python' || runner === 'node')

  function misfirePolicy(): MisfirePolicy {
    return misfire === 'runIfLateWithin' ? { runIfLateWithin: [Math.max(1, Math.floor(lateSeconds)), 0] } : misfire
  }

  // Schedule preview: asked from the server after a pause in typing, so the description and
  // times come from the scheduler's own parser, and so does any error.
  let preview = $state<CronPreview | null>(null)
  let cronError = $state<string | null>(null)

  $effect(() => {
    const expr = cron.trim()
    preview = null
    cronError = null
    if (expr === '') return

    let stale = false
    const timer = setTimeout(() => {
      cronPreview(expr, PREVIEW_COUNT)
        .then((result) => {
          if (!stale) preview = result
        })
        .catch((error) => {
          if (!stale) cronError = errorMessage(error)
        })
    }, PREVIEW_DELAY_MS)

    return () => {
      stale = true
      clearTimeout(timer)
    }
  })

  async function submit(event: SubmitEvent) {
    event.preventDefault()
    saving = true
    saveError = null
    try {
      const fields = {
        name: name.trim(),
        scheduleCron: optional(cron),
        runnerConfig: runnerConfig(),
        maxConcurrency: Math.max(1, Math.floor(maxConcurrency)),
        prearmSecs: Math.min(MAX_PREPARE_AHEAD_SECS, Math.max(0, Math.floor(prearmSecs))),
        misfirePolicy: misfirePolicy(),
        retry: {
          maxAttempts: Math.max(1, Math.floor(maxAttempts)),
          backoffStrategy: backoff,
          backoffBaseSecs: Math.max(1, Math.floor(backoffBaseSecs)),
          backoffCapSecs: Math.max(1, Math.floor(backoffCapSecs)),
        },
        // Sent as a whole: on an edit it replaces the job's variables, so removing a line
        // here removes that variable.
        env: usesEnv ? parseEnv(envText) : {},
      }
      const saved = id === null ? await createJob(fields) : await updateJob(id, fields)
      navigate(`/jobs/${saved.id}`)
    } catch (error) {
      saveError = errorMessage(error)
    } finally {
      saving = false
    }
  }

  const backHref = $derived(id === null ? '/jobs' : `/jobs/${id}`)
</script>

{#snippet timeoutField(target: { timeoutSec: string }, fieldId: string)}
  <div class="fld">
    <label for={fieldId}>Timeout in seconds (optional)</label>
    <input class="in" id={fieldId} type="number" min="1" step="1" bind:value={target.timeoutSec} />
  </div>
{/snippet}

<section class="fg">
  <div class="pagehd">
    <div>
      <a class="crumb" href={backHref}>
        <svg width="14" height="14" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="M15 6l-6 6 6 6" /></svg>
        {id === null ? 'Jobs' : 'Job'}
      </a>
      <h1>{id === null ? 'New job' : 'Edit job'}</h1>
    </div>
  </div>
  {#if loadError}<p class="notice" role="alert" style="border-top: 0">Could not load the job: {loadError}</p>{/if}
</section>

{#if session.user && !canWrite()}
  <!-- Reached by address: the pages that link here hide the link from viewers. -->
  <section class="fg panel">
    <div class="empty"><p>This account can view jobs but not create or change them.</p></div>
  </section>
{:else if loading}
  <section class="fg panel"><div class="empty"><p>Loading job</p></div></section>
{:else if !loadError}
  <div class="cols">
    <form class="fg" style="flex: 999 1 560px; min-width: 0" onsubmit={submit}>
      <div class="pbody">
        <h2 class="sec">Basics</h2>
        <div class="fld">
          <label for="job-name">Name</label>
          <input class="in" id="job-name" type="text" required bind:value={name} />
        </div>
        <div class="fld">
          <label for="job-cron">Schedule (cron)</label>
          <input
            class="in m"
            class:invalid={cronError !== null}
            id="job-cron"
            type="text"
            spellcheck="false"
            autocomplete="off"
            placeholder="*/15 * * * *"
            aria-describedby="job-cron-hint"
            aria-invalid={cronError !== null}
            bind:value={cron}
          />
          <div class="hint" class:bad={cronError !== null} id="job-cron-hint">
            {#if cronError}
              {cronError}
            {:else if preview}
              {tidy(preview.description)} (UTC).
            {:else if cron.trim() === ''}
              Five fields, or six with seconds first. Leave empty for a job that only runs when started by hand.
            {:else}
              Checking the schedule
            {/if}
          </div>
        </div>

        <h2 class="sec">What to run</h2>
        <div class="fld">
          <span class="lab" id="job-runner-label">Runner</span>
          <div class="seg" role="group" aria-labelledby="job-runner-label">
            {#each runnerTypes as type (type)}
              <button
                class="fbtn"
                class:sel={runner === type}
                type="button"
                aria-pressed={runner === type}
                onclick={() => (runner = type)}
              >
                {type}
              </button>
            {/each}
          </div>
        </div>

        {#if runner === 'shell'}
          <div class="fld">
            <label for="job-command">Command</label>
            <textarea class="in" id="job-command" spellcheck="false" required bind:value={shell.command}></textarea>
          </div>
          <div class="fld">
            <label for="job-workdir">Working directory (optional)</label>
            <input class="in m" id="job-workdir" type="text" spellcheck="false" bind:value={shell.workingDir} />
          </div>
          {@render timeoutField(shell, 'job-shell-timeout')}
        {:else if runner === 'http'}
          <div class="row2">
            <div class="fld">
              <span class="lab">Method</span>
              <Dropdown options={httpMethods} bind:value={http.method} label="Method" />
            </div>
            {@render timeoutField(http, 'job-http-timeout')}
          </div>
          <div class="fld">
            <label for="job-url">URL</label>
            <input class="in m" id="job-url" type="url" spellcheck="false" required bind:value={http.url} />
          </div>
          <div class="fld">
            <label for="job-headers">Headers (optional)</label>
            <textarea class="in" id="job-headers" spellcheck="false" placeholder="Content-Type: application/json" aria-describedby="job-headers-hint" bind:value={http.headers}></textarea>
            <div class="hint" id="job-headers-hint">One header per line, as Name: value.</div>
          </div>
          <div class="fld">
            <label for="job-body">Body (optional)</label>
            <textarea class="in" id="job-body" spellcheck="false" bind:value={http.body}></textarea>
          </div>
        {:else if runner === 'pgSql' || runner === 'mySql'}
          {@const db = runner === 'pgSql' ? pgSql : mySql}
          <div class="fld">
            <span class="lab">Connection</span>
            {#if connectionOptions.length > 0}
              <Dropdown
                options={[{ value: '', label: 'Choose a connection' }, ...connectionOptions]}
                bind:value={db.configId}
                label="Connection"
              />
            {:else}
              <div class="hint" style="margin-top: 0">
                {#if dbConfigs.loaded}
                  No {runner === 'pgSql' ? 'PostgreSQL' : 'MySQL'} connection is stored yet.
                  <a href="/settings/connections" style="color: var(--cy)">Add one under Settings</a>, then come
                  back to this form.
                {:else}
                  Loading connections
                {/if}
              </div>
            {/if}
          </div>
          <div class="fld">
            <label for="job-query">Query</label>
            <textarea class="in" id="job-query" spellcheck="false" required bind:value={db.query}></textarea>
          </div>
          {@render timeoutField(db, 'job-db-timeout')}
        {:else if runner === 'python'}
          <div class="row2">
            <div class="fld">
              <label for="job-py-module">Module</label>
              <input class="in m" id="job-py-module" type="text" spellcheck="false" required bind:value={python.module} />
            </div>
            <div class="fld">
              <label for="job-py-class">Class</label>
              <input class="in m" id="job-py-class" type="text" spellcheck="false" required bind:value={python.className} />
            </div>
          </div>
          {@render timeoutField(python, 'job-py-timeout')}
        {:else}
          <div class="row2">
            <div class="fld">
              <label for="job-node-module">Module</label>
              <input class="in m" id="job-node-module" type="text" spellcheck="false" required bind:value={node.module} />
            </div>
            <div class="fld">
              <label for="job-node-fn">Function</label>
              <input class="in m" id="job-node-fn" type="text" spellcheck="false" required bind:value={node.functionName} />
            </div>
          </div>
          {@render timeoutField(node, 'job-node-timeout')}
        {/if}

        {#if usesEnv}
          <div class="fld">
            <label for="job-env">Environment variables (optional)</label>
            <textarea class="in" id="job-env" spellcheck="false" placeholder="API_URL=https://example.internal" aria-describedby="job-env-hint" bind:value={envText}></textarea>
            <div class="hint" id="job-env-hint">
              One per line, as NAME=value. To use a stored secret, write secret: and its name as the
              value, for example TOKEN=secret:deploy-token.
            </div>
          </div>
        {/if}

        <h2 class="sec">Behaviour</h2>
        <div class="row2">
          <div class="fld">
            <label for="job-concurrency">Max concurrency</label>
            <input
              class="in"
              id="job-concurrency"
              type="number"
              min="1"
              step="1"
              required
              aria-describedby="job-concurrency-hint"
              bind:value={maxConcurrency}
            />
            <div class="hint" id="job-concurrency-hint">
              Runs of this job in progress at once. Further runs wait their turn.
            </div>
          </div>
          <div class="fld">
            <span class="lab">Misfire policy</span>
            <Dropdown options={misfireOptions} bind:value={misfire} label="Misfire policy" />
            <div class="hint">{misfireHelp}</div>
          </div>
          {#if misfire === 'runIfLateWithin'}
            <div class="fld">
              <label for="job-late">Late by at most (seconds)</label>
              <input class="in" id="job-late" type="number" min="1" step="1" required bind:value={lateSeconds} />
            </div>
          {/if}
          <div class="fld">
            <label for="job-prepare">Prepare ahead (seconds)</label>
            <input
              class="in"
              id="job-prepare"
              type="number"
              min="0"
              max={MAX_PREPARE_AHEAD_SECS}
              step="1"
              required
              aria-describedby="job-prepare-hint"
              bind:value={prearmSecs}
            />
            <div class="hint" id="job-prepare-hint">
              A worker takes each run this long before its time and gets it ready, so the run
              starts on time. 0 = nothing is done until the run is due. At most {MAX_PREPARE_AHEAD_SECS}.
            </div>
          </div>
        </div>

        <h2 class="sec">If a run fails</h2>
        <div class="row2">
          <div class="fld">
            <label for="job-attempts">Attempts in total</label>
            <input class="in" id="job-attempts" type="number" min="1" step="1" required bind:value={maxAttempts} />
          </div>
          {#if maxAttempts > 1}
            <div class="fld">
              <span class="lab">Wait between attempts</span>
              <Dropdown options={backoffOptions} bind:value={backoff} label="Wait between attempts" />
            </div>
            <div class="fld">
              <label for="job-backoff-base">{backoff === 'fixed' ? 'Wait (seconds)' : 'First wait (seconds)'}</label>
              <input class="in" id="job-backoff-base" type="number" min="1" step="1" required bind:value={backoffBaseSecs} />
            </div>
            {#if backoff !== 'fixed'}
              <div class="fld">
                <label for="job-backoff-cap">Longest wait (seconds)</label>
                <input class="in" id="job-backoff-cap" type="number" min="1" step="1" required bind:value={backoffCapSecs} />
              </div>
            {/if}
          {/if}
        </div>
        <div class="hint">
          {maxAttempts > 1
            ? `${backoffHelp} Each wait is varied a little at random, so retries do not arrive together.`
            : 'With one attempt, a failed run is not retried.'}
        </div>
      </div>

      {#if saveError}<p class="notice" role="alert">{saveError}</p>{/if}
      <div class="formfoot">
        <a class="btn" href={backHref}>Cancel</a>
        <button class="btn solid" type="submit" disabled={saving || cronError !== null}>
          {id === null ? 'Create job' : 'Save changes'}
        </button>
      </div>
    </form>

    <section class="fg" style="flex: 1 1 300px; min-width: 0; align-self: flex-start">
      <div class="gh"><h2>Schedule preview</h2></div>
      <div class="pbody">
        {#if preview && preview.next.length > 0}
          <div class="dim" style="font-size: 14px; margin-bottom: 12px">
            Next runs for <span class="m">{cron.trim()}</span>, in local time
          </div>
          {#each preview.next as at, i (at)}
            <div class="tr" style="padding: 6px 0; min-height: 40px; grid-template-columns: 1fr auto" style:border-top={i === 0 ? '0' : null}>
              <span>{formatDay(at)}</span>
              <span class="m">{formatClock(at)}</span>
            </div>
          {/each}
        {:else if cronError}
          <div class="dim" style="font-size: 14px">The schedule is not valid yet.</div>
        {:else if cron.trim() === ''}
          <div class="dim" style="font-size: 14px">No schedule. The job runs only when started by hand.</div>
        {:else}
          <div class="dim" style="font-size: 14px">Checking the schedule</div>
        {/if}
      </div>
    </section>
  </div>
{/if}
