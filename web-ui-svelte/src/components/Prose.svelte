<script lang="ts">
  // Text taken from the API description, where names are wrapped in backticks. Those spans
  // are shown as inline code; everything else is plain text. No other markup is interpreted.
  let { text }: { text: string } = $props()

  // Splitting on a capture group puts the code spans at the odd positions.
  const parts = $derived(text.split(/`([^`]+)`/))
</script>

{#each parts as part, i (i)}{#if i % 2 === 1}<code>{part}</code>{:else}{part}{/if}{/each}
