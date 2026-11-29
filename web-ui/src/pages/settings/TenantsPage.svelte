<script lang="ts">
  import SettingsNav from '../../components/SettingsNav.svelte'
  import When from '../../components/When.svelte'
  import { createAction } from '../../lib/action.svelte'
  import { createTenant, listTenants } from '../../lib/api'
  import { plural } from '../../lib/format'
  import { polled } from '../../lib/poll.svelte'
  import { isSystemAdmin } from '../../lib/session.svelte'

  const tenants = polled(listTenants, { everyMs: 60_000 })
  const list = $derived([...(tenants.data ?? [])].sort((a, b) => a.name.localeCompare(b.name)))

  const action = createAction()
  let name = $state('')

  async function save(event: SubmitEvent) {
    event.preventDefault()
    const ok = await action.run(async () => {
      await createTenant({ name: name.trim() })
      await tenants.refresh()
    })
    if (ok) name = ''
  }
</script>

<SettingsNav current="tenants" />

<div class="cols">
  <section class="fg" style="flex: 999 1 560px; min-width: 0; align-self: flex-start">
    <div class="gh">
      <h2>Tenants</h2>
      {#if tenants.data}<span class="dim" style="font-size: 14px">{plural(list.length, 'tenant')}</span>{/if}
    </div>
    <p class="lead" style="padding-bottom: 16px">
      A tenant keeps one group's jobs, secrets and connections apart from every other group's. A user
      belongs to one tenant and sees only what is in it. A system administrator belongs to none and sees
      all of them.
    </p>
    {#if tenants.error}<p class="notice" role="alert">Could not load tenants: {tenants.error}</p>{/if}

    {#if list.length > 0}
      <div class="scroll">
        <div class="t-tenants" role="table" aria-label="Tenants">
          <div class="tr head" role="row">
            <span role="columnheader">Name</span>
            <span role="columnheader">Id</span>
            <span role="columnheader">Created</span>
          </div>
          {#each list as tenant (tenant.id)}
            <div class="tr" role="row">
              <b class="clip" role="cell" title={tenant.name}>{tenant.name}</b>
              <span class="m dim" role="cell">{tenant.id}</span>
              <span class="m" role="cell"><When at={tenant.createdAt} /></span>
            </div>
          {/each}
        </div>
      </div>
    {:else if !tenants.loaded}
      <div class="empty" style="padding: 32px 24px 44px"><p>Loading tenants</p></div>
    {/if}
  </section>

  <section class="fg" style="flex: 1 1 320px; min-width: 0; align-self: flex-start">
    <div class="gh"><h2>Add a tenant</h2></div>
    {#if isSystemAdmin()}
      <form onsubmit={save}>
        <div class="pbody">
          <div class="fld" style="margin-top: 0">
            <label for="tenant-name">Name</label>
            <input class="in" id="tenant-name" type="text" required placeholder="acme" bind:value={name} />
          </div>
        </div>
        {#if action.error}<p class="notice" role="alert">{action.error}</p>{/if}
        <div class="formfoot">
          <button class="btn solid" type="submit" disabled={action.busy}>Add tenant</button>
        </div>
      </form>
    {:else}
      <div class="pbody dim" style="font-size: 14px">Only a system administrator can add tenants.</div>
    {/if}
  </section>
</div>
