import licenseOriginal from '../../../../LICENSE?raw'
import licenseKorean from '../../../../LICENSE.ko.md?raw'
import termsOriginal from '../../../../TERMS.md?raw'
import termsKorean from '../../../../TERMS.ko.md?raw'
// The app's own icon (the brand's, `src-tauri/icons`), shown in About.
import appIcon from '../../../src-tauri/icons/128x128@2x.png'
import { useCallback, useEffect, useRef, useState } from 'react'
import {
  AccountSettings,
  DetectedRunners,
  effortLevelsFor,
  permissionModesFor,
  useLang,
  useT,
  type DetectedRunnerView,
  type MessageKey,
} from '@ari/agent-ui'
import { Banner } from '@astryxdesign/core/Banner'
import { Button } from '@astryxdesign/core/Button'
import { Card } from '@astryxdesign/core/Card'
import { CheckboxList, CheckboxListItem } from '@astryxdesign/core/CheckboxList'
import { Dialog, DialogHeader } from '@astryxdesign/core/Dialog'
import { Icon, type IconType } from '@astryxdesign/core/Icon'
import { Layout, LayoutContent, LayoutFooter } from '@astryxdesign/core/Layout'
import { SegmentedControl, SegmentedControlItem } from '@astryxdesign/core/SegmentedControl'
import { Selector } from '@astryxdesign/core/Selector'
import { Switch } from '@astryxdesign/core/Switch'
import { Text } from '@astryxdesign/core/Text'
import { TextInput } from '@astryxdesign/core/TextInput'
import {
  Bot,
  Download,
  Globe,
  Info,
  KeyRound,
  LifeBuoy,
  LogIn,
  MessagesSquare,
  PanelTop,
  Pencil,
  Plus,
  Power,
  Radar,
  RefreshCw,
  Rocket,
  RotateCcw,
  Save,
  Settings as SettingsIcon,
  ShieldCheck,
  Trash2,
  Undo2,
} from 'lucide-react'
import type { Account, AddAccount, AppApi, SettingsView } from '../platform/api'
import { ErrorNotice, Loading, PageHead, SectionTitle, useAction, useResource, useWords } from '../ui'
import { IconRow } from '../art'
import { NoticeDialog } from '../notice'
import { ExternalAgents } from './ExternalAgents'
import { LocalModel } from './LocalModel'

type Section = 'general' | 'accounts' | 'updates' | 'storage'
export function Settings({ api }: { api: AppApi }) {
  const w = useWords()
  const [section, select] = useState<Section>(
    window.__APP_SHOW_ACCOUNTS__ ? 'accounts' : window.__APP_SHOW_UPDATES__ ? 'updates' : 'general',
  )
  useEffect(() => {
    const showUpdates = () => select('updates')
    const showAccounts = () => select('accounts')
    window.addEventListener('app-show-updates', showUpdates)
    window.addEventListener('app-show-accounts', showAccounts)
    return () => {
      window.removeEventListener('app-show-updates', showUpdates)
      window.removeEventListener('app-show-accounts', showAccounts)
    }
  }, [])
  const sections: [Section, string, IconType][] = [
    ['general', w('일반', 'General'), SettingsIcon],
    ['accounts', w('AI 에이전트', 'AI agents'), Bot],
    ['updates', w('업데이트', 'Updates'), Download],
    ...(api.storageResetAvailable ? [['storage', w('저장소 복구', 'Storage recovery'), LifeBuoy] as [Section, string, IconType]] : []),
  ]
  return (
    <main className="page settings-page">
      <PageHead title={w('설정', 'Settings')} />
      <nav className="settings-tabs" aria-label={w('설정 항목', 'Settings sections')}>
        {sections.map(([id, label, icon]) => (
          <Button key={id} label={label} icon={<Icon icon={icon} />} variant={id === section ? 'primary' : 'ghost'} onClick={() => select(id)} />
        ))}
      </nav>
      {/* Keep drafts mounted when switching sections. No URL-driven state on bundled screens. */}
      <div hidden={section !== 'general'}>
        <General api={api} />
      </div>
      <div hidden={section !== 'accounts'}>
        <Accounts api={api} active={section === 'accounts'} />
      </div>
      <div hidden={section !== 'updates'}>
        <Updates api={api} />
      </div>
      <div hidden={section !== 'storage'}>
        <Storage api={api} />
      </div>
    </main>
  )
}
function General({ api }: { api: AppApi }) {
  const resource = useResource(api.getSettings)
  return (
    <div className="stack">
      <ErrorNotice error={resource.error} retry={() => void resource.refresh()} />
      {resource.loading ? <Loading /> : resource.value ? <GeneralForm api={api} initial={resource.value} /> : null}
    </div>
  )
}
function GeneralForm({ api, initial }: { api: AppApi; initial: SettingsView }) {
  const w = useWords()
  const [value, setValue] = useState(initial)
  const action = useAction()
  return (
    <div className="stack">
      <ErrorNotice error={action.error} />
      {value.protectedStoreUnavailable && (
        <Banner
          status="warning"
          title={w('보호된 저장소를 사용할 수 없습니다', 'Protected storage is unavailable')}
          description={w(
            api.storageResetAvailable ? '키체인을 확인하십시오. 키를 잃었다면 저장소 복구에서 초기화하십시오.' : '키체인을 확인하십시오.',
            api.storageResetAvailable ? 'Check the keychain. If the key is lost, reset storage in Storage recovery.' : 'Check the keychain.',
          )}
        />
      )}
      <Card>
        <div className="stack">
          <SectionTitle icon={Rocket}>{w('시작', 'Startup')}</SectionTitle>
          <IconRow icon={Power} tone="green">
            <Switch
              label={w('로그인 시 자동 시작', 'Start at login')}
              labelPosition="start"
              labelSpacing="spread"
              width="100%"
              value={value.autostart}
              isDisabled={action.busy}
              onChange={(v) => void action.run(async () => setValue({ ...value, autostart: await api.setAutostart(v) }))}
            />
          </IconRow>
          {/* Only a build with a tray (brand.json `tray`) has somewhere to start in. */}
          {__BRAND__.tray && (
            <IconRow icon={PanelTop} tone="purple">
              <Switch
                label={w('창을 열지 않고 트레이에서 시작', 'Start in the tray')}
                labelPosition="start"
                labelSpacing="spread"
                width="100%"
                value={value.startInTray}
                isDisabled={action.busy}
                onChange={(v) =>
                  void action.run(async () => setValue({ ...value, startInTray: await api.setStartInTray(v) }))
                }
              />
            </IconRow>
          )}
        </div>
      </Card>
      <About api={api} version={withBuild(value.appVersion, value.buildId)} />
    </div>
  )
}
// The translation first, then the original it defers to — for the license and the terms alike.
const licenseText = `${licenseKorean.trim()}\n\n---\n\n${licenseOriginal}`
const termsText = `${termsKorean.trim()}\n\n---\n\n${termsOriginal}`
// Legal files are hard-wrapped for a terminal. The lines of a paragraph are joined so the dialog
// wraps them at its own width; a line that starts a list item stays on its own line.
function reflow(text: string): string {
  return text
    .replace(/\r\n?/g, '\n')
    .split(/\n\s*\n/)
    .map((block) =>
      block.split('\n').reduce((out, line) => {
        const t = line.trim()
        if (!out) return t
        return /^(\d+\.|[-*])\s/.test(t) ? `${out}\n${t}` : `${out} ${t}`
      }, ''),
    )
    .join('\n\n')
}
// The icon set has no brand marks, so the mark is drawn here.
function GitHubMark() {
  return (
    <svg viewBox="0 0 16 16" width="16" height="16" fill="currentColor" aria-hidden="true">
      <path d="M8 0C3.58 0 0 3.58 0 8c0 3.54 2.29 6.53 5.47 7.59.4.07.55-.17.55-.38 0-.19-.01-.82-.01-1.49-2.01.37-2.53-.49-2.69-.94-.09-.23-.48-.94-.82-1.13-.28-.15-.68-.52-.01-.53.63-.01 1.08.58 1.23.82.72 1.21 1.87.87 2.33.66.07-.52.28-.87.51-1.07-1.78-.2-3.64-.89-3.64-3.95 0-.87.31-1.59.82-2.15-.08-.2-.36-1.02.08-2.12 0 0 .67-.21 2.2.82.64-.18 1.32-.27 2-.27s1.36.09 2 .27c1.53-1.04 2.2-.82 2.2-.82.44 1.1.16 1.92.08 2.12.51.56.82 1.27.82 2.15 0 3.07-1.87 3.75-3.65 3.95.29.25.54.73.54 1.48 0 1.07-.01 1.93-.01 2.2 0 .21.15.46.55.38A8.013 8.013 0 0 0 16 8c0-4.42-3.58-8-8-8z" />
    </svg>
  )
}
/** The version with the build it is (`251208.1545.56859b4`): two builds of one version tell apart. */
function withBuild(version: string, build: string | null | undefined) {
  return build ? `${version} (${build})` : version
}

