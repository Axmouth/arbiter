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

// Admins and operators may change jobs, runs, secrets and connections inside their scope.
// Viewers may only read. False until the user is known, so controls appear once it is.
export function canWrite(): boolean {
  return session.user?.role === 'admin' || session.user?.role === 'operator'
}

// Admins also manage users. Within a tenant they see only that tenant's.
export function isAdmin(): boolean {
  return session.user?.role === 'admin'
}

// An admin that belongs to no tenant: the platform owner. Only this account may create
// tenants, replace the encryption key, and manage which nodes hold it.
export function isSystemAdmin(): boolean {
  return isAdmin() && session.user?.tenantId == null
}
