import type { User } from '$types'
import { me } from './api'

// The signed-in user, shared by the header and by pages that show or hide things by role.
//
// The server enforces every permission itself. What is derived here only decides what the
// interface offers, so that a user is not shown controls that would be refused.

export const session = $state<{ user: User | null }>({ user: null })

// Loads the user after a page load or a sign-in. A failure leaves the user unknown; a 401 has
// already sent the app to the sign-in page inside the API client.
export function loadSession() {
  me()
    .then((user) => {
      session.user = user
    })
    .catch(() => {})
}

export function clearSession() {
  session.user = null
}

// Admins manage users. Within a tenant they see only that tenant.
export function isAdmin(): boolean {
  return session.user?.role === 'admin'
}

// An admin that belongs to no tenant. Only this account may create secrets and tenants,
// rotate the encryption key, and manage which nodes hold it.
export function isSystemAdmin(): boolean {
  return isAdmin() && session.user?.tenantId == null
}
