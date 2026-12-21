// The built-in model's section of the settings window: what this computer can run, the download the
// user agrees to by one click, and the models added — as many as the user likes, each picked per
// conversation, several running at once as memory allows.
import { useEffect, useRef, useState, type ReactNode } from 'react'
import { Badge } from '@astryxdesign/core/Badge'
import { Button } from '@astryxdesign/core/Button'
import { Card } from '@astryxdesign/core/Card'
import { Collapsible } from '@astryxdesign/core/Collapsible'
import { Icon } from '@astryxdesign/core/Icon'
import { SegmentedControl, SegmentedControlItem } from '@astryxdesign/core/SegmentedControl'
import { ProgressBar } from '@astryxdesign/core/ProgressBar'
import { Text } from '@astryxdesign/core/Text'
import { TextInput } from '@astryxdesign/core/TextInput'
import { Cpu, Download, ExternalLink, FileCheck, FolderOpen, Globe, HardDrive, Pause, Play, RotateCcw, Search, Square, Trash2 } from 'lucide-react'
import type { AppApi, LocalModelAdded, LocalModelFound, LocalModelHub, LocalModelStatus } from '../platform/api'
import type { LocalModelAdapter, LocalModelHubEntry } from '../platform/dto'
import { ErrorNotice, Loading, SectionTitle, errorText, useAction, useLang, useResource, useWords } from '../ui'
import { NoticeDialog } from '../notice'

const SMALL = { fontSize: 'var(--font-size-sm)' } as const

/** How long typing rests before the search is sent. */
export const SEARCH_DELAY_MS = 500

/** Gigabytes as the download page counts them (10^9), one decimal. */
export const gb = (bytes: number) => `${(bytes / 1e9).toFixed(1)} GB`
/** Whole megabytes (10^6), grouped: a download of many gigabytes visibly moves. */
export const mb = (bytes: number) => `${Math.floor(bytes / 1e6).toLocaleString('en-US')} MB`
/** A rate in megabytes a second, one decimal. */
export const mbps = (bytesPerSecond: number) => `${(bytesPerSecond / 1e6).toFixed(1)} MB/s`

/**
 * How fast `received` grows, in bytes a second, over the last few seconds of readings; `null`
 * until two readings a second apart, and again from a reading that went back or while `active`
 * is false (a pause, or a check of what an earlier run kept).
 */
export function useRate(received: number | null, active: boolean): number | null {
  const samples = useRef<{ at: number; received: number }[]>([])
  const [rate, setRate] = useState<number | null>(null)
  useEffect(() => {
    if (!active || received == null) {
      samples.current = []
      setRate(null)
      return
    }
    const at = Date.now()
    const kept = samples.current.filter((s) => at - s.at <= 5000 && s.received <= received)
    samples.current = [...kept, { at, received }]
    const first = samples.current[0]!
    const seconds = (at - first.at) / 1000
    setRate(seconds >= 1 ? (received - first.received) / seconds : null)
  }, [received, active])
  return rate
}

