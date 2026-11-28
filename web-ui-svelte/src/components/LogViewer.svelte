<script lang="ts">
  import { tick, untrack } from 'svelte'
  import '../theme/log.css'
  import { formatCount } from '../lib/format'

  // Shows one stream of run output.
  //
  // A long log opens collapsed to its first and last lines, which is where the cause of a
  // failure usually is, and both fit in the box without scrolling. The hidden middle is revealed
  // on request, in steps when it is large, so the page never has to render a whole huge log.
  //
  // While a run is live the view follows new lines, until the reader scrolls up.

  let {
    text,
    live = false,
    label,
    filename,
    emptyText = 'No output',
  }: {
    text: string
    live?: boolean
    label: string
    filename: string
    emptyText?: string
  } = $props()

  const HEAD = 6 // lines shown at the start of a collapsed log
  const TAIL = 10 // lines shown at the end of a collapsed log
  const COLLAPSE_OVER = 60 // a log up to this many lines is shown in full
  const REVEAL_ALL_UP_TO = 5000 // a hidden part up to this size is revealed in one step
  const STEP = 1000 // lines revealed per step when the hidden part is larger
  const LIVE_WINDOW = 3000 // most lines kept on screen while following a live run
  const END_SLACK_PX = 24 // how close to the bottom still counts as "at the end"

  // Windows programs end lines with a carriage return and a line feed. Both forms are split
  // the same way, so no stray carriage return is left on a line.
  const lines = $derived(text === '' ? [] : text.replace(/\r?\n$/, '').split(/\r?\n/))
  const total = $derived(lines.length)

  // Two ranges are visible: [0, headEnd) and [tailStart, total). They are absolute line
  // indexes, so lines arriving on a live run extend the tail without moving what is on screen.
  const collapsedAtStart = untrack(() => total > COLLAPSE_OVER)
  let headEnd = $state(collapsedAtStart ? HEAD : 0)
  let tailStart = $state(collapsedAtStart ? untrack(() => total) - TAIL : 0)

  const head = $derived(lines.slice(0, Math.min(headEnd, tailStart)))
  const tail = $derived(lines.slice(tailStart))
  const hidden = $derived(Math.max(0, tailStart - headEnd))

  let box = $state<HTMLDivElement>()
  // True while the view is at the end of the log. It starts true so that a run which goes
  // live after the viewer opened (queued, then running) is followed from its first line.
  let follow = $state(true)
  let wrap = $state(false)
  let copyState = $state<'idle' | 'done' | 'failed'>('idle')

  const status = $derived.by(() => {
    if (total === 0) return emptyText
    const count = `${formatCount(total)} ${total === 1 ? 'line' : 'lines'}`
    if (live) return follow ? `Live, ${count}, following new output` : `Live, ${count}. Scrolled up, not following`
    if (hidden > 0) {
      return `Showing the first ${formatCount(head.length)} and last ${formatCount(tail.length)} of ${count}`
    }
    return `All ${count}`
  })

  // Keeps the newest line in view while following.
  $effect(() => {
    void total
    if (live && follow && box) box.scrollTop = box.scrollHeight
  })

  // Bounds the rendered tail on a long live run. Skipped while the reader has scrolled up, so
  // lines they are reading are never taken away.
  $effect(() => {
    if (live && follow && total - tailStart > LIVE_WINDOW) {
      headEnd = Math.max(headEnd, HEAD)
      tailStart = total - (LIVE_WINDOW - STEP)
    }
  })

  function onscroll() {
    if (!box) return
    follow = box.scrollHeight - box.scrollTop - box.clientHeight < END_SLACK_PX
  }

  function jumpToEnd() {
    follow = true
    if (box) box.scrollTop = box.scrollHeight
  }

  function revealAll() {
    tailStart = headEnd
  }

  function revealNext() {
    headEnd = Math.min(headEnd + STEP, tailStart)
  }

  // Lines are inserted above the reader's position, so the scroll offset is moved by the
  // inserted height to keep the same lines in view.
  async function revealPrevious() {
    const before = box?.scrollHeight ?? 0
    tailStart = Math.max(tailStart - STEP, headEnd)
    await tick()
    if (box) box.scrollTop += box.scrollHeight - before
  }

  async function copy() {
    try {
      await navigator.clipboard.writeText(text)
      copyState = 'done'
    } catch {
      copyState = 'failed'
    }
    setTimeout(() => (copyState = 'idle'), 1600)
  }

  function download() {
    const url = URL.createObjectURL(new Blob([text], { type: 'text/plain' }))
    const link = document.createElement('a')
    link.href = url
    link.download = filename
    link.click()
    URL.revokeObjectURL(url)
  }
</script>

<div class="logbar">
  <span class="status">
    {#if live}<i class="nd run"></i>{/if}
    {status}
  </span>
  <div class="tools">
    <button class="btn small" type="button" onclick={jumpToEnd} disabled={total === 0}>Jump to end</button>
    <button class="btn small" type="button" aria-pressed={wrap} onclick={() => (wrap = !wrap)}>
      {wrap ? 'Unwrap lines' : 'Wrap lines'}
    </button>
    <button class="btn small" type="button" onclick={copy} disabled={total === 0}>
      {copyState === 'done' ? 'Copied' : copyState === 'failed' ? 'Copy failed' : 'Copy'}
    </button>
    <button class="btn small" type="button" onclick={download} disabled={total === 0}>Download</button>
  </div>
</div>

<!-- The box takes keyboard focus so it can be scrolled with the keyboard. -->
<!-- svelte-ignore a11y_no_noninteractive_tabindex -->
<div
  class="log"
  class:wrap
  bind:this={box}
  {onscroll}
  tabindex="0"
  role="region"
  aria-label={label}
  style:--nw="max(60px, {String(total).length + 3}ch)"
>
  {#if total === 0}
    <div class="lognote">{emptyText}</div>
  {:else}
    {#each head as line, i (i)}
      <div class="ll"><span class="n">{i + 1}</span><span>{line}</span></div>
    {/each}
    {#if hidden > 0}
      <div class="lgap">
        {#if hidden <= REVEAL_ALL_UP_TO}
          <button type="button" onclick={revealAll}>Show {formatCount(hidden)} hidden lines</button>
        {:else}
          <span>{formatCount(hidden)} lines hidden</span>
          <button type="button" onclick={revealNext}>Show next {formatCount(STEP)}</button>
          <button type="button" onclick={revealPrevious}>Show previous {formatCount(STEP)}</button>
        {/if}
      </div>
    {/if}
    {#each tail as line, i (tailStart + i)}
      <div class="ll"><span class="n">{tailStart + i + 1}</span><span>{line}</span></div>
    {/each}
  {/if}
</div>
