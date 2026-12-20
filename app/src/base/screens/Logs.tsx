import { useEffect, useRef, useState } from 'react'
import { useLang } from '@ari/agent-ui'
import { Button } from '@astryxdesign/core/Button'
import { EmptyState } from '@astryxdesign/core/EmptyState'
import { Icon } from '@astryxdesign/core/Icon'
import { Switch } from '@astryxdesign/core/Switch'
import { TextInput } from '@astryxdesign/core/TextInput'
import { Check, Copy, Eraser, RefreshCw, ScrollText, Search, SearchX } from 'lucide-react'
import type { AppApi } from '../platform/api'
import { IconTile } from '../art'
import { ErrorNotice, Loading, PageHead, useAction, useResource, useWords } from '../ui'
// A captured line names its level only in its words (the log is the app's stderr): an error or a
// warning gets the theme's mark for it, the rest none.
const levelOf = (text: string) => (/\b(ERROR|FATAL|panicked)\b/.test(text) ? 'error' : /\bWARN(ING)?\b/.test(text) ? 'warning' : null)
export function Logs({ api }: { api: AppApi }) {
  const w = useWords()
  const lang = useLang()
  const resource = useResource(api.logsRecent, 1000)
  const action = useAction()
  const [filter, setFilter] = useState('')
  const [follow, setFollow] = useState(true)
  const [copied, setCopied] = useState(false)
  const box = useRef<HTMLDivElement>(null)
  const previous = useRef('')
  const lines = resource.value ?? []
  const shown = lines.filter((l) => l.text.toLowerCase().includes(filter.trim().toLowerCase()))
  const last = lines.at(-1)
  const signature = last ? `${last.at}:${last.text}` : ''
  useEffect(() => {
    if (follow && signature !== previous.current && box.current) box.current.scrollTop = box.current.scrollHeight
    previous.current = signature
  }, [follow, signature])
  const time = (at: number) => new Date(at).toLocaleTimeString(lang, { hour: '2-digit', minute: '2-digit', second: '2-digit', hour12: false, fractionalSecondDigits: 3 })
  return (
    <main className="page logs-page">
      <PageHead
        title={w('활동 로그', 'Activity log')}
        description={w('최근 1,000줄 · 앱을 닫으면 지워집니다.', 'Last 1,000 lines · cleared when the app closes.')}
      />
      <div className="log-toolbar">
        <TextInput
          label={w('로그 검색', 'Search logs')}
          isLabelHidden
          placeholder={w('로그 검색', 'Search logs')}
          startIcon={Search}
          type="search"
          value={filter}
          onChange={setFilter}
          hasClear
          width="100%"
        />
        <div className="actions">
          <Switch label={w('새 줄 따라가기', 'Follow new lines')} value={follow} onChange={setFollow} />
          <Button label={w('새로 고침', 'Refresh')} icon={<Icon icon={RefreshCw} />} onClick={() => void resource.refresh()} />
          <Button
            label={copied ? w('복사했습니다', 'Copied') : w('보이는 줄 복사', 'Copy visible lines')}
            icon={<Icon icon={copied ? Check : Copy} />}
            onClick={() =>
              void action.run(async () => {
                await api.copyText(shown.map((l) => `${time(l.at)} ${l.text}`).join('\n'))
                setCopied(true)
              })
            }
          />
          <Button
            label={w('지우기', 'Clear')}
            icon={<Icon icon={Eraser} />}
            isDisabled={action.busy}
            onClick={() =>
              void action.run(async () => {
                await api.logsClear()
                await resource.refresh()
              })
            }
          />
        </div>
      </div>
      <ErrorNotice error={resource.error || action.error} />
      {resource.loading ? (
        <Loading />
      ) : !shown.length ? (
        <EmptyState
          icon={<IconTile icon={filter ? SearchX : ScrollText} tone="neutral" size="lg" />}
          title={filter ? w('일치하는 로그가 없습니다', 'No matching logs') : w('아직 로그가 없습니다', 'No logs yet')}
        />
      ) : (
        <div ref={box} className="log-lines" tabIndex={0} aria-label={w('로그 내용', 'Log entries')}>
          {shown.map((line, i) => {
            const level = levelOf(line.text)
            return (
              <div className="log-line" key={`${line.at}-${i}`}>
                <time>{time(line.at)}</time>
                <span>
                  {level && (
                    <Icon
                      icon={level}
                      size="sm"
                      color={level}
                      label={level === 'error' ? w('오류', 'Error') : w('경고', 'Warning')}
                      className="log-level"
                    />
                  )}
                  {line.text}
                </span>
              </div>
            )
          })}
        </div>
      )}
    </main>
  )
}
