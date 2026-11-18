// The TypeScript twin of `server/schema.js`. Each case's message is the one the server gives for the
// same input, so a tool's arguments and an askJson answer are judged by one rule.
// TODO(P4 C2): replace these with `protocol/schema-cases.json` when lane S writes it.

import { describe, expect, it } from 'vitest'

import { schemaProblem, validate } from './schema'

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
