import { useState } from 'react'
import { Badge } from '@astryxdesign/core/Badge'
import { Button } from '@astryxdesign/core/Button'
import { Card } from '@astryxdesign/core/Card'
import { EmptyState } from '@astryxdesign/core/EmptyState'
import { Heading } from '@astryxdesign/core/Heading'
import { Icon } from '@astryxdesign/core/Icon'
import { List, ListItem } from '@astryxdesign/core/List'
import { Text } from '@astryxdesign/core/Text'
import { TextInput } from '@astryxdesign/core/TextInput'
import { useLang } from '@ari/agent-ui'
import { AppWindow, ExternalLink, Globe, MessagesSquare, Package, Plus, Server, Trash2 } from 'lucide-react'
import type { AppApi } from '../platform/api'
import { IconTile } from '../art'
import { ErrorNotice, hasModule, Loading, PageHead, SectionTitle, useAction, useResource, useWords } from '../ui'
export function Home({ api, onAgent }: { api: AppApi; onAgent: () => void }) {
  const w = useWords()
  const lang = useLang()
  const list = useResource(api.listServers)
  const gate = useResource(api.pickerError)
  const [url, setUrl] = useState('')
  const action = useAction()
  const open = (value: string, tabbed = true) =>
    action.run(async () => {
      const resolved = await api.probeServer(value)
      await api.openServer(resolved, tabbed)
      setUrl('')
      await list.refresh()
    })
  return (
    <main className="page home">
      <PageHead
        title={__BRAND__.productName}
        description={w('이 컴퓨터에서 시작하십시오.', 'Start on this computer.')}
      />
      {__BRAND__.pickerAgent && (
        <section className="home-start">
          <div>
            <Badge variant="success" label={w('서버 없이 사용', 'No server needed')} />
            <Heading level={2}>{w('에이전트와 대화하기', 'Talk to your agent')}</Heading>
            <Text>
              {w(
                '계정과 작업 폴더를 선택해 이 앱에서 바로 대화할 수 있습니다.',
                'Your conversations and work folders are here in the app.',
              )}
            </Text>
          </div>
          <Button variant="primary" label={w('에이전트 열기', 'Open agent')} icon={<Icon icon={MessagesSquare} />} onClick={onAgent} />
        </section>
      )}
      <div className="home-columns">
        <section className="stack">
          <div>
            <SectionTitle icon={Server}>{w('서버', 'Servers')}</SectionTitle>
            <Text type="supporting">
              {w(
                '원격 서버는 탭으로 열립니다. 아직 에이전트를 사용할 수 없습니다.',
                'Remote servers open in tabs. Agent access is not available there yet.',
              )}
            </Text>
          </div>
          <ErrorNotice error={action.error || list.error || gate.value} retry={() => void list.refresh()} />
          {list.loading ? (
            <Loading />
          ) : list.value?.length ? (
            <div className="server-list">
              <List hasDividers>
                {list.value
                  .filter((s) => !s.standalone)
                  .map((s) => (
                    <ListItem
                      key={s.url}
                      label={s.label || s.url}
                      description={s.confirmed ? s.url : `${s.url} · ${w('아직 확인하지 않은 주소', 'Not yet confirmed')}`}
                      endContent={
                        <div className="actions">
                          <Button
                            label={w('열기', 'Open')}
                            icon={<Icon icon={ExternalLink} />}
                            size="sm"
                            isDisabled={action.busy}
                            onClick={() => void open(s.url)}
                          />
                          <Button
                            label={w('새 창', 'New window')}
                            icon={<Icon icon={AppWindow} />}
                            variant="ghost"
                            size="sm"
                            isDisabled={action.busy}
                            onClick={() => void open(s.url, false)}
                          />
                          <Button
                            label={w('목록에서 제거', 'Forget')}
                            icon={<Icon icon={Trash2} />}
                            variant="ghost"
                            size="sm"
                            isDisabled={action.busy}
                            onClick={() => void action.run(async () => list.setValue(await api.removeServer(s.url)))}
                          />
                        </div>
                      }
                    />
                  ))}
              </List>
            </div>
          ) : !list.error ? (
            <EmptyState
              icon={<IconTile icon={Server} tone="blue" size="md" />}
              title={w('저장된 서버가 없습니다', 'No saved servers')}
              description={w('아래에 주소를 입력하여 서버를 여십시오.', 'Enter an address below to open a server.')}
              isCompact
            />
          ) : null}
          <Card>
            <div className="stack">
              <TextInput
                label={w('서버 주소', 'Server address')}
                type="url"
                value={url}
                onChange={setUrl}
                placeholder="https://server.example"
                startIcon={Globe}
                width="100%"
                onEnter={() => void open(url)}
              />
              <div className="actions">
                <Button
                  label={w('서버 추가 및 열기', 'Add and open server')}
                  icon={<Icon icon={Plus} />}
                  isDisabled={!url.trim() || action.busy}
                  isLoading={action.busy}
                  onClick={() => void open(url)}
                />
              </div>
            </div>
          </Card>
        </section>
        {hasModule('standalone') && (
          <Card>
            <div className="stack">
              <Badge variant="neutral" label={w('단독버전', 'Standalone')} />
              <SectionTitle icon={Package}>{__BRAND__.standaloneLabel[lang]}</SectionTitle>
              <Text>
                {w(
                  '번들 서버를 설치하면 로컬 대시보드와 앱 도구를 사용할 수 있습니다.',
                  'Install the bundled server for the local dashboard and app tools.',
                )}
              </Text>
              <Button
                label={w('단독버전 관리', 'Manage standalone')}
                onClick={() => void action.run(api.openStandalone)}
              />
            </div>
          </Card>
        )}
      </div>
    </main>
  )
}
