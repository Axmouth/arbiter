<script lang="ts">
  import type { NotificationDelivery, NotificationRule } from '$types'
  import ConfirmDialog from '../../components/ConfirmDialog.svelte'
  import Dropdown from '../../components/Dropdown.svelte'
  import SettingsNav from '../../components/SettingsNav.svelte'
  import When from '../../components/When.svelte'
  import { createAction, type Confirmation } from '../../lib/action.svelte'
  import {
    createNotificationRule,
    createSecret,
    deleteNotificationRule,
    listJobs,
    listNotificationDeliveries,
    listNotificationRules,
    listSecrets,
    testNotificationRule,
    updateNotificationRule,
  } from '../../lib/api'
  import { plural } from '../../lib/format'
  import { polled } from '../../lib/poll.svelte'
  import { queryParam, setQueryParams } from '../../lib/router.svelte'
  import { canWrite } from '../../lib/session.svelte'

  // An alert sends a message to a web address when a run fails: every job, or one. The
  // server calls these notification rules. Sending happens on a worker node and is retried,
  // so each alert also shows what became of its recent messages.

  const NEW_SECRET = 'new'
  const SECRET_PREFIX = 'secret:'
  const ALL_JOBS = ''
  const UNSIGNED = ''

  const rules = polled(listNotificationRules, { everyMs: 30_000 })
  const jobs = polled(() => listJobs().catch(() => []), { everyMs: 60_000 })
  const secrets = polled(() => listSecrets().catch(() => []), { everyMs: 30_000 })
  const list = $derived([...(rules.data ?? [])].sort((a, b) => a.name.localeCompare(b.name)))

  const action = createAction()
  let confirming = $state<Confirmation | null>(null)

  // The alert being looked at is named in the address (?edit=<id>), so it can be linked to
  // and the back button leaves it. Its recent messages are listed while it is open.
  const editId = $derived(queryParam('edit'))
  const editing = $derived(list.find((rule) => rule.id === editId) ?? null)

  const sends = polled(
    (): Promise<NotificationDelivery[]> => (editId ? listNotificationDeliveries(editId) : Promise.resolve([])),
    { everyMs: 3000 },
  )
  let sendsFor: string | null | undefined = undefined
  $effect(() => {
    if (editId !== sendsFor) {
      sendsFor = editId
      void sends.refresh()
    }
  })

  let name = $state('')
  let address = $state('')
  let jobId = $state(ALL_JOBS)
  let signingRef = $state(UNSIGNED)
  let newSecretName = $state('')
  let newSecretValue = $state('')

  function fill(rule: NotificationRule | null) {
    name = rule?.name ?? ''
    address = rule?.url ?? ''
    jobId = rule?.jobId ?? ALL_JOBS
    signingRef = rule?.signingSecret ?? UNSIGNED
    newSecretName = ''
    newSecretValue = ''
  }

  // Refill the form when the alert being edited changes, including to none.
  let filledFor: string | null | undefined = undefined
  $effect(() => {
    const target = editing?.id ?? null
    if (editId !== null && editing === null) return // the list has not loaded yet
    if (target !== filledFor) {
      filledFor = target
      fill(editing)
    }
  })

  const jobNames = $derived(new Map((jobs.data ?? []).map((job) => [job.id, job.name])))
  const jobOptions = $derived.by(() => {
    const options = [...(jobs.data ?? [])]
      .sort((a, b) => a.name.localeCompare(b.name))
      .map((job) => ({ value: job.id, label: job.name }))
    // Keep a job that is no longer listed selectable, so editing does not silently drop it.
    if (jobId !== ALL_JOBS && !options.some((option) => option.value === jobId)) {
      options.unshift({ value: jobId, label: 'A job that is no longer listed' })
    }
    return [{ value: ALL_JOBS, label: 'Every job' }, ...options]
  })

  const signingOptions = $derived.by(() => {
    const refs = (secrets.data ?? []).map((secret) => SECRET_PREFIX + secret.name).sort()
    if (signingRef && signingRef !== NEW_SECRET && !refs.includes(signingRef)) refs.unshift(signingRef)
    return [
      { value: UNSIGNED, label: 'Not signed' },
      ...refs.map((ref) => ({ value: ref, label: ref.slice(SECRET_PREFIX.length) })),
      { value: NEW_SECRET, label: 'New secret...' },
    ]
  })

  function forJob(rule: NotificationRule): string {
    if (rule.jobId === null) return 'Every job'
    return jobNames.get(rule.jobId) ?? 'One job'
  }

  // An address kept in a secret is shown by the secret's name, never resolved here.
  function shownAddress(url: string): string {
    return url.startsWith(SECRET_PREFIX) ? `kept in secret ${url.slice(SECRET_PREFIX.length)}` : url
  }

  async function save(event: SubmitEvent) {
    event.preventDefault()
    const ok = await action.run(async () => {
      let signingSecret: string | null = signingRef === UNSIGNED ? null : signingRef
      if (signingRef === NEW_SECRET) {
        const secretName = newSecretName.trim()
        await createSecret({ name: secretName, value: newSecretValue })
        signingSecret = SECRET_PREFIX + secretName
        await secrets.refresh()
      }
      const fields = {
        name: name.trim(),
        url: address.trim(),
        jobId: jobId === ALL_JOBS ? null : jobId,
        signingSecret,
      }
      if (editing) await updateNotificationRule(editing.id, fields)
      else await createNotificationRule(fields)
      await rules.refresh()
    })
    if (ok) {
      if (editing) setQueryParams({ edit: null })
      else fill(null)
    }
  }

  async function setEnabled(rule: NotificationRule, enabled: boolean) {
    await action.run(async () => {
      await updateNotificationRule(rule.id, { enabled })
      await rules.refresh()
    })
  }

  // A test is queued, not sent from here. Open the alert so its outcome can be watched.
  async function sendTest(rule: NotificationRule) {
    const ok = await action.run(async () => {
      await testNotificationRule(rule.id)
    })
    if (ok) {
      if (editId !== rule.id) setQueryParams({ edit: rule.id })
      else await sends.refresh()
    }
  }

  function askDelete(rule: NotificationRule) {
    confirming = {
      title: `Delete ${rule.name}?`,
      message: 'Failed runs will no longer be sent to this address. Messages still waiting to be sent are dropped.',
      label: 'Delete alert',
      run: async () => {
        await deleteNotificationRule(rule.id)
        if (editId === rule.id) setQueryParams({ edit: null })
        await rules.refresh()
      },
    }
  }

  async function confirm() {
    const pending = confirming
    if (pending && (await action.run(pending.run))) confirming = null
  }

  function what(send: NotificationDelivery): string {
    if (send.event.kind === 'test') return 'Test message'
    return `Run failed: ${send.event.job?.name ?? 'a job'}`
  }

  const outcomes = {
    delivered: { mark: 'ok', label: 'Delivered' },
    failed: { mark: 'bad', label: 'Gave up' },
    waiting: { mark: 'q', label: 'Waiting to send' },
    retrying: { mark: 'run', label: 'Will try again' },
  }
  function outcome(send: NotificationDelivery) {
    if (send.state === 'delivered') return outcomes.delivered
    if (send.state === 'failed') return outcomes.failed
    return send.attempts === 0 ? outcomes.waiting : outcomes.retrying
  }
