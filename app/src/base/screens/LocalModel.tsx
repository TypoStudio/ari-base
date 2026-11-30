// The built-in model's section of the settings window (the localmodel module): what this computer
// can run, the download the user agrees to by one click, and the model once it is installed.
import { useEffect, useRef, useState, type ReactNode } from 'react'
import { AlertDialog } from '@astryxdesign/core/AlertDialog'
import { Badge } from '@astryxdesign/core/Badge'
import { Button } from '@astryxdesign/core/Button'
import { Card } from '@astryxdesign/core/Card'
import { Collapsible } from '@astryxdesign/core/Collapsible'
import { Icon } from '@astryxdesign/core/Icon'
import { SegmentedControl, SegmentedControlItem } from '@astryxdesign/core/SegmentedControl'
import { ProgressBar } from '@astryxdesign/core/ProgressBar'
import { Text } from '@astryxdesign/core/Text'
import { Cpu, FolderOpen, Globe, RotateCcw, Search, Square, Trash2, X } from 'lucide-react'
import type { AppApi, LocalModelFound, LocalModelHub, LocalModelStatus } from '../platform/api'
import { ErrorNotice, Loading, SectionTitle, useAction, useResource, useWords } from '../ui'

const SMALL = { fontSize: 'var(--font-size-sm)' } as const

/** Gigabytes as the download page counts them (10^9), one decimal. */
export const gb = (bytes: number) => `${(bytes / 1e9).toFixed(1)} GB`

