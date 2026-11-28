import { errorMessage } from './api'

// Loads data for a page and keeps it fresh.
//
// Call it while a component is being set up. The fetcher runs inside an effect, so any
// reactive value it reads before its first await (a filter, an id) triggers a reload when it
// changes. Until the reload arrives the previous data stays in place, so a change does not
// blank the page.
//
// Freshness comes from two sources:
//   - "stream": a server-sent event stream that sends a "change" event when the data may be
//     out of date. Events arriving close together cause one reload.
//   - "everyMs": a timer. With a stream it is only a backstop, for a dropped connection or a
//     missed event, and can be long. Without one it is the only refresh.
//
// Nothing is fetched on the timer while the tab is hidden. A failed request keeps the last
// good data and reports the error beside it.

const CHANGE_DEBOUNCE_MS = 300

export function polled<T>(
  fetcher: () => Promise<T>,
  options: { everyMs?: number; stream?: string } = {},
) {
  const everyMs = options.everyMs ?? (options.stream ? 60_000 : 5000)

  let data = $state.raw<T | undefined>(undefined)
  let error = $state<string | null>(null)
  let loaded = $state(false)
  let refreshNow: () => Promise<void> = async () => {}

  $effect(() => {
    let stopped = false
    let timer: ReturnType<typeof setTimeout> | undefined

    const run = async (onTimer = false): Promise<void> => {
      clearTimeout(timer)
      if (!onTimer || !document.hidden || !loaded) {
        try {
          const next = await fetcher()
          if (stopped) return
          data = next
          error = null
        } catch (e) {
          if (stopped) return
          error = errorMessage(e)
        }
        loaded = true
      }
      if (everyMs > 0) timer = setTimeout(() => void run(true), everyMs)
    }

    refreshNow = () => run()
    void run()

    return () => {
      stopped = true
      clearTimeout(timer)
    }
  })

  // The stream is kept apart from the effect above, so a filter change reloads the data
  // without reconnecting. The browser reconnects a dropped stream by itself.
  $effect(() => {
    if (!options.stream) return
    const source = new EventSource(options.stream, { withCredentials: true })
    let debounce: ReturnType<typeof setTimeout> | undefined
    source.addEventListener('change', () => {
      clearTimeout(debounce)
      debounce = setTimeout(() => void refreshNow(), CHANGE_DEBOUNCE_MS)
    })
    return () => {
      clearTimeout(debounce)
      source.close()
    }
  })

  return {
    get data() {
      return data
    },
    get error() {
      return error
    },
    // False until the first request has finished, whether it succeeded or not.
    get loaded() {
      return loaded
    },
    refresh: () => refreshNow(),
  }
}
