// The JSON Schema subset tool arguments and route bodies are written in — the TypeScript twin of
// `server/base/schema.js` and of the Rust `toolhost::schema` (P4 plan §1.5, §4.2): type (one name or a
// list, "null" among them), properties, required, additionalProperties (must be false on objects),
// enum, minLength, maxLength, minimum, maximum, items, maxItems, description, title. A schema using
// anything else is refused, so a check is never silently skipped.
//
// All three run `protocol/schema-cases.json` (`schema.test.ts` here): the same schemas load, and
// a value gets the same first error, word for word.
//
// Interpreted, not compiled: the pages this runs in have `script-src 'self'`, which rules out
// validators that build functions from a schema.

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

const isPlainObject = (v: unknown): v is Record<string, unknown> => typeof v === 'object' && v !== null && !Array.isArray(v)

/**
 * The first thing outside the subset, as a sentence, or null when the schema is inside it. Every
 * part is checked whatever `type` says, and every keyword's value has its one shape, so a keyword
 * outside the subset cannot hide where the check does not look (the cases marked `gap`).
 */
export function schemaProblem(schema: unknown, where = 'schema'): string | null {
  if (!isPlainObject(schema)) return `${where}: a schema must be an object`
  const has = (key: string) => Object.hasOwn(schema, key)
  const problem = (what: string) => `${where}: ${what}`
  for (const key of Object.keys(schema)) if (!KEYWORDS.has(key)) return problem(`unsupported schema keyword ${key}`)
  for (const type of has('type') ? [schema.type].flat() : []) {
    if (typeof type !== 'string' || !Object.hasOwn(TYPES, type)) return problem(`unknown type ${String(type)}`)
  }
  if (schema.type === 'object' && !has('additionalProperties')) return problem('objects must set additionalProperties: false')
  if (has('additionalProperties') && schema.additionalProperties !== false) return problem('objects must set additionalProperties: false')
  for (const word of ['description', 'title']) if (has(word) && typeof schema[word] !== 'string') return problem(`${word} must be a string`)
  for (const word of ['minLength', 'maxLength', 'maxItems']) {
    const n = schema[word]
    if (has(word) && !(Number.isInteger(n) && (n as number) >= 0)) return problem(`${word} must be a non-negative integer`)
  }
  for (const word of ['minimum', 'maximum']) if (has(word) && !Number.isFinite(schema[word])) return problem(`${word} must be a number`)
  if (has('required') && !(Array.isArray(schema.required) && schema.required.every((n) => typeof n === 'string'))) {
    return problem('required must be a list of names')
  }
  if (has('enum') && !(Array.isArray(schema.enum) && schema.enum.every((v) => v === null || typeof v !== 'object'))) {
    return problem('enum must be a list of strings, numbers, booleans or null')
  }
  if (has('properties')) {
    if (!isPlainObject(schema.properties)) return problem('properties must be an object')
    for (const [name, sub] of Object.entries(schema.properties)) {
      const inner = schemaProblem(sub, `${where}.${name}`)
      if (inner) return inner
    }
  }
  if (has('items')) return schemaProblem(schema.items, `${where}[]`)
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
