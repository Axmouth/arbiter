import type { LogChunk, LogSize, LogStream } from '$types'
import { errorMessage, getRunLogs } from './api'

// The output of one run, as far as it has been loaded.
//
// The server stores output as numbered chunks, with stdout and stderr interleaved in the
// order they were captured. A long log is not loaded whole: the page loads its start and its
// end, and fills in the middle only when asked. So what is held here is either one block
// (everything from some point to the end) or two blocks with a gap between them.

const TAIL_CHUNKS = 200 // chunks loaded from the end at first
const HEAD_CHUNKS = 20 // chunks loaded from the start at first, when the tail does not reach it
const PAGE_CHUNKS = 500 // chunks loaded per step when filling the gap
const EXPORT_CHUNKS = 5000 // chunks per request when reading a whole log; the server's maximum

export interface LogLine {
  key: string
  stream: LogStream
  text: string
}

// Rebuilds lines from chunks. A chunk can end in the middle of a line, and the two streams
// are interleaved, so each stream keeps its own unfinished line until its next chunk arrives.
export function toLines(chunks: LogChunk[]): LogLine[] {
  const lines: LogLine[] = []
  const unfinished: Partial<Record<LogStream, LogLine>> = {}

  for (const chunk of chunks) {
    const parts = chunk.content.split('\n')
    parts.forEach((part, i) => {
      const isLast = i === parts.length - 1
      let line = i === 0 ? unfinished[chunk.stream] : undefined
      if (line) {
        line.text += part
      } else if (!(isLast && part === '')) {
        // An empty last part only means the chunk ended on a line break.
        line = { key: `${chunk.seq}:${i}`, stream: chunk.stream, text: part }
        lines.push(line)
      }
      // A part followed by a line break is finished. The last part stays open, unless the
      // chunk ended on a line break.
      unfinished[chunk.stream] = isLast && !(part === '' && i > 0) ? line : undefined
    })
  }

  // Windows programs end lines with a carriage return and a line feed.
  for (const line of lines) {
    if (line.text.endsWith('\r')) line.text = line.text.slice(0, -1)
  }
  return lines
}

const byteLength = (chunks: LogChunk[]) =>
  chunks.reduce((sum, chunk) => sum + new TextEncoder().encode(chunk.content).length, 0)

export class RunLog {
  // Chunks from the start of the log. Empty unless there is a gap.
  head = $state.raw<LogChunk[]>([])
  // Chunks up to the end of the log. Without a gap, this is everything loaded.
  tail = $state.raw<LogChunk[]>([])
  // True while chunks between head and tail have not been loaded.
  gap = $state(false)
  loaded = $state(false)
  busy = $state(false)
  error = $state<string | null>(null)

  private totalBytes = $state(0)
  private loadedBytes = $state(0)

  constructor(readonly runId: string) {}

  // The newest chunk held, for asking the server only for what comes after it.
  get lastSeq(): number | null {
    return this.tail.at(-1)?.seq ?? null
  }

  get isEmpty(): boolean {
    return this.tail.length === 0
  }

  // Roughly how much output sits in the gap.
  get unloadedBytes(): number {
    return this.gap ? Math.max(0, this.totalBytes - this.loadedBytes) : 0
  }

  private noteSize(size: LogSize) {
    this.totalBytes = size.totalBytes
    this.loadedBytes = byteLength(this.head) + byteLength(this.tail)
  }

  // Loads the end of the log and, if that does not reach the beginning, its start as well.
  async load() {
    this.busy = true
    try {
      const end = await getRunLogs(this.runId, { limit: TAIL_CHUNKS })
      this.tail = end.chunks
      this.head = []
      this.gap = false

      const first = end.chunks[0]
      if (first && first.seq > 0) {
        // "after: -1" reads from the first chunk, whose number is 0.
        const start = await getRunLogs(this.runId, { after: -1, limit: HEAD_CHUNKS })
        const before = start.chunks.filter((chunk) => chunk.seq < first.seq)
        if (before.length < start.chunks.length || start.chunks.length < HEAD_CHUNKS) {
          // The two reads met, so there is no gap after all.
          this.tail = [...before, ...end.chunks]
        } else {
          this.head = before
          this.gap = true
        }
      }
      this.noteSize(end.size)
      this.error = null
    } catch (e) {
      this.error = errorMessage(e)
    } finally {
      this.loaded = true
      this.busy = false
    }
  }

  // Adds chunks that arrived on the live stream. Anything already held is ignored.
  append(chunks: LogChunk[]) {
    const last = this.lastSeq ?? -1
    const fresh = chunks.filter((chunk) => chunk.seq > last)
    if (fresh.length === 0) return
    this.tail = [...this.tail, ...fresh]
    const bytes = byteLength(fresh)
    this.totalBytes += bytes
    this.loadedBytes += bytes
  }

  // A retry starts a new attempt with its own, empty log.
  reset() {
    this.head = []
    this.tail = []
    this.gap = false
    this.totalBytes = 0
    this.loadedBytes = 0
  }

  // Loads the next chunks after the head block.
  async loadNext() {
    const lastHead = this.head.at(-1)
    const firstTail = this.tail[0]
    if (!this.gap || !lastHead || !firstTail) return
    await this.fill(async () => {
      const page = await getRunLogs(this.runId, { after: lastHead.seq, limit: PAGE_CHUNKS })
      const between = page.chunks.filter((chunk) => chunk.seq < firstTail.seq)
      const met = between.length < page.chunks.length || page.chunks.length < PAGE_CHUNKS
      if (met) this.close([...this.head, ...between, ...this.tail])
      else this.head = [...this.head, ...between]
      return page.size
    })
  }

  // Loads the chunks just before the tail block.
  async loadPrevious() {
    const lastHead = this.head.at(-1)
    const firstTail = this.tail[0]
    if (!this.gap || !lastHead || !firstTail) return
    await this.fill(async () => {
      const page = await getRunLogs(this.runId, { before: firstTail.seq, limit: PAGE_CHUNKS })
      const between = page.chunks.filter((chunk) => chunk.seq > lastHead.seq)
      const met = between.length < page.chunks.length || page.chunks.length < PAGE_CHUNKS
      if (met) this.close([...this.head, ...between, ...this.tail])
      else this.tail = [...between, ...this.tail]
      return page.size
    })
  }

  private close(all: LogChunk[]) {
    this.tail = all
    this.head = []
    this.gap = false
  }

  private async fill(step: () => Promise<LogSize>) {
    this.busy = true
    try {
      this.noteSize(await step())
      this.error = null
    } catch (e) {
      this.error = errorMessage(e)
    } finally {
      this.busy = false
    }
  }

  // The whole log as text, for copying and downloading. Reads the server again from the
  // start when part of the log is not loaded, without changing what is shown.
  async fullText(): Promise<string> {
    let chunks = this.tail
    if (this.gap) {
      chunks = []
      let after = -1
      for (;;) {
        const page = await getRunLogs(this.runId, { after, limit: EXPORT_CHUNKS })
        chunks.push(...page.chunks)
        if (page.chunks.length < EXPORT_CHUNKS) break
        after = page.chunks[page.chunks.length - 1].seq
      }
    }
    return toLines(chunks)
      .map((line) => line.text)
      .join('\n')
  }
}
