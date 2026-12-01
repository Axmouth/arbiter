<script lang="ts">
  import { allowUpgrade, errorMessage, getNodes } from '../lib/api'
  import { polled } from '../lib/poll.svelte'
  import { isSystemAdmin } from '../lib/session.svelte'

  // Shown on every page while a node of a newer build is waiting to change the database.
  // That node serves no pages while it waits, so this is the only place the wait shows:
  // on the nodes that are in its way. Nothing is drawn in the normal case.
  const status = polled(getNodes, { everyMs: 15_000 })
  const upgrades = $derived(status.data?.upgrades ?? [])

  // The migration the platform owner is being asked to confirm, between the two clicks.
  let confirming = $state<number | null>(null)
  let busy = $state(false)
  let error = $state<string | null>(null)

  async function set(migration: number | null) {
    busy = true
    error = null
    try {
      await allowUpgrade(migration)
      confirming = null
      await status.refresh()
    } catch (e) {
      error = errorMessage(e)
    } finally {
      busy = false
    }
  }
</script>

{#each upgrades as upgrade (upgrade.nodeId)}
  <section class="fg upgrade" aria-live="polite">
    <h2>An upgrade is waiting</h2>
    <p>
      <b>{upgrade.nodeName}</b> on {upgrade.hostname} runs a newer version and has a change to
      make to the database (schema change {upgrade.migration}) that older versions cannot work
      with. It has not made it, and does not start, while
      {upgrade.heldBy.length === 1 ? 'this node is' : 'these nodes are'} still running:
    </p>
    <ul>
      {#each upgrade.heldBy as node (node.name + node.hostname)}
        <li><b>{node.name}</b> on {node.hostname}</li>
      {/each}
    </ul>
    {#if upgrade.allowed}
      <p>It has been allowed to go ahead regardless, and does so within a few seconds.</p>
      {#if isSystemAdmin()}
        <div class="tools">
          <button class="btn" type="button" onclick={() => set(null)} disabled={busy}>Take that back</button>
        </div>
      {/if}
    {:else}
      <p>
        Stop {upgrade.heldBy.length === 1 ? 'it' : 'them'} and start
        {upgrade.heldBy.length === 1 ? 'it' : 'them'} again on the new version. The waiting node
        goes ahead by itself once the last one has stopped.
      </p>
      {#if isSystemAdmin()}
        {#if confirming === upgrade.migration}
          <p class="warn">
            The nodes listed would carry on against a database they were not built for, and may
            fail or do the wrong thing until they are replaced.
          </p>
          <div class="tools">
            <button class="btn danger" type="button" onclick={() => set(upgrade.migration)} disabled={busy}>
              Go ahead without stopping them
            </button>
            <button class="btn" type="button" onclick={() => (confirming = null)} disabled={busy}>Cancel</button>
          </div>
        {:else}
          <div class="tools">
            <button class="btn" type="button" onclick={() => (confirming = upgrade.migration)}>
              Let it go ahead now...
            </button>
          </div>
        {/if}
      {/if}
    {/if}
    {#if error}<p class="notice" role="alert" style="border-top: 0; padding-left: 0">{error}</p>{/if}
  </section>
{/each}
