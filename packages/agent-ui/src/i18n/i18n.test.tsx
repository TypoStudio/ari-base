import { describe, expect, test } from 'vitest'
import { screen } from '@testing-library/react'
import { useTranslator } from '@astryxdesign/core/i18n'
import enCatalog from '@astryxdesign/core/locales/en.json'
import koCatalog from '@astryxdesign/core/locales/ko-KR.json'
import { renderUi } from '../../test/render'
import { astryxKoOverrides } from './astryxKo'
import { format, useT } from './I18n'
import { en, ko } from './messages'

describe('dictionaries', () => {
  test('ko and en have the same keys, none empty, and the same placeholders', () => {
    expect(Object.keys(en).sort()).toEqual(Object.keys(ko).sort())
    for (const k of Object.keys(ko) as Array<keyof typeof ko>) {
      expect(ko[k].trim(), k).not.toBe('')
      const ph = (s: string) => (s.match(/\{\w+\}/g) ?? []).sort()
      expect(ph(en[k]), k).toEqual(ph(ko[k]))
    }
  })
  test('format fills placeholders and leaves unknown ones', () => {
    expect(format('{a} / {b}', { a: 1 })).toBe('1 / {b}')
  })
})

describe('Astryx Korean fill-ins', () => {
  test('every override is a real Astryx key the shipped ko-KR catalogue lacks', () => {
    for (const k of Object.keys(astryxKoOverrides)) {
      expect(enCatalog, k).toHaveProperty([k])
      expect(koCatalog, k).not.toHaveProperty([k])
    }
  })
  test('the provider serves them: a missing key reads Korean, not English', () => {
    function Probe() {
      const t = useTranslator()
      const ours = useT()
      return (
        <span>
          {t('@astryx.codeBlock.copyFailed')}|{t('@astryx.chat.status.sent')}|{ours('chat.resume')}
        </span>
      )
    }
    renderUi(<Probe />)
    expect(screen.getByText('클립보드에 복사하지 못했습니다.|보냄|이어서 시작')).toBeTruthy()
  })
  test('English uses the English catalogue and dictionary', () => {
    function Probe() {
      const t = useTranslator()
      const ours = useT()
      return <span>{`${t('@astryx.codeBlock.copyFailed')}|${ours('chat.resume')}`}</span>
    }
    renderUi(<Probe />, { lang: 'en' })
    expect(screen.getByText('Failed to copy value to clipboard.|Resume')).toBeTruthy()
  })
})
