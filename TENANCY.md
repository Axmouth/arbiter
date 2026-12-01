# Tenancy: model, roles, and enforcement

Status: design (in progress). Tracks FOLLOWUPS section 14.

## 1. The model: scope x level

Access has two orthogonal dimensions, and we encode them separately (the old flat role
enum conflated them):

- **Scope** = which data you can touch. Encoded as the user's `tenant_id`:
  `NULL` = system (all tenants, platform-wide), `Some(x)` = only tenant x.
- **Level** = what you can do within that scope. Encoded as the `role`:
  `Admin` / `Operator` / `Viewer`. (The old `Tenant` role is removed, it was a scope
  pretending to be a level.)

Effective access = scope x level:

| user | tenant_id | role | can do |
|---|---|---|---|
| System Admin | NULL | Admin | everything, all tenants, manage tenants + users (platform owner) |
| System Operator | NULL | Operator | run/cancel/manage jobs across all tenants (platform support) |
| System Viewer | NULL | Viewer | read-only across all tenants |
| Tenant Admin | X | Admin | manage tenant X fully (its users, jobs, secrets, configs), not other tenants, not the platform |
| Tenant Operator | X | Operator | create/run/cancel jobs + manage secrets/configs in X, not X's users/settings |
| Tenant Viewer | X | Viewer | read-only within X |

## 2. Resource ownership

- A `tenants` table (`id`, `name`, `created_at`) with a seeded **default** tenant
  (a fixed well-known id).
- **Tenant-owned (NOT NULL `tenant_id`, defaults to the default tenant):** jobs, secrets,
  shared configs (pgsql/mysql). Runs derive their tenant from their job. Env vars inherit
  from their job. Every such row always lives in exactly one tenant.
- **Users (`tenant_id` nullable):** `NULL` = system-scope, otherwise the user's tenant.
- Name uniqueness becomes **per tenant** rather than global (jobs, secrets): two tenants
  may each have a `db-pass` secret or a `nightly` job. (Applied in the scoping increment.)

## 3. Enforcement

Scoping lives in the **store queries**, not only in the API, so it cannot be bypassed:

- The API derives the caller's scope from their JWT (their `tenant_id` + role).
- List/get for jobs/runs/secrets/configs take a **tenant scope**: `None` for a system
  caller (sees all), `Some(x)` for a tenant caller (restricted to x). Writes stamp the
  caller's tenant.
- **Secret isolation (SECRETS.md I7):** `resolve_secret` checks the requesting job's tenant
  against the secret's tenant and refuses a mismatch (fail closed). A job may only resolve
  secrets in its own tenant.
- A tenant caller cannot escalate scope (cannot pass a tenant other than their own).

**Level** is enforced in the API, by extractors in `api/src/auth/jwt.rs` that refuse a
request before its handler runs:

| action | who |
|---|---|
| read jobs, runs, run output, workers, secret names, connections, alerts and their deliveries | any signed-in user, inside their scope |
| create / edit / delete / enable / disable / run a job, set its env; cancel a run; create / delete a secret; create / edit / delete a connection; create / edit / delete / test an alert | Admin or Operator (`WriterRequired`), inside their scope |
| list / create / edit / delete users | Admin (`AdminRequired`); a tenant admin reaches only its own tenant's users |
| list tenants | Admin; a tenant admin sees only its own |
| create a tenant; node keys; replace the encryption key | system Admin |
| read runtime settings | any system user |
| write a runtime setting; prune run history | system Admin (`SystemAdminRequired`) |
| list the cluster's nodes and waiting upgrades | any signed-in user |
| let a waiting upgrade go ahead over running older nodes | system Admin (`SystemAdminRequired`) |

Notes on the table:

- A refused level answers 403. Something outside the caller's scope answers 404, the same
  as something that does not exist, so a tenant cannot learn what other tenants hold.
- System users, and users of other tenants, are outside a tenant admin's scope. Without
  that a tenant admin could set a system admin's password and take over the platform.
- `cancel_run` is keyed by run id in the store. The handler first reads the run inside the
  caller's scope, which is what stops a cancel across tenants.
- An account cannot delete itself.
- Pruning and runtime settings act on every tenant at once, which is why a system operator
  is not enough for them.
- Role and tenant travel in the session token, which lasts 12 hours. A changed role, or a
  deleted user, keeps its old access until that token runs out.
- `api/src/permission_tests.rs` runs this table against the real routers.

## 4. Bootstrap / migration

Pre-alpha, so there is no production data to migrate. The schema seeds the default tenant.
The seeded admin becomes a **System Admin** (`tenant_id` NULL) so it can manage the
platform. Any pre-existing tenant-owned rows take the default tenant via the column default.

## 5. Increments

1. **Data model (this step):** `tenants` table + seeded default tenant + `tenant_id`
   columns (users nullable, jobs/secrets/configs NOT NULL default-tenant) + remove the
   `Tenant` role + `TenantStore` (create/get/list) + `users.tenant_id` read/write +
   conformance. Rows get the default tenant via the column default for now (no scoping yet).
2. **Scoping + API (done):** `create_job` stamps the caller's tenant, `list_jobs`/`get_job`/
   `list_recent_runs` filter by scope; secrets are per-tenant (increment 2a). The JWT
   `Claims` carry `tenant_id` (encoded at login); handlers derive scope (`None` = system,
   `Some(t)` = tenant) and gate job mutations via a scoped `get_job`. Conformance
   `tenant::jobs_and_runs_scoped`. (`cancel_run` and the create-user tenant gap were
   closed later; see section 3 and increment 4.)
3. **Secret isolation (I7) (done):** secrets are unique per tenant; the worker resolves a
   run's secrets within its job's tenant (`job_tenant` + `get_secret_by_name(tenant, name)`),
   fail closed. Conformance `secrets::isolated_per_tenant`.
4. **Tenant + user API (done):** `POST /api/v1/tenants` (create, system admin only),
   `GET /api/v1/tenants` (system admin sees all, tenant admin sees only their own).
   `create_user` now assigns a tenant: a system admin honors the requested `tenantId`
   (`None` = system user), a tenant admin can only create within their own tenant (no
   scope escalation). This closes the increment-2 create-user gap.
5. **UI (partial):** tenant management (`web-ui` `/settings/tenants`) — system admins create and
   list all tenants; tenant admins see only their own; the nav link is admin-only.
   `[PLANNED]` A tenant context/picker for a system admin to view a specific tenant's
   resources needs a backend scope-override (the list endpoints derive scope from the JWT
   only, so a system caller currently always sees all tenants).

6. **Levels (done):** the role half of the model is enforced (section 3). Before this any
   signed-in user could write, a tenant admin could read and change every user, and
   `cancel_run` crossed tenants.

## 6. Open decisions

- A Tenant Admin manages its own users (decided, enforced). How user invitation works is
  still open.
- Per-tenant quotas/limits (out of scope for now).
