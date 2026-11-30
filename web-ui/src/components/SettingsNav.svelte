<script lang="ts" module>
  export type SettingsTab = 'connections' | 'secrets' | 'alerts' | 'users' | 'tenants' | 'keyholders'
</script>

<script lang="ts">
  import { isAdmin, isSystemAdmin } from '../lib/session.svelte'
  import '../theme/settings.css'

  // The heading and section tabs shared by every Settings page. A tab is offered only to
  // accounts the server will let in; the server checks again on every request.
  let { current }: { current: SettingsTab } = $props()

  const tabs = $derived(
    [
      { id: 'connections', label: 'Connections', show: true },
      { id: 'secrets', label: 'Secrets', show: true },
      { id: 'alerts', label: 'Alerts', show: true },
      { id: 'users', label: 'Users', show: isAdmin() },
      { id: 'tenants', label: 'Tenants', show: isAdmin() },
      { id: 'keyholders', label: 'Keyholders', show: isSystemAdmin() },
    ].filter((tab) => tab.show || tab.id === current),
  )
</script>

<section class="fg">
  <div class="pagehd" style="border-bottom: 0; padding-bottom: 8px">
    <div>
      <h1>Settings</h1>
      <div class="sub">What jobs can reach, who hears when they fail, and who can reach Arbiter</div>
    </div>
  </div>
  <nav class="tabs" aria-label="Settings sections" style="border-bottom: 0">
    {#each tabs as tab (tab.id)}
      <a
        class="tab"
        class:sel={tab.id === current}
        href="/settings/{tab.id}"
        aria-current={tab.id === current ? 'page' : undefined}
      >
        {tab.label}
      </a>
    {/each}
  </nav>
</section>