function About({ api, version }: { api: AppApi; version: string }) {
  const w = useWords()
  const [shown, setShown] = useState<'terms' | 'license' | null>(null)
  const action = useAction()
  const title = shown === 'terms' ? w('이용약관', 'Terms of use') : w('라이선스', 'License')
  return (
    <Card>
      <div className="stack">
        <SectionTitle icon={Info}>{w('정보', 'About')}</SectionTitle>
        <IconRow art={<img className="app-icon" src={appIcon} alt="" />}>
          <Text>
            {__BRAND__.productName} · {w('버전', 'Version')} {version}
          </Text>
          <Text type="supporting">{__BRAND__.copyright}</Text>
        </IconRow>
        <div className="actions">
          <Button label={w('이용약관', 'Terms of use')} variant="ghost" onClick={() => setShown('terms')} />
          <Button label={w('라이선스', 'License')} variant="ghost" onClick={() => setShown('license')} />
          {__BRAND__.repoUrl && (
            <Button label="GitHub" icon={<GitHubMark />} variant="ghost" onClick={() => void action.run(() => api.openLink(__BRAND__.repoUrl!))} />
          )}
        </div>
        <ErrorNotice error={action.error} />
      </div>
      {shown && (
        <Dialog isOpen width={560} aria-label={title} onOpenChange={(open) => !open && setShown(null)}>
          <Layout
            header={<DialogHeader title={title} onOpenChange={(open) => !open && setShown(null)} />}
            content={
              <LayoutContent>
                <pre className="legal-text">{reflow(shown === 'terms' ? termsText : licenseText)}</pre>
              </LayoutContent>
            }
          />
        </Dialog>
      )}
    </Card>
  )
}
function Accounts({ api, active }: { api: AppApi; active: boolean }) {
  const w = useWords()
  const load = useCallback(async () => {
    const settings = await api.getAgentSettings()
    const to = Date.now()
    // Status and usage are extra detail (P4, provisional): when either fails, the account list
    // still loads and the missing part stays unknown rather than zero.
    const usage = await api.accountUsage({ from: to - 30 * 86400000, to }).catch(() => [])
    settings.accounts = await Promise.all(
      settings.accounts.map(async (account) => {
        const status = await api.accountStatus(account.id).catch(() => ({ ...account, quota: undefined }))
        const rows = usage.filter((row) => row.accountId === account.id)
        // A missing usage row means unknown, not zero. A missing price means unknown cost.
        const costs = rows.map((row) => {
          const price = status.prices?.[row.model]
          return row.costUsd !== undefined
            ? row.costUsd * 1_000_000
            : price
              ? row.input * price.inPerMTok + row.output * price.outPerMTok
              : undefined
        })
        return {
          ...account,
          ...status,
          quota: status.quota,
          ...(rows.length
            ? {
                usage: {
                  inputTokens: rows.reduce((sum, row) => sum + row.input, 0),
                  outputTokens: rows.reduce((sum, row) => sum + row.output, 0),
                  ...(costs.every((cost) => cost !== undefined)
                    ? { costMicros: costs.reduce<number>((sum, cost) => sum + (cost ?? 0), 0) }
                    : {}),
                  range: w('최근 30일', 'Last 30 days'),
                },
              }
            : {}),
        }
      }),
    )
    return settings
  }, [api, w])
  const resource = useResource(load)
  useEffect(() => {
    if (!active) return
    if (!resource.loading) void resource.refresh()
    const refreshOnFocus = () => void resource.refresh()
    window.addEventListener('focus', refreshOnFocus)
    return () => window.removeEventListener('focus', refreshOnFocus)
  }, [active, resource.loading, resource.refresh])
  const action = useAction()
  const cancelLogin = useAction()
  const [adding, setAdding] = useState(false)
  const [pricing, setPricing] = useState<Account | null>(null)
  // The account whose models are being chosen, from its row.
  const [choosing, setChoosing] = useState<string | null>(null)
  const [envOf, setEnvOf] = useState<string | null>(null)
  const [renaming, setRenaming] = useState<string | null>(null)
  const [credentialOf, setCredentialOf] = useState<string | null>(null)
  // `runners.list` carries no test result, so the last answer of `testAccount` is kept here.
  const [tests, setTests] = useState<Record<string, NonNullable<Account['test']>>>({})
  const [login, setLogin] = useState<{ id: string; text: string; running: boolean } | null>(null)
  const [eventError, setEventError] = useState<unknown>(null)
  const [eventsReady, setEventsReady] = useState(false)
  useEffect(() => {
    let live = true
    let off: (() => void) | undefined
    api
      .onSignIn((event) => {
        if (live) {
          setLogin((old) => ({
            id: event.accountId,
            text: old?.id === event.accountId ? `${old.text}\n${event.text}` : event.text,
            running: event.state === 'running',
          }))
          if (event.state !== 'running') void resource.refresh()
        }
      })
      .then((f) => {
        if (live) {
          off = f
          setEventsReady(true)
        } else f()
      })
      .catch((e) => {
        if (live) setEventError(e)
      })
    return () => {
      live = false
      off?.()
    }
  }, [api, resource.refresh])
  const change = (fn: () => Promise<unknown>) =>
    action.run(async () => {
      await fn()
      await resource.refresh()
    })
  const value = resource.value
  // The first AI agent added while this window is open: conversations can begin, so say where.
  const count = value?.accounts.length
  const before = useRef<number | undefined>(undefined)
  const [ready, setReady] = useState(false)
  useEffect(() => {
    if (count === undefined) return
    if (before.current === 0 && count > 0) setReady(true)
    before.current = count
  }, [count])
  if (resource.error && !value) return <ErrorNotice error={resource.error} retry={() => void resource.refresh()} />
  return (
    <div className="stack">
      <ErrorNotice
        error={resource.error || action.error || cancelLogin.error || eventError}
        retry={() => void resource.refresh()}
      />
      {ready && (
        <Banner
          status="success"
          title={w('AI 에이전트를 쓸 준비가 됐습니다', 'An AI agent is ready')}
          description={w('대화 창에서 이 에이전트와 대화할 수 있습니다.', 'You can talk to it in the conversation window.')}
          endContent={
            <Button
              label={w('대화 창 열기', 'Open conversations')}
              icon={<Icon icon={MessagesSquare} />}
              size="sm"
              onClick={() => void action.run(() => api.openWindow('agent'))}
            />
          }
          isDismissable
          onDismiss={() => setReady(false)}
        />
      )}
      <AccountSettings
        accounts={(value?.accounts ?? []).map((a) => (tests[a.id] ? { ...a, test: tests[a.id] } : a))}
        isLoading={resource.loading}
        roleDefaults={value?.roles ?? {}}
        defaultAccountId={value?.defaultAccountId ?? value?.roles.chat?.accountId ?? value?.accounts[0]?.id}
        onDefaultAccountChange={(id) => void change(() => api.setDefaultAccount(id))}
        session={value?.session}
        can={{
          editAccounts: !action.busy,
          editSession: !action.busy,
        }}
        onAddAccount={() => setAdding(true)}
        onEditModels={setChoosing}
        onEditEnv={setEnvOf}
        onEditName={setRenaming}
        onEditCredential={setCredentialOf}
        onEditPrices={(id) => setPricing(value?.accounts.find((a) => a.id === id) ?? null)}
        onTestAccount={(id) =>
          void change(async () => {
            setTests((t) => ({ ...t, [id]: { state: 'testing' } }))
            try {
              const result = await api.testAccount(id)
              setTests((t) => ({ ...t, [id]: result }))
            } catch (e) {
              setTests(({ [id]: _, ...rest }) => rest)
              throw e
            }
          })
        }
        onRemoveAccount={(id) => void change(() => api.removeAccount(id))}
        onToolsChange={(id, on) => void change(() => api.setAccountTools(id, on ? 'on' : 'off'))}
        onSignIn={
          eventsReady && __BRAND__.managedLogin.length
            ? (id) => {
                const a = value?.accounts.find((a) => a.id === id)
                if (a && __BRAND__.managedLogin.includes(a.provider)) void change(() => api.signIn(id))
              }
            : undefined
        }
        onRoleDefaultChange={(role, v) => void change(() => api.setRole(role, v))}
        onSessionChange={(patch) => void change(() => api.setSession(patch))}
        afterAccounts={<LocalModel api={api} onChanged={() => void resource.refresh()} />}

      />
      <ExternalAgents api={api} active={active} />
      {login && (
        <Card>
          <div className="stack">
            <SectionTitle icon={LogIn} level={3}>{w('계정 로그인', 'Account sign-in')}</SectionTitle>
            <pre className="exact-text" role="log">
              {login.text}
            </pre>
            {login.running && (
              <Button
                label={w('로그인 취소', 'Cancel sign-in')}
                isLoading={cancelLogin.busy}
                onClick={() =>
                  void cancelLogin.run(async () => {
                    await api.cancelSignIn(login.id)
                    setLogin({ ...login, running: false })
                  })
                }
              />
            )}
          </div>
        </Card>
      )}
      {pricing && (
        <PricesDialog
          account={pricing}
          api={api}
          onClose={() => setPricing(null)}
          onSaved={() => void resource.refresh()}
        />
      )}
      {choosing && value?.accounts.some((a) => a.id === choosing) && (
        <ModelsDialog
          account={value.accounts.find((a) => a.id === choosing)!}
          api={api}
          onClose={() => setChoosing(null)}
          onSaved={() => void resource.refresh()}
        />
      )}
      {envOf && value?.accounts.some((a) => a.id === envOf) && (
        <EnvDialog
          account={value.accounts.find((a) => a.id === envOf)!}
          api={api}
          onClose={() => setEnvOf(null)}
          onSaved={() => void resource.refresh()}
        />
      )}
      {credentialOf && value?.accounts.some((a) => a.id === credentialOf) && (
        <CredentialDialog account={value.accounts.find((a) => a.id === credentialOf)!} api={api} onClose={() => setCredentialOf(null)} onSaved={() => void resource.refresh()} />
      )}
      {renaming && value?.accounts.some((a) => a.id === renaming) && (
        <RenameAccountDialog
          account={value.accounts.find((a) => a.id === renaming)!}
          api={api}
          onClose={() => setRenaming(null)}
          onSaved={() => void resource.refresh()}
        />
      )}
      {adding && (
        <AddAccountDialog
          api={api}
          detected={value?.detected ?? []}
          onClose={() => setAdding(false)}
          onAdded={() => resource.refresh()}
        />
      )}

    </div>
  )
}
function CredentialDialog({ account, api, onClose, onSaved }: { account: Account; api: AppApi; onClose: () => void; onSaved: () => void }) {
  const w = useWords()
  const action = useAction()
  const [credential, setCredential] = useState('')
  const title = w('API 키 변경', 'Change API key')
  return <Dialog isOpen onOpenChange={(open) => !open && !action.busy && onClose()} width={460} aria-label={title}>
    <DialogHeader title={title} subtitle={account.label} onOpenChange={(open) => !open && !action.busy && onClose()} />
    <div className="stack">
      <TextInput label={w('새 API 키', 'New API key')} type="password" value={credential} onChange={setCredential} width="100%" />
      <ErrorNotice error={action.error} />
      <div className="actions">
        <Button label={w('저장', 'Save')} variant="primary" isDisabled={!credential} isLoading={action.busy} onClick={() => void action.run(async () => {
          await api.setAccountCredential(account.id, credential)
          onSaved()
          onClose()
        })} />
        <Button label={w('취소', 'Cancel')} isDisabled={action.busy} onClick={onClose} />
      </div>
    </div>
  </Dialog>
}

