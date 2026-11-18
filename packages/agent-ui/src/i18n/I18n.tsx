// This package's strings (ko, en) and the Astryx locale under them, behind one provider.
import { createContext, useCallback, useContext, useMemo, type ReactNode } from 'react'
import { InternationalizationProvider } from '@astryxdesign/core/i18n'
import koKR from '@astryxdesign/core/locales/ko-KR.generated.js'
import { en, ko, type MessageKey } from './messages'
import { astryxKoOverrides } from './astryxKo'

export type Lang = 'ko' | 'en'
export type { MessageKey }

const DICTS: Record<Lang, Record<MessageKey, string>> = { ko, en }

interface I18nValue {
  lang: Lang
  dict: Record<MessageKey, string>
}

const I18nContext = createContext<I18nValue>({ lang: 'ko', dict: ko })

export type Translate = (key: MessageKey, vars?: Record<string, string | number>) => string

/** `{name}` placeholders only; plurals are avoided in the copy rather than encoded. */
export function format(template: string, vars?: Record<string, string | number>): string {
  if (!vars) return template
  return template.replace(/\{(\w+)\}/g, (m, k: string) => (k in vars ? String(vars[k]) : m))
}

/** The same lookup outside React — for code that builds view models in a plain store (P5). */
export function translator(lang: Lang, messages?: Partial<Record<MessageKey, string>>): Translate {
  const dict = messages ? { ...DICTS[lang], ...stripUndefined(messages) } : DICTS[lang]
  return (key, vars) => format(dict[key] ?? key, vars)
}

/** Whether `key` is one of this package's message keys (for keys built from data, such as refusal codes). */
export function isMessageKey(key: string): key is MessageKey {
  return Object.hasOwn(ko, key)
}

export function useT(): Translate {
  const { dict } = useContext(I18nContext)
  return useCallback((key, vars) => format(dict[key] ?? key, vars), [dict])
}

export function useLang(): Lang {
  return useContext(I18nContext).lang
}

export interface AgentUiI18nProviderProps {
  lang: Lang
  /** Product wording that replaces this package's own, per key. */
  messages?: Partial<Record<MessageKey, string>>
  /** Extra Astryx built-in string overrides, by Astryx locale tag. */
  astryxOverrides?: Partial<Record<string, Record<string, string>>>
  children: ReactNode
}

/**
 * Wraps Astryx's InternationalizationProvider (shipped ko-KR catalogue plus our fill-ins for the
 * keys it lacks) and this package's dictionary. Put it inside Astryx's `<Theme>`.
 */
export function AgentUiI18nProvider({ lang, messages, astryxOverrides, children }: AgentUiI18nProviderProps) {
  const value = useMemo<I18nValue>(() => ({ lang, dict: messages ? { ...DICTS[lang], ...stripUndefined(messages) } : DICTS[lang] }), [lang, messages])
  const overrides = useMemo(
    () => ({ ...astryxOverrides, 'ko-KR': { ...astryxKoOverrides, ...astryxOverrides?.['ko-KR'] } }),
    [astryxOverrides],
  )
  return (
    <InternationalizationProvider locale={lang === 'ko' ? 'ko-KR' : 'en'} messages={{ 'ko-KR': koKR }} overrides={overrides}>
      <I18nContext.Provider value={value}>{children}</I18nContext.Provider>
    </InternationalizationProvider>
  )
}

function stripUndefined<T extends object>(o: Partial<T>): Partial<T> {
  return Object.fromEntries(Object.entries(o).filter(([, v]) => v !== undefined)) as Partial<T>
}
