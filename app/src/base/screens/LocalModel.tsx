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
import { Cpu, FolderOpen, Globe, Pause, Play, RotateCcw, Search, Square, Trash2 } from 'lucide-react'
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
  const [discarding, setDiscarding] = useState(false)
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
  // This app keeps one downloaded file, and one paused download: another model replaces them, so ask first.
  const paused = v?.paused ?? null
  const replaces = (id: string | null) => !!(v?.downloaded && v.downloaded.id !== id)
  const drops = (id: string | null) => !!(paused && paused.id !== id)
  const askDownload = (id: string) => (replaces(id) || drops(id) ? setReplacing(id) : download(id))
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
      <Badge variant="success" label={w('앱 기능 사용 가능', 'Works with the app’s features')} />
    ) : tools === 'no' ? (
      <Badge variant="neutral" label={w('대화만 가능', 'Chat only')} />
    ) : tools === 'hint' ? (
      <Badge variant="neutral" label={w('앱 기능 사용 예상', 'May work with the app’s features')} />
    ) : null
  const unusable: Record<string, string> = {
    ollama_tensors: w(
      'Ollama 전용 형식이라 여기서는 쓸 수 없습니다. Ollama 를 켜 두면 AI 에이전트 목록에 나타납니다.',
      'This is Ollama’s own format, so it cannot be used here. With Ollama running, it appears in the AI agent list.',
    ),
    too_large: w('이 컴퓨터에는 너무 큰 모델입니다.', 'Too large for this computer.'),
    projector: w('이미지를 읽는 보조 파일이라 혼자서는 쓸 수 없습니다.', 'A helper file for reading images; it cannot be used on its own.'),
    adapter: w('다른 모델에 덧붙이는 파일이라 혼자서는 쓸 수 없습니다.', 'An add-on for another model; it cannot be used on its own.'),
    embedding: w('글을 비교하는 용도의 모델이라 대화에는 쓸 수 없습니다.', 'Made for comparing texts, so it cannot be used for chat.'),
    split: w('여러 조각으로 나뉜 파일이라 쓸 수 없습니다.', 'A file split in parts; it cannot be used.'),
    no_template: w('대화에 쓸 수 없는 모델입니다.', 'A model that cannot be used for chat.'),
    small_context: w('한 번에 읽을 수 있는 글이 너무 짧은 모델입니다.', 'A model that can read too little text at once.'),
    not_gguf: w('AI 모델 파일이 아닙니다.', 'Not an AI model file.'),
  }
  const hubLoaded = hub != null && (hub.fetchedAt != null || hub.failure != null)
  const inUse = <Text type="supporting">{w('사용 중', 'In use')}</Text>
  // A file this app downloaded earlier is used again in place, without another download.
  const downloadedId = v?.downloaded?.id
  const reuse = (id: string) => (
    <Button label={w('사용', 'Use')} size="sm" style={SMALL} isDisabled={locked} onClick={() => void apply(() => api.localModelUse(id))} />
  )
  const resume = (id: string, primary?: boolean) => (
    <Button
      label={w('이어받기', 'Resume')}
      icon={<Icon icon={Play} />}
      size="sm" style={SMALL}
      variant={primary ? 'primary' : undefined}
      isDisabled={locked}
      onClick={() => download(id)}
    />
  )
  const getButton = (id: string, primary?: boolean) =>
    paused?.id === id ? (
      resume(id, primary)
    ) : downloadedId === id ? (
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
                    ? w('AI 를 돌리는 프로그램을 내려받는 중입니다', 'Downloading the program that runs the AI')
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
                    label={w('일시중지', 'Pause')}
                    icon={<Icon icon={Pause} />}
                    size="sm" style={SMALL}
                    onClick={() => void apply(api.localModelCancel)}
                  />
                </div>
              </>
            ) : null}
            {v.supported && phase !== 'unsupported' && phase !== 'downloading' && (
              <>
                {paused && (
                  <>
                    <Text weight="semibold">{paused.label}</Text>
                    <Text role="status">
                      {w('내려받기를 멈췄습니다', 'Download paused')} · {w(`${gb(paused.received)} / ${gb(paused.total)} 받음`, `${gb(paused.received)} / ${gb(paused.total)} received`)}
                    </Text>
                    <ProgressBar
                      label={w('내려받기 진행', 'Download progress')}
                      isLabelHidden
                      value={paused.received}
                      max={Math.max(paused.total, 1)}
                      formatValueLabel={(value, max) => `${Math.floor((value / max) * 100)}%`}
                      hasValueLabel
                    />
                    <div className="actions">
                      {resume(paused.id, true)}
                      <Button
                        label={w('받던 것 지우기', 'Discard')}
                        variant="ghost"
                        size="sm" style={SMALL}
                        isDisabled={locked}
                        onClick={() => setDiscarding(true)}
                      />
                    </div>
                  </>
                )}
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
                          {!sel.missing && (v.phase.state === 'ready' || v.phase.state === 'running') && (
                            <Text>
                              {w('AI 에이전트 목록에 나타나며, 대화에서 골라 쓸 수 있습니다.', 'It appears in the AI agent list, and you can choose it in a conversation.')}
                            </Text>
                          )}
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
                <Text>
                  {w(
                    '인터넷 없이 이 컴퓨터 안에서 도는 AI 입니다. 한 번 내려받으면 계속 쓸 수 있고, 대화 내용이 밖으로 나가지 않습니다. 잘 모르겠으면 ‘추천’이 붙은 것을 받으십시오.',
                    'An AI that runs inside this computer, with no internet needed once it is downloaded. What you say never leaves this computer. If you are not sure, pick the one marked ‘Recommended’.',
                  )}
                </Text>
                <SegmentedControl label={w('모델 고르기', 'Choose a model')} value={tab} onChange={(t) => setTab(t as typeof tab)} size="sm" style={SMALL}>
                  <SegmentedControlItem value="recommended" label={w('추천', 'Recommended')} />
                  <SegmentedControlItem value="local" label={w('이미 받은 모델', 'Already on this computer')} />
                  <SegmentedControlItem value="hub" label={w('더 많은 모델', 'More models')} />
                </SegmentedControl>

                {tab === 'recommended' && (
                  <>
                    <Text type="supporting">
                      {w('추천은 이 컴퓨터에서 무리 없이 돌아가는 가장 큰 모델입니다.', 'The recommended one is the largest that runs comfortably on this computer.')}
                      {` ${w('내려받는 데 디스크 공간과 몇 분이 걸립니다. 도중에 일시중지했다가 나중에 이어받을 수 있고, 앱을 껐다 켜도 이어집니다.', 'Downloading takes disk space and a few minutes. You can pause it and continue later, even after quitting the app.')}`}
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
                    <Text type="supporting">
                      {w('이 컴퓨터에 이미 있는 AI 모델을 찾아 그대로 씁니다. 다시 내려받지 않아도 됩니다.', 'Finds AI models already on this computer and uses them as they are. No new download is needed.')}
                    </Text>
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
                            byline={sourceName('found', m.source)}
                            hint={m.quant}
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
                    <Text type="supporting">
                      {w(
                        'Hugging Face 에서 가져옵니다. 널리 알려진 게시자의 모델만 보이고, 내려받는 동안 파일이 맞는지 확인합니다. 이 앱에서 직접 써 본 모델은 아닙니다.',
                        'These come from Hugging Face. Only models from well-known publishers are listed, and each file is checked while it downloads. This app has not tried them itself.',
                      )}
                    </Text>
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
                        <div className="aui-list">
                          {hub.entries.map((m) => (
                            <Row
                              key={m.id}
                              name={m.label}
                              badge={toolsBadge(m.toolsHint === true ? 'hint' : 'unknown')}
                              byline={m.publisher}
                              hint={m.quant}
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
        isOpen={discarding}
        onOpenChange={setDiscarding}
        title={w('받던 것을 지우시겠습니까?', 'Discard the paused download?')}
        description={w(
          '지금까지 받은 부분을 지워 디스크 공간을 비웁니다. 다음에 내려받으면 처음부터 다시 받습니다.',
          'What was received so far is deleted, which frees the disk space. Next time, the download starts over.',
        )}
        actionLabel={w('지우기', 'Discard')}
        cancelLabel={w('취소', 'Cancel')}
        onAction={() => {
          setDiscarding(false)
          void apply(api.localModelDiscard)
        }}
      />
      <AlertDialog
        isOpen={replacing != null}
        onOpenChange={(open) => !open && setReplacing(null)}
        title={replaces(replacing) ? w('내려받은 모델을 바꾸시겠습니까?', 'Replace the downloaded model?') : w('다른 모델을 내려받으시겠습니까?', 'Download another model?')}
        description={[
          drops(replacing) && w(`받다 만 ${paused?.label ?? ''} 내려받기는 지워집니다.`, `The paused download of ${paused?.label ?? ''} is discarded.`),
          replaces(replacing) &&
            w(
              `이 앱은 내려받은 모델을 하나만 둡니다. ${v?.downloaded?.label ?? ''} 파일이 지워지고 새 모델을 내려받습니다.`,
              `This app keeps one downloaded model. ${v?.downloaded?.label ?? ''} is deleted and the new one is downloaded.`,
            ),
        ]
          .filter(Boolean)
          .join(' ')}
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

/** A rule of thumb from the file size, in plain words: a headline of what the model is like and one sentence of what it is good and not good at. */
export function suitedFor(bytes: number, label: string, w: (ko: string, en: string) => string) {
  const g = bytes / 1e9
  const tier =
    g < 4
      ? {
          headline: w('가볍고 빠름', 'Light and fast'),
          detail: w('짧은 질문과 간단한 요약, 글 고쳐 쓰기에 좋습니다. 긴 글이나 복잡한 부탁은 어려워합니다.', 'Good for short questions, simple summaries and rewriting. Struggles with long texts or complicated requests.'),
        }
      : g < 6
        ? {
            headline: w('일상 작업용', 'For everyday tasks'),
            detail: w('요약, 번역, 글 다듬기 같은 가벼운 일상 작업에 알맞습니다.', 'Fits light everyday work such as summaries, translation and polishing text.'),
          }
        : g < 10
          ? {
              headline: w('균형 잡힌 선택', 'A balanced choice'),
              detail: w('긴 글 다듬기나 여러 단계의 부탁도 비교적 안정적으로 해내고, 앱 기능도 더 잘 씁니다.', 'Handles long texts and multi-step requests more reliably, and makes better use of the app’s features.'),
            }
          : g <= 20
            ? {
                headline: w('똑똑하지만 느림', 'Smarter, but slower'),
                detail: w('복잡한 글쓰기와 어려운 부탁에 좋습니다. 답이 느리고 컴퓨터 자원을 많이 씁니다.', 'Good for complex writing and hard requests. Answers come slowly and it uses a lot of this computer’s resources.'),
              }
            : {
                headline: w('가장 강력 · 매우 느림', 'The strongest · very slow'),
                detail: w('가장 어려운 작업용입니다. 답이 아주 오래 걸릴 수 있고, 성능이 낮은 컴퓨터에서는 쓰기 어렵습니다.', 'For the hardest work. Answers can take very long, and it is hard to use on a modest computer.'),
              }
  return /cod(e|er)/i.test(label) ? { ...tier, headline: `${tier.headline} · ${w('코드 작업용', 'for coding')}` } : tier
}

/** One model in a list: a plain headline (the strong text) and sentence, then its name and size as quiet facts, and one action. */
function Row({
  name,
  badge,
  byline,
  hint,
  bytes,
  remark,
  action,
}: {
  name: string
  badge?: ReactNode
  byline?: string
  /** Developer detail (the file's quantisation): only in the row's tooltip. */
  hint?: string | null
  bytes: number
  remark?: ReactNode | false
  action?: ReactNode
}) {
  const w = useWords()
  const { headline, detail } = suitedFor(bytes, name, w)
  return (
    <div role="group" aria-label={name} title={hint ?? undefined} className={remark ? 'aui-item aui-item-dim' : 'aui-item'}>
      <div className="aui-item-main">
        <div className="aui-item-title">
          <Text weight="semibold">{remark ? name : headline}</Text>
          {badge}
        </div>
        <Text>{remark || detail}</Text>
        <div className="aui-item-meta">
          {!remark && <span>{name}</span>}
          {byline && <span>{byline}</span>}
          <span>
            <span>{w('용량', 'Size')}</span> <span>{gb(bytes)}</span>
          </span>
        </div>
      </div>
      <div className="aui-item-side">
        <div className="aui-cell aui-cell-act">{action || null}</div>
      </div>
    </div>
  )
}
