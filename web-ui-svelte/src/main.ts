import { mount } from 'svelte'
// Fonts come from npm packages: fetched at install time, with versions and checksums pinned
// in package-lock.json, and never committed to the repository.
import '@fontsource-variable/inter'
import '@fontsource-variable/space-grotesk'
import '@fontsource-variable/jetbrains-mono'
import './theme/tokens.css'
import './theme/base.css'
import './theme/forms.css'
import App from './App.svelte'
import { startRouter } from './lib/router.svelte'

startRouter()

mount(App, { target: document.getElementById('app')! })