export function LocalModel({ api, onChanged }: { api: AppApi; onChanged?: () => void }) {
  const w = useWords()
  const [poll, setPoll] = useState(0)
  const resource = useResource(api.localModelStatus, poll)
  const action = useAction()
  const [tab, setTab] = useState<'recommended' | 'local' | 'hub'>('recommended')
  const [removing, setRemoving] = useState(false)
  const [replacing, setReplacing] = useState<string | null>(null)
  const [found, setFound] = useState<LocalModelFound | null>(null)
  const [hub, setHub] = useState<LocalModelHub | null>(null)
  const [loadingList, setLoadingList] = useState<'found' | 'hub' | null>(null)
  const v = resource.value
  const phase = v?.phase.state
  // No events: ask again once a second, only while a download or a start is under way.
  useEffect(() => setPoll(phase === 'downloading' || phase === 'starting' ? 1000 : 0), [phase])
  // A finished download or start adds or changes the runner in the accounts list.
  const before = useRef(phase)
  useEffect(() => {
    if (before.current && before.current !== phase) onChanged?.()
    before.current = phase
  }, [phase, onChanged])
  const apply = (fn: () => Promise<LocalModelStatus>) =>
    action.run(async () => {
      resource.setValue(await fn())
    })
  // What an earlier click already loaded; nothing here scans or uses the network.
  useEffect(() => {
    api.localModelFound(false).then(setFound, () => {})
    api.localModelHub(false).then(setHub, () => {})
  }, [api])
  const locked = action.busy || phase === 'downloading' || phase === 'starting'
  const sel = v?.selected ?? null
  const download = (id: string) => void apply(() => api.localModelDownload(id))
  // This app keeps one downloaded file: another model replaces it, so ask first.
  const askDownload = (id: string) => (v?.downloaded && v.downloaded.id !== id ? setReplacing(id) : download(id))
  const load = (which: 'found' | 'hub', read: () => Promise<void>) =>
    action.run(async () => {
      setLoadingList(which)
      try {
        await read()
      } finally {
        setLoadingList(null)
      }
    })
  const scan = () => load('found', async () => setFound(await api.localModelFound(true)))
  const pick = () => load('found', async () => setFound(await api.localModelPickFile()))
  const fetchHub = () => load('hub', async () => setHub(await api.localModelHub(true)))
  const ours = sel?.kind !== 'found'
  const remove = (
    <Button
      label={ours ? w('지우기', 'Remove') : w('잊기', 'Forget')}
      icon={<Icon icon={Trash2} />}
      size="sm" style={SMALL}
      isDisabled={action.busy || phase === 'starting'}
      onClick={() => setRemoving(true)}
    />
  )
  // Where a model comes from, readable: the built-in list, a store, or a Hugging Face repo.
  const sourceName = (kind: string, source: string) =>
    kind === 'pinned'
      ? w('내장 목록', 'Built-in list')
      : kind === 'hub'
        ? source
        : ({
            ollama: 'Ollama',
            lmstudio: 'LM Studio',
            huggingface: w('Hugging Face 캐시', 'Hugging Face cache'),
            llamacpp: w('llama.cpp 캐시', 'llama.cpp cache'),
            picked: w('고른 파일', 'Picked file'),
          } as Record<string, string>)[source] ?? source
  // Only what is known is said: no badge at all when the model's tool support is not.
  const toolsBadge = (tools: 'yes' | 'no' | 'hint' | 'unknown') =>
    tools === 'yes' ? (
      <Badge variant="success" label={w('도구 사용 가능', 'Tools available')} />
    ) : tools === 'no' ? (
      <Badge variant="neutral" label={w('도구 사용 불가', 'Tools unavailable')} />
    ) : tools === 'hint' ? (
      <Badge variant="neutral" label={w('도구 지원 예상', 'Tools: likely')} />
    ) : null
  const unusable: Record<string, string> = {
    ollama_tensors: w(
      'Ollama 전용 형식입니다 — Ollama 를 켜 두면 러너로 이미 잡힙니다',
      'Ollama’s own format — with Ollama running, it is already found as a runner',
    ),
    too_large: w('RAM 에 비해 큽니다', 'Too large for this computer’s RAM'),
    projector: w('이미지 보조 파일입니다', 'An image helper file'),
    adapter: w('어댑터 파일입니다', 'An adapter file'),
    embedding: w('임베딩 모델입니다', 'An embedding model'),
    split: w('여러 조각으로 나뉜 파일입니다', 'A file split in parts'),
    no_template: w('대화 형식이 없는 모델입니다 — 대화에 쓸 수 없습니다', 'A model without a chat format — it cannot be used for chat'),
    small_context: w('한 번에 읽을 수 있는 글이 너무 짧은 모델입니다', 'A model that reads too little text at once'),
    not_gguf: w('GGUF 파일이 아닙니다', 'Not a GGUF file'),
  }
  // RAM as people know their machine: binary units, whole numbers (16 GB), unlike file sizes.
  const ram = v ? `${Math.round(v.ramBytes / 2 ** 30)} GB` : ''
  const hubLoaded = hub != null && (hub.fetchedAt != null || hub.failure != null)
  const inUse = <Text type="supporting">{w('사용 중', 'In use')}</Text>
  // A file this app downloaded earlier is used again in place, without another download.
  const downloadedId = v?.downloaded?.id
  const reuse = (id: string) => (
    <Button label={w('사용', 'Use')} size="sm" style={SMALL} isDisabled={locked} onClick={() => void apply(() => api.localModelUse(id))} />
  )
  const getButton = (id: string, primary?: boolean) =>
    downloadedId === id ? (
      reuse(id)
    ) : (
      <Button label={w('내려받기', 'Download')} size="sm" style={SMALL} variant={primary ? 'primary' : undefined} isDisabled={locked} onClick={() => askDownload(id)} />
    )
  const listedIds = new Set([...(v?.models ?? []).map((m) => m.id), ...(hub?.entries ?? []).map((m) => m.id)])
  const orphan = v?.downloaded && sel?.id !== v.downloaded.id && !listedIds.has(v.downloaded.id) ? v.downloaded : null
  const stateBadge =
    v && v.phase.state !== 'failed' && sel && !sel.missing ? (
      <Badge
        variant={v.phase.state === 'running' ? 'success' : 'neutral'}
        label={v.phase.state === 'running' ? w('실행 중', 'Running') : v.phase.state === 'starting' ? w('시작 중', 'Starting') : w('준비됨', 'Ready')}
      />
    ) : null

  return (
    <Card>
      <div className="stack">
        <SectionTitle icon={Cpu}>{w('내장 모델', 'Built-in model')}</SectionTitle>
        <ErrorNotice
          error={action.error || resource.error || (v?.phase.state === 'failed' ? { message: v.phase.message } : null)}
          retry={() => void resource.refresh()}
        />
        {resource.loading ? (
          <Loading />
        ) : v ? (
          <>
            {!v.supported || phase === 'unsupported' ? (
              <Text>{v.reason ?? w('이 컴퓨터에서는 쓸 수 없습니다.', 'Not available on this computer.')}</Text>
            ) : v.phase.state === 'downloading' ? (
              <>
                <Text role="status">
                  {v.phase.what === 'engine'
                    ? w('실행 엔진(llama.cpp)을 내려받는 중입니다', 'Downloading the engine (llama.cpp)')
                    : w('모델을 내려받는 중입니다', 'Downloading the model')}
                </Text>
                <ProgressBar
                  label={w('내려받기 진행', 'Download progress')}
                  isLabelHidden
                  value={v.phase.received}
                  max={Math.max(v.phase.total, 1)}
                  formatValueLabel={(value, max) => `${Math.floor((value / max) * 100)}%`}
                  hasValueLabel
                />
                <Text type="supporting">
                  {gb(v.phase.received)} / {v.phase.total > 0 ? gb(v.phase.total) : '…'}
                </Text>
                <div className="actions">
                  <Button
                    label={w('취소', 'Cancel')}
                    icon={<Icon icon={X} />}
                    size="sm" style={SMALL}
                    onClick={() => void apply(api.localModelCancel)}
                  />
                </div>
              </>
            ) : null}
            {v.supported && phase !== 'unsupported' && phase !== 'downloading' && (
              <>
                {(sel || orphan || v.phase.state === 'failed') && (
                  <div className="aui-list">
                    {sel && (
                      <div className="aui-item">
                        <div className="aui-item-main">
                          <div className="aui-item-title">
                            <Text weight="semibold">{sel.label}</Text>
                            {stateBadge}
                            {toolsBadge(sel.tools)}
                          </div>
                          <Text type="supporting">
                            {gb(sel.bytes)} · {sourceName(sel.kind, sel.source)}
                          </Text>
                          {sel.missing && (
                            <Text role="status">
                              {w(
                                '파일이 없어졌거나 바뀌었습니다. 이 앱에서 잊고 다른 모델을 고르십시오.',
                                'The file is gone or has changed. Forget it here and pick another model.',
                              )}
                            </Text>
                          )}
                        </div>
                        <div className="aui-item-side">
                          {v.phase.state === 'failed' && (
                            <Button
                              label={w('다시 시작', 'Start again')}
                              icon={<Icon icon={RotateCcw} />}
                              size="sm" style={SMALL}
                              variant="primary"
                              isDisabled={action.busy}
                              onClick={() => void apply(api.localModelStop)}
                            />
                          )}
                          {v.phase.state === 'running' && (
                            <Button
                              label={w('중지', 'Stop')}
                              icon={<Icon icon={Square} />}
                              size="sm" style={SMALL}
                              isDisabled={action.busy}
                              onClick={() => void apply(api.localModelStop)}
                            />
                          )}
                          {remove}
                        </div>
                      </div>
                    )}
                    {!sel && v.phase.state === 'failed' && (
                      <div className="aui-item">
                        <div className="aui-item-main" />
                        <div className="aui-item-side">{remove}</div>
                      </div>
                    )}
                    {orphan && (
                      <div className="aui-item" role="group" aria-label={orphan.label}>
                        <div className="aui-item-main">
                          <Text weight="semibold">{orphan.label}</Text>
                          <Text type="supporting">{w('내려받아 둔 모델', 'Downloaded earlier')}</Text>
                        </div>
                        <div className="aui-item-side">
                          <div className="aui-cell aui-cell-fact">
                            <span>{w('용량', 'Size')}</span>
                            <span>{gb(orphan.bytes)}</span>
                          </div>
                          <div className="aui-cell aui-cell-act">{reuse(orphan.id)}</div>
                        </div>
                      </div>
                    )}
                  </div>
                )}
                <SegmentedControl label={w('모델 고르기', 'Choose a model')} value={tab} onChange={(t) => setTab(t as typeof tab)} size="sm" style={SMALL}>
                  <SegmentedControlItem value="recommended" label={w('추천', 'Recommended')} />
                  <SegmentedControlItem value="local" label={w('이 컴퓨터', 'On this computer')} />
                  <SegmentedControlItem value="hub" label="Hugging Face" />
                </SegmentedControl>

                {tab === 'recommended' && (
                  <>
                    <Text type="supporting">
                      {w('구독이나 다른 프로그램 없이 이 컴퓨터에서 직접 실행합니다.', 'Runs on this computer, with no subscription or other program.')}
                      {v.models.some((m) => m.recommended && m.fits) &&
                        ` ${w(`추천은 RAM ${ram}에 맞는 가장 큰 모델입니다.`, `The pick is the largest that fits this computer’s RAM (${ram}).`)}`}
                      {v.freeDiskBytes != null && ` ${w('남은 디스크', 'Free disk')}: ${gb(v.freeDiskBytes)}`}
                    </Text>
                    <div className="aui-list">
                      {v.models.map((m) => (
                        <Row
                          key={m.id}
                          name={m.label}
                          badge={m.recommended && m.fits ? <Badge variant="blue" label={w('추천', 'Recommended')} /> : null}
                          bytes={m.bytes}
                          remark={!m.fits && w('너무 큼', 'Too large')}
                          action={m.fits && (sel?.id === m.id ? inUse : getButton(m.id, m.recommended))}
                        />
                      ))}
                    </div>
                  </>
                )}

                {tab === 'local' && (
                  <>
                    <div className="actions">
                      <Button
                        label={found?.scanned ? w('다시 찾기', 'Search again') : w('찾기', 'Search')}
                        icon={<Icon icon={Search} />}
                        size="sm" style={SMALL}
                        isDisabled={locked}
                        onClick={() => void scan()}
                      />
                      <Button
                        label={w('파일 고르기…', 'Pick a file…')}
                        icon={<Icon icon={FolderOpen} />}
                        size="sm" style={SMALL}
                        isDisabled={locked}
                        onClick={() => void pick()}
                      />
                    </div>
                    {loadingList === 'found' && <Loading />}
                    {found?.scanned && found.entries.length === 0 && loadingList !== 'found' && (
                      <Text type="supporting">{w('찾은 모델이 없습니다', 'No models found')}</Text>
                    )}
                    {found && found.entries.length > 0 && (
                      <div className="aui-list">
                        {found.entries.map((m) => (
                          <Row
                            key={m.id}
                            name={m.label}
                            byline={[sourceName('found', m.source), m.quant].filter(Boolean).join(' · ')}
                            bytes={m.bytes}
                            remark={!m.usable && m.reason && (unusable[m.reason] ?? m.reason)}
                            action={m.usable && (sel?.id === m.id ? inUse : reuse(m.id))}
                          />
                        ))}
                      </div>
                    )}
                  </>
                )}

                {tab === 'hub' && (
                  <>
                    <div className="actions">
                      <Button
                        label={hub?.failure ? w('다시 시도', 'Try again') : hubLoaded ? w('새로 고침', 'Refresh') : w('목록 불러오기', 'Load the list')}
                        icon={<Icon icon={Globe} />}
                        size="sm" style={SMALL}
                        isDisabled={locked}
                        onClick={() => void fetchHub()}
                      />
                    </div>
                    {loadingList === 'hub' && <Loading />}
                    {hub?.failure && loadingList !== 'hub' && <Text role="status">{hub.failure}</Text>}
                    {hubLoaded && !hub?.failure && hub.entries.length === 0 && loadingList !== 'hub' && (
                      <Text type="supporting">{w('이 컴퓨터에 맞는 새 모델이 없습니다', 'No new model fits this computer')}</Text>
                    )}
                    {hub && hub.entries.length > 0 && (
                      <>
                        <Text type="supporting">
                          {w(
                            'Hugging Face 의 정해진 게시자 목록에서 가져오며, Hugging Face 가 알리는 파일 해시로 확인합니다. 이 앱이 시험한 모델은 아닙니다.',
                            'These come from a fixed list of publishers on Hugging Face and are checked against Hugging Face’s own file hash. This app has not tested them.',
                          )}
                        </Text>
                        <div className="aui-list">
                          {hub.entries.map((m) => (
                            <Row
                              key={m.id}
                              name={m.label}
                              badge={toolsBadge(m.toolsHint === true ? 'hint' : 'unknown')}
                              byline={[m.publisher, m.quant].filter(Boolean).join(' · ')}
                              bytes={m.bytes}
                              action={sel?.id === m.id ? inUse : getButton(m.id)}
                            />
                          ))}
                        </div>
                      </>
                    )}
                  </>
                )}

                <Text type="supporting">
                  {w(
                    '설명은 모델 크기를 기준으로 한 일반적인 안내입니다.',
                    'The descriptions are general guidance based on model size.',
                  )}
                </Text>
                <Collapsible defaultIsOpen={false} trigger={w('라이선스', 'Licenses')}>
                  <div className="stack">
                    <Text type="supporting">
                      {w(
                        '모델과 엔진을 만든 곳이 정한 사용 조건입니다. 내려받기 전에 확인할 수 있습니다.',
                        'The terms of use set by whoever made the model and the engine. You can read them before downloading.',
                      )}
                    </Text>
                    <Text type="supporting">{`llama.cpp — ${v.engine.license}`}</Text>
                    {[...v.models, ...(hub?.entries ?? [])].map((m) => (
                      <Button
                        key={m.id}
                        label={`${m.label} — ${m.license}`}
                        variant="ghost"
                        size="sm" style={SMALL}
                        onClick={() => void action.run(() => api.openLink(m.page))}
                      />
                    ))}
                  </div>
                </Collapsible>
              </>
            )}
          </>
        ) : null}
      </div>
      <AlertDialog
        isOpen={removing}
        onOpenChange={setRemoving}
        title={ours ? w('내장 모델을 지우시겠습니까?', 'Remove the built-in model?') : w('이 모델을 잊으시겠습니까?', 'Forget this model?')}
        description={
          ours
            ? w(
                '모델 파일을 지웁니다. 다시 쓰려면 다시 내려받아야 합니다.',
                'The model file is deleted. You would have to download it again.',
              )
            : w(
                '이 앱에서만 잊습니다 — 파일은 그대로 둡니다.',
                'Only this app forgets it — the file stays where it is.',
              )
        }
        actionLabel={ours ? w('지우기', 'Remove') : w('잊기', 'Forget')}
        cancelLabel={w('취소', 'Cancel')}
        onAction={() => {
          setRemoving(false)
          void apply(api.localModelRemove)
        }}
      />
      <AlertDialog
        isOpen={replacing != null}
        onOpenChange={(open) => !open && setReplacing(null)}
        title={w('내려받은 모델을 바꾸시겠습니까?', 'Replace the downloaded model?')}
        description={w(
          `이 앱은 내려받은 모델을 하나만 둡니다. ${v?.downloaded?.label ?? ''} 파일이 지워지고 새 모델을 내려받습니다.`,
          `This app keeps one downloaded model. ${v?.downloaded?.label ?? ''} is deleted and the new one is downloaded.`,
        )}
        actionLabel={w('내려받기', 'Download')}
        cancelLabel={w('취소', 'Cancel')}
        onAction={() => {
          const id = replacing
          setReplacing(null)
          if (id) download(id)
        }}
      />
    </Card>
  )
}