function RenameAccountDialog({ account, api, onClose, onSaved }: { account: Account; api: AppApi; onClose: () => void; onSaved: () => void }) {
  const w = useWords()
  const action = useAction()
  const [name, setName] = useState(account.label)
  const title = w('이름 변경', 'Rename')
  return <Dialog isOpen onOpenChange={(open) => !open && !action.busy && onClose()} width={460} aria-label={title}>
    <DialogHeader title={title} onOpenChange={(open) => !open && !action.busy && onClose()} />
    <div className="stack">
      <TextInput label={w('표시 이름', 'Display name')} value={name} onChange={setName} width="100%" />
      <ErrorNotice error={action.error} />
      <div className="actions">
        <Button label={w('저장', 'Save')} variant="primary" isDisabled={!name.trim()} isLoading={action.busy} onClick={() => void action.run(async () => {
          await api.setAccountName(account.id, name.trim())
          onSaved()
          onClose()
        })} />
        <Button label={w('취소', 'Cancel')} isDisabled={action.busy} onClick={onClose} />
      </div>
    </div>
  </Dialog>
}
// A CLI agent's environment variables: what its program is started with.
function EnvDialog({
  account,
  api,
  onClose,
  onSaved,
}: {
  account: Account
  api: AppApi
  onClose: () => void
  onSaved: () => void
}) {
  const w = useWords()
  const action = useAction()
  const names = useResource(useCallback(() => api.accountEnv(account.id), [api, account.id]))
  const next = useRef(0)
  const [rows, setRows] = useState<{ key: number; name: string; value: string }[] | null>(null)
  useEffect(() => {
    if (names.value && rows === null)
      setRows(names.value.map(({ name, value }) => ({ key: next.current++, name, value })))
  }, [names.value, rows])
  const list = rows ?? []
  const set = (key: number, patch: { name?: string; value?: string }) =>
    setRows((rs) => rs?.map((r) => (r.key === key ? { ...r, ...patch } : r)) ?? rs)
  const valid = list.every((r) => r.name.length > 0 && !/[=\0]/.test(r.name) && !r.value.includes('\0'))
  const close = (open: boolean) => !open && !action.busy && onClose()
  const title = w('환경변수', 'Environment variables')
  return (
    <Dialog isOpen onOpenChange={close} width={560} aria-label={title}>
      <Layout
        header={<DialogHeader title={title} subtitle={account.label} onOpenChange={close} />}
        footer={
          <LayoutFooter hasDivider>
            <div className="actions">
              <Button
                label={w('저장', 'Save')}
                variant="primary"
                isDisabled={rows === null || !valid}
                isLoading={action.busy}
                onClick={() =>
                  void action.run(async () => {
                    await api.setAccountEnv(
                      account.id,
                      list.map((r) => ({ name: r.name, value: r.value })),
                    )
                    onSaved()
                    onClose()
                  })
                }
              />
              <Button label={w('취소', 'Cancel')} isDisabled={action.busy} onClick={onClose} />
            </div>
          </LayoutFooter>
        }
        content={
          <LayoutContent>
            <div className="stack">
              <Text>
                {w(
                  '이 에이전트를 실행할 때 적용할 환경변수입니다.',
                  'These environment variables apply when this agent runs.',
                )}
              </Text>
              {names.loading && rows === null ? <Loading /> : null}
              <ErrorNotice error={names.error} />
              {list.map((r, i) => (
                <div className="env-row" key={r.key}>
                  <TextInput
                    label={w(`이름 ${i + 1}`, `Name ${i + 1}`)}
                    isLabelHidden
                    placeholder={w('이름 (예: ANTHROPIC_API_KEY)', 'Name (e.g. ANTHROPIC_API_KEY)')}
                    value={r.name}
                    onChange={(name) => set(r.key, { name })}
                    width="100%"
                  />
                  <TextInput
                    label={w(`값 ${i + 1}`, `Value ${i + 1}`)}
                    isLabelHidden
                    type="text"
                    placeholder={w('값 (비워 둘 수 있음)', 'Value (may be empty)')}
                    value={r.value}
                    onChange={(value) => set(r.key, { value })}
                    width="100%"
                  />
                  <Button
                    label={w('삭제', 'Remove')}
                    icon={<Icon icon={Trash2} />}
                    size="sm"
                    variant="ghost"
                    onClick={() => setRows((rs) => rs?.filter((x) => x.key !== r.key) ?? rs)}
                  />
                </div>
              ))}
              {rows !== null && !list.length ? (
                <Text type="supporting">{w('환경변수가 없습니다.', 'No environment variables.')}</Text>
              ) : null}
              <div>
                <Button
                  label={w('변수 추가', 'Add a variable')}
                  icon={<Icon icon={Plus} />}
                  size="sm"
                  variant="secondary"
                  isDisabled={rows === null}
                  onClick={() => setRows((rs) => [...(rs ?? []), { key: next.current++, name: '', value: '' }])}
                />
              </div>
              <ErrorNotice error={action.error} />
            </div>
          </LayoutContent>
        }
      />
    </Dialog>
  )
}

