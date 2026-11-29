<script lang="ts">
  import Board, { type Camera } from './components/Board.svelte'
  import Header, { type Section } from './components/Header.svelte'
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
  import ConnectionsPage from './pages/settings/ConnectionsPage.svelte'
  import KeyholdersPage from './pages/settings/KeyholdersPage.svelte'
  import SecretsPage from './pages/settings/SecretsPage.svelte'
  import TenantsPage from './pages/settings/TenantsPage.svelte'
  import UsersPage from './pages/settings/UsersPage.svelte'
  import WorkersPage from './pages/WorkersPage.svelte'

  type View =
    | { page: 'overview' | 'jobs' | 'job-new' | 'runs' | 'workers' | 'api' | 'login' | 'not-found' }
    | { page: 'connections' | 'secrets' | 'users' | 'tenants' | 'keyholders' }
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
    users: 'settings',
    tenants: 'settings',
    keyholders: 'settings',
    api: 'api',
    login: null,
    'not-found': null,
  }
  const section = $derived(sections[view.page])

  // Each area looks at its own part of the board. Pages that are mostly tables and text use
  // the calm board, so it does not compete with the content.
  const cameras: Record<Section, Camera> = {
    overview: 'overview',
    jobs: 'jobs',
    runs: 'runs',
    workers: 'workers',
    settings: 'workers',
    api: 'jobs',
  }
  const camera = $derived<Camera>(section ? cameras[section] : 'login')
  const calm = $derived(section !== null && section !== 'overview' && section !== 'workers')
</script>

<Board {calm} {camera} />

{#if view.page === 'login'}
  <LoginPage />
{:else}
  <Header {section} />
  <div class="band" class:tall={view.page === 'overview'} aria-hidden="true"></div>
  <main class="wrap">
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
