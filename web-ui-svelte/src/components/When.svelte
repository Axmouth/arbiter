<script lang="ts">
  import { formatFullTime, formatTime } from '../lib/format'

  // A timestamp shown compactly, with the full date and time on hover. A missing time is "-".
  let { at }: { at: string | null | undefined } = $props()
</script>

{#if at}
  <time datetime={at} title={formatFullTime(at)}>{formatTime(at)}</time>
{:else}
  -
{/if}
