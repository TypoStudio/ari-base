import { describe, expect, test, vi } from 'vitest'
import { fireEvent, screen, waitFor, within } from '@testing-library/react'
import { renderUi } from '../../test/render'
import type { PermissionRequestView } from '../types'
import { PermissionBox } from './PermissionBox'
import { blockedReason, changeOf, inputSummary, optionTone, slotsOf } from './permissionLogic'

const approval = (over: Partial<PermissionRequestView> = {}): PermissionRequestView => ({
  id: 'p1',
  toolName: 'Bash',
  title: '테스트 실행',
  input: { command: 'yarn test', timeout: 1000 },
  options: [
    { id: 'allow', label: '허용', kind: 'allow_once' },
    { id: 'always', label: '항상 허용', kind: 'allow_always' },
    { id: 'deny', label: '거부', kind: 'reject_once' },
  ],
  ...over,
})

describe('permission rules', () => {
  test('one slot per approval, one per question', () => {
    const slots = slotsOf([approval(), { id: 'q', options: [], questions: [{ question: 'a' }, { question: 'b' }] }])
    expect(slots.map((s) => s.key)).toEqual(['p1', 'q#0', 'q#1'])
  })
  test('expired wins over target-only; a request without expiry never expires', () => {
    expect(blockedReason(approval({ expiresAtMs: 100, native: true }), 200)).toBe('expired')
    expect(blockedReason(approval({ native: true }), 200)).toBe('native')
    expect(blockedReason(approval({ expiresAtMs: 300 }), 200)).toBeNull()
    expect(blockedReason(approval(), 1e15)).toBeNull()
  })
  test('option tones', () => {
    expect(optionTone('reject_always')).toBe('reject')
    expect(optionTone('allow_always')).toBe('allowAlways')
    expect(optionTone(undefined)).toBe('allow')
  })
  test('an Edit call becomes a diff, and its arguments are not repeated in the summary', () => {
    const req = approval({ toolName: 'Edit', input: { file_path: 'a.ts', old_string: 'x', new_string: 'y', replace_all: false } })
    const change = changeOf(req)
    expect(change).toEqual({ kind: 'diff', path: 'a.ts', oldText: 'x', newText: 'y' })
    expect(inputSummary(req, change)).toBe('{\n  "replace_all": false\n}')
  })
  test('the telling argument comes first', () => {
    expect(inputSummary(approval(), null)).toBe('yarn test\n\n{\n  "timeout": 1000\n}')
  })
})