export function LocalModel({ api, onChanged }: { api: AppApi; onChanged?: () => void }) {
  const w = useWords()
  const lang = useLang()
  const [poll, setPoll] = useState(0)
  const resource = useResource(api.localModelStatus, poll)
  const action = useAction()
  const [tab, setTab] = useState<'recommended' | 'local' | 'hub'>('recommended')
  const [removing, setRemoving] = useState<LocalModelAdded | null>(null)
  const [removingLora, setRemovingLora] = useState<{ model: LocalModelAdded; adapter: LocalModelAdapter } | null>(null)
  // The model each Hugging Face LoRA row will be added to (by the entry's id); the first fit when not chosen.
  const [loraChoice, setLoraChoice] = useState<Record<string, string>>({})
  const [replacing, setReplacing] = useState<string | null>(null)
  const [discarding, setDiscarding] = useState(false)
  const [found, setFound] = useState<LocalModelFound | null>(null)
  const [hub, setHub] = useState<LocalModelHub | null>(null)
  // The Hugging Face tab: what is typed, the last search's answer, and whether a fetch is under way.
  const [hubQuery, setHubQuery] = useState('')
  const [searched, setSearched] = useState<LocalModelHub | null>(null)
  const [listLoading, setListLoading] = useState(false)
  const [searchLoading, setSearchLoading] = useState(false)
  // Only the newest ask of each kind is shown.
  const listAsk = useRef(0)
  const searchAsk = useRef(0)
  const [loadingList, setLoadingList] = useState<'found' | null>(null)
  const v = resource.value
  const phase = v?.phase.state
  const downloading = v?.phase.state === 'downloading' ? v.phase : null
  const rate = useRate(downloading?.received ?? null, !!downloading && !downloading.checking)
  // No events: ask again once a second, only while a download or a start is under way.
  useEffect(() => setPoll(phase === 'downloading' || phase === 'starting' ? 1000 : 0), [phase])
  // A finished download or start adds or changes the runner in the accounts list.
  const before = useRef(phase)
  useEffect(() => {
    if (before.current && before.current !== phase) onChanged?.()
    before.current = phase
  }, [phase, onChanged])
  // An addition, a removal or a new default changes the runner's models with no change of phase.
  const apply = (fn: () => Promise<LocalModelStatus>) =>
    action.run(async () => {
      const next = await fn()
      const ids = (s: LocalModelStatus | null | undefined) => (s?.added ?? []).map((a) => a.id).join(' ')
      const changed = ids(next) !== ids(resource.value)
      resource.setValue(next)
      if (changed) onChanged?.()
    })
  // What was already loaded; nothing here scans or uses the network (the Hugging Face tab does once opened).
  useEffect(() => {
    api.localModelFound(false).then(setFound, () => {})
    api.localModelHub(false).then((cached) => setHub((h) => (h && (h.fetchedAt != null || h.failure != null) ? h : cached)), () => {})
  }, [api])
  const locked = action.busy || phase === 'downloading' || phase === 'starting'
  const added = v?.added ?? []
  const addedIds = new Set(added.map((a) => a.id))
  const download = (id: string) => void apply(() => api.localModelDownload(id))
  // This app keeps one paused download: another model's download discards it, so ask first.
  const paused = v?.paused ?? null
  const drops = (id: string | null) => !!(paused && paused.id !== id)
  const askDownload = (id: string) => (drops(id) ? setReplacing(id) : download(id))
  const load = (which: 'found', read: () => Promise<void>) =>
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
  // The list of what is popular, and a search of it. Neither takes the action lock, so other buttons
  // stay usable while they load.
  const fetchList = async () => {
    const ask = ++listAsk.current
    setListLoading(true)
    try {
      const next = await api.localModelHub(true)
      if (ask === listAsk.current) setHub(next)
    } catch (e) {
      if (ask === listAsk.current) setHub((h) => ({ query: null, fetchedAt: null, skipped: 0, entries: [], ...h, failure: errorText(e, lang === 'ko') }))
    } finally {
      if (ask === listAsk.current) setListLoading(false)
    }
  }
  const fetchSearch = async (query: string) => {
    const ask = ++searchAsk.current
    setSearchLoading(true)
    try {
      const next = await api.localModelHub(true, query)
      if (ask === searchAsk.current) setSearched(next)
    } catch (e) {
      if (ask === searchAsk.current) setSearched({ query, fetchedAt: null, failure: errorText(e, lang === 'ko'), skipped: 0, entries: [] })
    } finally {
      if (ask === searchAsk.current) setSearchLoading(false)
    }
  }
  const hubLoaded = hub != null && (hub.fetchedAt != null || hub.failure != null)
  const query = hubQuery.trim()
  const searching = query !== ''
  // Opening the tab loads the list by itself, once; typing searches after a short rest.
  useEffect(() => {
    if (tab !== 'hub') return
    if (searching) {
      const timer = setTimeout(() => void fetchSearch(query), SEARCH_DELAY_MS)
      return () => clearTimeout(timer)
    }
    // Cleared: an answer still coming for an earlier search is dropped.
    searchAsk.current++
    setSearched(null)
    setSearchLoading(false)
    if (!hubLoaded && !listLoading) void fetchList()
    // eslint-disable-next-line react-hooks/exhaustive-deps -- the fetches are new each render; their inputs are listed
  }, [tab, query, hubLoaded])
  const hubLoading = searching ? searchLoading : listLoading
  const shownHub = searching ? searched : hub
  // What 삭제 does to the model's file, said before it is done: deleted, or only taken off the list.
  const removalText = (a: LocalModelAdded) => {
    switch (a.removal) {
      case 'deletes_file':
        return w(
          `모델 파일(${gb(a.bytes)})도 이 컴퓨터에서 삭제합니다. 다시 쓰려면 다시 다운로드해야 합니다.`,
          `The model file (${gb(a.bytes)}) is deleted from this computer. To use it again, you would download it again.`,
        )
      case 'shared_file':
        return w(
          '다른 Ari 앱이 이 모델 파일을 쓰고 있어 목록에서만 삭제합니다. 파일은 그대로 남습니다.',
          'Another Ari app uses this model file, so it is only removed from this list. The file stays.',
        )
      case 'found_file':
        return w(
          `이 컴퓨터에 있던 파일(${sourceName(a.kind, a.source)})을 그대로 쓴 모델이라 목록에서만 삭제합니다. 파일은 그대로 남습니다.`,
          `This model used a file already on this computer (${sourceName(a.kind, a.source)}), so it is only removed from this list. The file stays.`,
        )
      default:
        return w(
          '다른 Ari 앱이 이 파일을 쓰는지 확인하지 못해 목록에서만 삭제합니다. 파일은 그대로 남습니다.',
          'Whether another Ari app uses this file could not be checked, so it is only removed from this list. The file stays.',
        )
    }
  }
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
            picked: w('선택한 파일', 'Picked file'),
            ari: w('다른 Ari 앱이 다운로드한 모델', 'Downloaded by another Ari app'),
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
  const isAdded = <Text type="supporting">{w('추가됨', 'Added')}</Text>
  // A found model is tried, and added once it runs.
  const add = (id: string) => (
    <Button label={w('추가', 'Add')} size="sm" style={SMALL} isDisabled={locked} onClick={() => void apply(() => api.localModelUse(id))} />
  )
  const resume = (id: string, primary?: boolean) => (
    <Button
      label={w('이어서 다운로드', 'Resume')}
      icon={<Icon icon={Play} />}
      size="sm" style={SMALL}
      variant={primary ? 'primary' : undefined}
      isDisabled={locked}
      onClick={() => download(id)}
    />
  )
  // A model already on this computer (another Ari app, or this one before, downloaded it): added without a download.
  const addOnDisk = (id: string, primary?: boolean) => (
    <Button label={w('추가', 'Add')} size="sm" style={SMALL} variant={primary ? 'primary' : undefined} isDisabled={locked} onClick={() => askDownload(id)} />
  )
  const onDiskText = w('이 컴퓨터에 이미 있습니다', 'Downloaded already')
  const getButton = (id: string, primary?: boolean, onDisk?: boolean) =>
    addedIds.has(id) ? (
      isAdded
    ) : onDisk ? (
      addOnDisk(id, primary)
    ) : paused?.id === id ? (
      resume(id, primary)
    ) : (
      <Button label={w('다운로드', 'Download')} size="sm" style={SMALL} variant={primary ? 'primary' : undefined} isDisabled={locked} onClick={() => askDownload(id)} />
    )
  const serverBadge = (a: LocalModelAdded) =>
    a.missing ? null : a.server === 'running' ? (
      <Badge variant="success" label={w('실행 중', 'Running')} />
    ) : a.server === 'starting' ? (
      <Badge variant="neutral" label={w('시작 중', 'Starting')} />
    ) : a.server === 'failed' ? (
      <Badge variant="error" label={w('중지됨', 'Stopped')} />
    ) : null

  // A LoRA adds to a llama.cpp model of its architecture; a model whose architecture is not known may be offered too.
  const loraTargets = (m: LocalModelHubEntry) =>
    added
      .filter((a) => a.engine === 'llama' && (m.arch == null || a.arch == null || a.arch === m.arch))
      .sort((x, y) => Number(y.arch === m.arch && m.arch != null) - Number(x.arch === m.arch && m.arch != null))
  const loraAction = (m: LocalModelHubEntry) => {
    const targets = loraTargets(m)
    if (targets.length === 0) {
      return (
        <Text type="supporting">
          {m.arch
            ? w(`맞는 기반 모델(${m.arch})을 먼저 추가하십시오.`, `Add a matching base model (${m.arch}) first.`)
            : w('맞는 기반 모델을 먼저 추가하십시오.', 'Add a matching base model first.')}
        </Text>
      )
    }
    const chosen = targets.find((t) => t.id === loraChoice[m.id])?.id ?? targets[0]!.id
    const has = targets.find((t) => t.id === chosen)?.adapters.some((a) => a.source === m.repo)
    return (
      <div className="actions">
        <select
          aria-label={w('LoRA 를 추가할 모델', 'Model to add the LoRA to')}
          value={chosen}
          disabled={locked}
          style={SMALL}
          onChange={(e) => setLoraChoice((c) => ({ ...c, [m.id]: e.target.value }))}
        >
          {targets.map((t) => (
            <option key={t.id} value={t.id}>
              {t.label}
            </option>
          ))}
        </select>
        {has ? (
          isAdded
        ) : (
          <Button label={w('추가', 'Add')} size="sm" style={SMALL} isDisabled={locked} onClick={() => void apply(() => api.localModelLoraDownload(chosen, m.id))} />
        )}
      </div>
    )
  }

  const usable = !!v && v.supported && phase !== 'unsupported'
  // The catalog's models already in the shared folder and not added here: shown with what was found, no download needed.
  const onDiskModels = v ? v.models.filter((m) => m.onDisk && m.fits && !addedIds.has(m.id)) : []
  // The lists to choose from: in the open while nothing is chosen, folded away once a model is.
  const picker = v && (
    <div className="stack">
      <SegmentedControl label={w('모델 선택', 'Choose a model')} value={tab} onChange={(t) => setTab(t as typeof tab)} size="sm" style={SMALL}>
        <SegmentedControlItem value="recommended" label={w('추천', 'Recommended')} />
        <SegmentedControlItem value="local" label={w('이미 있는 모델', 'Already on this computer')} />
        <SegmentedControlItem value="hub" label={w('더 많은 모델', 'More models')} />
      </SegmentedControl>

      {tab === 'recommended' && (
        <>
          <Text type="supporting">
            {w('추천은 이 컴퓨터에서 무리 없이 돌아가는 가장 큰 모델입니다. 잘 모르겠으면 추천 모델을 선택하십시오.', 'The recommended one is the largest that runs comfortably on this computer. If you are not sure, pick it.')}
            {` ${w('다운로드에는 디스크 공간과 몇 분이 걸립니다. 도중에 일시정지했다가 나중에 이어서 다운로드할 수 있고, 앱을 껐다 켜도 이어집니다.', 'Downloading takes disk space and a few minutes. You can pause it and continue later, even after quitting the app.')}`}
            {v.freeDiskBytes != null && ` ${w('남은 디스크', 'Free disk')}: ${gb(v.freeDiskBytes)}`}
          </Text>
          <div className="aui-list">
            {v.models.map((m) => (
              <Row
                key={m.id}
                name={m.label}
                badge={m.recommended && m.fits ? <Badge variant="blue" label={w('추천', 'Recommended')} /> : null}
                byline={m.onDisk && !addedIds.has(m.id) ? onDiskText : undefined}
                hint={m.quant}
                bytes={m.bytes}
                remark={!m.fits && w('너무 큼', 'Too large')}
                action={m.fits && getButton(m.id, m.recommended && added.length === 0, m.onDisk)}
              />
            ))}
          </div>
        </>
      )}

      {tab === 'local' && (
        <>
          <div className="lm-tab-head">
            <Text type="supporting">
              {w('이 컴퓨터에 이미 있는 AI 모델을 찾아 그대로 씁니다. 다시 다운로드하지 않아도 됩니다.', 'Finds AI models already on this computer and uses them as they are. No new download is needed.')}
            </Text>
            <div className="actions">
              <Button
                label={found?.scanned ? w('다시 검색', 'Search again') : w('검색', 'Search')}
                icon={<Icon icon={Search} />}
                size="sm" style={SMALL}
                isDisabled={locked}
                onClick={() => void scan()}
              />
              <Button
                label={w('파일 선택…', 'Pick a file…')}
                icon={<Icon icon={FolderOpen} />}
                size="sm" style={SMALL}
                isDisabled={locked}
                onClick={() => void pick()}
              />
            </div>
          </div>
          {onDiskModels.length > 0 && (
            <div className="aui-list">
              {onDiskModels.map((m) => (
                <Row key={m.id} name={m.label} byline={w('Ari 앱이 다운로드한 모델', 'Downloaded by an Ari app')} bytes={m.bytes} action={addOnDisk(m.id)} />
              ))}
            </div>
          )}
          {loadingList === 'found' && <Loading />}
          {found?.scanned && found.entries.length === 0 && onDiskModels.length === 0 && loadingList !== 'found' && (
            <Text type="supporting">{w('찾은 모델이 없습니다', 'No models found')}</Text>
          )}
          {found && found.entries.length > 0 && (
            <div className="aui-list">
              {found.entries.map((m) => (
                <Row
                  key={m.id}
                  name={m.label}
                  byline={m.engine === 'mlx' ? `${sourceName('found', m.source)} · MLX` : sourceName('found', m.source)}
                  hint={m.quant}
                  bytes={m.bytes}
                  remark={!m.usable && m.reason && (unusable[m.reason] ?? m.reason)}
                  action={m.usable && (addedIds.has(m.id) ? isAdded : add(m.id))}
                />
              ))}
            </div>
          )}
        </>
      )}

      {tab === 'hub' && (
        <>
          <div className="lm-tab-head">
            <Text type="supporting">
              {w(
                'Hugging Face 에서 가져옵니다. 처음 목록은 널리 알려진 게시자의 모델이고, 검색하면 Hugging Face 전체에서 찾습니다(누가 올렸는지 확인하십시오). 다운로드하는 동안 파일이 맞는지 확인하지만, 이 앱에서 직접 써 본 모델은 아닙니다.',
                'These come from Hugging Face. The first list is from well-known publishers; a search covers all of Hugging Face (check who published it). Each file is checked while it downloads, but this app has not tried them itself.',
              )}
            </Text>
            <div className="actions">
              <Button
                label={shownHub?.failure ? w('다시 시도', 'Try again') : w('새로 고침', 'Refresh')}
                icon={<Icon icon={Globe} />}
                size="sm" style={SMALL}
                isDisabled={hubLoading}
                onClick={() => void (searching ? fetchSearch(query) : fetchList())}
              />
            </div>
          </div>
          <TextInput
            type="search"
            label={w('모델 검색', 'Search models')}
            isLabelHidden
            placeholder={w('Hugging Face 전체 검색 (예: qwen, 또는 owner/name)', 'Search all of Hugging Face (e.g. qwen, or owner/name)')}
            startIcon={Search}
            value={hubQuery}
            onChange={setHubQuery}
            hasClear
            width="100%"
          />
          {hubLoading && <Loading />}
          {shownHub?.failure && !hubLoading && <Text role="status">{shownHub.failure}</Text>}
          {shownHub && (shownHub.fetchedAt != null || shownHub.failure != null) && !shownHub.failure && shownHub.entries.length === 0 && !hubLoading && (
            <Text type="supporting">
              {searching ? w('이 컴퓨터에 맞는 검색 결과가 없습니다', 'No result fits this computer') : w('이 컴퓨터에 맞는 새 모델이 없습니다', 'No new model fits this computer')}
            </Text>
          )}
          {shownHub && shownHub.entries.length > 0 && (
            <div className="aui-list">
              {shownHub.entries.map((m) => (
                <Row
                  key={m.id}
                  name={m.label}
                  badge={m.kind === 'lora' ? <Badge variant="blue" label="LoRA" /> : toolsBadge(m.toolsHint === true ? 'hint' : 'unknown')}
                  byline={m.publisher}
                  hint={m.quant}
                  bytes={m.bytes}
                  headline={m.kind === 'lora' ? m.label : undefined}
                  detail={
                    m.kind === 'lora'
                      ? m.baseModel
                        ? w(`기반 모델: ${m.baseModel}`, `Base model: ${m.baseModel}`)
                        : w('모델에 덧붙여 쓰는 LoRA 입니다.', 'A LoRA that is added on top of a model.')
                      : undefined
                  }
                  action={
                    <div className="actions">
                      <Button
                        label={w('사이트 열기', 'Open site')}
                        icon={<Icon icon={ExternalLink} />}
                        variant="ghost"
                        size="sm" style={SMALL}
                        onClick={() => void action.run(() => api.openLink(m.page))}
                      />
                      {m.kind === 'lora' ? loraAction(m) : getButton(m.id)}
                    </div>
                  }
                />
              ))}
            </div>
          )}
        </>
      )}

      <Text type="supporting">
        {w('설명은 모델 크기를 기준으로 한 일반적인 안내입니다.', 'The descriptions are general guidance based on model size.')}
      </Text>
      <Collapsible defaultIsOpen={false} trigger={w('라이선스', 'Licenses')}>
        <div className="stack">
          <Text type="supporting">
            {w(
              '모델과 엔진을 만든 곳이 정한 사용 조건입니다. 다운로드하기 전에 확인할 수 있습니다.',
              'The terms of use set by whoever made the model and the engine. You can read them before downloading.',
            )}
          </Text>
          <div className="license-list">
            <Text type="supporting">{`llama.cpp — ${v.engine.license}`}</Text>
            {v.mlxEngine && <Text type="supporting">{`Ollama (MLX) — ${v.mlxEngine.license}`}</Text>}
            {[...v.models, ...(hub?.entries ?? []), ...(searched?.entries ?? [])]
              .filter((m, at, all) => all.findIndex((n) => n.id === m.id) === at)
              .map((m) => (
              <Button
                key={m.id}
                label={`${m.label} — ${m.license}`}
                variant="ghost"
                size="sm" style={SMALL}
                className="license-link"
                onClick={() => void action.run(() => api.openLink(m.page))}
              />
            ))}
          </div>
        </div>
      </Collapsible>
    </div>
  )
  const progress = (received: number, total: number) => (
    <ProgressBar
      label={w('다운로드 진행', 'Download progress')}
      isLabelHidden
      value={received}
      max={Math.max(total, 1)}
      formatValueLabel={(value, max) => `${Math.floor((value / max) * 100)}%`}
      hasValueLabel
    />
  )

  return (
    <Card>
      <div className="stack">
        <div className="lm-head">
          <SectionTitle icon={Cpu} level={3}>{w('내장 모델', 'Built-in model')}</SectionTitle>
          <Text type="supporting">
            {w(
              '인터넷 없이 이 컴퓨터 안에서 도는 AI 입니다. 한 번 다운로드하면 계속 쓸 수 있고, 대화 내용이 밖으로 나가지 않습니다. 모델은 여러 개 추가할 수 있고, 위 AI 에이전트 목록에 나타납니다. 모델마다 LoRA(모델에 덧붙이는 파일)를 최대 8개 추가할 수 있고, 각 LoRA 는 대화의 모델 목록에 별도의 모델로 나타납니다.',
              'An AI that runs inside this computer, with no internet needed once it is downloaded. What you say never leaves this computer. You can add several models; they appear in the AI agent list above. Each model can take up to 8 LoRAs (add-on files); each LoRA shows as a separate model in a conversation’s model list.',
            )}
          </Text>
        </div>
        <ErrorNotice
          error={action.error || resource.error || (v?.phase.state === 'failed' ? { message: v.phase.message } : null)}
          retry={() => void resource.refresh()}
        />
        {resource.loading ? (
          <Loading />
        ) : v && !usable ? (
          <Text>{v.reason ?? w('이 컴퓨터에서는 쓸 수 없습니다.', 'Not available on this computer.')}</Text>
        ) : v ? (
          <>
            {v.phase.state === 'downloading' && (
              <div className="lm-block">
                <Text role="status" weight="semibold">
                  {v.phase.checking
                    ? w('이어서 다운로드하기 전에 다운로드한 부분을 확인하는 중입니다', 'Checking what was already downloaded before going on')
                    : v.phase.what === 'engine'
                      ? w('AI 를 돌리는 프로그램을 다운로드하는 중입니다', 'Downloading the program that runs the AI')
                      : v.phase.what === 'adapter'
                        ? w('LoRA 를 다운로드하는 중입니다', 'Downloading the LoRA')
                        : w('모델을 다운로드하는 중입니다', 'Downloading the model')}
                </Text>
                {progress(v.phase.received, v.phase.total)}
                <div className="lm-block-foot">
                  <Text type="supporting">
                    {mb(v.phase.received)} / {v.phase.total > 0 ? mb(v.phase.total) : '…'}
                    {rate != null && ` · ${mbps(rate)}`}
                  </Text>
                  <Button
                    label={w('일시정지', 'Pause')}
                    icon={<Icon icon={Pause} />}
                    size="sm" style={SMALL}
                    onClick={() => void apply(api.localModelCancel)}
                  />
                </div>
              </div>
            )}
            {phase !== 'downloading' && paused && (
              <div className="lm-block">
                <Text weight="semibold">{paused.label}</Text>
                {progress(paused.received, paused.total)}
                <div className="lm-block-foot">
                  <Text role="status" type="supporting">
                    {w('다운로드를 일시정지했습니다', 'Download paused')} · {w(`${gb(paused.received)} / ${gb(paused.total)} 다운로드됨`, `${gb(paused.received)} / ${gb(paused.total)} received`)}
                  </Text>
                  <div className="actions">
                    <Button
                      label={w('삭제', 'Discard')}
                      variant="ghost"
                      size="sm" style={SMALL}
                      isDisabled={locked}
                      onClick={() => setDiscarding(true)}
                    />
                    {resume(paused.id, true)}
                  </div>
                </div>
              </div>
            )}
            {added.length > 0 && (
              <>
                <Text type="supporting">
                  {w(
                    '추가한 모델은 AI 에이전트 목록의 "내장 모델"에 모두 나오고, 대화마다 선택해 쓸 수 있습니다. 추가만 해서는 돌지 않고, 대화가 그 모델을 처음 부를 때 켜집니다. RAM이 허락하는 만큼 여러 모델이 함께 돌고, 모자라면 가장 오래 안 쓴 모델부터 멈춥니다. 맨 위가 기본 모델입니다.',
                    'Every model added shows under "Built-in model" in the AI agent list, and each conversation can pick one. Adding one does not start it: it starts when a conversation first calls it. As many run at once as memory allows; when it runs short, the one used longest ago stops first. The top one is the default.',
                  )}
                </Text>
                <div className="aui-list lm-current">
                  {added.map((a, i) => (
                    <div key={a.id} className="aui-item" role="group" aria-label={a.label}>
                      <div className="aui-item-main">
                        <div className="aui-item-title">
                          <Text weight="semibold">{a.label}</Text>
                          {i === 0 && <Badge variant="blue" label={w('기본', 'Default')} />}
                          {serverBadge(a)}
                          {toolsBadge(a.tools)}
                        </div>
                        <div className="aui-item-meta">
                          <span>{gb(a.bytes)}</span>
                          <span>{a.engine === 'mlx' ? `${sourceName(a.kind, a.source)} · MLX` : sourceName(a.kind, a.source)}</span>
                          {quantText(a.quant, w) && <span>{quantText(a.quant, w)}</span>}
                        </div>
                        {a.missing && (
                          <Text role="status">
                            {w(
                              '파일이 없어졌거나 바뀌었습니다. 목록에서 삭제하고 다시 추가하십시오.',
                              'The file is gone or has changed. Remove it from the list and add it again.',
                            )}
                          </Text>
                        )}
                        {a.failure && <Text role="status">{a.failure}</Text>}
                        {a.adapters.length > 0 && (
                          <div className="stack" role="list" aria-label={w('LoRA', 'LoRA')}>
                            {a.adapters.map((ad) => (
                              <div key={ad.id} className="aui-item-meta" role="listitem">
                                <Badge variant="neutral" label="LoRA" />
                                <span>{ad.label}</span>
                                <span>{gb(ad.bytes)}</span>
                                <span>{ad.source === 'picked' ? w('선택한 파일', 'Picked file') : ad.source}</span>
                                {ad.missing && <Text role="status">{w('파일 없음', 'File missing')}</Text>}
                                <Button
                                  label={w('삭제', 'Remove')}
                                  aria-label={w(`${ad.label} LoRA 삭제`, `Remove LoRA ${ad.label}`)}
                                  size="sm" style={SMALL}
                                  isDisabled={locked}
                                  onClick={() => setRemovingLora({ model: a, adapter: ad })}
                                />
                              </div>
                            ))}
                          </div>
                        )}
                      </div>
                      <div className="aui-item-side">
                        {i > 0 && !a.missing && (
                          <Button
                            label={w('기본으로', 'Make default')}
                            size="sm" style={SMALL}
                            isDisabled={locked}
                            onClick={() => void apply(() => api.localModelUse(a.id))}
                          />
                        )}
                        {a.server === 'failed' && (
                          <Button
                            label={w('다시 시작', 'Start again')}
                            icon={<Icon icon={RotateCcw} />}
                            size="sm" style={SMALL}
                            variant="primary"
                            isDisabled={action.busy}
                            onClick={() => void apply(() => api.localModelStop(a.id))}
                          />
                        )}
                        {a.server === 'running' && (
                          <Button
                            label={w('중지', 'Stop')}
                            icon={<Icon icon={Square} />}
                            size="sm" style={SMALL}
                            isDisabled={action.busy}
                            onClick={() => void apply(() => api.localModelStop(a.id))}
                          />
                        )}
                        {a.engine === 'llama' && !a.missing && (
                          <Button
                            label={w('LoRA 파일 선택…', 'Pick a LoRA file…')}
                            icon={<Icon icon={FolderOpen} />}
                            size="sm" style={SMALL}
                            isDisabled={locked || a.adapters.length >= 8}
                            onClick={() => void apply(() => api.localModelLoraPick(a.id))}
                          />
                        )}
                        <Button
                          label={w('삭제', 'Remove')}
                          icon={<Icon icon={Trash2} />}
                          size="sm" style={SMALL}
                          isDisabled={action.busy || a.server === 'starting'}
                          onClick={() => setRemoving(a)}
                        />
                      </div>
                    </div>
                  ))}
                </div>
              </>
            )}
            {phase !== 'downloading' &&
              (added.length > 0 ? (
                <Collapsible defaultIsOpen={false} trigger={w('모델 추가', 'Add a model')}>
                  {picker}
                </Collapsible>
              ) : (
                picker
              ))}
          </>
        ) : null}
      </div>
      <NoticeDialog
        isOpen={removing != null}
        onOpenChange={(open) => !open && setRemoving(null)}
        tone={removing?.removal === 'deletes_file' ? 'danger' : 'question'}
        icon={Cpu}
        title={w(`${removing?.label ?? ''} 모델을 삭제할까요?`, `Remove ${removing?.label ?? ''}?`)}
        points={removing ? [{ icon: removing.removal === 'deletes_file' ? Trash2 : FileCheck, text: removalText(removing), mood: removing.removal === 'deletes_file' ? 'bad' : 'good' }] : []}
        actionLabel={w('삭제', 'Remove')}
        cancelLabel={w('취소', 'Cancel')}
        onAction={() => {
          const id = removing?.id
          setRemoving(null)
          if (id) void apply(() => api.localModelRemove(id))
        }}
      />
      <NoticeDialog
        isOpen={removingLora != null}
        onOpenChange={(open) => !open && setRemovingLora(null)}
        tone="question"
        icon={Cpu}
        title={w(`${removingLora?.adapter.label ?? ''} LoRA 를 삭제할까요?`, `Remove the LoRA ${removingLora?.adapter.label ?? ''}?`)}
        points={
          removingLora?.adapter.kind === 'hub'
            ? [
                { icon: Trash2, text: w('다운로드한 LoRA 파일을 삭제합니다.', 'The downloaded LoRA file is deleted.'), mood: 'bad' },
                { icon: FileCheck, text: w('다른 모델이나 다른 Ari 앱이 쓰고 있으면 파일은 남습니다.', 'If another model or Ari app uses it, the file stays.'), mood: 'good' },
              ]
            : [{ icon: FileCheck, text: w('직접 선택한 파일이라 목록에서만 삭제합니다. 파일은 그대로 남습니다.', 'You picked this file, so it only leaves the list. The file stays.'), mood: 'good' }]
        }
        actionLabel={w('삭제', 'Remove')}
        cancelLabel={w('취소', 'Cancel')}
        onAction={() => {
          const r = removingLora
          setRemovingLora(null)
          if (r) void apply(() => api.localModelLoraRemove(r.model.id, r.adapter.id))
        }}
      />
      <NoticeDialog
        isOpen={discarding}
        onOpenChange={setDiscarding}
        tone="question"
        icon={Download}
        title={w('일시정지한 다운로드를 삭제할까요?', 'Discard the paused download?')}
        points={[
          { icon: HardDrive, text: w('지금까지 받은 부분을 삭제해 디스크 공간을 비웁니다.', 'What was downloaded so far is deleted to free disk space.'), mood: 'good' },
          { icon: RotateCcw, text: w('다음에는 처음부터 다시 다운로드합니다.', 'Next time, the download starts over.') },
        ]}
        actionLabel={w('삭제', 'Discard')}
        cancelLabel={w('취소', 'Cancel')}
        onAction={() => {
          setDiscarding(false)
          void apply(api.localModelDiscard)
        }}
      />
      <NoticeDialog
        isOpen={replacing != null}
        onOpenChange={(open) => !open && setReplacing(null)}
        tone="question"
        icon={Download}
        title={w('다른 모델을 다운로드할까요?', 'Download another model?')}
        points={[{ icon: Trash2, text: w(`일시정지한 ${paused?.label ?? ''} 다운로드는 삭제됩니다.`, `The paused download of ${paused?.label ?? ''} is discarded.`), mood: 'bad' }]}
        actionLabel={w('다운로드', 'Download')}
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

/**
 * A quantisation as a row shows it: `Q4_K_M · 4비트`. A name that says no bits (`MLX`, `LoRA`,
 * an unknown one) as it is; nothing for none.
 */
function quantText(quant: string | null | undefined, w: (ko: string, en: string) => string): string | null {
  if (!quant || quant === 'LoRA' || quant === 'MLX' || quant === 'other') return null
  const upper = quant.toUpperCase()
  const bits = upper === 'MXFP4' ? 4 : upper === 'F32' ? 32 : upper === 'F16' || upper === 'BF16' ? 16 : Number(/^(?:UD-)?[IT]?Q([1-8])(?:_|$)/.exec(upper)?.[1] ?? NaN)
  return Number.isFinite(bits) ? `${quant} · ${w(`${bits}비트`, `${bits}-bit`)}` : quant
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
  headline: headlineOverride,
  detail: detailOverride,
}: {
  name: string
  badge?: ReactNode
  byline?: string
  /** The file's quantisation (`Q4_K_M`), shown with its bits. */
  hint?: string | null
  bytes: number
  remark?: ReactNode | false
  action?: ReactNode
  /** Replaces the size-based headline and sentence (a LoRA is not described by its size). */
  headline?: string
  detail?: string
}) {
  const w = useWords()
  const quant = quantText(hint, w)
  const suited = suitedFor(bytes, name, w)
  const headline = headlineOverride ?? suited.headline
  const detail = detailOverride ?? suited.detail
  return (
    <div role="group" aria-label={name} className={remark ? 'aui-item aui-item-dim' : 'aui-item'}>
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
          {quant && <span>{quant}</span>}
        </div>
      </div>
      <div className="aui-item-side">
        <div className="aui-cell aui-cell-act">{action || null}</div>
      </div>
    </div>
  )
}
