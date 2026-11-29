<script lang="ts">
  import { onMount } from 'svelte'
  import type { NodeKeyResponse, RotateKekResponse } from '$types'
  import ConfirmDialog from '../../components/ConfirmDialog.svelte'
  import SettingsNav from '../../components/SettingsNav.svelte'
  import When from '../../components/When.svelte'
  import { createAction, type Confirmation } from '../../lib/action.svelte'
  import { approveNode, evictNode, getRotation, listNodeKeys, revokeNode, rotateKey, streams } from '../../lib/api'
  import { plural } from '../../lib/format'
  import { polled } from '../../lib/poll.svelte'

  // Secrets are encrypted under one key, and only nodes approved here are given it. This
  // page approves and removes those nodes, and replaces the key.

  const keys = polled(listNodeKeys, { everyMs: 15_000 })
  const list = $derived(keys.data ?? [])

  // Which key version is in use, shown in the heading.
  const current = polled(getRotation, { everyMs: 30_000 })

  const action = createAction()
  let confirming = $state<Confirmation | null>(null)

  // A rotation in progress, as last reported, and whether one finished while this page was
  // open. A rotation on a single node can finish inside the request that starts it, before
  // the stream connects, so the request's own answer counts too.
  let rotation = $state<RotateKekResponse | null>(null)
  let finished = $state<RotateKekResponse | null>(null)
  let source: EventSource | undefined

  // Follows a rotation to its end. The server closes the stream when none is under way.
  // EventSource would reconnect by itself after that, so it is closed here.
  function watch() {
    source?.close()
    let sawActive = false
    source = new EventSource(streams.rotation, { withCredentials: true })
    source.onmessage = (event) => {
      const status = JSON.parse(event.data) as RotateKekResponse
      if (status.phase === 'idle') {
        if (sawActive && rotation) finished = { ...rotation, phase: 'done' }
        rotation = null
        source?.close()
        void current.refresh()
        void keys.refresh()
        return
      }
      sawActive = true
      rotation = status
    }
    source.onerror = () => source?.close()
  }

  onMount(() => {
    watch()
    return () => source?.close()
  })

  const marks: Record<string, { label: string; mark: string }> = {
    approved: { label: 'Approved', mark: 'ok' },
    pending: { label: 'Pending', mark: 'q' },
    evicted: { label: 'Evicted', mark: 'off' },
  }
  const mark = (key: NodeKeyResponse) => marks[key.status] ?? { label: key.status, mark: 'q' }

  const phases: Record<string, string> = {
    distributing: 'Giving the new key to the approved nodes',
    rewrapping: 'Re-encrypting secrets under the new key',
  }

  function ask(confirmation: Confirmation) {
    confirming = confirmation
  }

  const afterChange = async () => {
    await keys.refresh()
  }

  const approve = (key: NodeKeyResponse) =>
    action.run(async () => {
      await approveNode(key.nodeId)
      await afterChange()
    })

  const askRevoke = (key: NodeKeyResponse) =>
    ask({
      title: 'Revoke this node?',
      message:
        'The node is given no further keys. It still holds the current one, so replace the key afterwards to shut it out of the secrets.',
      label: 'Revoke',
      run: async () => {
        await revokeNode(key.nodeId)
        await afterChange()
      },
    })

  const askEvict = (key: NodeKeyResponse) =>
    ask({
      title: 'Evict this node?',
      message:
        'Use this only for a node that is gone for good. It is dropped from the set a key replacement waits for, so a dead node cannot hold one up.',
      label: 'Evict',
      run: async () => {
        await evictNode(key.nodeId)
        await afterChange()
      },
    })

  const askRotate = () =>
    ask({
      title: 'Replace the encryption key?',
      message:
        'Every secret is re-encrypted under a new key, and any revoked node is shut out. It cannot be undone. Jobs keep running meanwhile.',
      label: 'Replace key',
      run: async () => {
        finished = null
        const started = await rotateKey()
        if (started.phase === 'done') finished = started
        else rotation = started
        watch()
        await current.refresh()
      },
    })

  async function confirm() {
    const pending = confirming
    if (pending && (await action.run(pending.run))) confirming = null
  }

  const percent = (value: number, total: number) => (total > 0 ? Math.round((value / total) * 100) : 100)
</script>

