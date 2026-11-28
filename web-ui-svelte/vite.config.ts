import { defineConfig } from 'vite'
import { svelte } from '@sveltejs/vite-plugin-svelte'

// The dev server serves this app and passes everything the API server owns on to a node
// running locally on port 8080: the API itself, its OpenAPI description, and the Swagger UI
// it serves. Server-sent event streams pass through the same proxy.
export default defineConfig({
  plugins: [svelte()],
  server: {
    port: 5173,
    strictPort: true,
    proxy: {
      // A key starting with "^" is a regular expression. A plain "/api" key would also catch
      // any page whose path merely starts with it.
      '^/(api|apidoc|swagger-ui)(/|$)': { target: 'http://localhost:8080', changeOrigin: true },
    },
  },
})
