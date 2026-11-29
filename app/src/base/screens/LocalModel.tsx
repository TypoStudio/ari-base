// The built-in model's section of the settings window (the localmodel module): what this computer
// can run, the download the user agrees to by one click, and the model once it is installed.
import { useEffect, useRef, useState } from 'react'
import { AlertDialog } from '@astryxdesign/core/AlertDialog'
import { Badge } from '@astryxdesign/core/Badge'
import { Button } from '@astryxdesign/core/Button'
import { Card } from '@astryxdesign/core/Card'
import { Icon } from '@astryxdesign/core/Icon'
import { ProgressBar } from '@astryxdesign/core/ProgressBar'
import { Selector } from '@astryxdesign/core/Selector'
import { Text } from '@astryxdesign/core/Text'
import { Cpu, Download, RotateCcw, Square, Trash2, X } from 'lucide-react'
import type { AppApi, LocalModelStatus } from '../platform/api'
import { ErrorNotice, Loading, SectionTitle, useAction, useResource, useWords } from '../ui'

/** Gigabytes as the download page counts them (10^9), one decimal. */
export const gb = (bytes: number) => `${(bytes / 1e9).toFixed(1)} GB`

export function LocalModel({ api, onChanged }: { api: AppApi; onChanged?: () => void }) {
  const w = useWords()
  const [poll, setPoll] = useState(0)
  const resource = useResource(api.localModelStatus, poll)
  const action = useAction()
  const [removing, setRemoving] = useState(false)
  const [picked, setPicked] = useState<string | null>(null)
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
  const fits = v?.models.filter((m) => m.fits) ?? []
  const choice = fits.find((m) => m.id === picked) ?? fits.find((m) => m.recommended) ?? fits[0]
  const installed = v?.models.find((m) => m.id === v.installed)
  const download = (id: string) => void apply(() => api.localModelDownload(id))
  const remove = (
    <Button
      label={w('지우기', 'Remove')}
      icon={<Icon icon={Trash2} />}
      isDisabled={action.busy || phase === 'starting'}
      onClick={() => setRemoving(true)}
    />
  )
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
                    onClick={() => void apply(api.localModelCancel)}
                  />
                </div>
              </>
            ) : installed ? (
              <>
                <div className="actions">
                  <Text weight="semibold">{installed.label}</Text>
                  {v.phase.state !== 'failed' && (
                    <Badge
                      variant={v.phase.state === 'running' ? 'success' : 'neutral'}
                      label={
                        v.phase.state === 'running'
                          ? w('실행 중', 'Running')
                          : v.phase.state === 'starting'
                            ? w('시작 중', 'Starting')
                            : w('준비됨', 'Ready')
                      }
                    />
                  )}
                </div>
                <div className="actions">
                  {v.phase.state === 'failed' ? (
                    <Button
                      label={w('다시 시작', 'Start again')}
                      icon={<Icon icon={RotateCcw} />}
                      variant="primary"
                      isDisabled={action.busy}
                      onClick={() => void apply(api.localModelStop)}
                    />
                  ) : null}
                  {v.phase.state === 'running' && (
                    <Button
                      label={w('중지', 'Stop')}
                      icon={<Icon icon={Square} />}
                      isDisabled={action.busy}
                      onClick={() => void apply(api.localModelStop)}
                    />
                  )}
                  {remove}
                </div>
              </>
            ) : choice ? (
              <>
                <Text>
                  {w(
                    `${choice.label} 을 이 컴퓨터에 내려받아 직접 실행합니다. 구독이나 다른 프로그램이 필요하지 않습니다.`,
                    `Download ${choice.label} and run it on this computer. No subscription or other program needed.`,
                  )}
                </Text>
                {fits.length > 1 && (
                  <Selector
                    label={w('모델 고르기', 'Choose a model')}
                    value={choice.id}
                    onChange={setPicked}
                    options={fits.map((m) => ({ value: m.id, label: `${m.label} · ${gb(m.bytes)}` }))}
                  />
                )}
                <Text type="supporting">
                  {w('내려받는 크기', 'Download size')}: {gb(choice.bytes)}
                  {v.freeDiskBytes != null && ` · ${w('남은 디스크', 'Free disk')}: ${gb(v.freeDiskBytes)}`}
                </Text>
                <div className="actions">
                  <Button
                    label={`${w('내려받기', 'Download')} · ${gb(choice.bytes)}`}
                    icon={<Icon icon={Download} />}
                    variant="primary"
                    isDisabled={action.busy}
                    onClick={() => download(choice.id)}
                  />
                  <Button
                    label={choice.license}
                    variant="ghost"
                    size="sm"
                    onClick={() => void action.run(() => api.openLink(choice.page))}
                  />
                </div>
                <Text type="supporting">
                  {w(
                    `엔진 llama.cpp(${v.engine.license})와 모델(${choice.license})을 내려받습니다.`,
                    `This downloads the llama.cpp engine (${v.engine.license}) and the model (${choice.license}).`,
                  )}
                </Text>
              </>
            ) : (
              <Text>{w('이 컴퓨터에 맞는 모델이 없습니다.', 'No model fits this computer.')}</Text>
            )}
            {!installed && v.phase.state === 'failed' && (
              <div className="actions">{remove}</div>
            )}
          </>
        ) : null}
      </div>
      <AlertDialog
        isOpen={removing}
        onOpenChange={setRemoving}
        title={w('내장 모델을 지우시겠습니까?', 'Remove the built-in model?')}
        description={w(
          '모델 파일과 이 모델의 러너가 지워집니다. 다시 쓰려면 다시 내려받아야 합니다.',
          'The model file and its runner are deleted. You would have to download it again.',
        )}
        actionLabel={w('지우기', 'Remove')}
        cancelLabel={w('취소', 'Cancel')}
        onAction={() => {
          setRemoving(false)
          void apply(api.localModelRemove)
        }}
      />
    </Card>
  )
}
