<script lang="ts">
  import { onMount, tick } from 'svelte'
  import Prose from '../components/Prose.svelte'
  import SchemaView from '../components/SchemaView.svelte'
  import { errorMessage, fetchOpenApi } from '../lib/api'
  import {
    endpointGroups,
    envelopePayload,
    isEnvelope,
    refName,
    type Endpoint,
    type OpenApiDoc,
    type Schema,
  } from '../lib/openapi'
  import '../theme/apidocs.css'

  // A reference for the HTTP API, drawn from the OpenAPI description the server generates
  // from its own route and type definitions. Nothing here is written by hand per endpoint, so
  // the page cannot fall out of step with the server it is served by.

  let doc = $state.raw<OpenApiDoc | null>(null)
  let error = $state<string | null>(null)

  onMount(() => {
    fetchOpenApi()
      .then(async (result) => {
        doc = result as OpenApiDoc
        // An address that names a section or model (#model-JobRun) cannot be honoured by the
        // browser on load, because that content is only drawn now. Go there once it exists.
        await tick()
        if (window.location.hash) document.getElementById(window.location.hash.slice(1))?.scrollIntoView()
      })
      .catch((e) => (error = errorMessage(e)))
  })

  const groups = $derived(doc ? endpointGroups(doc) : [])
  const schemas = $derived(doc?.components?.schemas ?? {})
  // Envelope schemas repeat the payload model inside a wrapper; the page explains the wrapper
  // once and lists only the payload models.
  const models = $derived(
    Object.entries(schemas)
      .filter(([name]) => !isEnvelope(name))
      .sort(([a], [b]) => a.localeCompare(b)),
  )
  const endpointCount = $derived(groups.reduce((sum, group) => sum + group.endpoints.length, 0))

  const firstLine = (text: string) => text.split('\n')[0]

  // What a response carries inside the envelope, when the schema is one of the envelopes.
  function payloadOf(schema: Schema | null): { model: string; list: boolean } | null {
    if (!schema?.$ref) return null
    const payload = envelopePayload(refName(schema.$ref))
    return payload && payload.model in schemas ? payload : null
  }

  const pathParams = (endpoint: Endpoint) => endpoint.parameters.filter((p) => p.in === 'path')
  const queryParams = (endpoint: Endpoint) => endpoint.parameters.filter((p) => p.in === 'query')
</script>

{#snippet parameterTable(title: string, parameters: Endpoint['parameters'])}
  {#if parameters.length > 0}
    <h4>{title}</h4>
    <div class="fields" role="table" aria-label={title}>
      {#each parameters as parameter (parameter.name)}
        <div class="field" role="row">
          <span class="fname m" role="cell">
            {parameter.name}{#if !parameter.required}<span class="opt-mark" title="Optional">?</span>{/if}
          </span>
          <span class="ftype" role="cell">
            {#if parameter.schema}<SchemaView schema={parameter.schema} />{/if}
          </span>
          <span class="fdesc" role="cell"><Prose text={parameter.description ?? ''} /></span>
        </div>
      {/each}
    </div>
  {/if}
{/snippet}

<section class="fg">
  <div class="pagehd">
    <div>
      <h1>API reference</h1>
      {#if doc}
        <div class="sub">
          {doc.info.title} {doc.info.version}, {endpointCount} endpoints, {models.length} models
        </div>
      {/if}
    </div>
    <div class="tools">
      <!-- target keeps these out of client-side routing: both are served by the API server. -->
      <a class="btn" href="/apidoc/openapi.json" target="_blank" rel="noopener">OpenAPI JSON</a>
      <a class="btn" href="/swagger-ui" target="_blank" rel="noopener">Try it in Swagger UI</a>
    </div>
  </div>

  {#if error}
    <p class="notice" role="alert" style="border-top: 0">{error}</p>
  {:else if !doc}
    <div class="empty"><p>Loading the API description</p></div>
  {:else}
    <div class="doc-intro">
      <p>
        Everything this interface does goes through the endpoints below, so scripts and other tools can do
        the same. Requests and responses are JSON.
      </p>
      <p>
        Sign in by posting a username and password to <code>/api/login</code>. The server answers with a
        session cookie, which must accompany every other request.
      </p>
      <p>
        Every response has a <code>status</code> field. On success it is <code>"ok"</code> and the result
        is in <code>data</code>. On failure it is <code>"error"</code>, with a short <code>error</code>
        name, a readable <code>message</code>, and the HTTP status again as <code>code</code>. The
        endpoints below list what <code>data</code> holds.
      </p>
    </div>
    <nav class="toc" aria-label="Sections">
      {#each groups as group (group.id)}
        <a href="#group-{group.id}">{group.title}</a>
      {/each}
      <a href="#models">Models</a>
    </nav>
  {/if}
</section>

{#if doc}
  {#each groups as group (group.id)}
    <section class="fg panel group" id="group-{group.id}">
      <div class="gh"><h2>{group.title}</h2></div>
      {#each group.endpoints as endpoint (endpoint.id)}
        <details class="ep">
          <summary>
            <span class="method {endpoint.method}">{endpoint.method}</span>
            <span class="path">{endpoint.path}</span>
            <span class="short"><Prose text={firstLine(endpoint.summary)} /></span>
          </summary>
          <div class="ep-body">
            {#if endpoint.summary}<p class="ep-desc"><Prose text={endpoint.summary} /></p>{/if}

            {@render parameterTable('Path parameters', pathParams(endpoint))}
            {@render parameterTable('Query parameters', queryParams(endpoint))}

            {#if endpoint.body}
              <h4>Request body</h4>
              <SchemaView schema={endpoint.body} />
            {/if}

            {#if endpoint.responses.length > 0}
              <h4>Responses</h4>
              {#each endpoint.responses as response (response.status)}
                {@const payload = payloadOf(response.schema)}
                <div class="resp">
                  <span class="m {response.status.startsWith('2') ? 'code-ok' : 'code-err'}">{response.status}</span>
                  <span>
                    {#if payload}
                      {payload.list ? 'A list of' : 'One'}
                      <a class="ref lone" href="#model-{payload.model}">{payload.model}</a>
                      in <span class="m">data</span>
                    {:else if response.schema}
                      <SchemaView schema={response.schema} />
                    {:else}
                      <span class="dim">{response.description || 'No content'}</span>
                    {/if}
                  </span>
                </div>
              {/each}
            {/if}
          </div>
        </details>
      {/each}
    </section>
  {/each}

  <section class="fg panel group" id="models">
    <div class="gh"><h2>Models</h2></div>
    {#each models as [name, schema] (name)}
      <article class="model" id="model-{name}">
        <h3>{name}</h3>
        {#if schema.description}<p class="mdesc"><Prose text={schema.description} /></p>{/if}
        <SchemaView {schema} />
      </article>
    {/each}
  </section>
{/if}
