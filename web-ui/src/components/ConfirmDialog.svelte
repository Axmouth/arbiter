<script lang="ts">
  // Asks for confirmation before an action that cannot be undone. Built on the native
  // <dialog>, which provides the focus trap, Escape to close, and the backdrop.

  let {
    open = $bindable(false),
    title,
    message,
    confirmLabel,
    busy = false,
    onconfirm,
  }: {
    open: boolean
    title: string
    message: string
    confirmLabel: string
    busy?: boolean
    onconfirm: () => void
  } = $props()

  let dialog = $state<HTMLDialogElement>()

  $effect(() => {
    if (!dialog) return
    if (open && !dialog.open) dialog.showModal()
    if (!open && dialog.open) dialog.close()
  })
</script>

<dialog class="dialog" bind:this={dialog} onclose={() => (open = false)} aria-labelledby="confirm-title">
  <h2 id="confirm-title">{title}</h2>
  <p>{message}</p>
  <div class="formfoot">
    <!-- Cancel comes first so it has focus when the dialog opens. -->
    <button class="btn" type="button" onclick={() => (open = false)}>Cancel</button>
    <button class="btn danger" type="button" onclick={onconfirm} disabled={busy}>{confirmLabel}</button>
  </div>
</dialog>
