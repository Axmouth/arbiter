import { defineConfig } from 'vite'
import { svelte } from '@sveltejs/vite-plugin-svelte'

// The dev server serves this app and passes everything the API server owns on to a node
// running locally on port 8080: the API itself, its OpenAPI description, and the Swagger UI
// it serves. Server-sent event streams pass through the same proxy.
//
// The production build goes to ui_dist at the repository root, the folder a node serves as
// its interface. That folder is build output and is not kept in git.
export default defineConfig({
  plugins: [svelte()],
  build: {
    outDir: '../ui_dist',
    // The folder sits outside this project, so Vite will not clear it unless told to.
    emptyOutDir: true,
  },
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
