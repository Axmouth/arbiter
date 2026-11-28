<script lang="ts">
  import { objectShapes, referencedModels, typeLabel, type Schema } from '../lib/openapi'
  import Prose from './Prose.svelte'
  import SchemaView from './SchemaView.svelte'

  // Shows a schema: its type on one line, then a table of fields for each object shape in
  // it. Fields that are themselves objects are shown nested, by this component calling itself.
  let { schema, depth = 0 }: { schema: Schema; depth?: number } = $props()

  const MAX_DEPTH = 4 // guards against a schema that nests without end

  const shapes = $derived(objectShapes(schema))
</script>

{#snippet typeOf(target: Schema)}
  {#if target.$ref}
    <!-- A plain reference: the model name is the whole type, so it is the link. -->
    <a class="ref lone" href="#model-{typeLabel(target)}">{typeLabel(target)}</a>
  {:else}
    <span class="m">{typeLabel(target)}</span>
    {#each referencedModels(target) as model (model)}
      <a class="ref" href="#model-{model}" aria-label="Go to the {model} model">{model}</a>
    {/each}
  {/if}
{/snippet}

{#if shapes.length === 0}
  <div class="ty">{@render typeOf(schema)}</div>
{:else}
  {#each shapes as shape, i (i)}
    {#if shape.label}<div class="variant m">{shape.label}</div>{/if}
    <div class="fields" role="table" aria-label="Fields">
      {#each Object.entries(shape.schema.properties ?? {}) as [name, field] (name)}
        {@const required = shape.schema.required?.includes(name) ?? false}
        <div class="field" role="row">
          <span class="fname m" role="cell">
            {name}{#if !required}<span class="opt-mark" title="Optional">?</span>{/if}
          </span>
          <span class="ftype" role="cell">{@render typeOf(field)}</span>
          <span class="fdesc" role="cell"><Prose text={field.description ?? ''} /></span>
        </div>
        {#if depth < MAX_DEPTH && !field.$ref && objectShapes(field).length > 0}
          <div class="nested"><SchemaView schema={field} depth={depth + 1} /></div>
        {/if}
      {/each}
    </div>
  {/each}
{/if}
