<script lang="ts">
  import ConfirmDialog from '../../components/ConfirmDialog.svelte'
  import SettingsNav from '../../components/SettingsNav.svelte'
  import When from '../../components/When.svelte'
  import { createAction, type Confirmation } from '../../lib/action.svelte'
  import { createSecret, deleteSecret, listSecrets } from '../../lib/api'
  import { plural } from '../../lib/format'
  import { polled } from '../../lib/poll.svelte'
  import { isSystemAdmin } from '../../lib/session.svelte'

  const secrets = polled(listSecrets, { everyMs: 30_000 })
  const list = $derived([...(secrets.data ?? [])].sort((a, b) => a.name.localeCompare(b.name)))

  const action = createAction()
  let confirming = $state<Confirmation | null>(null)

  let name = $state('')
  let value = $state('')
  let savedName = $state<string | null>(null)

  const replaces = $derived(list.some((secret) => secret.name === name.trim()))

  async function save(event: SubmitEvent) {
    event.preventDefault()
    const saved = name.trim()
    const ok = await action.run(async () => {
      await createSecret({ name: saved, value })
      await secrets.refresh()
    })
    if (ok) {
      // The value is cleared at once: it is not needed again and should not stay on screen.
      savedName = saved
      name = ''
      value = ''
    }
  }

  function askDelete(id: string, secretName: string) {
    confirming = {
      title: `Delete ${secretName}?`,
      message:
        'Jobs and connections that refer to this secret will fail until a secret with the same name exists again. The value cannot be recovered.',
      label: 'Delete secret',
      run: async () => {
        await deleteSecret(id)
        await secrets.refresh()
      },
    }
  }

  async function confirm() {
    const pending = confirming
    if (pending && (await action.run(pending.run))) confirming = null
  }
</script>

<SettingsNav current="secrets" />

<div class="cols">
  <section class="fg" style="flex: 999 1 560px; min-width: 0; align-self: flex-start">
    <div class="gh">
      <h2>Secrets</h2>
      {#if secrets.data}<span class="dim" style="font-size: 14px">{plural(list.length, 'secret')}</span>{/if}
    </div>
    <p class="lead" style="padding-bottom: 16px">
      A secret is a value the server keeps encrypted, such as a password or a token. It can be written
      but never read back here. Use one in a job's environment or as a connection's password by writing
      <code>secret:</code> followed by its name.
    </p>
    {#if secrets.error}<p class="notice" role="alert">Could not load secrets: {secrets.error}</p>{/if}

    {#if list.length > 0}
      <div class="scroll">
        <div class="t-secrets" role="table" aria-label="Secrets">
          <div class="tr head" role="row">
            <span role="columnheader">Name</span>
            <span role="columnheader">Key version</span>
            <span role="columnheader">Created</span>
            <span role="columnheader">Updated</span>
            <span role="columnheader" class="sr">Actions</span>
          </div>
          {#each list as secret (secret.id)}
            <div class="tr" role="row">
              <span class="m clip" role="cell" title={secret.name}>{secret.name}</span>
              <span class="m" role="cell">v{secret.kekVersion}</span>
              <span class="m" role="cell"><When at={secret.createdAt} /></span>
              <span class="m" role="cell"><When at={secret.updatedAt} /></span>
              <span class="rowacts" role="cell">
                {#if isSystemAdmin()}
                  <button class="btn small danger" type="button" onclick={() => askDelete(secret.id, secret.name)}>
                    Delete
                  </button>
                {/if}
              </span>
            </div>
          {/each}
        </div>
      </div>
    {:else if secrets.loaded && !secrets.error}
      <div class="empty" style="padding: 32px 24px 44px; border-top: 1px solid var(--hair)">
        <p>No secrets are stored yet.</p>
      </div>
    {:else if !secrets.loaded}
      <div class="empty" style="padding: 32px 24px 44px"><p>Loading secrets</p></div>
    {/if}
  </section>

  <section class="fg" style="flex: 1 1 320px; min-width: 0; align-self: flex-start">
    <div class="gh"><h2>Add a secret</h2></div>
    {#if isSystemAdmin()}
      <form onsubmit={save}>
        <div class="pbody">
          <div class="fld" style="margin-top: 0">
            <label for="secret-name">Name</label>
            <input class="in m" id="secret-name" type="text" spellcheck="false" autocomplete="off" required placeholder="db-password" aria-describedby="secret-name-hint" bind:value={name} />
            <div class="hint" id="secret-name-hint">
              {replaces ? 'A secret with this name exists. Saving replaces its value.' : 'Jobs refer to the secret by this name.'}
            </div>
          </div>
          <div class="fld">
            <label for="secret-value">Value</label>
            <textarea class="in" id="secret-value" spellcheck="false" autocomplete="off" required bind:value></textarea>
          </div>
          {#if savedName && !action.error}
            <div class="hint" role="status">Saved {savedName}.</div>
          {/if}
        </div>
        {#if action.error && !confirming}<p class="notice" role="alert">{action.error}</p>{/if}
        <div class="formfoot">
          <button class="btn solid" type="submit" disabled={action.busy}>
            {replaces ? 'Replace value' : 'Save secret'}
          </button>
        </div>
      </form>
    {:else}
      <div class="pbody dim" style="font-size: 14px">
        Only a system administrator can add or remove secrets. You can still use the ones listed here by
        name.
      </div>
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
