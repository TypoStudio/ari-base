// The timeline over the store's rows, not only over hand-made view models.
import { expect, test } from 'vitest'
import { normalizeEvent } from '@ari/agent-client'
import { renderUi } from '../../test/render'
import { translator } from '../i18n/I18n'
import { toTimelineItems } from '../adapter/viewModels'
import { ChatTimeline } from './ChatTimeline'
import type { TimelineItem } from '../types'

const input = { file_path: '/w/a.ts', old_string: 'const a = 1\nconst b = 2', new_string: 'const a = 1\nconst b = 3' }

test('an Edit call shows its +/− diff whether it comes from a view model or from the store (relay event)', () => {
  const direct: TimelineItem = { kind: 'tool', key: 't1', name: 'Edit', input, result: 'ok', resultOk: true }
  const a = renderUi(<ChatTimeline items={[direct]} />)
  expect(a.container.textContent).toMatch(/\+1/)
  a.unmount()

  const rows = normalizeEvent({ type: 'relay', channel: 'tool-call', toolName: 'Edit', toolUseId: 'u1', input }).map((i) => ({ ...i, key: 't1', result: 'ok', resultOk: true }))
  const b = renderUi(<ChatTimeline items={toTimelineItems(rows, translator('ko'))} />)
  expect(b.container.textContent).toMatch(/\+1/)
  // The row's subject is the path, not the first formatted line.
  expect(b.container.textContent).not.toMatch(/file_path:/)
})
