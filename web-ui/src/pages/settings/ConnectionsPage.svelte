<script lang="ts">
  import type { DbEngine, SharedDbConfig } from '$types'
  import ConfirmDialog from '../../components/ConfirmDialog.svelte'
  import Dropdown from '../../components/Dropdown.svelte'
  import SettingsNav from '../../components/SettingsNav.svelte'
  import { createAction, type Confirmation } from '../../lib/action.svelte'
  import { createDbConfig, createSecret, deleteDbConfig, listDbConfigs, listSecrets, updateDbConfig } from '../../lib/api'
  import { plural } from '../../lib/format'
  import { polled } from '../../lib/poll.svelte'
  import { queryParam, setQueryParams } from '../../lib/router.svelte'
  import { canWrite } from '../../lib/session.svelte'

  // A connection says how to reach a database: where it is and who to sign in as. Database
  // jobs name a connection instead of repeating those details. The password is not stored
  // with it: the connection names a secret that holds it.

  const engines: Record<DbEngine, { label: string; port: number }> = {
    pgSql: { label: 'PostgreSQL', port: 5432 },
    mySql: { label: 'MySQL', port: 3306 },
  }
  const engineOptions = (Object.keys(engines) as DbEngine[]).map((value) => ({ value, label: engines[value].label }))

  // The dropdown choice for making a secret on the spot. A real reference always starts with
  // "secret:", so this value cannot be one.
  const NEW_SECRET = 'new'
  const SECRET_PREFIX = 'secret:'

  const configs = polled(listDbConfigs, { everyMs: 30_000 })
  const secrets = polled(() => listSecrets().catch(() => []), { everyMs: 30_000 })
  const list = $derived([...(configs.data ?? [])].sort((a, b) => a.name.localeCompare(b.name)))

  const action = createAction()
  let confirming = $state<Confirmation | null>(null)

  // The connection being edited is named in the address (?edit=<id>), so the edit view can
  // be linked to and the back button leaves it.
  const editId = $derived(queryParam('edit'))
  const editing = $derived(list.find((config) => config.id === editId) ?? null)

  let engine = $state<DbEngine>('pgSql')
  let name = $state('')
  let host = $state('')
  let port = $state(engines.pgSql.port)
  let username = $state('')
  let database = $state('')
  let passwordRef = $state('')
  let newSecretName = $state('')
  let newSecretValue = $state('')

  function fill(config: SharedDbConfig | null) {
    engine = config?.engine ?? 'pgSql'
    name = config?.name ?? ''
    host = config?.host ?? ''
    port = config?.port ?? engines[engine].port
    username = config?.username ?? ''
    database = config?.database ?? ''
    passwordRef = config?.passwordSecret ?? ''
    newSecretName = ''
    newSecretValue = ''
  }

  // Refill the form when the connection being edited changes, including to none.
  let filledFor: string | null | undefined = undefined
  $effect(() => {
    const target = editing?.id ?? null
    if (editId !== null && editing === null) return // the list has not loaded yet
    if (target !== filledFor) {
      filledFor = target
      fill(editing)
    }
  })

  // Changing engine moves the port along, unless it was set to something else by hand.
  function setEngine(next: DbEngine) {
    if (port === engines[engine].port) port = engines[next].port
    engine = next
  }

  const passwordOptions = $derived.by(() => {
    const refs = (secrets.data ?? []).map((secret) => SECRET_PREFIX + secret.name).sort()
    // Keep a reference that no longer matches a listed secret selectable, so editing does
    // not silently change it.
    if (passwordRef && passwordRef !== NEW_SECRET && !refs.includes(passwordRef)) refs.unshift(passwordRef)
    return [
      { value: '', label: 'Choose a secret' },
      ...refs.map((ref) => ({ value: ref, label: ref.slice(SECRET_PREFIX.length) })),
      { value: NEW_SECRET, label: 'New secret...' },
    ]
  })

  async function save(event: SubmitEvent) {
    event.preventDefault()
    const ok = await action.run(async () => {
      let passwordSecret = passwordRef
      if (passwordRef === NEW_SECRET) {
        const secretName = newSecretName.trim()
        await createSecret({ name: secretName, value: newSecretValue })
        passwordSecret = SECRET_PREFIX + secretName
        await secrets.refresh()
      }
      if (passwordSecret === '') throw new Error('Choose the secret that holds the password.')

      const fields = {
        name: name.trim(),
        host: host.trim(),
        port: Math.floor(port),
        username: username.trim(),
        database: database.trim(),
        passwordSecret,
      }
      if (editing) await updateDbConfig(editing.id, fields)
      else await createDbConfig({ engine, ...fields })
      await configs.refresh()
    })
    if (ok) {
      if (editing) setQueryParams({ edit: null })
      else fill(null)
    }
  }

  function askDelete(config: SharedDbConfig) {
    confirming = {
      title: `Delete ${config.name}?`,
      message: 'Jobs that use this connection will fail until they are pointed at another one.',
      label: 'Delete connection',
      run: async () => {
        await deleteDbConfig(config.id)
        if (editId === config.id) setQueryParams({ edit: null })
        await configs.refresh()
      },
    }
  }

  async function confirm() {
    const pending = confirming
    if (pending && (await action.run(pending.run))) confirming = null
  }
</script>

<SettingsNav current="connections" />

