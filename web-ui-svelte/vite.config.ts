import { defineConfig } from 'vite'
import { svelte } from '@sveltejs/vite-plugin-svelte'
import { mockApi } from './dev/mock-api.ts'

// Two ways to run the dev server:
//   vite              proxies /api to a locally running Arbiter API on port 8080
//   vite --mode mock  answers /api from dev/mock-api.ts, so no backend or database is needed
export default defineConfig(({ mode }) => ({
  plugins: [svelte(), ...(mode === 'mock' ? [mockApi()] : [])],
  server: {
    port: 5173,
    strictPort: true,
    proxy:
      mode === 'mock'
        ? undefined
        : {
            // Everything the API server owns: the API itself, its OpenAPI description, and
            // the Swagger UI it serves. A key starting with "^" is a regular expression; a
            // plain "/api" key would also catch any page whose path merely starts with it.
            '^/(api|apidoc|swagger-ui)(/|$)': { target: 'http://localhost:8080', changeOrigin: true },
          },
  },
}))
