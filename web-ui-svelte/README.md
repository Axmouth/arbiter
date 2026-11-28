# Arbiter web UI (Svelte)

The Arbiter web interface, written in Svelte. It is built beside the earlier React app in
`web-ui` so the two can be compared, and covers every page of that app plus an API reference.

## Running it

```
npm install
npm run dev
```

`dev` serves the app on http://localhost:5173 and passes API calls to an Arbiter API server on
port 8080. Start that server first, and a node if runs should execute.

```
npm run dev:mock
```

`dev:mock` needs no API server, database or worker. It answers the API from
`dev/mock-api.ts`, which keeps made-up jobs, runs and workers in memory. Any username and
password sign in. The mock includes a failed run, a run with a 30,000-line log, and a run
that is in progress when the server starts. Starting a run by hand produces output for about
a minute.

`npm run check` type-checks the code and templates. `npm run build` writes the production
files to `dist`.

## Pages

| Address | Page |
| --- | --- |
| `/` | Dashboard: counts, run activity for the last hour, recent runs, workers |
| `/jobs` | Job list |
| `/jobs/new`, `/jobs/{id}/edit` | Job form, with a live preview of the schedule |
| `/jobs/{id}` | One job: configuration, next run, recent runs, run now, enable, delete |
| `/runs` | Run list, filtered by job, time range and state. Filters are kept in the address |
| `/runs/{id}` | One run, with output that updates while the run is in progress |
| `/workers` | Worker list |
| `/reference` | API reference, generated from the server's OpenAPI description |
| `/login` | Sign in |

## Shape of the app

- Plain Svelte 5 with Vite. No SvelteKit and no server rendering: the browser renders
  everything and the JSON API is the only contract with the server.
- No runtime dependencies besides the three font packages. Routing
  (`src/lib/router.svelte.ts`), data loading (`src/lib/api.ts`, `src/lib/poll.svelte.ts`) and
  the controls under `src/components` are small local modules.
- API types are imported from `web-ui/src/backend-types`, which ts-rs generates from the Rust
  code (`cargo test export_bindings`). They need a new home if `web-ui` is removed.
- The look lives in plain CSS under `src/theme`. `tokens.css` holds every color for the dark
  and light themes; the other files style shared parts and single pages. Components have no
  `<style>` blocks of their own: the board forces global rules anyway (see `tokens.css`), and
  one place for styles is easier to follow than two.
- Fonts come from `@fontsource-variable` packages. They are downloaded by `npm install`, with
  versions and checksums pinned in `package-lock.json`, and are not committed.
- `dev/openapi.snapshot.json` is a copy of the server's `/apidoc/openapi.json`, used only by
  the mock. Refresh it from a running server when the API changes.

## Known gaps

- Workers run shell jobs only. Other runner types can be saved; the job form says their runs
  will not finish.
- Database jobs need the id of a stored connection config, and there is no page to manage
  those configs yet.
- A run can be cancelled only while it is queued.
- Narrow screens work but have not been designed for.
