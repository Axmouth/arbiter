<script lang="ts">
  import type { JobRunState } from '$types'
  import { runStates } from '../lib/format'

  // The mark and label for a run state. With label false only the mark is drawn, and the
  // state name is given to assistive technology instead.
  let { state, label = true }: { state: JobRunState; label?: boolean } = $props()
</script>

{#if label}
  <span class="st"><i class="nd {runStates[state].mark}"></i>{runStates[state].label}</span>
{:else}
  <i class="nd {runStates[state].mark}" role="img" aria-label={runStates[state].label}></i>
{/if}
