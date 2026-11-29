// Minimal client-side routing on the History API. The app has about a dozen routes, each a
// plain path with at most one parameter, so a routing library is not warranted.
//
// The API server answers unknown paths with index.html, so every route also works on a full
// page load, in a new tab, and from a bookmark.

export const router = $state({
  path: window.location.pathname,
  search: window.location.search,
})

function sync() {
  router.path = window.location.pathname
  router.search = window.location.search
}

export function navigate(to: string, options: { replace?: boolean } = {}) {
  const url = new URL(to, window.location.href)
  const samePage = url.pathname === window.location.pathname
  if (options.replace) {
    history.replaceState(null, '', url)
  } else {
    history.pushState(null, '', url)
  }
  sync()
  if (!samePage) window.scrollTo(0, 0)
}

// Query string access for pages that keep filters in the address, which makes a filtered view
// something that can be linked to and returned to with the back button.
export function queryParam(name: string): string | null {
  return new URLSearchParams(router.search).get(name)
}

// Sets or removes (null) query parameters on the current page without adding a history entry.
export function setQueryParams(changes: Record<string, string | null>) {
  const params = new URLSearchParams(router.search)
  for (const [name, value] of Object.entries(changes)) {
    if (value === null) params.delete(name)
    else params.set(name, value)
  }
  const search = params.toString()
  navigate(router.path + (search ? `?${search}` : ''), { replace: true })
}

// Turns clicks on ordinary same-origin links into client-side navigation, so pages use plain
// <a href> and keep the browser's own behavior for new tabs, modifier keys, and downloads.
export function startRouter() {
  window.addEventListener('popstate', sync)

  document.addEventListener('click', (event) => {
    if (event.defaultPrevented || event.button !== 0) return
    if (event.metaKey || event.ctrlKey || event.shiftKey || event.altKey) return
    const target = event.target
    if (!(target instanceof Element)) return
    const link = target.closest('a[href]')
    if (!(link instanceof HTMLAnchorElement)) return
    if (link.target || link.hasAttribute('download')) return
    if (link.origin !== window.location.origin) return
    // Server-owned paths are left to the browser.
    if (/^\/(api|apidoc|swagger-ui)(\/|$)/.test(link.pathname)) return
    // So is a link to an anchor on the current page: the browser scrolls to it, which a
    // history.pushState call would not do. Path and query are unchanged, so the router's
    // own state needs no update.
    const samePage = link.pathname === window.location.pathname && link.search === window.location.search
    if (samePage && link.hash !== '') return
    event.preventDefault()
    navigate(link.pathname + link.search + link.hash)
  })
}

// Matches a path against a pattern such as "/runs/:id". Returns the named parts, or null.
export function matchRoute(pattern: string, path: string): Record<string, string> | null {
  const want = pattern.split('/').filter(Boolean)
  const have = path.split('/').filter(Boolean)
  if (want.length !== have.length) return null
  const params: Record<string, string> = {}
  for (let i = 0; i < want.length; i++) {
    if (want[i].startsWith(':')) {
      params[want[i].slice(1)] = decodeURIComponent(have[i])
    } else if (want[i] !== have[i]) {
      return null
    }
  }
  return params
}
