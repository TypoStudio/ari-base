import { describe, expect, test } from 'vitest'
import { withHardBreaks } from './hardBreaks'

describe('withHardBreaks', () => {
  test('a newline between two lines becomes a hard break', () => {
    expect(withHardBreaks('a\nb\nc')).toBe('a  \nb  \nc')
  })
  test('blank lines, the last line and lines already ending in a break are left alone', () => {
    expect(withHardBreaks('a\n\nb\n')).toBe('a\n\nb\n')
    expect(withHardBreaks('a  \nb\\\nc')).toBe('a  \nb\\\nc')
  })
  test('lines inside a fenced code block are not touched', () => {
    expect(withHardBreaks('x\n```\none\ntwo\n```\ny\nz')).toBe('x\n```\none\ntwo\n```\ny  \nz')
    expect(withHardBreaks('~~~~\na\n~~~\nb\n~~~~\nc\nd')).toBe('~~~~\na\n~~~\nb\n~~~~\nc  \nd')
  })
  test('no break where the next line starts a block, or the line is a block of its own', () => {
    const md = '# 제목\n줄\n- 하나\n- 둘\n> 인용\n| a |\n|---|\n끝\n---'
    expect(withHardBreaks(md)).toBe(md)
    expect(withHardBreaks('1. 첫째\n이어서\n2. 둘째')).toBe('1. 첫째  \n이어서\n2. 둘째')
  })
  test('CRLF is read as a newline', () => {
    expect(withHardBreaks('a\r\nb')).toBe('a  \nb')
  })
})
