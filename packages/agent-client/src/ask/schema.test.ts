// The TypeScript twin of `server/base/schema.js` and the Rust `toolhost::schema`. The shared cases decide
// what loads and what each value's first error is; the rest pins what only askJson relies on.

import { readFileSync } from 'node:fs'
import { describe, expect, it } from 'vitest'

import { schemaProblem, validate } from './schema'

interface Cases {
  root: string
  schemas: { name: string; ok: boolean; gap?: boolean; schema: unknown }[]
  values: { name: string; schema: Record<string, unknown>; value: unknown; error: string | null }[]
}

const cases = JSON.parse(readFileSync(new URL('../../../../protocol/schema-cases.json', import.meta.url), 'utf8')) as Cases

describe('protocol/schema-cases.json', () => {
  it('every schema case: inside the subset or refused', () => {
    const wrong = cases.schemas.filter((c) => (schemaProblem(c.schema) === null) !== c.ok).map((c) => c.name)
    expect(wrong).toEqual([])
  })

  it('refuses every case the loose twin used to accept', () => {
    const gaps = cases.schemas.filter((c) => c.gap)
    expect(gaps.length).toBeGreaterThan(0)
    expect(gaps.filter((c) => schemaProblem(c.schema) === null).map((c) => c.name)).toEqual([])
  })

  it('every value case: the same first error, word for word', () => {
    const wrong: string[] = []
    for (const c of cases.values) {
      if (schemaProblem(c.schema) !== null) wrong.push(`${c.name}: schema refused`)
      else if (validate(c.schema, c.value, cases.root) !== c.error) wrong.push(c.name)
    }
    expect(wrong).toEqual([])
  })
})

const SUMMARY = {
  type: 'object',
  additionalProperties: false,
  required: ['summary', 'tags'],
  properties: {
    summary: { type: 'string', minLength: 1, maxLength: 200 },
    tags: { type: 'array', maxItems: 3, items: { type: 'string', maxLength: 20 } },
    score: { type: ['integer', 'null'], minimum: 0, maximum: 10 },
    mood: { enum: ['good', 'bad'] },
  },
}

describe('the schema subset', () => {
  it('accepts what the server accepts', () => {
    expect(schemaProblem(SUMMARY)).toBeNull()
  })

  it('refuses a keyword outside it, at any depth', () => {
    expect(schemaProblem({ type: 'string', pattern: '^a' })).toBe('schema: unsupported schema keyword pattern')
    expect(schemaProblem({ ...SUMMARY, properties: { a: { type: 'string', format: 'email' } } })).toBe(
      'schema.a: unsupported schema keyword format',
    )
    expect(schemaProblem({ type: 'array', items: { $ref: '#/x' } })).toBe('schema[]: unsupported schema keyword $ref')
  })

  it('refuses an open object and an unknown type', () => {
    expect(schemaProblem({ type: 'object', properties: {} })).toBe('schema: objects must set additionalProperties: false')
    expect(schemaProblem({ type: 'date' })).toBe('schema: unknown type date')
  })
})

describe('validate', () => {
  it('passes a valid value', () => {
    expect(validate(SUMMARY, { summary: '요약', tags: ['a'], score: null, mood: 'good' })).toBeNull()
  })

  it.each([
    [{ tags: [] }, 'answer.summary is required'],
    [{ summary: '', tags: [] }, 'answer.summary must be at least 1 characters'],
    [{ summary: 'x', tags: ['a', 'b', 'c', 'd'] }, 'answer.tags must have at most 3 items'],
    [{ summary: 'x', tags: [1] }, 'answer.tags[0] must be a string'],
    [{ summary: 'x', tags: [], score: 1.5 }, 'answer.score must be an integer or null'],
    [{ summary: 'x', tags: [], score: 11 }, 'answer.score must be at most 10'],
    [{ summary: 'x', tags: [], mood: 'meh' }, 'answer.mood must be one of "good", "bad"'],
    [{ summary: 'x', tags: [], extra: 1 }, 'answer.extra is not a known field'],
    [[], 'answer must be a object'],
  ])('%j → %s', (value, message) => {
    expect(validate(SUMMARY, value)).toBe(message)
  })

  it('counts characters, not UTF-16 units', () => {
    expect(validate({ type: 'string', maxLength: 2 }, '😀😀')).toBeNull()
  })
})
