<script lang="ts" module>
  export type Section = 'overview' | 'jobs' | 'runs' | 'workers' | 'settings' | 'api'
</script>

<script lang="ts">
  import { onMount } from 'svelte'
  import '../theme/shell.css'
  import { logout } from '../lib/api'
  import { navigate } from '../lib/router.svelte'
  import { clearSession, loadSession, session } from '../lib/session.svelte'
  import { theme, toggleTheme } from '../lib/theme.svelte'

  let { section }: { section: Section | null } = $props()

  const user = $derived(session.user)

  const links: { section: Section; href: string; label: string }[] = [
    { section: 'overview', href: '/', label: 'Overview' },
    { section: 'jobs', href: '/jobs', label: 'Jobs' },
    { section: 'runs', href: '/runs', label: 'Runs' },
    { section: 'workers', href: '/workers', label: 'Workers' },
    { section: 'settings', href: '/settings', label: 'Settings' },
    { section: 'api', href: '/reference', label: 'API' },
  ]

  // The header appears on every signed-in page and is recreated after a sign-in, so this is
  // where the session is loaded.
  onMount(loadSession)

  async function signOut() {
    await logout()
    clearSession()
    navigate('/login')
  }
</script>

<header class="bar">
  <div class="bar-group">
    <a class="brand" href="/">
      <svg width="30" height="30" viewBox="0 0 32 32" fill="none" aria-hidden="true">
        <path stroke="var(--pu)" stroke-width="1.6" d="M16 3l11.3 6.5v13L16 29 4.7 22.5v-13z" />
        <path stroke="var(--cy)" stroke-width="1.6" d="M16 16V7M16 16l7.8 4.5M16 16l-7.8 4.5" />
        <circle fill="var(--tx)" cx="16" cy="16" r="3" />
      </svg>
      Nexus Arbiter
    </a>
    <nav class="nav" aria-label="Main">
      {#each links as link (link.section)}
        <a
          href={link.href}
          class:current={link.section === section}
          aria-current={link.section === section ? 'page' : undefined}
        >
          {link.label}
        </a>
      {/each}
    </nav>
  </div>

  <div class="bar-group end">
    <!-- One icon that shows the current theme: an unlit torch for dark, a lit one for light. -->
    <button
      class="ib"
      type="button"
      onclick={toggleTheme}
      aria-label={theme.current === 'dark'
        ? 'Dark theme is on. Switch to light theme'
        : 'Light theme is on. Switch to dark theme'}
    >
      {#if theme.current === 'dark'}
        <svg width="18" height="18" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">
          <path d="M3 9.7h8.5l4.5-3.4v11.4l-4.5-3.4H3z" />
          <path d="M6 12h2.5" />
        </svg>
      {:else}
        <svg width="18" height="18" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">
          <path fill="currentColor" d="M1.5 9.7h7.5l4.5-3.4v11.4L9 14.3H1.5z" />
          <path stroke-width="2" d="M16.5 12H22M16.2 8.3l4-2.6M16.2 15.7l4 2.6" />
        </svg>
      {/if}
    </button>
    {#if user}
      <span class="who">{user.username} <span class="role">{user.role}</span></span>
      <span class="sep" aria-hidden="true"></span>
    {/if}
    <!-- A quiet text button: signing out is rare, and should not outweigh the name beside it. -->
    <button class="quiet" type="button" onclick={signOut}>Log out</button>
  </div>
</header>
