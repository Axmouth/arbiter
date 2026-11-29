<script lang="ts">
  import { tick } from 'svelte'
  import '../theme/log.css'
  import { formatBytes, formatCount } from '../lib/format'
  import { toLines, type RunLog } from '../lib/runlog.svelte'

  // Shows the output of one run: stdout and stderr together, in the order they were captured,
  // with stderr lines marked.
  //
  // A long log opens collapsed to its first and last lines, which is where the cause of a
  // failure usually is, and both fit in the box without scrolling. The middle is revealed on
  // request, in steps. Some of it may not have been loaded from the server yet; revealing it
  // loads it.
  //
  // While a run is live the view follows new lines, until the reader scrolls up.

  let {
    log,
    live = false,
    label,
    filename,
    emptyText = 'No output',
  }: {
    log: RunLog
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

  // With a gap in what is loaded there are two blocks of lines, the start and the end.
  // Without one they are the same list.
  const startLines = $derived(toLines(log.gap ? log.head : log.tail))
  const endLines = $derived(log.gap ? toLines(log.tail) : startLines)

  // Two ranges are visible: startLines[0, headTo) and endLines[tailFrom, end).
  let headTo = $state(0)
  let tailFrom = $state(0)
  let windowSet = false

  // Chooses the opening view once the first load has finished.
  $effect(() => {
    if (!log.loaded || windowSet) return
    windowSet = true
    if (log.gap || endLines.length > COLLAPSE_OVER) {
      headTo = Math.min(HEAD, startLines.length)
      tailFrom = Math.max(endLines.length - TAIL, log.gap ? 0 : headTo)
    }
  })

  const headShown = $derived(startLines.slice(0, log.gap ? headTo : Math.min(headTo, tailFrom)))
  const tailShown = $derived(endLines.slice(tailFrom))
  // Lines that are loaded but collapsed.
  const hiddenLines = $derived(
    log.gap ? startLines.length - headTo + tailFrom : Math.max(0, tailFrom - headTo),
  )
  const collapsed = $derived(hiddenLines > 0 || log.gap)
  const shownCount = $derived(headShown.length + tailShown.length)

  let box = $state<HTMLDivElement>()
  // True while the view is at the end of the log. It starts true so that a run which goes
  // live after the viewer opened (queued, then running) is followed from its first line.
  let follow = $state(true)
  let wrap = $state(false)
  let copyState = $state<'idle' | 'done' | 'failed'>('idle')

  const status = $derived.by(() => {
    if (!log.loaded) return 'Loading output'
    if (log.error) return `Could not load output: ${log.error}`
    if (log.isEmpty) return emptyText
    if (live) return follow ? 'Live, following new output' : 'Live. Scrolled up, not following'
    if (collapsed) return `Showing the first ${formatCount(headShown.length)} and last ${formatCount(tailShown.length)} lines`
    return `All ${formatCount(shownCount)} ${shownCount === 1 ? 'line' : 'lines'}`
  })

  const hiddenText = $derived.by(() => {
    const parts: string[] = []
    if (hiddenLines > 0) parts.push(`${formatCount(hiddenLines)} lines hidden`)
    if (log.gap) parts.push(`about ${formatBytes(log.unloadedBytes)} not loaded yet`)
    return parts.join(', ')
  })

  // Keeps the newest line in view while following.
  $effect(() => {
    void endLines.length
    void tailShown.at(-1)?.text
    if (live && follow && box) box.scrollTop = box.scrollHeight
  })

  // Bounds the lines on screen during a long live run. Skipped while the reader has scrolled
  // up, so lines they are reading are never taken away.
  $effect(() => {
    if (live && follow && endLines.length - tailFrom > LIVE_WINDOW) {
      if (!log.gap) headTo = Math.max(headTo, Math.min(HEAD, startLines.length))
      tailFrom = endLines.length - (LIVE_WINDOW - STEP)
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
    tailFrom = headTo
  }

  // Loading can join the two blocks into one or lengthen the end block at its front. The
  // end window is therefore remembered as a distance from the end and restored afterwards.
  async function revealNext() {
    const fromEnd = endLines.length - tailFrom
    if (log.gap && headTo >= startLines.length) await log.loadNext()
    tailFrom = endLines.length - fromEnd
    headTo = Math.min(headTo + STEP, log.gap ? startLines.length : tailFrom)
  }

  // Lines are inserted above the reader's position, so the scroll offset is moved by the
  // inserted height to keep the same lines in view.
  async function revealPrevious() {
    const before = box?.scrollHeight ?? 0
    const fromEnd = endLines.length - tailFrom
    if (log.gap && tailFrom === 0) await log.loadPrevious()
    const floor = log.gap ? 0 : headTo
    tailFrom = Math.max(floor, endLines.length - fromEnd - STEP)
    await tick()
    if (box) box.scrollTop += box.scrollHeight - before
  }

  async function copy() {
    try {
      await navigator.clipboard.writeText(await log.fullText())
      copyState = 'done'
    } catch {
      copyState = 'failed'
    }
    setTimeout(() => (copyState = 'idle'), 1600)
  }

  async function download() {
    const url = URL.createObjectURL(new Blob([await log.fullText()], { type: 'text/plain' }))
    const link = document.createElement('a')
    link.href = url
    link.download = filename
    link.click()
    URL.revokeObjectURL(url)
  }

  // Line numbers are known for the start block, and for the end block only when nothing
  // between the two is missing.
  const lastNumber = $derived(log.gap ? headTo : endLines.length)
</script>

<div class="logbar">
  <span class="status">
    {#if live}<i class="nd run"></i>{/if}
    {status}
  </span>
  <div class="tools">
    <button class="btn small" type="button" onclick={jumpToEnd} disabled={log.isEmpty}>Jump to end</button>
    <button class="btn small" type="button" aria-pressed={wrap} onclick={() => (wrap = !wrap)}>
      {wrap ? 'Unwrap lines' : 'Wrap lines'}
    </button>
    <button class="btn small" type="button" onclick={copy} disabled={log.isEmpty}>
      {copyState === 'done' ? 'Copied' : copyState === 'failed' ? 'Copy failed' : 'Copy'}
    </button>
    <button class="btn small" type="button" onclick={download} disabled={log.isEmpty}>Download</button>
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
  style:--nw="max(60px, {String(lastNumber).length + 3}ch)"
>
  {#if log.isEmpty}
    <div class="lognote">{log.loaded ? emptyText : 'Loading output'}</div>
  {:else}
    {#each headShown as line, i (line.key)}
      <div class="ll" class:err={line.stream === 'stderr'}><span class="n">{i + 1}</span><span>{line.text}</span></div>
    {/each}
    {#if collapsed}
      <div class="lgap">
        {#if !log.gap && hiddenLines <= REVEAL_ALL_UP_TO}
          <button type="button" onclick={revealAll}>Show {formatCount(hiddenLines)} hidden lines</button>
        {:else}
          <span>{hiddenText}</span>
          <button type="button" onclick={revealNext} disabled={log.busy}>Show next</button>
          <button type="button" onclick={revealPrevious} disabled={log.busy}>Show previous</button>
        {/if}
      </div>
    {/if}
    {#each tailShown as line, i (line.key)}
      <div class="ll" class:err={line.stream === 'stderr'}>
        <span class="n">{log.gap ? '' : tailFrom + i + 1}</span><span>{line.text}</span>
      </div>
    {/each}
  {/if}
</div>
