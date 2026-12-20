import { useState } from 'react'
import { useLang } from '@ari/agent-ui'
import { Badge } from '@astryxdesign/core/Badge'
import { Button } from '@astryxdesign/core/Button'
import { Card } from '@astryxdesign/core/Card'
import { Collapsible } from '@astryxdesign/core/Collapsible'
import { Heading } from '@astryxdesign/core/Heading'
import { Icon } from '@astryxdesign/core/Icon'
import { ProgressBar } from '@astryxdesign/core/ProgressBar'
import { Spinner } from '@astryxdesign/core/Spinner'
import { Text } from '@astryxdesign/core/Text'
import { TextInput } from '@astryxdesign/core/TextInput'
import { Download, ExternalLink, FileUp, FolderOpen, HardDrive, History, Play, RefreshCw, RotateCcw, Server, Square, Trash2, X } from 'lucide-react'
import type { AppApi, StandaloneView } from '../platform/api'
import { ErrorNotice, Loading, PageHead, SectionTitle, useAction, useResource, useWords } from '../ui'
import { NoticeDialog } from '../notice'
export function Standalone({ api }: { api: AppApi }) {
  const w = useWords()
  const lang = useLang()
  const resource = useResource(api.standaloneStatus, 1000)
  const action = useAction()
  const cancelAction = useAction()
  const [remove, setRemove] = useState<'data' | 'package' | null>(null)
  const [path, setPath] = useState('')
  // The button whose request is still out, to spin while the app answers.
  const [pressed, setPressed] = useState<string | null>(null)
  const v = resource.value
  const apply = (key: string, fn: () => Promise<StandaloneView>) =>
    action.run(async () => {
      setPressed(key)
      resource.setValue(await fn())
      await resource.refresh()
    })
  const busy =
    action.busy || !!v?.installing || !!v?.deleting || v?.status.state === 'starting' || v?.status.state === 'stopping'
  const running = v?.status.state === 'running'
  const spins = (key: string) => action.busy && pressed === key
  const work = v ? workOf(v, w, lang) : null
  const phase = v?.deleting
    ? w('삭제 중입니다', 'Deleting')
    : v?.installing
      ? w('설치 중입니다', 'Installing')
      : !v?.installed
        ? w('설치되지 않았습니다', 'Not installed')
        : running
          ? w('실행 중입니다', 'Running')
          : v?.status.state === 'starting'
            ? w('시작 중입니다', 'Starting')
            : v?.status.state === 'stopping'
              ? w('정지 중입니다', 'Stopping')
              : v?.status.state === 'failed' || v?.status.state === 'crashed'
                ? w('서버가 멈췄습니다', 'Server stopped unexpectedly')
                : w('정지되어 있습니다', 'Stopped')
  const failure =
    v?.status.state === 'failed' || v?.status.state === 'crashed'
      ? v.status.message
      : v?.lastFailure
        ? { code: v.lastFailure.code, message: v.lastFailure.detail }
        : null
  // A package that cannot start for want of something on this computer names where to get it with an
  // https address in its message (the run contract's `error` event), offered here as a button.
  const failureText = typeof failure === 'string' ? failure : failure?.message
  const link = failureText?.match(/https:\/\/[^\s"'<>]+/)?.[0].replace(/[.,;:!?)\]]+$/, '')
  return (
    <main className="page standalone-page">
      <PageHead
        title={__BRAND__.standaloneLabel[lang]}
        description={w('이 컴퓨터에서 실행하는 번들 서버입니다.', 'The bundled server runs on this computer.')}
      />
      <ErrorNotice
        error={action.error || cancelAction.error || resource.error || failure}
        retry={() => void resource.refresh()}
      />
      {link ? (
        <div className="actions">
          <Button
            label={w('안내 링크 열기', 'Open the link')}
            icon={<Icon icon={ExternalLink} />}
            onClick={() => void action.run(() => api.openLink(link))}
          />
        </div>
      ) : null}
      {resource.loading ? (
        <Loading />
      ) : v ? (
        <>
          <Card>
            <div className="stack">
              <Badge variant={running ? 'success' : 'neutral'} label={phase} />
              <SectionTitle icon={Server}>{w('단독버전 서버', 'Standalone server')}</SectionTitle>
              {v.status.state === 'running' ? (
                <Text>{v.status.origin}</Text>
              ) : !v.installed && !work ? (
                <Text>
                  {w(
                    '설치 후 바로 시작할 수 있습니다. 별도의 계정이나 데이터베이스는 필요하지 않습니다.',
                    'Install it, then start. No separate account or database is needed.',
                  )}
                </Text>
              ) : null}
              <Text type="supporting">
                {w('설치 버전', 'Installed version')}: {v.installed ? v.version : '—'}
              </Text>
              {work ? (
                <div className="stack standalone-work" role="status">
                  <ProgressBar
                    label={work.title}
                    value={work.percent ?? undefined}
                    isIndeterminate={work.percent === null}
                    hasValueLabel={work.percent !== null}
                  />
                  {work.detail ? <Text type="supporting">{work.detail}</Text> : null}
                </div>
              ) : null}
              <div className="actions">
                {!v.installed ? (
                  <Button
                    label={w('설치', 'Install')}
                    icon={<Icon icon={Download} />}
                    variant="primary"
                    isDisabled={busy || !v.release.compatible || v.release.state === 'noRelease'}
                    isLoading={spins('install')}
                    onClick={() => void apply('install', api.standaloneInstallLatest)}
                  />
                ) : running ? (
                  <>
                    <Button
                      label={w('열기', 'Open')}
                      icon={<Icon icon={ExternalLink} />}
                      variant="primary"
                      onClick={() => void action.run(api.standaloneOpen)}
                    />
                    <Button
                      label={w('정지', 'Stop')}
                      icon={<Icon icon={Square} />}
                      isDisabled={busy}
                      isLoading={spins('stop')}
                      onClick={() => void apply('stop', api.standaloneStop)}
                    />
                  </>
                ) : (
                  <Button
                    label={w('시작', 'Start')}
                    icon={<Icon icon={Play} />}
                    variant="primary"
                    isDisabled={busy}
                    isLoading={spins('start')}
                    onClick={() => void apply('start', api.standaloneStart)}
                  />
                )}
                {v.installing && (
                  <Button
                    label={w('설치 취소', 'Cancel install')}
                    icon={<Icon icon={X} />}
                    isLoading={cancelAction.busy}
                    onClick={() =>
                      void cancelAction.run(async () => {
                        await api.standaloneCancelInstall()
                        await resource.refresh()
                      })
                    }
                  />
                )}
                <Button
                  label={w('업데이트 확인', 'Check for updates')}
                  icon={<Icon icon={RefreshCw} />}
                  isDisabled={busy}
                  isLoading={spins('check')}
                  onClick={() => void apply('check', api.standaloneCheckUpdate)}
                />
                {v.installed && (v.release.state === 'update' || v.release.state === 'available') && (
                  <Button
                    label={w('업데이트 설치', 'Install update')}
                    icon={<Icon icon={Download} />}
                    isDisabled={busy || !v.release.compatible}
                    isLoading={spins('update')}
                    onClick={() => void apply('update', api.standaloneInstallLatest)}
                  />
                )}
                {v.installed && (
                  <Button
                    label={w('단독버전 제거', 'Remove Standalone')}
                    icon={<Icon icon={Trash2} />}
                    variant="ghost"
                    isDisabled={busy}
                    onClick={() => setRemove('package')}
                  />
                )}
              </div>
              {work ? (
                <div className="standalone-wait">
                  <Spinner size="sm" />
                  <Text type="supporting">{work.wait}</Text>
                </div>
              ) : null}
              {v.release.state === 'noRelease' && (
                <Text>{w('아직 배포된 패키지가 없습니다.', 'No package has been published yet.')}</Text>
              )}
              {v.release.state === 'latest' && <Text>{w('최신 버전입니다.', 'You’re up to date.')}</Text>}
              {!v.release.compatible && (
                <Text>{w('이 패키지를 실행하려면 앱을 업데이트하십시오.', 'Update the app to run this package.')}</Text>
              )}
            </div>
          </Card>
          {!!v.release.changelog.length && (
            <section className="stack">
              <SectionTitle icon={History}>{w('변경 사항', 'What changed')}</SectionTitle>
              {v.release.changelog.map((entry) => (
                <Card key={entry.version}>
                  <Heading level={3}>{entry.version}</Heading>
                  <pre className="exact-text">{entry[lang]}</pre>
                </Card>
              ))}
            </section>
          )}
          <section className="stack">
            <SectionTitle icon={HardDrive}>{w('데이터 관리', 'Data')}</SectionTitle>
            <Text type="supporting">
              {w(
                '단독버전을 제거해도 데이터는 남습니다. 데이터 초기화는 되돌릴 수 없습니다.',
                'Removing Standalone keeps your data. Resetting data cannot be undone.',
              )}
            </Text>
            <div className="actions">
              <Button
                label={w('데이터 폴더 열기', 'Show data folder')}
                icon={<Icon icon={FolderOpen} />}
                onClick={() => void action.run(api.standaloneReveal)}
              />
              <Button
                label={w('데이터 초기화', 'Reset data')}
                icon={<Icon icon={RotateCcw} />}
                isDisabled={busy || !v.dataExists}
                onClick={() => setRemove('data')}
              />
            </div>
          </section>
          {v.localInstall && (
            <Collapsible
              defaultIsOpen={false}
              trigger={w('로컬 패키지 설치 (개발용)', 'Install local package (development)')}
            >
              <div className="stack">
                <TextInput
                  label={w('패키지 파일 경로', 'Package file path')}
                  value={path}
                  onChange={setPath}
                  width="100%"
                />
                <Button
                  label={w('로컬 파일 설치', 'Install local file')}
                  icon={<Icon icon={FileUp} />}
                  isDisabled={busy || !path.trim()}
                  isLoading={spins('local')}
                  onClick={() => void apply('local', () => api.standaloneInstallLocal(path))}
                />
              </div>
            </Collapsible>
          )}
        </>
      ) : null}
      <NoticeDialog
        isOpen={remove !== null}
        onOpenChange={(open) => !open && setRemove(null)}
        tone={remove === 'data' ? 'danger' : 'question'}
        icon={Server}
        title={
          remove === 'data'
            ? w('모든 서버 데이터를 삭제할까요?', 'Delete all server data?')
            : w('단독버전을 제거할까요?', 'Remove Standalone?')
        }
        points={
          remove === 'data'
            ? [
                { icon: Square, text: w('서버가 정지됩니다.', 'The server stops.') },
                { icon: Trash2, text: w('데이터가 영구 삭제되어 되돌릴 수 없습니다.', 'Its data is deleted for good and cannot come back.'), mood: 'bad' },
              ]
            : [
                { icon: Trash2, text: w('이 컴퓨터에서 단독버전 서버를 제거합니다.', 'The Standalone server is removed from this computer.') },
                { icon: HardDrive, text: w('데이터는 남아 있어 다시 설치하면 쓸 수 있습니다.', 'Your data stays and works again after reinstalling.'), mood: 'good' },
              ]
        }
        actionLabel={w('계속', 'Continue')}
        cancelLabel={w('취소', 'Cancel')}
        onAction={() => {
          const fn = remove === 'data' ? api.standaloneDeleteData : api.standaloneDeletePackage
          setRemove(null)
          void apply(remove ?? 'data', fn)
        }}
      />
    </main>
  )
}

/** What the app is doing for this page, while it does it: the page never looks idle meanwhile. */
interface Work {
  title: string
  /** 0–100, or null when there is nothing to count. */
  percent: number | null
  detail?: string
  /** Why the buttons wait, and what comes next. */
  wait: string
}
const mb = (bytes: number) => `${(bytes / 1_000_000).toFixed(1)} MB`
function workOf(v: StandaloneView, w: (ko: string, en: string) => string, lang: 'ko' | 'en'): Work | null {
  const p = v.progress
  const percent = p && p.total > 0 ? Math.min(100, Math.floor((p.done / p.total) * 100)) : null
  if (v.deleting) {
    return {
      title: w('삭제하는 중입니다', 'Deleting'),
      percent: null,
      wait: w('삭제가 끝날 때까지 기다리십시오.', 'Wait for the deletion to finish.'),
    }
  }
  if (v.installing) {
    const wait = w('설치가 끝나면 서버가 자동으로 시작됩니다.', 'The server starts by itself once installed.')
    // Before the first byte (asking the release) and after the last (putting the package in place).
    if (!p) return { title: w('설치를 준비하는 중입니다', 'Preparing the install'), percent: null, wait }
    const title = {
      downloading: w('다운로드하는 중입니다', 'Downloading'),
      verifying: w('서명을 확인하는 중입니다', 'Verifying signature'),
      unpacking: w('압축을 푸는 중입니다', 'Unpacking'),
    }[p.phase]
    const detail = p.phase === 'downloading' && p.total > 0 ? `${mb(p.done)} / ${mb(p.total)}` : undefined
    return { title, percent, detail, wait }
  }
  if (v.status.state === 'starting') {
    // The server's own words for its stage: the base cannot know a product's stages.
    const label = v.status.label
    return {
      title: w('서버를 시작하는 중입니다', 'Starting the server'),
      percent: null,
      detail:
        label?.[lang] ?? label?.en ?? label?.ko ?? w('처음 시작할 때는 조금 더 걸립니다.', 'The first start takes a little longer.'),
      wait: w('서버가 준비되면 열 수 있습니다.', 'You can open it once the server is ready.'),
    }
  }
  if (v.status.state === 'stopping') {
    return {
      title: w('정지하는 중입니다', 'Stopping'),
      percent: null,
      wait: w('정지가 끝날 때까지 기다리십시오.', 'Wait for the server to stop.'),
    }
  }
  return null
}
