// Reading the OpenAPI 3.1 description that the API server generates from its own code
// (served at /apidoc/openapi.json), in the shape the API reference page needs.
//
// Only the parts of OpenAPI that the server emits are modelled. Unknown keywords are ignored,
// so a newer description still renders, with less detail where it uses something new.

export interface Schema {
  $ref?: string
  type?: string | string[]
  format?: string
  description?: string
  enum?: unknown[]
  properties?: Record<string, Schema>
  required?: string[]
  items?: Schema
  prefixItems?: Schema[]
  oneOf?: Schema[]
  anyOf?: Schema[]
  allOf?: Schema[]
  additionalProperties?: Schema | boolean
}

export interface Parameter {
  name: string
  in: string
  description?: string
  required?: boolean
  schema?: Schema
}

interface Content {
  content?: Record<string, { schema?: Schema }>
  description?: string
}

interface Operation {
  summary?: string
  description?: string
  operationId?: string
  parameters?: Parameter[]
  requestBody?: Content
  responses?: Record<string, Content>
}

export interface OpenApiDoc {
  openapi: string
  info: { title: string; version: string; description?: string }
  paths: Record<string, Record<string, Operation>>
  components?: { schemas?: Record<string, Schema> }
}

export interface Endpoint {
  id: string
  method: string
  path: string
  summary: string
  parameters: Parameter[]
  body: Schema | null
  responses: { status: string; description: string; schema: Schema | null }[]
}

export interface EndpointGroup {
  id: string
  title: string
  endpoints: Endpoint[]
}

const METHODS = ['get', 'post', 'put', 'patch', 'delete']

const jsonSchema = (content: Content | undefined): Schema | null =>
  content?.content?.['application/json']?.schema ?? null

// The name a "#/components/schemas/Name" reference points at.
export function refName(ref: string): string {
  return ref.slice(ref.lastIndexOf('/') + 1)
}

// Every response is wrapped in the same envelope, generated as one schema per payload type:
// ApiResponse_JobRun, ApiResponse_Vec_JobRun, and so on. The reference page explains the
// envelope once and shows each endpoint's payload type instead, which this recovers from the
// name. Null when the name does not follow that pattern.
export function envelopePayload(name: string): { model: string; list: boolean } | null {
  const match = /^ApiResponse_(Vec_)?(.+)$/.exec(name)
  return match ? { model: match[2], list: match[1] !== undefined } : null
}

export const isEnvelope = (name: string) => name.startsWith('ApiResponse_')

// Groups by resource: the first path segment after the /api or /api/v1 prefix.
function groupOf(path: string): { id: string; title: string } {
  const rest = path.replace(/^\/api(\/v\d+)?/, '')
  const resource = rest.split('/').filter(Boolean)[0] ?? 'other'
  if (['login', 'logout', 'me'].includes(resource)) return { id: 'session', title: 'Session' }
  return { id: resource, title: resource.charAt(0).toUpperCase() + resource.slice(1) }
}

export function endpointGroups(doc: OpenApiDoc): EndpointGroup[] {
  const groups = new Map<string, EndpointGroup>()

  for (const [path, operations] of Object.entries(doc.paths)) {
    for (const method of METHODS) {
      const operation = operations[method]
      if (!operation) continue

      const { id, title } = groupOf(path)
      let group = groups.get(id)
      if (!group) {
        group = { id, title, endpoints: [] }
        groups.set(id, group)
      }

      group.endpoints.push({
        id: `${method}-${path.replace(/[^a-zA-Z0-9]+/g, '-')}`,
        method: method.toUpperCase(),
        path,
        summary: [operation.summary, operation.description].filter(Boolean).join('\n\n'),
        parameters: operation.parameters ?? [],
        body: jsonSchema(operation.requestBody),
        responses: Object.entries(operation.responses ?? {}).map(([status, response]) => ({
          status,
          description: response.description ?? '',
          schema: jsonSchema(response),
        })),
      })
    }
  }

  return [...groups.values()]
}

// A one-line name for a schema's type, such as "string (uuid) or null" or "list of JobRun".
// Object shapes are named "object"; their fields are shown separately.
export function typeLabel(schema: Schema | undefined): string {
  if (!schema) return 'any'
  if (schema.$ref) return refName(schema.$ref)

  const alternatives = schema.oneOf ?? schema.anyOf
  if (alternatives) return alternatives.map(typeLabel).join(' or ')
  if (schema.allOf) return schema.allOf.map(typeLabel).join(' and ')

  if (schema.enum) return schema.enum.map((value) => JSON.stringify(value)).join(' | ')

  const types = Array.isArray(schema.type) ? schema.type : schema.type ? [schema.type] : []
  if (types.length === 0) return schema.properties ? 'object' : 'any'

  return types
    .map((type) => {
      if (type === 'array') {
        if (schema.prefixItems) return `[${schema.prefixItems.map(typeLabel).join(', ')}]`
        return `list of ${typeLabel(schema.items)}`
      }
      if (type === 'object' && typeof schema.additionalProperties === 'object') {
        return `map of string to ${typeLabel(schema.additionalProperties)}`
      }
      // A format such as int32 or uuid describes the value, not the "or null" alternative.
      return schema.format && type !== 'null' ? `${type} (${schema.format})` : type
    })
    .join(' or ')
}

// Model names a schema refers to directly, for linking its type label.
export function referencedModels(schema: Schema | undefined): string[] {
  if (!schema) return []
  if (schema.$ref) return [refName(schema.$ref)]
  const parts = [
    ...(schema.oneOf ?? []),
    ...(schema.anyOf ?? []),
    ...(schema.allOf ?? []),
    ...(schema.prefixItems ?? []),
  ]
  if (schema.items) parts.push(schema.items)
  if (typeof schema.additionalProperties === 'object') parts.push(schema.additionalProperties)
  return [...new Set(parts.flatMap(referencedModels))]
}

// The object shapes inside a schema, each to be shown as a table of fields: the schema
// itself if it has properties, or its alternatives if it is a choice between objects.
export function objectShapes(schema: Schema): { label: string | null; schema: Schema }[] {
  if (schema.properties) return [{ label: null, schema }]
  const alternatives = schema.oneOf ?? schema.anyOf
  if (!alternatives) return []
  return alternatives
    .filter((option) => option.properties)
    .map((option) => {
      // A tagged choice names each variant in a one-value enum field, such as type: "shell".
      const tag = Object.entries(option.properties ?? {}).find(([, field]) => field.enum?.length === 1)
      return { label: tag ? `${tag[0]}: ${JSON.stringify(tag[1].enum?.[0])}` : null, schema: option }
    })
}