/** A rule of thumb from the file size: what a model of this size is good for. */
export function suitedFor(bytes: number, label: string, w: (ko: string, en: string) => string) {
  const g = bytes / 1e9
  const size =
    g < 4
      ? w('가장 가볍고 빠릅니다. 짧은 질문, 간단한 요약과 고쳐 쓰기에 맞습니다. 긴 글이나 복잡한 지시에는 약합니다.', 'The lightest and fastest. Good for short questions, simple summaries and rewrites; weak on long texts or complex instructions.')
      : g < 6
        ? w('가벼운 일상 작업에 맞습니다. 요약, 번역, 글 다듬기.', 'Good for light everyday work: summaries, translation, polishing text.')
        : g < 10
          ? w('균형 잡힌 선택입니다. 긴 글 다듬기, 여러 단계의 지시, 도구 사용이 더 안정적입니다.', 'A balanced choice. More reliable for long texts, multi-step instructions and tool use.')
          : g <= 20
            ? w('복잡한 글쓰기와 추론, 도구를 여러 번 쓰는 작업에 맞습니다. 답이 느리고 RAM 을 많이 씁니다.', 'Good for complex writing, reasoning and work that uses tools many times. Slower, and uses a lot of RAM.')
            : w('가장 어려운 작업용입니다. 매우 느릴 수 있습니다.', 'For the hardest work. It can be very slow.')
  return /cod(e|er)/i.test(label) ? `${size} ${w('코드 작업에 맞춰진 모델입니다.', 'Tuned for coding.')}` : size
}

/** One model in a list: its name (the only strong text), what it suits, the size in its own column and one action. */
function Row({
  name,
  badge,
  byline,
  bytes,
  remark,
  action,
}: {
  name: string
  badge?: ReactNode
  byline?: string
  bytes: number
  remark?: ReactNode | false
  action?: ReactNode
}) {
  const w = useWords()
  return (
    <div role="group" aria-label={name} className={remark ? 'aui-item aui-item-dim' : 'aui-item'}>
      <div className="aui-item-main">
        <div className="aui-item-title">
          <Text weight="semibold">{name}</Text>
          {badge}
          {byline && <Text type="supporting">{byline}</Text>}
        </div>
        <Text type="supporting">{remark || suitedFor(bytes, name, w)}</Text>
      </div>
      <div className="aui-item-side">
        <div className="aui-cell aui-cell-fact">
          <span>{w('용량', 'Size')}</span>
          <span>{gb(bytes)}</span>
        </div>
        <div className="aui-cell aui-cell-act">{action || null}</div>
      </div>
    </div>
  )
}
