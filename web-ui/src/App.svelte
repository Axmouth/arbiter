<script lang="ts">
  import Board, { type Camera } from './components/Board.svelte'
  import Header, { type Section } from './components/Header.svelte'
  import UpgradeNotice from './components/UpgradeNotice.svelte'
  import { matchRoute, router } from './lib/router.svelte'
  import ApiDocsPage from './pages/ApiDocsPage.svelte'
  import OverviewPage from './pages/OverviewPage.svelte'
  import JobFormPage from './pages/JobFormPage.svelte'
  import JobPage from './pages/JobPage.svelte'
  import JobsPage from './pages/JobsPage.svelte'
  import LoginPage from './pages/LoginPage.svelte'
  import NotFoundPage from './pages/NotFoundPage.svelte'
  import RunPage from './pages/RunPage.svelte'
  import RunsPage from './pages/RunsPage.svelte'
  import AlertsPage from './pages/settings/AlertsPage.svelte'
  import ConnectionsPage from './pages/settings/ConnectionsPage.svelte'
  import KeyholdersPage from './pages/settings/KeyholdersPage.svelte'
  import SecretsPage from './pages/settings/SecretsPage.svelte'
  import TenantsPage from './pages/settings/TenantsPage.svelte'
  import UsersPage from './pages/settings/UsersPage.svelte'
  import WorkersPage from './pages/WorkersPage.svelte'

  type View =
    | { page: 'overview' | 'jobs' | 'job-new' | 'runs' | 'workers' | 'api' | 'login' | 'not-found' }
    | { page: 'connections' | 'secrets' | 'alerts' | 'users' | 'tenants' | 'keyholders' }
    | { page: 'job' | 'job-edit' | 'run'; id: string }

  // Fixed paths are checked before patterns, so "/jobs/new" is not read as a job id.
  const view = $derived.by<View>(() => {
    const path = router.path.replace(/\/+$/, '') || '/'
    switch (path) {
      case '/':
        return { page: 'overview' }
      case '/jobs':
        return { page: 'jobs' }
      case '/jobs/new':
        return { page: 'job-new' }
      case '/runs':
        return { page: 'runs' }
      case '/workers':
        return { page: 'workers' }
      // Settings opens on its first section.
      case '/settings':
      case '/settings/connections':
        return { page: 'connections' }
      case '/settings/secrets':
        return { page: 'secrets' }
      case '/settings/alerts':
        return { page: 'alerts' }
      case '/settings/users':
        return { page: 'users' }
      case '/settings/tenants':
        return { page: 'tenants' }
      case '/settings/keyholders':
        return { page: 'keyholders' }
      case '/reference':
        return { page: 'api' }
      case '/login':
        return { page: 'login' }
    }
    let match = matchRoute('/jobs/:id/edit', path)
    if (match) return { page: 'job-edit', id: match.id }
    match = matchRoute('/jobs/:id', path)
    if (match) return { page: 'job', id: match.id }
    match = matchRoute('/runs/:id', path)
    if (match) return { page: 'run', id: match.id }
    return { page: 'not-found' }
  })

  const sections: Record<View['page'], Section | null> = {
    overview: 'overview',
    jobs: 'jobs',
    'job-new': 'jobs',
    job: 'jobs',
    'job-edit': 'jobs',
    runs: 'runs',
    run: 'runs',
    workers: 'workers',
    connections: 'settings',
    secrets: 'settings',
    alerts: 'settings',
    users: 'settings',
    tenants: 'settings',
    keyholders: 'settings',
    api: 'api',
    login: null,
    'not-found': null,
  }
  const section = $derived(sections[view.page])

  // Every signed-in page shows the board in the same place and at the same strength, so
  // the background stays put while moving between pages. Only the sign-in screen, which has
  // no page frame and nothing for the board to compete with, shows it differently.
  const camera = $derived<Camera>(section ? 'page' : 'login')
</script>

<Board {camera} />

{#if view.page === 'login'}
  <LoginPage />
{:else}
  <Header {section} />
  <div class="band" aria-hidden="true"></div>
  <main class="wrap">
    <UpgradeNotice />
    {#if view.page === 'overview'}
      <OverviewPage />
    {:else if view.page === 'jobs'}
      <JobsPage />
    {:else if view.page === 'job-new'}
      <JobFormPage />
    {:else if view.page === 'job'}
      {#key view.id}<JobPage id={view.id} />{/key}
    {:else if view.page === 'job-edit'}
      {#key view.id}<JobFormPage id={view.id} />{/key}
    {:else if view.page === 'runs'}
      <RunsPage />
    {:else if view.page === 'run'}
      {#key view.id}<RunPage id={view.id} />{/key}
    {:else if view.page === 'workers'}
      <WorkersPage />
    {:else if view.page === 'connections'}
      <ConnectionsPage />
    {:else if view.page === 'secrets'}
      <SecretsPage />
    {:else if view.page === 'alerts'}
      <AlertsPage />
    {:else if view.page === 'users'}
      <UsersPage />
    {:else if view.page === 'tenants'}
      <TenantsPage />
    {:else if view.page === 'keyholders'}
      <KeyholdersPage />
    {:else if view.page === 'api'}
      <ApiDocsPage />
    {:else}
      <NotFoundPage />
    {/if}
  </main>
{/if}
