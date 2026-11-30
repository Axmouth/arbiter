# Arbiter web UI

The Arbiter web interface, in Svelte. A node running the `api` role serves its production
build.

## Running it

Start a node first (`./dev.sh --skip-ui` from the repository root starts Postgres and an
all-in-one node on port 8080). Then:

```
npm ci
npm run dev
```

`dev` serves the app on http://localhost:5173 and passes API calls, the OpenAPI description,
the Swagger UI and the server-sent event streams on to the node. Sign in with the admin
account from the node's config.

`npm run check` type-checks the code and templates. `npm run build` writes the production
files to `ui_dist` at the repository root, the folder a node serves. That folder is build
output and is not kept in git, so a fresh checkout has to build it once (`./dev.sh` does).

## Pages

| Address | Page |
| --- | --- |
| `/` | Overview: counts, run activity for the last hour, recent runs, workers |
| `/jobs` | Job list, with each job's last run |
| `/jobs/new`, `/jobs/{id}/edit` | Job form: all six runner types, environment variables, retry settings, a live preview of the schedule |
| `/jobs/{id}` | One job: configuration, next run, recent runs, run now, enable, delete |
| `/runs` | Run list, filtered by job, time range and state, with a count per state. Filters are kept in the address |
| `/runs/{id}` | One run: live output, structured result and error, configuration at run time |
| `/workers` | Worker list |
| `/reference` | API reference, generated from the server's OpenAPI description |
| `/settings/connections` | Stored database connections, which database jobs pick from |
| `/settings/secrets` | Secrets: add, replace, delete. Values are never shown |
| `/settings/users` | Users and their roles (admins) |
| `/settings/tenants` | Tenants (admins) |
| `/settings/keyholders` | Nodes that hold the encryption key, and replacing that key (system admins) |
| `/login` | Sign in |

## Shape of the app

- Plain Svelte 5 with Vite. No SvelteKit and no server rendering: the browser renders
  everything and the JSON API is the only contract with the server.
- No runtime dependencies besides the three font packages. Routing
  (`src/lib/router.svelte.ts`), data loading (`src/lib/api.ts`, `src/lib/poll.svelte.ts`) and
  the controls under `src/components` are small local modules.
- Lists stay current through the server's change streams (`/jobs/stream`, `/runs/stream`,
  `/workers/stream`): a ping reloads the list, with a slow timer as a backstop. The run page
  follows `/runs/{id}/stream` for the run's state and new output.
- Run output is read as the numbered chunks the server stores (`src/lib/runlog.svelte.ts`).
  A long log loads only its start and end; the middle is fetched when the reader asks.
- API types live in `src/backend-types`, which ts-rs generates from the Rust code
  (`cargo test export_bindings`, run from the repository root). Nothing there is edited by
  hand. `src/lib/types.ts` re-exports the ones the app uses.
- The look lives in plain CSS under `src/theme`. `tokens.css` holds every color for the dark
  and light themes; the other files style shared parts and single pages. Components have no
  `<style>` blocks of their own: the board forces global rules anyway (see `tokens.css`), and
  one place for styles is easier to follow than two.
- Fonts come from `@fontsource-variable` packages. They are downloaded by `npm ci`, with
  versions and checksums pinned in `package-lock.json`, and are not committed. The build
  copies the font files into `ui_dist`, which is one reason that folder is not tracked.

## Roles

The server decides what each account may do (`TENANCY.md`, section 3). The interface only
mirrors that so nobody is offered a control that would be refused: `src/lib/session.svelte.ts`
has `canWrite()` (admin or operator), `isAdmin()` and `isSystemAdmin()`. A viewer sees
every page without its buttons and forms; the Users and Tenants tabs are for admins and
Keyholders for the system admin.

## Known gaps

- The job list finds each job's last run among the newest 500 runs, then asks once per job
  for any job not among them.
- The progress of a key replacement has only been watched on a single node, not across
  several.
- The runtime settings the API exposes (`/settings`) have no page yet.
- A job can be started by hand only while it is enabled, because workers skip runs of
  disabled jobs. New jobs are created disabled.
- A run can be cancelled only while it is queued.
- Narrow screens work but have not been designed for.