{#snippet meter(label: string, value: number, total: number, active: boolean)}
  <div class="meter" class:active>
    <div class="line"><span>{label}</span><span class="m">{value} of {total}</span></div>
    <div class="track" role="progressbar" aria-label={label} aria-valuemin="0" aria-valuemax={total} aria-valuenow={value}>
      <div class="fill" style:width="{percent(value, total)}%"></div>
    </div>
  </div>
{/snippet}

<SettingsNav current="keyholders" />

<section class="fg panel">
  <div class="gh">
    <h2>
      Encryption key
      {#if current.data?.activeVersion != null}
        <span class="dim" style="margin-left: 10px; font: 400 13px 'Inter Variable', Inter, sans-serif">
          version <span class="m">{current.data.activeVersion}</span> in use
        </span>
      {/if}
    </h2>
    <button class="btn" type="button" onclick={askRotate} disabled={action.busy || rotation !== null}>
      Replace key
    </button>
  </div>
  <p class="lead" style="padding-bottom: 16px">
    Secrets are encrypted under one key, held only in the memory of approved nodes. Replacing it gives
    every approved node a new key and re-encrypts all secrets. Do it after revoking a node.
  </p>

  {#if rotation}
    <div class="progress" style="border-top: 1px solid var(--hair)">
      <h3>Replacing with version {rotation.targetVersion}: {phases[rotation.phase] ?? rotation.phase}</h3>
      {@render meter('Nodes holding the new key', rotation.nodesAcked, rotation.nodesTotal, rotation.phase === 'distributing')}
      {@render meter('Secrets re-encrypted', rotation.secretsRewrapped, rotation.secretsTotal, rotation.phase === 'rewrapping')}
      <div class="hint">It finishes once every approved node has the new key. It keeps going if you leave this page.</div>
    </div>
  {:else if finished}
    <p class="done-note" role="status" style="border-top: 1px solid var(--hair)">
      <span class="st"><i class="nd ok"></i>Key replaced with version {finished.targetVersion}.</span>
      {plural(finished.secretsTotal, 'secret')} re-encrypted.
    </p>
  {/if}
  {#if action.error && !confirming}<p class="notice" role="alert">{action.error}</p>{/if}
</section>

<section class="fg panel">
  <div class="gh">
    <h2>Nodes</h2>
    {#if keys.data}<span class="dim" style="font-size: 14px">{plural(list.length, 'node')}</span>{/if}
  </div>
  <p class="lead" style="padding-bottom: 16px">
    A node that joins registers as pending. Approve it only after checking its fingerprint against the
    one the node itself prints, since approval lets it read every secret.
  </p>
  {#if keys.error}<p class="notice" role="alert">Could not load nodes: {keys.error}</p>{/if}

  {#if list.length > 0}
    <div class="scroll">
      <div class="t-keyholders" role="table" aria-label="Nodes">
        <div class="tr head" role="row">
          <span role="columnheader">Node</span>
          <span role="columnheader">Identity key</span>
          <span role="columnheader">Fingerprint</span>
          <span role="columnheader">Status</span>
          <span role="columnheader">Approved</span>
          <span role="columnheader" class="sr">Actions</span>
        </div>
        {#each list as key (`${key.nodeId}:${key.keyVersion}`)}
          <div class="tr" class:dis={key.status === 'evicted'} role="row">
            <span class="m" role="cell">{key.nodeId}</span>
            <span class="m" role="cell">v{key.keyVersion}</span>
            <span class="m dim" role="cell" title={key.publicKey}>{key.publicKey.slice(0, 16)}...</span>
            <span class="st" role="cell"><i class="nd {mark(key).mark}"></i>{mark(key).label}</span>
            <span class="m" role="cell"><When at={key.approvedAt} /></span>
            <span class="rowacts" role="cell">
              {#if key.status === 'approved'}
                <button class="btn small danger" type="button" onclick={() => askRevoke(key)}>Revoke</button>
              {:else}
                <button class="btn small" type="button" onclick={() => approve(key)} disabled={action.busy}>Approve</button>
              {/if}
              {#if key.status !== 'evicted'}
                <button class="btn small" type="button" onclick={() => askEvict(key)}>Evict</button>
              {/if}
            </span>
          </div>
        {/each}
      </div>
    </div>
  {:else if keys.loaded && !keys.error}
    <div class="empty" style="padding: 32px 24px 44px; border-top: 1px solid var(--hair)">
      <p>No node has registered a key yet.</p>
    </div>
  {:else if !keys.loaded}
    <div class="empty" style="padding: 32px 24px 44px"><p>Loading nodes</p></div>
  {/if}
</section>

<ConfirmDialog
  bind:open={() => confirming !== null, (open) => !open && (confirming = null)}
  title={confirming?.title ?? ''}
  message={(confirming?.message ?? '') + (action.error && confirming ? ` Failed: ${action.error}` : '')}
  confirmLabel={confirming?.label ?? ''}
  busy={action.busy}
  onconfirm={confirm}
/>
