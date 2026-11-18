// The JSON Schema subset tool arguments and route bodies are written in — the TypeScript twin of
// `server/schema.js` (P4 plan §1.5, §4.2): type (one name or a list, "null" among them), properties,
// required, additionalProperties (must be false on objects), enum, minLength, maxLength, minimum,
// maximum, items, maxItems, description, title. A schema using anything else is refused, so a check
// is never silently skipped.
//
// Interpreted, not compiled: the pages this runs in have `script-src 'self'`, which rules out
// validators that build functions from a schema.
//
// TODO(P4 C2): run against `protocol/schema-cases.json` once lane S has written it, so this, the
// server's and the Rust `toolhost::schema` provably agree. Until then `schema.test.ts` pins the
// same messages `server/schema.js` gives.

export type JsonSchema = Record<string, unknown>

const KEYWORDS = new Set([
  'type',
  'properties',
  'required',
  'additionalProperties',
  'enum',
  'minLength',
  'maxLength',
  'minimum',
  'maximum',
  'items',
  'maxItems',
  'description',
  'title',
])

const TYPES: Record<string, (v: unknown) => boolean> = {
  object: (v) => typeof v === 'object' && v !== null && !Array.isArray(v),
  array: Array.isArray,
  string: (v) => typeof v === 'string',
  integer: (v) => Number.isSafeInteger(v),
  number: (v) => typeof v === 'number' && Number.isFinite(v),
  boolean: (v) => typeof v === 'boolean',
  null: (v) => v === null,
}

/** The first thing outside the subset, as a sentence, or null when the schema is inside it. */
export function schemaProblem(schema: JsonSchema, where = 'schema'): string | null {
  for (const key of Object.keys(schema)) if (!KEYWORDS.has(key)) return `${where}: unsupported schema keyword ${key}`
  for (const type of [schema.type ?? []].flat()) {
    if (typeof type !== 'string' || !Object.hasOwn(TYPES, type)) return `${where}: unknown type ${String(type)}`
  }
  if (schema.type === 'object') {
    if (schema.additionalProperties !== false) return `${where}: objects must set additionalProperties: false`
    for (const [name, sub] of Object.entries((schema.properties ?? {}) as Record<string, JsonSchema>)) {
      const problem = schemaProblem(sub, `${where}.${name}`)
      if (problem) return problem
    }
  }
  if (schema.items) return schemaProblem(schema.items as JsonSchema, `${where}[]`)
  return null
}

const typeName = (type: string) => (type === 'integer' ? 'an integer' : type === 'null' ? 'null' : `a ${type}`)

/** The first thing wrong with `value`, as a sentence a model can act on, or null. */
export function validate(schema: JsonSchema, value: unknown, at = 'answer'): string | null {
  const types = schema.type === undefined ? [] : ([schema.type].flat() as string[])
  if (types.length && !types.some((type) => TYPES[type]?.(value))) return `${at} must be ${types.map(typeName).join(' or ')}`
  const choices = schema.enum as unknown[] | undefined
  if (choices && !choices.includes(value)) return `${at} must be one of ${choices.map((e) => JSON.stringify(e)).join(', ')}`
  if (typeof value === 'string') {
    const length = [...value].length
    if (typeof schema.minLength === 'number' && length < schema.minLength) return `${at} must be at least ${schema.minLength} characters`
    if (typeof schema.maxLength === 'number' && length > schema.maxLength) return `${at} must be at most ${schema.maxLength} characters`
  }
  if (typeof value === 'number') {
    if (typeof schema.minimum === 'number' && value < schema.minimum) return `${at} must be at least ${schema.minimum}`
    if (typeof schema.maximum === 'number' && value > schema.maximum) return `${at} must be at most ${schema.maximum}`
  }
  if (Array.isArray(value)) {
    if (typeof schema.maxItems === 'number' && value.length > schema.maxItems) return `${at} must have at most ${schema.maxItems} items`
    for (const [i, item] of value.entries()) {
      const error = schema.items ? validate(schema.items as JsonSchema, item, `${at}[${i}]`) : null
      if (error) return error
    }
  }
  if (TYPES.object!(value)) {
    const object = value as Record<string, unknown>
    for (const name of (schema.required ?? []) as string[]) if (!Object.hasOwn(object, name)) return `${at}.${name} is required`
    const properties = (schema.properties ?? {}) as Record<string, JsonSchema>
    for (const [name, item] of Object.entries(object)) {
      const sub = Object.hasOwn(properties, name) ? properties[name] : null
      if (!sub) return `${at}.${name} is not a known field`
      const error = validate(sub, item, `${at}.${name}`)
      if (error) return error
    }
  }
  return null
}
