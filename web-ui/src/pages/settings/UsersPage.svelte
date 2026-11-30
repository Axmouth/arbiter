<script lang="ts">
  import type { User, UserRole } from '$types'
  import ConfirmDialog from '../../components/ConfirmDialog.svelte'
  import Dropdown from '../../components/Dropdown.svelte'
  import SettingsNav from '../../components/SettingsNav.svelte'
  import When from '../../components/When.svelte'
  import { createAction, type Confirmation } from '../../lib/action.svelte'
  import { createUser, deleteUser, listTenants, listUsers, updateUser } from '../../lib/api'
  import { plural } from '../../lib/format'
  import { polled } from '../../lib/poll.svelte'
  import { queryParam, setQueryParams } from '../../lib/router.svelte'
  import { isAdmin, isSystemAdmin, session } from '../../lib/session.svelte'

  const roles: { value: UserRole; label: string; can: string }[] = [
    { value: 'viewer', label: 'Viewer', can: 'Can look at jobs, runs and workers.' },
    { value: 'operator', label: 'Operator', can: 'Can also create, change and run jobs.' },
    { value: 'admin', label: 'Admin', can: 'Can also manage users.' },
  ]
  const SYSTEM = '' // the tenant choice that means "no tenant"

  const users = polled(listUsers, { everyMs: 30_000 })
  // Tenant names, for showing which tenant a user belongs to. Not being allowed to list them
  // only costs the names.
  const tenants = polled(() => listTenants().catch(() => []), { everyMs: 60_000 })
  const list = $derived([...(users.data ?? [])].sort((a, b) => a.username.localeCompare(b.username)))

  function tenantName(tenantId: string | null): string {
    if (tenantId === null) return 'System'
    return tenants.data?.find((tenant) => tenant.id === tenantId)?.name ?? tenantId.slice(0, 8)
  }

  const action = createAction()
  let confirming = $state<Confirmation | null>(null)

  // The user being edited is named in the address (?edit=<id>).
  const editId = $derived(queryParam('edit'))
  const editing = $derived(list.find((user) => user.id === editId) ?? null)

  let username = $state('')
  let password = $state('')
  let role = $state<UserRole>('viewer')
  let tenantId = $state(SYSTEM)

  function fill(user: User | null) {
    username = user?.username ?? ''
    password = ''
    role = user?.role ?? 'viewer'
    tenantId = user?.tenantId ?? SYSTEM
  }

  let filledFor: string | null | undefined = undefined
  $effect(() => {
    const target = editing?.id ?? null
    if (editId !== null && editing === null) return // the list has not loaded yet
    if (target !== filledFor) {
      filledFor = target
      fill(editing)
    }
  })

  const tenantOptions = $derived([
    { value: SYSTEM, label: 'System (no tenant)' },
    ...(tenants.data ?? []).map((tenant) => ({ value: tenant.id, label: tenant.name })),
  ])
  const roleHelp = $derived(roles.find((r) => r.value === role)?.can ?? '')

  async function save(event: SubmitEvent) {
    event.preventDefault()
    const ok = await action.run(async () => {
      if (editing) {
        // Only what changed is sent. An empty password field leaves the password as it is.
        await updateUser(editing.id, {
          username: username.trim() === editing.username ? null : username.trim(),
          password: password === '' ? null : password,
          role: role === editing.role ? null : role,
        })
      } else {
        await createUser({
          username: username.trim(),
          password,
          role,
          // A tenant admin's new users join that admin's tenant; the server decides.
          tenantId: tenantId === SYSTEM ? null : tenantId,
        })
      }
      await users.refresh()
    })
    if (ok) {
      if (editing) setQueryParams({ edit: null })
      else fill(null)
    }
  }

  function askDelete(user: User) {
    confirming = {
      title: `Delete ${user.username}?`,
      message: 'This account will no longer be able to sign in. This cannot be undone.',
      label: 'Delete user',
      run: async () => {
        await deleteUser(user.id)
        if (editId === user.id) setQueryParams({ edit: null })
        await users.refresh()
      },
    }
  }

  async function confirm() {
    const pending = confirming
    if (pending && (await action.run(pending.run))) confirming = null
  }
</script>

<SettingsNav current="users" />

