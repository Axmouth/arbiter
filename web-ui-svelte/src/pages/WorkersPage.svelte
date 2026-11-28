<script lang="ts">
  import { listWorkers, streams } from '../lib/api'
  import { formatSpan, isOnline } from '../lib/format'
  import { polled } from '../lib/poll.svelte'

  const workers = polled(listWorkers, { stream: streams.workers })

  // Ticks so "4s ago" keeps moving between reloads, and a worker that stops reporting turns
  // offline without waiting for one.
  let now = $state(Date.now())
  $effect(() => {
    const interval = setInterval(() => (now = Date.now()), 1000)
    return () => clearInterval(interval)
  })

  const list = $derived(workers.data ?? [])
  const onlineCount = $derived(list.filter((worker) => isOnline(worker, now)).length)
</script>

<section class="fg">
  <div class="pagehd">
    <div>
      <h1>Workers</h1>
      {#if workers.data}<div class="sub">{onlineCount} of {list.length} online</div>{/if}
    </div>
  </div>
  {#if workers.error}<p class="notice" role="alert">Could not load workers: {workers.error}</p>{/if}

  {#if list.length > 0}
    <div class="scroll">
      <div class="t-workers" role="table" aria-label="Workers">
        <div class="tr head" role="row">
          <span role="columnheader">Display name</span>
          <span role="columnheader">Hostname</span>
          <span role="columnheader">Status</span>
          <span role="columnheader">Last seen</span>
          <span role="columnheader">Restarts</span>
          <span role="columnheader">Version</span>
          <span role="columnheader">Capacity</span>
        </div>
        {#each list as worker (worker.id)}
          {@const online = isOnline(worker, now)}
          <div class="tr" class:dis={!online} role="row">
            <b class="clip" role="cell" title={worker.displayName}>{worker.displayName}</b>
            <span class="m clip" role="cell" title={worker.hostname}>{worker.hostname}</span>
            <span class="st" role="cell"><i class="nd {online ? 'ok' : 'off'}"></i>{online ? 'Online' : 'Offline'}</span>
            <span role="cell">{formatSpan(now - Date.parse(worker.lastSeen))} ago</span>
            <span class="m" role="cell">{worker.restartCount}</span>
            <span class="m" role="cell">{worker.version}</span>
            <span class="m" role="cell">{worker.capacity}</span>
          </div>
        {/each}
      </div>
    </div>
  {:else if workers.loaded && !workers.error}
    <div class="empty">
      <h2>No workers seen recently</h2>
      <p>
        A worker appears here once it starts and reports in. Workers that have been silent for more than
        20 minutes are left out.
      </p>
    </div>
  {:else if !workers.loaded}
    <div class="empty"><p>Loading workers</p></div>
  {/if}
</section>
