<script lang="ts">
  import type { ConfigRow } from '../lib/runner'

  // Renders configuration rows as the term/description pairs of a surrounding <dl class="dl">.
  let { rows }: { rows: ConfigRow[] } = $props()
</script>

{#each rows as row (row.label)}
  <dt>{row.label}</dt>
  <dd>
    {#if row.kind === 'tag'}
      <span class="tag">{row.value}</span>
    {:else if row.kind === 'code'}
      <pre class="code">{row.value}</pre>
    {:else}
      <span class:m={row.kind === 'mono'} style="overflow-wrap: anywhere">{row.value}</span>
    {/if}
  </dd>
{/each}