</script>

<SettingsNav current="alerts" />

<div class="cols">
  <div style="flex: 999 1 760px; min-width: 0; align-self: flex-start; display: grid; gap: var(--gap, 20px)">
    <section class="fg">
      <div class="gh">
        <h2>Alerts</h2>
        {#if rules.data}<span class="dim" style="font-size: 14px">{plural(list.length, 'alert')}</span>{/if}
      </div>
      <p class="lead" style="padding-bottom: 16px">
        An alert sends a message to a web address when a run fails for good, after any retries. The
        message is a JSON <code>POST</code> that chat tools, pagers and your own services can receive.
      </p>
      {#if rules.error}<p class="notice" role="alert">Could not load alerts: {rules.error}</p>{/if}
      {#if action.error && !confirming && !editing}<p class="notice" role="alert">{action.error}</p>{/if}

      {#if list.length > 0}
        <div class="scroll">
          <div class="t-alerts" role="table" aria-label="Alerts">
            <div class="tr head" role="row">
              <span role="columnheader">Name</span>
              <span role="columnheader">Sends to</span>
              <span role="columnheader">When this fails</span>
              <span role="columnheader">Signed with</span>
              <span role="columnheader" class="sr">Actions</span>
            </div>
            {#each list as rule (rule.id)}
              <div class="tr" role="row" style:background={rule.id === editId ? 'var(--hair)' : null}>
                <span class="clip" role="cell" title={rule.name}>
                  <b>{rule.name}</b>
                  {#if !rule.enabled}<span class="tag" style="margin-left: 8px">Paused</span>{/if}
                </span>
                <span class="m clip" role="cell" title={shownAddress(rule.url)}>{shownAddress(rule.url)}</span>
                <span class="clip" role="cell">{forJob(rule)}</span>
                <span class="m dim clip" role="cell">
                  {rule.signingSecret ? rule.signingSecret.replace(SECRET_PREFIX, '') : '-'}
                </span>
                <span class="rowacts" role="cell">
                  {#if canWrite()}
                    <button class="btn small" type="button" disabled={action.busy} onclick={() => sendTest(rule)}>
                      Send test
                    </button>
                    <button
                      class="btn small"
                      type="button"
                      disabled={action.busy}
                      onclick={() => setEnabled(rule, !rule.enabled)}
                    >
                      {rule.enabled ? 'Pause' : 'Resume'}
                    </button>
                    <a class="btn small" href="/settings/alerts?edit={rule.id}">Edit</a>
                    <button class="btn small danger" type="button" onclick={() => askDelete(rule)}>Delete</button>
                  {:else}
                    <a class="btn small" href="/settings/alerts?edit={rule.id}">Recent messages</a>
                  {/if}
                </span>
              </div>
            {/each}
          </div>
        </div>
      {:else if rules.loaded && !rules.error}
        <div class="empty" style="padding: 32px 24px 44px; border-top: 1px solid var(--hair)">
          <p>No alerts yet. Add one to hear about failed runs without watching this page.</p>
        </div>
      {:else if !rules.loaded}
        <div class="empty" style="padding: 32px 24px 44px"><p>Loading alerts</p></div>
      {/if}
    </section>

    {#if editing}
      <section class="fg">
        <div class="gh">
          <h2>Recent messages for {editing.name}</h2>
          <a class="btn small" href="/settings/alerts">Close</a>
        </div>
        {#if sends.error}<p class="notice" role="alert">Could not load messages: {sends.error}</p>{/if}
        {#if (sends.data ?? []).length > 0}
          <div class="scroll">
            <div class="t-sends" role="table" aria-label="Recent messages">
              <div class="tr head" role="row">
                <span role="columnheader">Raised</span>
                <span role="columnheader">About</span>
                <span role="columnheader">Outcome</span>
                <span role="columnheader">Tries</span>
                <span role="columnheader">Last answer</span>
              </div>
              {#each sends.data ?? [] as send (send.id)}
                <div class="tr" role="row">
                  <span role="cell"><When at={send.createdAt} /></span>
                  <span class="clip" role="cell" title={what(send)}>
                    {#if send.event.run}
                      <a href="/runs/{send.event.run.id}">{what(send)}</a>
                    {:else}
                      {what(send)}
                    {/if}
                  </span>
                  <span role="cell"><span class="st"><i class="nd {outcome(send).mark}"></i>{outcome(send).label}</span></span>
                  <span class="m" role="cell">{send.attempts}</span>
                  <span class="m dim clip" role="cell" title={send.lastError ?? ''}>
                    {send.lastError ?? (send.responseStatus ? `HTTP ${send.responseStatus}` : '-')}
                  </span>
                </div>
              {/each}
            </div>
          </div>
        {:else if sends.loaded && !sends.error}
          <div class="empty" style="padding: 28px 24px 36px; border-top: 1px solid var(--hair)">
            <p>Nothing sent yet. Send a test to check that the address receives.</p>
          </div>
        {/if}
      </section>
    {/if}
  </div>

  <section class="fg" style="flex: 1 1 320px; min-width: 0; align-self: flex-start">
    <div class="gh"><h2>{editing ? `Edit ${editing.name}` : 'Add an alert'}</h2></div>
    {#if !canWrite()}
      <div class="pbody dim" style="font-size: 14px">This account can view alerts but not add or change them.</div>
    {:else}
      <form onsubmit={save}>
        <div class="pbody">
          <div class="fld" style="margin-top: 0">
            <label for="alert-name">Name</label>
            <input class="in" id="alert-name" type="text" required placeholder="on-call" bind:value={name} />
          </div>
          <div class="fld">
            <label for="alert-address">Send to</label>
            <input
              class="in m"
              id="alert-address"
              type="text"
              spellcheck="false"
              autocomplete="off"
              required
              placeholder="https://hooks.example.com/arbiter"
              aria-describedby="alert-address-hint"
              bind:value={address}
            />
            <div class="hint" id="alert-address-hint">
              A web address that accepts a POST. If the address contains a token, store it as a secret and
              enter <code>secret:</code> followed by the secret's name, so it is not shown here.
            </div>
          </div>
          <div class="fld">
            <span class="lab">When this fails</span>
            <Dropdown options={jobOptions} bind:value={jobId} label="Which job's failures to send" />
          </div>
          <div class="fld">
            <span class="lab">Signing key</span>
            <Dropdown options={signingOptions} bind:value={signingRef} label="Secret holding the signing key" />
            <div class="hint">
              With a key, each message carries an <code>X-Arbiter-Signature</code> header (HMAC-SHA256 of the
              body), so the receiver can tell it is genuine.
            </div>
          </div>
          {#if signingRef === NEW_SECRET}
            <div class="fld">
              <label for="alert-secret-name">New secret name</label>
              <input class="in m" id="alert-secret-name" type="text" spellcheck="false" autocomplete="off" required placeholder="alert-signing-key" bind:value={newSecretName} />
            </div>
            <div class="fld">
              <label for="alert-secret-value">Key</label>
              <input class="in m" id="alert-secret-value" type="password" autocomplete="new-password" required bind:value={newSecretValue} />
            </div>
          {/if}
        </div>
        {#if action.error && !confirming && editing}<p class="notice" role="alert">{action.error}</p>{/if}
        <div class="formfoot">
          {#if editing}<a class="btn" href="/settings/alerts">Cancel</a>{/if}
          <button class="btn solid" type="submit" disabled={action.busy}>
            {editing ? 'Save changes' : 'Add alert'}
          </button>
        </div>
      </form>
    {/if}
  </section>
</div>

<ConfirmDialog
  bind:open={() => confirming !== null, (open) => !open && (confirming = null)}
  title={confirming?.title ?? ''}
  message={(confirming?.message ?? '') + (action.error && confirming ? ` Failed: ${action.error}` : '')}
  confirmLabel={confirming?.label ?? ''}
  busy={action.busy}
  onconfirm={confirm}
/>
