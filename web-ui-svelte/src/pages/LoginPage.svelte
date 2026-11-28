<script lang="ts">
  import { errorMessage, login } from '../lib/api'
  import { navigate } from '../lib/router.svelte'
  import '../theme/login.css'

  let username = $state('')
  let password = $state('')
  let busy = $state(false)
  let error = $state<string | null>(null)

  async function submit(event: SubmitEvent) {
    event.preventDefault()
    busy = true
    error = null
    try {
      await login(username, password)
      navigate('/')
    } catch (e) {
      error = errorMessage(e)
    } finally {
      busy = false
    }
  }
</script>

<main class="login">
  <form class="fg" onsubmit={submit}>
    <svg width="44" height="44" viewBox="0 0 32 32" fill="none" aria-hidden="true">
      <path stroke="var(--pu)" stroke-width="1.6" d="M16 3l11.3 6.5v13L16 29 4.7 22.5v-13z" />
      <path stroke="var(--cy)" stroke-width="1.6" d="M16 16V7M16 16l7.8 4.5M16 16l-7.8 4.5" />
      <circle fill="var(--tx)" cx="16" cy="16" r="3" />
    </svg>
    <h1>Sign in</h1>
    <div class="dim">Nexus Arbiter</div>

    <div class="fld">
      <label for="login-user">Username</label>
      <input class="in" id="login-user" type="text" autocomplete="username" required bind:value={username} />
    </div>
    <div class="fld">
      <label for="login-pass">Password</label>
      <input
        class="in"
        id="login-pass"
        type="password"
        autocomplete="current-password"
        required
        bind:value={password}
      />
    </div>
    {#if error}<p class="hint bad" role="alert">{error}</p>{/if}

    <button class="btn solid" type="submit" disabled={busy}>{busy ? 'Signing in' : 'Sign in'}</button>
  </form>
</main>