<div class="cols">
  <section class="fg" style="flex: 999 1 560px; min-width: 0; align-self: flex-start">
    <div class="gh">
      <h2>Users</h2>
      {#if users.data}<span class="dim" style="font-size: 14px">{plural(list.length, 'user')}</span>{/if}
    </div>
    {#if users.error}<p class="notice" role="alert" style="border-top: 0">Could not load users: {users.error}</p>{/if}

    {#if list.length > 0}
      <div class="scroll">
        <div class="t-users" role="table" aria-label="Users">
          <div class="tr head" role="row">
            <span role="columnheader">Username</span>
            <span role="columnheader">Role</span>
            <span role="columnheader">Tenant</span>
            <span role="columnheader">Created</span>
            <span role="columnheader" class="sr">Actions</span>
          </div>
          {#each list as user (user.id)}
            {@const self = user.id === session.user?.id}
            <div class="tr" role="row" style:background={user.id === editId ? 'var(--hair)' : null}>
              <b class="clip" role="cell" title={user.username}>
                {user.username}{#if self}<span class="dim" style="font-weight: 400"> (you)</span>{/if}
              </b>
              <span role="cell">{roles.find((r) => r.value === user.role)?.label ?? user.role}</span>
              <span class="clip" role="cell" class:dim={user.tenantId === null}>{tenantName(user.tenantId)}</span>
              <span class="m" role="cell"><When at={user.createdAt} /></span>
              <span class="rowacts" role="cell">
                <a class="btn small" href="/settings/users?edit={user.id}">Edit</a>
                <button
                  class="btn small danger"
                  type="button"
                  disabled={self}
                  title={self ? 'You cannot delete your own account' : undefined}
                  onclick={() => askDelete(user)}
                >
                  Delete
                </button>
              </span>
            </div>
          {/each}
        </div>
      </div>
    {:else if !users.loaded}
      <div class="empty" style="padding: 32px 24px 44px"><p>Loading users</p></div>
    {/if}
  </section>

  <section class="fg" style="flex: 1 1 320px; min-width: 0; align-self: flex-start">
    <div class="gh"><h2>{editing ? `Edit ${editing.username}` : 'Add a user'}</h2></div>
    {#if session.user && !isAdmin()}
      <!-- Reached by address: the tab is only offered to admins. -->
      <div class="pbody dim" style="font-size: 14px">Only an admin can manage users.</div>
    {:else}
    <form onsubmit={save}>
      <div class="pbody">
        <div class="fld" style="margin-top: 0">
          <label for="user-name">Username</label>
          <input class="in" id="user-name" type="text" autocomplete="off" required bind:value={username} />
        </div>
        <div class="fld">
          <label for="user-password">{editing ? 'New password' : 'Password'}</label>
          <input
            class="in"
            id="user-password"
            type="password"
            autocomplete="new-password"
            required={!editing}
            aria-describedby={editing ? 'user-password-hint' : undefined}
            bind:value={password}
          />
          {#if editing}<div class="hint" id="user-password-hint">Leave empty to keep the current password.</div>{/if}
        </div>
        <div class="fld">
          <span class="lab">Role</span>
          <Dropdown options={roles} bind:value={role} label="Role" />
          <div class="hint">{roleHelp}</div>
        </div>
        {#if !editing && isSystemAdmin()}
          <div class="fld">
            <span class="lab">Tenant</span>
            <Dropdown options={tenantOptions} bind:value={tenantId} label="Tenant" />
            <div class="hint">A user sees only the jobs, secrets and connections of their tenant. It cannot be changed later.</div>
          </div>
        {/if}
      </div>
      {#if action.error && !confirming}<p class="notice" role="alert">{action.error}</p>{/if}
      <div class="formfoot">
        {#if editing}<a class="btn" href="/settings/users">Cancel</a>{/if}
        <button class="btn solid" type="submit" disabled={action.busy}>{editing ? 'Save changes' : 'Add user'}</button>
      </div>
    </form>
    {/if}
  </section>
</div>

<ConfirmDialog
  bind:open={() => confirming !== null, (open) => !open && (confirming = null)}
  title={confirming?.title ?? ''}
  message={(confirming?.message ?? '') + (action.error && confirming ? ` Failed: ${action.error}` : '')}
  confirmLabel={confirming?.label ?? ''}
  busy={action.busy}
  onconfirm={confirm}
/>