<!-- The list needs room for seven columns. With these sizes the form moves below the list
     once the two no longer fit side by side, before the table would have to scroll. -->
<div class="cols">
  <section class="fg" style="flex: 999 1 880px; min-width: 0; align-self: flex-start">
    <div class="gh">
      <h2>Connections</h2>
      {#if configs.data}<span class="dim" style="font-size: 14px">{plural(list.length, 'connection')}</span>{/if}
    </div>
    <p class="lead" style="padding-bottom: 16px">
      A connection says how to reach a database. A PostgreSQL or MySQL job picks one, so the address and
      sign-in are kept in one place.
    </p>
    {#if configs.error}<p class="notice" role="alert">Could not load connections: {configs.error}</p>{/if}

    {#if list.length > 0}
      <div class="scroll">
        <div class="t-connections" role="table" aria-label="Connections">
          <div class="tr head" role="row">
            <span role="columnheader">Name</span>
            <span role="columnheader">Database type</span>
            <span role="columnheader">Host</span>
            <span role="columnheader">Database</span>
            <span role="columnheader">User</span>
            <span role="columnheader">Password secret</span>
            <span role="columnheader" class="sr">Actions</span>
          </div>
          {#each list as config (config.id)}
            <div class="tr" role="row" style:background={config.id === editId ? 'var(--hair)' : null}>
              <b class="clip" role="cell" title={config.name}>{config.name}</b>
              <span role="cell">{engines[config.engine].label}</span>
              <span class="m clip" role="cell" title="{config.host}:{config.port}">{config.host}:{config.port}</span>
              <span class="m clip" role="cell">{config.database}</span>
              <span class="m clip" role="cell">{config.username}</span>
              <span class="m dim clip" role="cell" title={config.passwordSecret}>
                {config.passwordSecret.replace(SECRET_PREFIX, '')}
              </span>
              <span class="rowacts" role="cell">
                {#if canWrite()}
                  <a class="btn small" href="/settings/connections?edit={config.id}">Edit</a>
                  <button class="btn small danger" type="button" onclick={() => askDelete(config)}>Delete</button>
                {/if}
              </span>
            </div>
          {/each}
        </div>
      </div>
    {:else if configs.loaded && !configs.error}
      <div class="empty" style="padding: 32px 24px 44px; border-top: 1px solid var(--hair)">
        <p>No connections yet. Add one to let database jobs run.</p>
      </div>
    {:else if !configs.loaded}
      <div class="empty" style="padding: 32px 24px 44px"><p>Loading connections</p></div>
    {/if}
  </section>

  <section class="fg" style="flex: 1 1 300px; min-width: 0; align-self: flex-start">
    <div class="gh"><h2>{editing ? `Edit ${editing.name}` : 'Add a connection'}</h2></div>
    {#if !canWrite()}
      <div class="pbody dim" style="font-size: 14px">
        This account can view connections but not add or change them.
      </div>
    {:else}
    <form onsubmit={save}>
      <div class="pbody">
        <div class="fld" style="margin-top: 0">
          <span class="lab">Database type</span>
          {#if editing}
            <!-- The type of an existing connection cannot be changed. -->
            <div>{engines[engine].label}</div>
          {:else}
            <Dropdown options={engineOptions} value={engine} label="Database type" onchange={setEngine} />
          {/if}
        </div>
        <div class="fld">
          <label for="conn-name">Name</label>
          <input class="in" id="conn-name" type="text" required placeholder="primary" bind:value={name} />
        </div>
        <div class="row2" style="grid-template-columns: minmax(0, 2fr) minmax(90px, 1fr)">
          <div class="fld">
            <label for="conn-host">Host</label>
            <input class="in m" id="conn-host" type="text" spellcheck="false" required placeholder="db.internal" bind:value={host} />
          </div>
          <div class="fld">
            <label for="conn-port">Port</label>
            <input class="in m" id="conn-port" type="number" min="1" max="65535" step="1" required bind:value={port} />
          </div>
        </div>
        <div class="fld">
          <label for="conn-database">Database</label>
          <input class="in m" id="conn-database" type="text" spellcheck="false" required bind:value={database} />
        </div>
        <div class="fld">
          <label for="conn-user">User</label>
          <input class="in m" id="conn-user" type="text" spellcheck="false" autocomplete="off" required bind:value={username} />
        </div>
        <div class="fld">
          <span class="lab">Password</span>
          <Dropdown options={passwordOptions} bind:value={passwordRef} label="Secret holding the password" />
          <div class="hint">
            The password is kept as a secret, and the connection only names it.
          </div>
        </div>
        {#if passwordRef === NEW_SECRET}
          <div class="fld">
            <label for="conn-secret-name">New secret name</label>
            <input class="in m" id="conn-secret-name" type="text" spellcheck="false" autocomplete="off" required placeholder="primary-db-password" bind:value={newSecretName} />
          </div>
          <div class="fld">
            <label for="conn-secret-value">Password</label>
            <input class="in m" id="conn-secret-value" type="password" autocomplete="new-password" required bind:value={newSecretValue} />
          </div>
        {/if}
      </div>
      {#if action.error && !confirming}<p class="notice" role="alert">{action.error}</p>{/if}
      <div class="formfoot">
        {#if editing}<a class="btn" href="/settings/connections">Cancel</a>{/if}
        <button class="btn solid" type="submit" disabled={action.busy}>
          {editing ? 'Save changes' : 'Add connection'}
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