function PricesDialog({
  account,
  api,
  onClose,
  onSaved,
}: {
  account: Account
  api: AppApi
  onClose: () => void
  onSaved: () => void
}) {
  const w = useWords()
  const action = useAction()
  const initial = Object.keys(account.prices ?? {})[0] ?? account.models[0] ?? ''
  const [model, setModel] = useState(initial)
  const [input, setInput] = useState(String(account.prices?.[initial]?.inPerMTok ?? ''))
  const [output, setOutput] = useState(String(account.prices?.[initial]?.outPerMTok ?? ''))
  // `accounts_set_prices` replaces the whole map, so a save needs every stored price. An app that
  // does not send them (the row has no `prices`) would have the other models' prices deleted.
  const known = account.prices !== undefined
  const valid =
    known &&
    !!model.trim() &&
    [input, output].every((v) => v.trim() !== '' && Number.isFinite(Number(v)) && Number(v) >= 0)
  return (
    <Dialog
      isOpen
      width={480}
      aria-label={w('모델 가격', 'Model prices')}
      onOpenChange={(open) => !open && !action.busy && onClose()}
    >
      <DialogHeader
        title={w('모델 가격', 'Model prices')}
        subtitle={account.label}
        onOpenChange={(open) => !open && !action.busy && onClose()}
      />
      <div className="stack">
        <Text>
          {w(
            '백만 토큰당 USD 가격입니다. 기존 모델의 가격은 유지됩니다.',
            'USD per million tokens. Other model prices are kept.',
          )}
        </Text>
        <TextInput
          label={w('모델 이름', 'Model name')}
          value={model}
          width="100%"
          onChange={(v) => {
            setModel(v)
            setInput(String(account.prices?.[v]?.inPerMTok ?? ''))
            setOutput(String(account.prices?.[v]?.outPerMTok ?? ''))
          }}
        />
        <TextInput label={w('입력 가격', 'Input price')} value={input} onChange={setInput} width="100%" />
        <TextInput label={w('출력 가격', 'Output price')} value={output} onChange={setOutput} width="100%" />
        {!known && (
          <Text>
            {w(
              '앱이 저장된 가격을 알려 주지 않아 여기서는 저장할 수 없습니다. 저장하면 다른 모델의 가격이 삭제됩니다.',
              'Prices cannot be saved here: the app does not report the stored prices, and saving would delete the other models’ prices.',
            )}
          </Text>
        )}
        <ErrorNotice error={action.error} />
        <div className="actions">
          <Button
            label={w('가격 저장', 'Save prices')}
            variant="primary"
            isDisabled={!valid || action.busy}
            isLoading={action.busy}
            onClick={() =>
              void action.run(async () => {
                if (!known) return
                await api.setAccountPrices(account.id, {
                  ...account.prices,
                  [model.trim()]: { inPerMTok: Number(input), outPerMTok: Number(output) },
                })
                onSaved()
                onClose()
              })
            }
          />
          <Button label={w('취소', 'Cancel')} isDisabled={action.busy} onClick={onClose} />
        </div>
      </div>
    </Dialog>
  )
}
// The models an AI agent offers to conversations, and for a CLI agent where a new conversation
// starts (its thinking effort and permission mode). The list is what the agent can be asked for —
// its server's own list, what its CLI answers, the documented aliases — plus the ones it already
// has and any name typed here. Nothing chosen leaves the choice to the agent's own default model.
function ModelsDialog({
  account,
  api,
  onClose,
  onSaved,
}: {
  account: Account
  api: AppApi
  onClose: () => void
  onSaved: () => void
}) {
  const w = useWords()
  const t = useT()
  const action = useAction()
  // `10` after `9`, not after `1`: model names carry versions.
  const merge = (a: string[], b: string[]) =>
    [...new Set([...a, ...b])].sort((x, y) => x.localeCompare(y, undefined, { numeric: true, sensitivity: 'base' }))
  const [chosen, setChosen] = useState<string[]>(account.models)
  const [offered, setOffered] = useState<string[]>(() => merge(account.models, []))
  const [asking, setAsking] = useState(false)
  const [nothing, setNothing] = useState(false)
  const [typed, setTyped] = useState('')
  const [effort, setEffort] = useState(account.defaultEffort ?? '')
  const [mode, setMode] = useState(account.defaultMode ?? '')
  const [defaultModel, setDefaultModel] = useState(account.defaultModel ?? '')
  const selectedDefaultModel = chosen.includes(defaultModel) ? defaultModel : ''
  const efforts = account.kind === 'cli' ? effortLevelsFor(account.protocol) : []
  // The launch-flag protocols take these mode names; an agent that names its own has none here.
  const takesModes = account.kind === 'cli' && (account.protocol === 'stream-json' || account.protocol === 'app-server')
  const live = useRef(true)
  // Asked when the window opens and again from its button. An agent that cannot be asked is not a
  // failure: the list stays, and a name can be typed.
  const ask = useCallback(() => {
    setAsking(true)
    api
      .accountModels(account.id)
      .then(
        (found) => {
          if (!live.current) return
          setOffered((old) => merge(old, found))
          setNothing(!found.length)
        },
        () => live.current && setNothing(true),
      )
      .finally(() => live.current && setAsking(false))
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [api, account.id])
  useEffect(() => {
    live.current = true
    ask()
    return () => {
      live.current = false
    }
  }, [ask])
  const add = () => {
    const name = typed.trim()
    if (!name) return
    setOffered((old) => merge(old, [name]))
    setChosen((old) => [...new Set([...old, name])])
    setTyped('')
  }
  const close = (open: boolean) => !open && !action.busy && onClose()
  // A CLI agent's dialog holds its two defaults too, first: under a long list of models they were
  // out of sight.
  const title = efforts.length || takesModes || account.kind === 'http' ? w('모델 · 사고모드 · 권한', 'Models, effort and permission') : w('모델 선택', 'Choose models')
  return (
    <Dialog isOpen onOpenChange={close} width={480} aria-label={title}>
      <Layout
        header={<DialogHeader title={title} subtitle={account.label} onOpenChange={close} />}
        footer={
          <LayoutFooter hasDivider>
            <div className="actions">
              <Button
                label={w('저장', 'Save')}
                variant="primary"
                isLoading={action.busy}
                onClick={() =>
                  void action.run(async () => {
                    // In the order shown, so the conversation's picker lists them the same way.
                    await api.setAccountModels(
                      account.id,
                      offered.filter((m) => chosen.includes(m)),
                    )
                    if (effort !== (account.defaultEffort ?? '') || mode !== (account.defaultMode ?? '') || selectedDefaultModel !== (account.defaultModel ?? ''))
                      await api.setAccountDefaults(account.id, { effort, mode, ...(account.kind === 'http' ? { model: selectedDefaultModel } : {}) })
                    onSaved()
                    onClose()
                  })
                }
              />
              <Button label={w('취소', 'Cancel')} isDisabled={action.busy} onClick={onClose} />
            </div>
          </LayoutFooter>
        }
        content={
          <LayoutContent>
            <div className="stack">
              {account.kind === 'http' && (
                <Selector label={w('기본 모델', 'Default model')} value={selectedDefaultModel} options={[
                  { value: '', label: w('에이전트 기본값', 'Agent default') },
                  ...offered.filter((model) => chosen.includes(model)).map((model) => ({ value: model, label: model })),
                ]} onChange={setDefaultModel} width="100%" />
              )}
              {efforts.length > 0 && (
                <Selector
                  label={w('기본 사고모드', 'Default thinking effort')}
                  description={w(
                    '이 에이전트로 시작하는 새 대화의 사고모드입니다. 작업 폴더에 정한 값이 있으면 그 값이 먼저입니다.',
                    'The effort a new conversation on this agent starts with. A work folder’s own setting comes first.',
                  )}
                  value={effort}
                  options={[
                    { value: '', label: w('CLI 기본값', 'The CLI’s default') },
                    ...efforts.map((e) => ({ value: e, label: t(`effort.${e}` as MessageKey) })),
                  ]}
                  onChange={setEffort}
                  width="100%"
                />
              )}
              {(takesModes || account.kind === 'http') && (
                <Selector
                  label={w('기본 권한', 'Default permission')}
                  description={w(
                    '대화를 시작할 때 권한을 선택하지 않으면 이 권한으로 시작합니다.',
                    'A conversation started without a permission picked starts in this one.',
                  )}
                  value={mode}
                  options={permissionModesFor(account.kind).map((m) => ({ value: m, label: m ? t(`mode.${m}` as MessageKey) : account.kind === 'http' ? w('쓰기 전 확인', 'Confirm writes') : w('CLI 기본값', 'The CLI’s default') }))}
                  onChange={setMode}
                  width="100%"
                />
              )}
              <Text>
                {w(
                  '대화에서 선택할 수 있게 할 모델을 선택하십시오. 아무것도 선택하지 않으면 에이전트의 기본 모델을 씁니다.',
                  'Choose the models conversations can pick from. With none chosen, the agent’s own default model is used.',
                )}
              </Text>
              {offered.length > 1 && (
                <div className="model-add">
                  <Text type="supporting">
                    {w(`모델 ${offered.length}개 중 ${chosen.length}개 선택`, `${chosen.length} of ${offered.length} chosen`)}
                  </Text>
                  <Button
                    label={w('전체 선택', 'Select all')}
                    size="sm"
                    variant="ghost"
                    isDisabled={chosen.length === offered.length || action.busy}
                    onClick={() => setChosen(offered)}
                  />
                  <Button
                    label={w('전체 해제', 'Clear all')}
                    size="sm"
                    variant="ghost"
                    isDisabled={!chosen.length || action.busy}
                    onClick={() => setChosen([])}
                  />
                </div>
              )}
              {offered.length ? (
                <CheckboxList label={w('모델', 'Models')} isLabelHidden value={chosen} onChange={setChosen} density="compact">
                  {offered.map((m) => (
                    <CheckboxListItem key={m} value={m} label={m} />
                  ))}
                </CheckboxList>
              ) : asking ? (
                <Loading />
              ) : null}
              {nothing && !asking && (
                <Text type="supporting">
                  {w(
                    '이 에이전트에게서 모델 목록을 받지 못했습니다. 아래에 모델 이름을 직접 적을 수 있습니다.',
                    'This agent gave no list of models. A model name can be typed below.',
                  )}
                </Text>
              )}
              <div className="model-add">
                <Text type="supporting">{offered.length > 1 ? '' : w(`선택 ${chosen.length}개`, `${chosen.length} chosen`)}</Text>
                <Button
                  label={asking ? w('불러오는 중…', 'Loading…') : w('모델 다시 불러오기', 'Load models again')}
                  icon={<Icon icon={RefreshCw} />}
                  size="sm"
                  variant="ghost"
                  isDisabled={asking || action.busy}
                  onClick={ask}
                />
              </div>
              <div className="model-add">
                <TextInput
                  label={w('모델 이름 직접 추가', 'Add a model by name')}
                  value={typed}
                  onChange={setTyped}
                  onKeyDown={(e) => e.key === 'Enter' && add()}
                  width="100%"
                />
                <Button label={w('추가', 'Add')} icon={<Icon icon={Plus} />} isDisabled={!typed.trim()} onClick={add} />
              </div>
              <ErrorNotice error={action.error} />
            </div>
          </LayoutContent>
        }
      />
    </Dialog>
  )
}
// Adding an AI agent, two ways: one found on this computer (an installed agent CLI, a local model
// server) in a press, or one described by hand — its provider, address and key.
function AddAccountDialog({
  api,
  detected,
  onClose,
  onAdded,
}: {
  api: AppApi
  detected: DetectedRunnerView[]
  onClose: () => void
  /** Something was added or found: the settings are read again. */
  onAdded: () => Promise<unknown>
}) {
  const w = useWords()
  const action = useAction()
  const [how, setHow] = useState<'auto' | 'manual'>('auto')
  const [probe, setProbe] = useState<'idle' | 'probing' | 'done' | 'failed'>('idle')
  const [provider, setProvider] = useState<AddAccount['provider']>('ollama')
  const [name, setName] = useState('')
  const [endpoint, setEndpoint] = useState('http://localhost:11434/v1')
  const [credential, setCredential] = useState('')
  // A found server that needs a key: the form, filled in with what was found.
  const [found, setFound] = useState<DetectedRunnerView | null>(null)
  const [foundCli, setFoundCli] = useState<DetectedRunnerView | null>(null)
  const [adoptingKey, setAdoptingKey] = useState<string | null>(null)
  const cli = ['claude', 'codex', 'gemini'].includes(provider)
  const options: { value: AddAccount['provider']; label: string; endpoint?: string }[] = [
    { value: 'ollama', label: 'Ollama', endpoint: 'http://localhost:11434/v1' },
    { value: 'lmstudio', label: 'LM Studio', endpoint: 'http://localhost:1234/v1' },
    { value: 'llamacpp', label: 'llama.cpp (llama-server)', endpoint: 'http://localhost:8080/v1' },
    { value: 'jan', label: 'Jan', endpoint: 'http://localhost:1337/v1' },
    { value: 'localai', label: 'LocalAI', endpoint: 'http://localhost:8080/v1' },
    { value: 'vllm', label: 'vLLM', endpoint: 'http://localhost:8000/v1' },
    { value: 'llamafile', label: 'llamafile', endpoint: 'http://localhost:8080/v1' },
    { value: 'koboldcpp', label: 'KoboldCpp', endpoint: 'http://localhost:5001/v1' },
    { value: 'mlx-lm', label: 'MLX-LM', endpoint: 'http://localhost:8080/v1' },
    { value: 'oobabooga', label: 'text-generation-webui', endpoint: 'http://localhost:5000/v1' },
    { value: 'anthropic', label: 'Anthropic API', endpoint: 'https://api.anthropic.com' },
    {
      value: 'openai-compat',
      label: w('OpenAI 호환 서버 (주소와 API 키)', 'OpenAI-compatible server (address and API key)'),
      endpoint: '',
    },
    ...(['claude', 'codex', 'gemini'] as const)
      .filter((p) => __BRAND__.managedLogin.includes(p))
      .map((p) => ({ value: p, label: { claude: 'Claude Code', codex: 'Codex', gemini: 'Gemini CLI' }[p] })),
  ]
  // What is on this computer is looked for when the window opens, and again from the list's button.
  const search = () =>
    void action.run(async () => {
      setProbe('probing')
      try {
        await api.detectRunners()
        await onAdded()
        setProbe('done')
      } catch (e) {
        setProbe('failed')
        throw e
      }
    })
  // eslint-disable-next-line react-hooks/exhaustive-deps
  useEffect(search, [])
  const close = (open: boolean) => !open && !action.busy && onClose()
  const title = w('AI 에이전트 추가', 'Add AI agent')
  const buttons = (
    <div className="actions">
      <Button
        label={w('저장', 'Save')}
        variant="primary"
        isLoading={action.busy}
        isDisabled={action.busy || !name.trim() || (!cli && !endpoint.trim())}
        onClick={() =>
          void action.run(async () => {
            await api.addAccount({
              provider,
              name: name.trim(),
              endpoint: endpoint || undefined,
              credential: credential || undefined,
            })
            setCredential('')
            void onAdded()
            onClose()
          })
        }
      />
      <Button label={w('취소', 'Cancel')} isDisabled={action.busy} onClick={onClose} />
    </div>
  )
  return (
    // The list of found agents and the form can be taller than the window: the content scrolls
    // between the dialog's header and the form's buttons.
    <Dialog isOpen onOpenChange={close} width={520} aria-label={title}>
      <Layout
        header={
          <DialogHeader
            title={title}
            subtitle={w(
              '같은 제공자의 계정을 여러 개 추가할 수 있습니다.',
              'You can add more than one account from the same provider.',
            )}
            onOpenChange={close}
          />
        }
        footer={how === 'manual' ? <LayoutFooter hasDivider>{buttons}</LayoutFooter> : undefined}
        content={
          <LayoutContent>
            <div className="stack">
              <SegmentedControl
                label={w('추가 방법', 'How to add')}
                value={how}
                onChange={(v) => setHow(v as 'auto' | 'manual')}
                size="sm"
              >
                <SegmentedControlItem value="auto" label={w('자동 추가', 'Automatic')} icon={<Icon icon={Radar} />} />
                <SegmentedControlItem value="manual" label={w('수동 추가', 'Manual')} icon={<Icon icon={Pencil} />} />
              </SegmentedControl>
              {how === 'auto' ? (
                <>
                  {foundCli ? <div className="stack">
                    <TextInput label={w('표시 이름', 'Display name')} value={name} onChange={setName} width="100%" />
                    <div className="actions">
                      <Button label={w('추가', 'Add')} variant="primary" isDisabled={!name.trim() || action.busy} isLoading={action.busy} onClick={() => void action.run(async () => {
                        await api.adoptRunner(foundCli.key, name.trim())
                        void onAdded()
                        onClose()
                      })} />
                      <Button label={w('뒤로', 'Back')} isDisabled={action.busy} onClick={() => setFoundCli(null)} />
                    </div>
                  </div> : <>
                  <DetectedRunners
                    plain
                    detected={detected}
                    probe={{ state: probe }}
                    can={{ probe: !action.busy, editAccounts: !action.busy }}
                    adoptingKey={adoptingKey}
                    onProbe={search}
                    onAdopt={(key) => {
                      const d = detected.find((d) => d.key === key)
                      if (!d || action.busy) return
                      if (d.kind === 'cli') {
                        setName(d.name)
                        setFoundCli(d)
                      } else if (d.needsKey) {
                        // A kind the form does not list speaks the OpenAI-compatible API.
                        setProvider((options.some((o) => o.value === d.provider) ? d.provider : 'openai-compat') as AddAccount['provider'])
                        setName(d.name)
                        setEndpoint(d.baseUrl ?? '')
                        setCredential('')
                        setFound(d)
                        setHow('manual')
                      } else
                        void action.run(async () => {
                          setAdoptingKey(key)
                          try {
                            await api.adoptRunner(key)
                            void onAdded()
                            onClose()
                          } finally {
                            setAdoptingKey(null)
                          }
                        })
                    }}
                  />
                  </>}
                  <ErrorNotice error={action.error} />
                </>
              ) : (
                <>
                  <Selector
                    label={w('제공자', 'Provider')}
                    value={provider}
                    options={options}
                    onChange={(p) => {
                      setProvider(p as AddAccount['provider'])
                      setEndpoint(options.find((o) => o.value === p)?.endpoint ?? '')
                      setCredential('')
                      setFound(null)
                    }}
                    width="100%"
                  />
                  <TextInput label={w('표시 이름', 'Display name')} value={name} onChange={setName} width="100%" />
                  {found?.provider === 'openai-compat' && (
                    <Text>
                      {w(
                        '이 앱은 이 서버와 OpenAI 호환 엔드포인트(/v1)와 Anthropic 엔드포인트(제공자 Anthropic API, 주소는 /v1 을 뺀 루트)로만 대화합니다.',
                        'The app talks to this server only through its OpenAI-compatible endpoint (/v1) and its Anthropic endpoint (provider Anthropic API, the root address without /v1).',
                      )}
                    </Text>
                  )}
                  {!cli && (
                    <>
                      <TextInput
                        label={w('주소', 'Endpoint')}
                        startIcon={Globe}
                        value={endpoint}
                        onChange={setEndpoint}
                        type="url"
                        placeholder={provider === 'openai-compat' ? 'http://127.0.0.1:8317/v1' : undefined}
                        description={
                          provider === 'openai-compat'
                            ? w(
                                '서버의 OpenAI 호환 주소입니다. 보통 /v1 로 끝납니다.',
                                'The server’s OpenAI-compatible address, usually ending in /v1.',
                              )
                            : undefined
                        }
                        width="100%"
                      />
                      <TextInput
                        label={w('API 키', 'API key')}
                        startIcon={KeyRound}
                        type="password"
                        value={credential}
                        onChange={setCredential}
                        autoComplete="off"
                        description={w(
                          '인증이 없는 로컬 서버는 비워 두십시오.',
                          'Leave empty for a local server without authentication.',
                        )}
                        width="100%"
                      />
                    </>
                  )}
                  {cli && (
                    <Text>
                      {w(
                        '추가한 뒤 목록의 메뉴에서 공식 CLI에 로그인하십시오.',
                        'After adding, sign in through the official CLI from its menu in the list.',
                      )}
                    </Text>
                  )}
                  <ErrorNotice error={action.error} />
                </>
              )}
            </div>
          </LayoutContent>
        }
      />
    </Dialog>
  )
}
function Updates({ api }: { api: AppApi }) {
  const w = useWords()
  const lang = useLang()
  const resource = useResource(api.getUpdates, 5000)
  const action = useAction()
  const [ask, setAsk] = useState(false)
  const v = resource.value
  const installing = v?.app.state === 'installing'
  const downloading = v?.ui.state === 'downloading'
  const busy = action.busy || !!v?.checking || installing || downloading
  const canApply = v?.app.state === 'available' || v?.ui.state === 'ready'
  const status = !v ? ''
    : installing ? w('설치 중입니다', 'Installing')
    : downloading ? w('다운로드하는 중입니다', 'Downloading')
    : v.checking ? w('업데이트를 확인하고 있습니다', 'Checking for updates')
    : v.app.state === 'available' ? w('업데이트가 있습니다', 'Update available')
    : v.ui.state === 'ready' ? w('다시 시작하면 적용됩니다', 'Ready after restart')
    : v.app.state === 'failed' || v.ui.state === 'failed' ? w('업데이트에 실패했습니다', 'Update failed')
    : v.ui.state === 'skipped' ? w('업데이트를 적용하지 못했습니다. 다시 확인하십시오.', 'The update could not be applied. Check again.')
    : v.app.state === 'notChecked' || v.ui.state === 'notChecked' ? w('아직 확인하지 않았습니다', 'Not checked yet')
    : v.app.state === 'notPublished' || v.ui.state === 'notPublished' ? w('업데이트 정보를 확인할 수 없습니다', 'Update information is unavailable')
    : w('최신 버전입니다', 'Up to date')
  return (
    <div className="stack">
      <ErrorNotice error={action.error || resource.error} />
      {resource.loading ? (
        <Loading />
      ) : v ? (
        <Card>
          <div className="stack">
            <SectionTitle icon={Download}>{w('앱 업데이트', 'App update')}</SectionTitle>
            <Text>{w('현재 버전', 'Current version')} {withBuild(v.appVersion, v.buildId)}</Text>
            <Text role="status">{status}</Text>
            {v.checkedAt && <Text type="supporting">{new Date(v.checkedAt).toLocaleString(lang)}</Text>}
            <ErrorNotice error={v.app.state === 'failed' ? v.app.error : v.ui.state === 'failed' ? v.ui.error : null} />
            <div className="actions">
              <Button
                label={w('업데이트 확인', 'Check for updates')}
                icon={<Icon icon={RefreshCw} />}
                isLoading={action.busy || v.checking}
                isDisabled={busy}
                onClick={() =>
                  void action.run(async () => {
                    await api.checkUpdates()
                    await resource.refresh()
                  })
                }
              />
              {canApply && (
                <Button label={w('업데이트 적용', 'Apply update')} icon={<Icon icon={Download} />} isDisabled={busy} onClick={() => setAsk(true)} />
              )}
            </div>
            {'changes' in v.app && v.app.changes && <pre className="exact-text">{v.app.changes}</pre>}
          </div>
        </Card>
      ) : null}
      <NoticeDialog
        isOpen={ask}
        onOpenChange={setAsk}
        tone="question"
        icon={Download}
        title={w('업데이트를 적용할까요?', 'Apply the update?')}
        points={[
          { icon: RotateCcw, text: w('앱이 다시 시작됩니다.', 'The app restarts.') },
          { icon: Save, text: w('하던 작업은 먼저 마쳐 주십시오.', 'Finish what you are doing first.') },
        ]}
        actionLabel={w('적용', 'Apply')}
        cancelLabel={w('취소', 'Cancel')}
        onAction={() => {
          setAsk(false)
          void action.run(async () => {
            if (busy || !canApply) return
            // Restarting after installation lets startup select the latest compatible assets.
            if (v?.app.state === 'available') await api.installAppUpdate()
            else await api.restartUi()
            await resource.refresh()
          })
        }}
      />
    </div>
  )
}
function Storage({ api }: { api: AppApi }) {
  const w = useWords()
  const action = useAction()
  const [open, setOpen] = useState(false)
  const [phrase, setPhrase] = useState('')
  const [done, setDone] = useState(false)
  const expected = w('초기화', 'RESET')
  if (!api.storageResetAvailable) return (
    <Banner status="warning" title={w('저장소 복구를 사용할 수 없습니다', 'Storage recovery is unavailable')}
      description={w('이 빌드에서는 저장소를 초기화할 수 없습니다.', 'Storage reset is not available in this build.')} />
  )
  return (
    <div className="stack">
      <Card>
        <div className="stack">
          <SectionTitle icon={KeyRound}>{w('저장소 키를 잃은 경우', 'Lost storage key')}</SectionTitle>
          <Text>
            {w(
              '키체인에 저장소 키가 없으면 기존 대화 저장소를 열 수 없습니다. 초기화하면 암호화된 대화, 권한 기록과 저장된 비밀 값을 잃습니다. 작업 폴더의 파일은 삭제하지 않습니다.',
              'If the keychain storage key is missing, existing conversation storage cannot open. Resetting loses encrypted conversations, permission history, and stored secrets. It does not delete files in work folders.',
            )}
          </Text>
          <TextInput
            label={w('계속하려면 “초기화”를 입력하십시오', 'Type RESET to continue')}
            value={phrase}
            onChange={setPhrase}
            width="100%"
          />
          <div className="actions">
            <Button
              label={w('에이전트 저장소 초기화', 'Reset agent storage')}
              icon={<Icon icon={RotateCcw} />}
              isDisabled={phrase !== expected || action.busy || done}
              onClick={() => setOpen(true)}
            />
          </div>
          <ErrorNotice error={action.error} />
          {done && (
            <Text role="status">
              {w('저장소를 초기화했습니다. 앱을 다시 시작하십시오.', 'Storage was reset. Restart the app.')}
            </Text>
          )}
        </div>
      </Card>
      <NoticeDialog
        isOpen={open}
        onOpenChange={setOpen}
        tone="danger"
        icon={KeyRound}
        title={w('에이전트 저장소를 삭제할까요?', 'Delete agent storage?')}
        points={[
          { icon: Trash2, text: w('대화, 권한 기록, 저장된 비밀 값이 삭제됩니다.', 'Conversations, permission history and saved secrets are deleted.'), mood: 'bad' },
          { icon: Undo2, text: w('되돌릴 수 없습니다.', 'This cannot be undone.'), mood: 'bad' },
          { icon: ShieldCheck, text: w('마지막으로 시스템 확인 창이 한 번 더 뜹니다.', 'The system asks once more at the end.') },
        ]}
        actionLabel={w('초기화 요청', 'Request reset')}
        cancelLabel={w('취소', 'Cancel')}
        onAction={() => {
          setOpen(false)
          void action.run(async () => {
            await api.resetStorage()
            setDone(true)
          })
        }}
      />
    </div>
  )
}
