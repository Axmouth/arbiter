<script lang="ts" generics="T extends string">
  // A single-choice dropdown that looks the same in every browser and theme. A native
  // <select> would be less code, but its open list is drawn by the system and ignores the theme.

  let {
    options,
    value = $bindable(),
    label,
    id,
    width,
    onchange,
  }: {
    options: { value: T; label: string }[]
    value: T
    // Accessible name, read together with the current choice.
    label: string
    id?: string
    width?: string
    onchange?: (value: T) => void
  } = $props()

  let details = $state<HTMLDetailsElement>()

  const current = $derived(options.find((option) => option.value === value)?.label ?? '')

  function choose(next: T) {
    if (details) details.open = false
    // Return focus to the field, so keyboard use continues from where the list was opened.
    details?.querySelector('summary')?.focus()
    if (next === value) return
    value = next
    onchange?.(next)
  }

  function onkeydown(event: KeyboardEvent) {
    if (event.key === 'Escape' && details?.open) {
      // Only return focus if it was inside this dropdown, so one Escape does not pull focus
      // away from wherever the reader is.
      const hadFocus = details.contains(document.activeElement)
      details.open = false
      if (hadFocus) details.querySelector('summary')?.focus()
    }
  }

  // Close when focus or a click lands anywhere outside the dropdown.
  function onOutside(event: Event) {
    if (details?.open && event.target instanceof Node && !details.contains(event.target)) {
      details.open = false
    }
  }
</script>

<svelte:document onclick={onOutside} onfocusin={onOutside} {onkeydown} />

<details class="dd" bind:this={details} style:width>
  <summary class="in" {id} aria-label="{label}: {current}"><span>{current}</span></summary>
  <div class="menu" role="listbox" aria-label={label}>
    {#each options as option (option.value)}
      <button
        class="opt"
        class:sel={option.value === value}
        type="button"
        role="option"
        aria-selected={option.value === value}
        onclick={() => choose(option.value)}
      >
        {option.label}
      </button>
    {/each}
  </div>
</details>
