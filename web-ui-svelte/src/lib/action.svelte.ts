import { errorMessage } from './api'

// Runs the request behind a button and tracks it: whether it is under way (so the button can
// be disabled) and what went wrong if it failed (so the page can say so next to the button).
// One per page is enough when only one request at a time makes sense.
export function createAction() {
  let busy = $state(false)
  let error = $state<string | null>(null)

  return {
    get busy() {
      return busy
    },
    get error() {
      return error
    },
    // Returns true if the request succeeded.
    async run(request: () => Promise<unknown>): Promise<boolean> {
      busy = true
      error = null
      try {
        await request()
        return true
      } catch (e) {
        error = errorMessage(e)
        return false
      } finally {
        busy = false
      }
    },
  }
}

// What a confirmation dialog asks, and what happens on yes.
export interface Confirmation {
  title: string
  message: string
  label: string
  run: () => Promise<unknown>
}
