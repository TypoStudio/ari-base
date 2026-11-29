import { useState } from 'react'
import { useLang } from '@ari/agent-ui'
import { AlertDialog } from '@astryxdesign/core/AlertDialog'
import { Badge } from '@astryxdesign/core/Badge'
import { Button } from '@astryxdesign/core/Button'
import { Card } from '@astryxdesign/core/Card'
import { Collapsible } from '@astryxdesign/core/Collapsible'
import { Heading } from '@astryxdesign/core/Heading'
import { Icon } from '@astryxdesign/core/Icon'
import { Text } from '@astryxdesign/core/Text'
import { TextInput } from '@astryxdesign/core/TextInput'
import { Download, ExternalLink, FileUp, FolderOpen, HardDrive, History, Play, RefreshCw, RotateCcw, Server, Square, Trash2, X } from 'lucide-react'
import type { AppApi, StandaloneView } from '../platform/api'
import { ErrorNotice, Loading, PageHead, SectionTitle, useAction, useResource, useWords } from '../ui'
export function Standalone({ api }: { api: AppApi }) {
  const w = useWords()
  const lang = useLang()
  const resource = useResource(api.standaloneStatus, 1000)
  const action = useAction()
  const cancelAction = useAction()
  const [remove, setRemove] = useState<'data' | 'package' | null>(null)
  const [path, setPath] = useState('')
  const v = resource.value
  const apply = (fn: () => Promise<StandaloneView>) =>
    action.run(async () => {
      resource.setValue(await fn())
      await resource.refresh()
    })
  const busy =
    action.busy || !!v?.installing || !!v?.deleting || v?.status.state === 'starting' || v?.status.state === 'stopping'
  const running = v?.status.state === 'running'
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
              <Text>
                {v.status.state === 'running'
                  ? v.status.origin
                  : w(
                      '설치 후 바로 시작할 수 있습니다. 별도의 계정이나 데이터베이스는 필요하지 않습니다.',
                      'Install it, then start. No separate account or database is needed.',
                    )}
              </Text>
              <Text type="supporting">
                {w('설치 버전', 'Installed version')}: {v.installed ? v.version : '—'}
              </Text>
              {v.progress ? (
                <Text role="status">
                  {
                    {
                      downloading: w('내려받는 중입니다', 'Downloading'),
                      verifying: w('서명을 확인하는 중입니다', 'Verifying signature'),
                      unpacking: w('압축을 푸는 중입니다', 'Unpacking'),
                    }[v.progress.phase]
                  }{' '}
                  · {v.progress.total > 0 ? `${Math.floor((v.progress.done / v.progress.total) * 100)}%` : '…'}
                </Text>
              ) : null}
              <div className="actions">
                {!v.installed ? (
                  <Button
                    label={w('설치', 'Install')}
                    icon={<Icon icon={Download} />}
                    variant="primary"
                    isDisabled={busy || !v.release.compatible || v.release.state === 'noRelease'}
                    onClick={() => void apply(api.standaloneInstallLatest)}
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
                      onClick={() => void apply(api.standaloneStop)}
                    />
                  </>
                ) : (
                  <Button
                    label={w('시작', 'Start')}
                    icon={<Icon icon={Play} />}
                    variant="primary"
                    isDisabled={busy}
                    onClick={() => void apply(api.standaloneStart)}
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
                  onClick={() => void apply(api.standaloneCheckUpdate)}
                />
                {v.installed && (v.release.state === 'update' || v.release.state === 'available') && (
                  <Button
                    label={w('업데이트 설치', 'Install update')}
                    icon={<Icon icon={Download} />}
                    isDisabled={busy || !v.release.compatible}
                    onClick={() => void apply(api.standaloneInstallLatest)}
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
                  onClick={() => void apply(() => api.standaloneInstallLocal(path))}
                />
              </div>
            </Collapsible>
          )}
        </>
      ) : null}
      <AlertDialog
        isOpen={remove !== null}
        onOpenChange={(open) => !open && setRemove(null)}
        title={
          remove === 'data'
            ? w('모든 서버 데이터를 지우시겠습니까?', 'Delete all server data?')
            : w('단독버전을 제거하시겠습니까?', 'Remove Standalone?')
        }
        description={
          remove === 'data'
            ? w('서버가 정지되고 데이터가 영구 삭제됩니다.', 'The server stops and its data is permanently deleted.')
            : w(
                '이 컴퓨터에서 단독버전 서버를 지웁니다. 데이터는 보관되며 다시 설치하면 사용할 수 있습니다.',
                'The Standalone server is removed from this computer. Your data stays and will be available after reinstalling.',
              )
        }
        actionLabel={w('계속', 'Continue')}
        cancelLabel={w('취소', 'Cancel')}
        onAction={() => {
          const fn = remove === 'data' ? api.standaloneDeleteData : api.standaloneDeletePackage
          setRemove(null)
          void apply(fn)
        }}
      />
    </main>
  )
}
