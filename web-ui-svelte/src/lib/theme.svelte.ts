export type Theme = 'dark' | 'light'

const STORAGE_KEY = 'arbiter-theme'

// index.html sets data-theme before first paint (stored choice, else the system preference).
const initial: Theme = document.documentElement.dataset.theme === 'light' ? 'light' : 'dark'

export const theme = $state({ current: initial })

export function toggleTheme() {
  theme.current = theme.current === 'dark' ? 'light' : 'dark'
  document.documentElement.dataset.theme = theme.current
  try {
    localStorage.setItem(STORAGE_KEY, theme.current)
  } catch {
    // Storage can be unavailable (private windows, blocked site data). The switch still
    // applies for this page load.
  }
}