describe('PermissionBox', () => {
  test('each option reaches the callback with the request id', async () => {
    const onRespond = vi.fn()
    renderUi(<PermissionBox requests={[approval()]} onRespond={onRespond} />)
    fireEvent.click(screen.getByRole('button', { name: '항상 허용' }))
    await waitFor(() => expect(onRespond).toHaveBeenCalledWith('p1', 'always'))
    fireEvent.click(screen.getByRole('button', { name: '거부' }))
    await waitFor(() => expect(onRespond).toHaveBeenLastCalledWith('p1', 'deny'))
  })

  test('expired and target-only requests show why and offer no buttons', () => {
    renderUi(<PermissionBox requests={[approval({ expiresAtMs: 1 })]} onRespond={() => {}} now={10} />)
    expect(screen.queryByRole('button', { name: '허용' })).toBeNull()
    expect(screen.getByText(/만료되어 답할 수 없습니다/)).toBeTruthy()
  })

  test('a target-only request offers no buttons', () => {
    renderUi(<PermissionBox requests={[approval({ native: true })]} onRespond={() => {}} now={10} />)
    expect(screen.queryByRole('button', { name: '허용' })).toBeNull()
    expect(screen.getByText(/대상 컴퓨터에서 확인해야 합니다/)).toBeTruthy()
  })

  test('an Edit request shows the change as numbered diff lines', () => {
    renderUi(<PermissionBox requests={[approval({ toolName: 'Edit', input: { file_path: 'a.ts', old_string: 'a\nb', new_string: 'a\nc' } })]} onRespond={() => {}} />)
    const diff = screen.getByTestId('diff-view')
    expect(diff.querySelector('.aui-diff-del .aui-diff-code')?.textContent).toBe('b')
    expect(diff.querySelector('.aui-diff-add .aui-diff-code')?.textContent).toBe('c')
  })

  // What the relay carries for a write or edit (`change`), through the view model.
  test('a write the app described shows its content, says it replaces the file, and says when it was cut', () => {
    renderUi(
      <PermissionBox
        requests={[approval({ toolName: 'Write', title: 'Write', input: undefined, text: '/w/b.ts', change: { kind: 'diff', path: '/w/b.ts', newText: 'one\ntwo', wholeFile: true, truncated: true } })]}
        onRespond={() => {}}
      />,
    )
    const added = [...screen.getByTestId('diff-view').querySelectorAll('.aui-diff-add .aui-diff-code')].map((e) => e.textContent)
    expect(added).toEqual(['one', 'two'])
    expect(screen.getByText('파일 전체를 이 내용으로 바꿉니다. 지금 내용은 보이지 않습니다.')).toBeTruthy()
    expect(screen.getByText('내용이 길어 앞부분만 보입니다.')).toBeTruthy()
  })

  // S-48: a MultiEdit (or replace_all, a notebook cell, codex's files) arrives as a patch, and an
  // app tool's preview as an edit of the whole text.
  test('a patch shows each hunk with what it is, and says when it was cut', () => {
    const diff = '@@ -1,1 +1,1 @@ 편집 1/2\n-old\n+new\n@@ -1,1 +1,1 @@ 편집 2/2 · 모든 곳\n-x\n+y\n'
    renderUi(
      <PermissionBox
        requests={[approval({ toolName: 'MultiEdit', title: 'MultiEdit', input: undefined, text: '/w/a.ts', change: { kind: 'unified', path: '/w/a.ts', diff, truncated: true } })]}
        onRespond={() => {}}
      />,
    )
    const view = screen.getByTestId('diff-view')
    expect([...view.querySelectorAll('.aui-diff-hunk-text')].map((e) => e.textContent)).toEqual([
      '@@ -1,1 +1,1 @@ 편집 1/2',
      '@@ -1,1 +1,1 @@ 편집 2/2 · 모든 곳',
    ])
    expect([...view.querySelectorAll('.aui-diff-del .aui-diff-code')].map((e) => e.textContent)).toEqual(['old', 'x'])
    expect([...view.querySelectorAll('.aui-diff-add .aui-diff-code')].map((e) => e.textContent)).toEqual(['new', 'y'])
    expect(screen.getByText('내용이 길어 앞부분만 보입니다.')).toBeTruthy()
  })

  test('a record body an app tool would replace shows the lines that change, under its title', () => {
    renderUi(
      <PermissionBox
        requests={[approval({ toolName: 'update_doc', title: 'update_doc', input: undefined, text: '"body": "…"', change: { kind: 'diff', path: '회의', oldText: '# 회의\n- 자료\n- 일정', newText: '# 회의\n- 자료 준비\n- 일정' } })]}
        onRespond={() => {}}
      />,
    )
    const view = screen.getByTestId('diff-view')
    expect(within(view).getByText('회의')).toBeTruthy()
    expect([...view.querySelectorAll('.aui-diff-del .aui-diff-code')].map((e) => e.textContent)).toEqual(['- 자료'])
    expect([...view.querySelectorAll('.aui-diff-add .aui-diff-code')].map((e) => e.textContent)).toEqual(['- 자료 준비'])
    expect(screen.queryByText('파일 전체를 이 내용으로 바꿉니다. 지금 내용은 보이지 않습니다.')).toBeNull()
  })

  test('a change the app left out says why, and shows no diff', () => {
    renderUi(<PermissionBox requests={[approval({ toolName: 'Edit', title: 'Edit', input: undefined, text: '/w/c.bin', changeOmitted: 'binary' })]} onRespond={() => {}} />)
    expect(screen.queryByTestId('diff-view')).toBeNull()
    expect(screen.getByText('바이너리 내용이라 변경을 보여 줄 수 없습니다.')).toBeTruthy()
    expect(screen.getByText('/w/c.bin')).toBeTruthy()
  })

  test('without a change, a write is drawn as before: the tool over its summary', () => {
    renderUi(<PermissionBox requests={[approval({ toolName: 'Write', title: 'Write', input: undefined, text: '/w/b.ts' })]} onRespond={() => {}} />)
    expect(screen.queryByTestId('diff-view')).toBeNull()
    expect(screen.getByText('/w/b.ts')).toBeTruthy()
  })

  test('a failed answer is shown and the buttons come back', async () => {
    const onRespond = vi.fn().mockRejectedValue(new Error('permission_expired'))
    renderUi(<PermissionBox requests={[approval()]} onRespond={onRespond} />)
    fireEvent.click(screen.getByRole('button', { name: '허용' }))
    expect(await screen.findByText('permission_expired')).toBeTruthy()
    expect(screen.getByRole('button', { name: '허용' }).getAttribute('aria-disabled')).not.toBe('true')
  })

  test('questions: picks and typed text are sent together as answers', async () => {
    const onRespond = vi.fn()
    const req: PermissionRequestView = {
      id: 'q1',
      options: [],
      questions: [
        { header: '범위', question: '어디까지 고칠까요?', options: [{ label: '로그인만' }, { label: '전부' }] },
        { header: '테스트', question: 'WebKit 시험도?', options: [{ label: '예' }, { label: '아니요' }] },
      ],
    }
    renderUi(<PermissionBox requests={[req]} onRespond={onRespond} />)
    const sendAll = () => screen.queryByRole('button', { name: '전체 답변 보내기' })
    fireEvent.click(screen.getByRole('radio', { name: '로그인만' }))
    // Picking in a batch moves to the next question.
    expect(await screen.findByRole('radio', { name: '예' })).toBeTruthy()
    fireEvent.change(screen.getByRole('textbox'), { target: { value: '나중에' } })
    await waitFor(() => expect(sendAll()?.getAttribute('aria-disabled')).not.toBe('true'))
    fireEvent.click(sendAll()!)
    await waitFor(() => expect(onRespond).toHaveBeenCalledWith('q1', 'allow', { '어디까지 고칠까요?': '로그인만', 'WebKit 시험도?': '나중에' }))
  })

  test('an expired or target-only question takes no answer', () => {
    const onRespond = vi.fn()
    renderUi(
      <PermissionBox
        requests={[
          { id: 'q', options: [], questions: [{ question: '이름?' }], expiresAtMs: 1 },
          { id: 'n', options: [], questions: [{ question: '어디?' }], native: true },
        ]}
        onRespond={onRespond}
        now={10}
      />,
    )
    expect(screen.queryByRole('textbox')).toBeNull()
    expect(screen.queryByRole('button', { name: /보내기/ })).toBeNull()
    expect(screen.getByText(/만료되어 답할 수 없습니다/)).toBeTruthy()
  })

  test('a new request never replaces the one shown; when the shown one goes, the next one\'s buttons wait a moment', async () => {
    const onRespond = vi.fn()
    const a = approval({ id: 'a', title: '첫 요청' })
    const b = approval({ id: 'b', title: '둘째 요청' })
    const { rerender } = renderUi(<PermissionBox requests={[a]} onRespond={onRespond} />)
    rerender(<PermissionBox requests={[b, a]} onRespond={onRespond} />)
    expect(screen.getByText('첫 요청')).toBeTruthy()
    rerender(<PermissionBox requests={[b]} onRespond={onRespond} />)
    expect(screen.getByText('둘째 요청')).toBeTruthy()
    expect(screen.getByRole('button', { name: '허용' }).getAttribute('aria-disabled')).toBe('true')
    fireEvent.click(screen.getByRole('button', { name: '허용' }))
    expect(onRespond).not.toHaveBeenCalled()
    await waitFor(() => expect(screen.getByRole('button', { name: '허용' }).getAttribute('aria-disabled')).not.toBe('true'), { timeout: 1500 })
  })

  test('several requests are pill tabs: picking one shows it, and reject is the danger-toned button', () => {
    const onRespond = vi.fn()
    renderUi(<PermissionBox requests={[approval({ id: 'a', title: '첫 요청', toolName: 'Edit' }), approval({ id: 'b', title: '둘째 요청' })]} onRespond={onRespond} />)
    const tabs = screen.getAllByRole('tab')
    expect(tabs.map((t) => [t.textContent, t.getAttribute('aria-selected')])).toEqual([
      ['1Edit', 'true'],
      ['2Bash', 'false'],
    ])
    expect(screen.getByText('첫 요청')).toBeTruthy()
    fireEvent.click(tabs[1]!)
    expect(screen.getByText('둘째 요청')).toBeTruthy()
    expect(screen.queryByText('첫 요청')).toBeNull()
    expect(screen.getByRole('button', { name: '거부' }).getAttribute('data-option-tone')).toBe('reject')
    expect(screen.getByRole('button', { name: '거부' }).style.color).toBe('var(--color-text-error)')
    expect(screen.getByRole('button', { name: '허용' }).style.color).toBe('')
  })

  test('a question lists its options as numbered rows; the picked one is checked', () => {
    renderUi(
      <PermissionBox
        requests={[{ id: 'q', options: [], questions: [{ question: '어디까지?', options: [{ label: '로그인만', description: '가장 작은 변경' }, { label: '전부' }] }] }]}
        onRespond={() => {}}
      />,
    )
    const rows = within(screen.getByRole('radiogroup', { name: '어디까지?' })).getAllByRole('radio')
    expect(rows.map((r) => r.textContent)).toEqual(['1로그인만가장 작은 변경', '2전부'])
    fireEvent.click(rows[1]!)
    expect(rows.map((r) => r.getAttribute('aria-checked'))).toEqual(['false', 'true'])
    // As a radio group: an arrow moves to the next row and picks it, one tab stop in the group.
    rows[1]!.focus()
    fireEvent.keyDown(rows[1]!, { key: 'ArrowUp' })
    const again = within(screen.getByRole('radiogroup', { name: '어디까지?' })).getAllByRole('radio')
    expect(document.activeElement).toBe(again[0])
    expect(again.map((r) => r.getAttribute('aria-checked'))).toEqual(['true', 'false'])
    expect(again.map((r) => r.tabIndex)).toEqual([0, -1])
  })

  test('a single question is sent with its own button, only once answered', async () => {
    const onRespond = vi.fn()
    renderUi(<PermissionBox requests={[{ id: 'q', options: [], questions: [{ question: '이름?' }] }]} onRespond={onRespond} />)
    const send = screen.getByRole('button', { name: '답변 보내기' })
    expect(send.getAttribute('aria-disabled')).toBe('true')
    fireEvent.change(screen.getByRole('textbox'), { target: { value: '아리' } })
    fireEvent.click(screen.getByRole('button', { name: '답변 보내기' }))
    await waitFor(() => expect(onRespond).toHaveBeenCalledWith('q', 'allow', { '이름?': '아리' }))
  })
})
