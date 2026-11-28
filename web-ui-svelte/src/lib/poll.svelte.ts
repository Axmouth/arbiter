import { errorMessage } from './api'

// Loads data for a page and keeps it fresh by asking again on an interval.
//
// Call it while a component is being set up. The fetcher runs inside an effect, so any
// reactive value it reads before its first await (a filter, an id) triggers a reload when it
// changes. Until the reload arrives the previous data stays in place, so a filter change does
// not blank the page.
//
// Nothing is fetched while the tab is hidden; the next tick after it becomes visible catches
// up. A failed request keeps the last good data and reports the error beside it.
export function polled<T>(fetcher: () => Promise<T>, intervalMs = 5000) {
  let data = $state.raw<T | undefined>(undefined)
  let error = $state<string | null>(null)
  let loaded = $state(false)
  let refreshNow: () => Promise<void> = async () => {}

  $effect(() => {
    let stopped = false
    let timer: ReturnType<typeof setTimeout> | undefined

    const run = async (): Promise<void> => {
      clearTimeout(timer)
      if (!document.hidden || !loaded) {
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
      if (intervalMs > 0) timer = setTimeout(run, intervalMs)
    }

    refreshNow = run
    void run()

    return () => {
      stopped = true
      clearTimeout(timer)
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
