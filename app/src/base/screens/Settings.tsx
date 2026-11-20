import { useCallback, useEffect, useRef, useState } from 'react'
import {
  AccountSettings,
  DetectedRunners,
  effortLevelsFor,
  PERMISSION_MODES,
  useLang,
  useT,
  type DetectedRunnerView,
  type MessageKey,
} from '@ari/agent-ui'
import { AlertDialog } from '@astryxdesign/core/AlertDialog'
import { Banner } from '@astryxdesign/core/Banner'
import { Button } from '@astryxdesign/core/Button'
import { Card } from '@astryxdesign/core/Card'
import { CheckboxList, CheckboxListItem } from '@astryxdesign/core/CheckboxList'
import { Collapsible } from '@astryxdesign/core/Collapsible'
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
  FolderOpen,
  Globe,
  KeyRound,
  Laptop,
  LifeBuoy,
  LogIn,
  MessagesSquare,
  MonitorSmartphone,
  Pause,
  Pencil,
  Play,
  Plus,
  Radar,
  RefreshCw,
  Rocket,
  RotateCcw,
  Settings as SettingsIcon,
  Trash2,
} from 'lucide-react'
import { BUNDLED_ORIGIN, type Account, type AddAccount, type AppApi, type DeploymentView, type SettingsView } from '../platform/api'
import { ErrorNotice, hasModule, Loading, PageHead, SectionTitle, useAction, useResource, useWords } from '../ui'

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
    ['storage', w('저장소 복구', 'Storage recovery'), LifeBuoy],
  ]
  return (
    <main className="page settings-page">
      <PageHead
        title={w('설정', 'Settings')}
        description={w(
          '이 컴퓨터의 모든 대화에 적용됩니다.',
          'These settings apply to conversations on this computer.',
        )}
      />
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
        <Accounts api={api} />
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
  const w = useWords()
  return (
    <div className="stack">
      <ErrorNotice error={resource.error} retry={() => void resource.refresh()} />
      {resource.loading ? <Loading /> : resource.value ? <GeneralForm api={api} initial={resource.value} /> : null}
      <Text type="supporting">
        {w(
          api.storageResetAvailable ? '저장소를 열 수 없으면 저장소 복구 항목에서 초기화할 수 있습니다.' : '이 빌드에서는 저장소를 초기화할 수 없습니다.',
          api.storageResetAvailable ? 'If storage cannot open, use Storage recovery to reset it.' : 'Storage reset is not available in this build.',
        )}
      </Text>
    </div>
  )
}
function GeneralForm({ api, initial }: { api: AppApi; initial: SettingsView }) {
  const w = useWords()
  const [value, setValue] = useState(initial)
  const [name, setName] = useState(initial.deviceName)
  const [saved, setSaved] = useState(false)
  const action = useAction()
  return (
    <div className="stack">
      <ErrorNotice error={action.error} />
      {value.protectedStoreUnavailable && (
        <Banner
          status="warning"
          title={w('보호된 저장소를 사용할 수 없습니다', 'Protected storage is unavailable')}
          description={w(
            '키체인을 확인하십시오. 키를 잃었다면 저장소 복구에서 초기화하십시오.',
            'Check the keychain. If the key is lost, reset storage in Storage recovery.',
          )}
        />
      )}
      <Card>
        <div className="stack">
          <SectionTitle icon={Laptop}>{w('이 컴퓨터', 'This computer')}</SectionTitle>
          <TextInput
            label={w('기기 이름', 'Device name')}
            value={name}
            onChange={(v) => {
              setName(v)
              setSaved(false)
            }}
            width="100%"
          />
          <div className="actions">
            <Button
              label={w('이름 저장', 'Save name')}
              isDisabled={action.busy || !name.trim()}
              onClick={() =>
                void action.run(async () => {
                  setName(await api.setDeviceName(name))
                  setSaved(true)
                })
              }
            />
            {saved && <Text role="status">{w('저장했습니다.', 'Saved.')}</Text>}
          </div>
          <Text type="supporting">
            {__BRAND__.productName} {value.appVersion}
            {value.buildId ? ` · ${value.buildId}` : ''}
          </Text>
        </div>
      </Card>
      <Card>
        <div className="stack">
          <SectionTitle icon={Rocket}>{w('시작과 로그인', 'Startup and sign-in')}</SectionTitle>
          <Switch
            label={w('로그인 시 자동 시작', 'Start at login')}
            value={value.autostart}
            isDisabled={action.busy}
            onChange={(v) => void action.run(async () => setValue({ ...value, autostart: await api.setAutostart(v) }))}
          />
          {/* Only a build with a tray (brand.json `tray`) has somewhere to start in. */}
          {__BRAND__.tray && (
            <Switch
              label={w('창을 열지 않고 트레이에서 시작', 'Start in the tray')}
              value={value.startInTray}
              isDisabled={action.busy}
              onChange={(v) =>
                void action.run(async () => setValue({ ...value, startInTray: await api.setStartInTray(v) }))
              }
            />
          )}
          {/* Window sign-ins are the server windows' (servers module). */}
          {hasModule('servers') && (
            <Switch
              label={w('창의 로그인 유지', 'Keep window sign-ins')}
              value={value.keepWindowLogins}
              isDisabled={action.busy}
              onChange={(v) =>
                void action.run(async () => setValue({ ...value, keepWindowLogins: await api.setKeepLogins(v) }))
              }
            />
          )}
        </div>
      </Card>
      {/* Without the standalone module the app's own screens are the only ones that connect. */}
      {hasModule('standalone') && <Origins api={api} />}
      <Diagnostics api={api} />
    </div>
  )
}
function Accounts({ api }: { api: AppApi }) {
  const w = useWords()
  const load = useCallback(async () => {
    const settings = await api.getAgentSettings()
    const to = Date.now()
    // Status and usage are extra detail (P4, provisional): when either fails, the account list
    // still loads and the missing part stays unknown rather than zero.
    const usage = await api.accountUsage({ from: to - 30 * 86400000, to }).catch(() => [])
    settings.accounts = await Promise.all(
      settings.accounts.map(async (account) => {
        const status = await api.accountStatus(account.id).catch(() => account)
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
  const action = useAction()
  const cancelLogin = useAction()
  const [adding, setAdding] = useState(false)
  const [pricing, setPricing] = useState<Account | null>(null)
  // The account whose models are being chosen, from its row.
  const [choosing, setChoosing] = useState<string | null>(null)
  const [envOf, setEnvOf] = useState<string | null>(null)
  // `runners.list` carries no test result, so the last answer of `testAccount` is kept here.
  const [tests, setTests] = useState<Record<string, NonNullable<Account['test']>>>({})
  const [folder, setFolder] = useState(false)
  const [key, setKey] = useState('')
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
        session={value?.session}
        folders={value?.folders}
        can={{
          editAccounts: !action.busy,
          editSession: !action.busy,
          editFolders: !action.busy,
          pickFolder: !action.busy,
        }}
        onAddAccount={() => setAdding(true)}
        onEditModels={setChoosing}
        onEditEnv={setEnvOf}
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
        onPickDefaultFolder={() => void change(api.pickDefaultFolder)}
        onClearDefaultFolder={() => void change(api.clearDefaultFolder)}
        onAddFolder={() => setFolder(true)}
        onRepickFolder={(id) =>
          void change(async () => {
            const f = value?.folders.find((f) => f.id === id)
            if (f) await api.registerFolder(f.key)
          })
        }
        onFolderChange={(id, patch) => void change(() => api.updateFolder(id, patch))}
        onRemoveFolder={(id) => void change(() => api.removeFolder(id))}
      />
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
      {adding && (
        <AddAccountDialog
          api={api}
          detected={value?.detected ?? []}
          onClose={() => setAdding(false)}
          onAdded={() => resource.refresh()}
        />
      )}
      <Dialog isOpen={folder} onOpenChange={setFolder} width={460} aria-label={w('작업 폴더 추가', 'Add work folder')}>
        <DialogHeader title={w('작업 폴더 추가', 'Add work folder')} onOpenChange={setFolder} />
        <div className="stack">
          <TextInput
            label={w('폴더 이름표', 'Folder label')}
            value={key}
            onChange={setKey}
            description={w(
              '다음 단계에서 이 컴퓨터의 폴더를 선택합니다.',
              'Next, choose a folder in the native dialog.',
            )}
            width="100%"
          />
          <ErrorNotice error={action.error} />
          <div className="actions">
            <Button
              label={w('폴더 선택', 'Choose folder')}
              icon={<Icon icon={FolderOpen} />}
              variant="primary"
              isDisabled={!key.trim() || action.busy}
              onClick={() =>
                void action.run(async () => {
                  const f = await api.registerFolder(key.trim())
                  if (f) {
                    setFolder(false)
                    setKey('')
                    await resource.refresh()
                  }
                })
              }
            />
            <Button label={w('취소', 'Cancel')} onClick={() => setFolder(false)} />
          </div>
        </div>
      </Dialog>
    </div>
  )
}
// A CLI agent's environment variables: what its program is started with. The app reads back the
// names and never a value, so a stored variable shows an empty value field — left empty it is kept.
// Which names may be set is the app's rule, said under the fields and enforced where it is saved.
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
  // `stored` is the name a row had when it was read: its value is kept only under that name.
  const [rows, setRows] = useState<{ key: number; name: string; value: string; stored?: string }[] | null>(null)
  useEffect(() => {
    if (names.value && rows === null)
      setRows(names.value.map((name) => ({ key: next.current++, name, value: '', stored: name })))
  }, [names.value, rows])
  const list = rows ?? []
  const set = (key: number, patch: { name?: string; value?: string }) =>
    setRows((rs) => rs?.map((r) => (r.key === key ? { ...r, ...patch } : r)) ?? rs)
  const keeps = (r: { name: string; stored?: string }) => r.stored !== undefined && r.stored === r.name.trim()
  // A new variable needs a name and a value, and so does a stored one that was renamed.
  const valid = list.every((r) => r.name.trim() && (r.value || keeps(r)))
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
                      list.map((r) => ({ name: r.name.trim(), ...(r.value ? { value: r.value } : {}) })),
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
                  '이 에이전트의 프로그램을 시작할 때 넘기는 환경변수입니다. 저장된 값은 보이지 않습니다 — 값을 비워 두면 그대로 둡니다.',
                  'The environment variables this agent’s program is started with. A stored value is not shown — leave the value empty to keep it.',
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
                    onChange={(name) => set(r.key, { name: name.toUpperCase() })}
                    width="100%"
                  />
                  <TextInput
                    label={w(`값 ${i + 1}`, `Value ${i + 1}`)}
                    isLabelHidden
                    type="password"
                    placeholder={keeps(r) ? w('저장된 값 유지', 'Keep the stored value') : w('값을 적으세요', 'Enter a value')}
                    value={r.value}
                    onChange={(value) => set(r.key, { value })}
                    width="100%"
                  />
                  <Button
                    label={w('지우기', 'Remove')}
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
              <Text type="supporting">
                {w(
                  '이름은 영문 대문자·숫자·밑줄입니다. API 키 모양의 이름(…_API_KEY, …_AUTH_TOKEN, …_API_TOKEN)은 그대로 받고, 그 밖의 이름은 저장할 때 이 컴퓨터의 확인 창에서 묻습니다(앱이 관리하는 계정은 키 모양의 이름만 받습니다). 프로그램이나 그 설정의 위치를 바꾸는 변수(PATH, NODE_OPTIONS, CLAUDE_CONFIG_DIR 등)는 받지 않습니다. 키 모양의 변수가 있는 에이전트는 종량으로 다룹니다.',
                  'A name is upper-case letters, digits and underscores. One shaped like an API key (…_API_KEY, …_AUTH_TOKEN, …_API_TOKEN) is taken as it is; any other is asked about in this computer’s confirmation window when it is saved (an account the app manages takes key-shaped names only). Variables that change which program runs or where its settings live (PATH, NODE_OPTIONS, CLAUDE_CONFIG_DIR and the like) are not accepted. An agent holding a key-shaped variable is treated as pay-per-use.',
                )}
              </Text>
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
              '앱이 저장된 가격을 알려 주지 않아 여기서는 저장할 수 없습니다. 저장하면 다른 모델의 가격이 지워집니다.',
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
  const title = efforts.length || takesModes ? w('모델 · 사고모드 · 권한', 'Models, effort and permission') : w('모델 선택', 'Choose models')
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
                    if (effort !== (account.defaultEffort ?? '') || mode !== (account.defaultMode ?? ''))
                      await api.setAccountDefaults(account.id, { effort, mode })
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
              {takesModes && (
                <Selector
                  label={w('기본 권한', 'Default permission')}
                  description={w(
                    '대화를 시작할 때 권한을 고르지 않으면 이 권한으로 시작합니다. 묻지 않는 권한은 시작할 때 이 컴퓨터에서 확인을 받습니다.',
                    'A conversation started without a permission picked starts in this one. One that does not ask is confirmed on this computer when it starts.',
                  )}
                  value={mode}
                  options={PERMISSION_MODES.map((m) => ({ value: m, label: m ? t(`mode.${m}` as MessageKey) : w('CLI 기본값', 'The CLI’s default') }))}
                  onChange={setMode}
                  width="100%"
                />
              )}
              <Text>
                {w(
                  '대화에서 고를 수 있게 할 모델을 선택하십시오. 아무것도 고르지 않으면 에이전트의 기본 모델을 씁니다.',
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
        isDisabled={!name.trim() || (!cli && !endpoint.trim())}
        onClick={() =>
          void action.run(async () => {
            await api.addAccount({
              provider,
              name: name.trim(),
              endpoint: endpoint || undefined,
              credential: credential || undefined,
            })
            setCredential('')
            await onAdded()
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
                  <DetectedRunners
                    detected={detected}
                    probe={{ state: probe }}
                    can={{ probe: !action.busy }}
                    onProbe={search}
                    onAdopt={(key) => {
                      const d = detected.find((d) => d.key === key)
                      if (!d || action.busy) return
                      if (d.needsKey) {
                        // A kind the form does not list speaks the OpenAI-compatible API.
                        setProvider((options.some((o) => o.value === d.provider) ? d.provider : 'openai-compat') as AddAccount['provider'])
                        setName(d.name)
                        setEndpoint(d.baseUrl ?? '')
                        setCredential('')
                        setFound(d)
                        setHow('manual')
                      } else
                        void action.run(async () => {
                          await api.adoptRunner(key)
                          await onAdded()
                        })
                    }}
                  />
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
  const settings = useResource(api.getSettings)
  const action = useAction()
  const [address, setAddress] = useState<string | null>(null)
  const [ask, setAsk] = useState<'app' | 'ui' | null>(null)
  const v = resource.value
  const status = (state: string) =>
    ({
      notChecked: w('아직 확인하지 않았습니다', 'Not checked yet'),
      latest: w('최신 버전입니다', 'Up to date'),
      notPublished: w('배포된 버전이 없습니다', 'No release published'),
      installing: w('설치 중입니다', 'Installing'),
      downloading: w('내려받는 중입니다', 'Downloading'),
      ready: w('다시 시작하면 적용됩니다', 'Ready after restart'),
      skipped: w('번들 화면을 사용 중입니다', 'Using bundled screens'),
      available: w('업데이트가 있습니다', 'Update available'),
      failed: w('업데이트에 실패했습니다', 'Update failed'),
    })[state] ?? state
  return (
    <div className="stack">
      <ErrorNotice error={action.error || resource.error} />
      {resource.loading ? (
        <Loading />
      ) : v ? (
        <Card>
          <div className="stack">
            <SectionTitle icon={Download}>{w('앱과 화면', 'App and screens')}</SectionTitle>
            <Text>
              {w('앱', 'App')} {v.appVersion} · {status(v.app.state)}
              {'version' in v.app ? ` · ${v.app.version}` : ''}
            </Text>
            <Text>
              {w('화면', 'Screens')} {v.uiBuild} · {status(v.ui.state)}
            </Text>
            {v.checkedAt && <Text type="supporting">{new Date(v.checkedAt).toLocaleString(lang)}</Text>}
            <ErrorNotice error={v.app.state === 'failed' ? v.app.error : v.ui.state === 'failed' ? v.ui.error : null} />
            <div className="actions">
              <Button
                label={w('업데이트 확인', 'Check for updates')}
                icon={<Icon icon={RefreshCw} />}
                isLoading={action.busy || v.checking}
                onClick={() =>
                  void action.run(async () => {
                    await api.checkUpdates()
                    await resource.refresh()
                  })
                }
              />
              {v.app.state === 'available' && (
                <Button label={w('앱 업데이트 설치', 'Install app update')} icon={<Icon icon={Download} />} onClick={() => setAsk('app')} />
              )}
              {v.ui.state === 'ready' && (
                <Button label={w('화면 업데이트 적용', 'Apply screen update')} icon={<Icon icon={Download} />} onClick={() => setAsk('ui')} />
              )}
            </div>
            {'changes' in v.app && v.app.changes && <pre className="exact-text">{v.app.changes}</pre>}
          </div>
        </Card>
      ) : null}
      <Card>
        <div className="stack">
          <TextInput
            label={w('업데이트 주소', 'Update address')}
            startIcon={Globe}
            value={address ?? settings.value?.updateAddress ?? ''}
            onChange={setAddress}
            description={w(
              '기본 배포 주소를 사용하려면 비워 두십시오.',
              'Leave empty to use the default release source.',
            )}
            width="100%"
          />
          <Button
            label={w('주소 저장', 'Save address')}
            isDisabled={action.busy || address === null}
            onClick={() => void action.run(async () => setAddress(await api.setUpdateAddress(address ?? '')))}
          />
        </div>
      </Card>
      <AlertDialog
        isOpen={ask !== null}
        onOpenChange={(o) => !o && setAsk(null)}
        title={w('업데이트를 적용하시겠습니까?', 'Apply the update?')}
        description={w(
          '열린 창이 닫히거나 앱이 다시 시작될 수 있습니다.',
          'Open windows may close and the app may restart.',
        )}
        actionLabel={w('적용', 'Apply')}
        cancelLabel={w('취소', 'Cancel')}
        onAction={() => {
          const fn = ask === 'app' ? api.installAppUpdate : api.restartUi
          setAsk(null)
          void action.run(fn)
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
      <AlertDialog
        isOpen={open}
        onOpenChange={setOpen}
        title={w('에이전트 저장소를 지우시겠습니까?', 'Delete agent storage?')}
        description={w(
          '이 작업은 되돌릴 수 없습니다. 앱이 마지막으로 네이티브 확인을 요청합니다.',
          'This cannot be undone. The app will ask for final native confirmation.',
        )}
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

function Origins({ api }: { api: AppApi }) {
  const w = useWords()
  const resource = useResource(api.getSettings, 5000)
  const action = useAction()
  const [removing, setRemoving] = useState<DeploymentView | null>(null)
  const [clearing, setClearing] = useState<DeploymentView | null>(null)
  const [cleared, setCleared] = useState<number | null>(null)
  return (
    <section className="stack">
      <SectionTitle icon={MonitorSmartphone}>{w('연결된 화면', 'Connected screens')}</SectionTitle>
      <Text type="supporting">
        {w(
          '일시 정지는 새 요청을 막습니다. 실행 중인 작업은 계속됩니다.',
          'Pausing blocks new requests. Work already running continues.',
        )}
      </Text>
      <ErrorNotice error={resource.error || action.error} />
      {resource.value?.deployments.map((row) => (
        <OriginRow
          key={row.deploymentId}
          api={api}
          row={row}
          refresh={resource.refresh}
          onRemove={() => setRemoving(row)}
          onClearHistory={() => setClearing(row)}
        />
      ))}
      {cleared !== null && (
        <Text role="status">{w(`대화 ${cleared}개를 지웠습니다.`, `Removed ${cleared} conversation(s).`)}</Text>
      )}
      {!resource.loading && !resource.value?.deployments.length && (
        <Text>{w('아직 연결된 화면이 없습니다.', 'No screens have connected yet.')}</Text>
      )}
      <AlertDialog
        isOpen={!!removing}
        onOpenChange={(o) => !o && setRemoving(null)}
        title={w('이 화면의 연결 정보를 지우시겠습니까?', 'Remove this screen’s connection?')}
        description={removing?.deploymentId ?? ''}
        actionLabel={w('제거', 'Remove')}
        cancelLabel={w('취소', 'Cancel')}
        onAction={() => {
          const row = removing
          setRemoving(null)
          if (row)
            void action.run(async () => {
              await api.removeOrigin(row.deploymentId)
              await resource.refresh()
            })
        }}
      />
      <AlertDialog
        isOpen={!!clearing}
        onOpenChange={(o) => !o && setClearing(null)}
        title={w('이 화면의 대화 기록을 지우시겠습니까?', 'Clear this screen’s conversation history?')}
        description={w(
          '모든 대화와 그 메시지·첨부·권한 기록이 지워집니다. 앱의 데이터와 설정은 그대로입니다. 되돌릴 수 없습니다.',
          'Every conversation goes, with its messages, attachments and permission records. The app’s own data and settings stay. This cannot be undone.',
        )}
        actionLabel={w('지우기', 'Clear')}
        cancelLabel={w('취소', 'Cancel')}
        onAction={() => {
          const row = clearing
          setClearing(null)
          if (row) void action.run(async () => setCleared(await api.clearOriginHistory(row.deploymentId)))
        }}
      />
    </section>
  )
}
function OriginRow({
  api,
  row,
  refresh,
  onRemove,
  onClearHistory,
}: {
  api: AppApi
  row: DeploymentView
  refresh: () => Promise<void>
  onRemove: () => void
  onClearHistory: () => void
}) {
  const w = useWords()
  const action = useAction()
  const [label, setLabel] = useState<string | null>(null)
  // The app's own screen (design §10 Q19): its rows are the app's data, not connection info, so it
  // is neither renamed, paused nor removed — only its conversations can be cleared.
  if (row.deploymentId === BUNDLED_ORIGIN)
    return (
      <Card>
        <div className="stack">
          <Text>{row.label}</Text>
          <pre className="exact-text">{row.deploymentId}</pre>
          <div className="actions">
            <Button
              label={w('대화 기록 지우기', 'Clear conversation history')}
              icon={<Icon icon={Trash2} />}
              variant="ghost"
              onClick={onClearHistory}
            />
          </div>
        </div>
      </Card>
    )
  return (
    <Card>
      <div className="stack">
        <TextInput label={w('화면 이름', 'Screen label')} value={label ?? row.label} onChange={setLabel} width="100%" />
        <pre className="exact-text">{row.deploymentId}</pre>
        <div className="actions">
          <Button
            label={w('이름표 저장', 'Save label')}
            isDisabled={label === null || action.busy}
            onClick={() =>
              void action.run(async () => {
                await api.setOriginLabel(row.deploymentId, label ?? row.label)
                setLabel(null)
                await refresh()
              })
            }
          />
          <Button
            label={row.status === 'paused' ? w('다시 연결', 'Resume') : w('일시 정지', 'Pause')}
            icon={<Icon icon={row.status === 'paused' ? Play : Pause} />}
            isDisabled={action.busy}
            onClick={() =>
              void action.run(async () => {
                await api.pauseOrigin(row.deploymentId, row.status !== 'paused')
                await refresh()
              })
            }
          />
          <Button label={w('연결 정보 제거', 'Remove connection')} icon={<Icon icon={Trash2} />} variant="ghost" onClick={onRemove} />
        </div>
        <ErrorNotice error={action.error} />
      </div>
    </Card>
  )
}
function Diagnostics({ api }: { api: AppApi }) {
  const w = useWords()
  const caps = useResource(api.getCapabilities)
  const metrics = useResource(api.getMetrics)
  return (
    <Collapsible defaultIsOpen={false} trigger={w('지원 기능과 진단', 'Capabilities and diagnostics')}>
      <div className="stack">
        <ErrorNotice error={caps.error || metrics.error} />
        <Button
          label={w('진단 새로 고침', 'Refresh diagnostics')}
          icon={<Icon icon={RefreshCw} />}
          onClick={() => {
            void caps.refresh()
            void metrics.refresh()
          }}
        />
        <Text>
          {w('프로토콜 버전', 'Protocol versions')}: {caps.value?.protocolVersions.join(', ') ?? '—'}
        </Text>
        <dl className="diagnostic-list">
          {Object.entries(caps.value?.features ?? {}).map(([key, value]) => (
            <div key={key}>
              <dt>{key}</dt>
              <dd>
                {value === 'direct'
                  ? w('지원', 'Supported')
                  : value === 'native'
                    ? w('이 컴퓨터에서 확인', 'On this computer')
                    : w('미지원', 'Not supported')}
              </dd>
            </div>
          ))}
        </dl>
        {metrics.value?.deployments.map((row) => (
          <section key={row.deploymentId}>
            <Text>{row.deploymentId}</Text>
            <dl className="diagnostic-list">
              {Object.entries(row)
                .filter(([, v]) => typeof v === 'number' || v === null)
                .map(([key, value]) => (
                  <div key={key}>
                    <dt>{key}</dt>
                    <dd>{value ?? '—'}</dd>
                  </div>
                ))}
            </dl>
          </section>
        ))}
      </div>
    </Collapsible>
  )
}
