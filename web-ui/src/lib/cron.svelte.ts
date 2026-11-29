import { cronPreview } from './api'

// Plain-language descriptions of cron expressions, fetched from the server so they come from
// the same parser the scheduler uses. A description never changes for a given expression, so
// each one is requested once and kept for the life of the page.

const descriptions = $state<Record<string, string>>({})
const requested = new Set<string>()

// Returns the description if it is known, and starts fetching it otherwise. Reading this in
// a template re-renders that spot when the description arrives.
export function cronDescription(expr: string): string | null {
  if (!requested.has(expr)) {
    requested.add(expr)
    cronPreview(expr, 1)
      .then((preview) => (descriptions[expr] = tidy(preview.description)))
      .catch(() => {})
  }
  return descriptions[expr] ?? null
}

// The server phrases descriptions as sentences ("At 01:15."). Dropping the final period lets
// them sit in table cells and beside other text.
export function tidy(description: string): string {
  return description.replace(/\.$/, '')
}
