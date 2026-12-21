// Agent settings for this computer, shaped for the account model (design §6.5): accounts (provider ·
// label · billing kind), what each role uses by default, runners found on the computer, session
// defaults, the MCP connection, and the 작업 폴더 list. Presentational: every change is a callback; the
// flows behind them (adding an account, signing a CLI in, picking a folder natively) are step P4.
// Sections and behaviour from LocalAgentSettings.vue; deploy rules, next steps, templates and the
// issue-project mapping are gone (project mappings became work folders).
import { useState, type ReactNode } from 'react'
import { AlertDialog } from '@astryxdesign/core/AlertDialog'
import { Badge } from '@astryxdesign/core/Badge'
import { Button } from '@astryxdesign/core/Button'
import { Card } from '@astryxdesign/core/Card'
import { Dialog, DialogHeader } from '@astryxdesign/core/Dialog'
import { EmptyState } from '@astryxdesign/core/EmptyState'
import { Heading } from '@astryxdesign/core/Heading'
import { HStack } from '@astryxdesign/core/HStack'
import { Icon, type IconType } from '@astryxdesign/core/Icon'
import { IconButton } from '@astryxdesign/core/IconButton'
import { List, ListItem } from '@astryxdesign/core/List'
import { MoreMenu } from '@astryxdesign/core/MoreMenu'
import type { DropdownMenuOption } from '@astryxdesign/core/DropdownMenu'
import { NumberInput } from '@astryxdesign/core/NumberInput'
import { Selector } from '@astryxdesign/core/Selector'
import { Spinner } from '@astryxdesign/core/Spinner'
import { Switch } from '@astryxdesign/core/Switch'
import { Text } from '@astryxdesign/core/Text'
import { TextArea } from '@astryxdesign/core/TextArea'
import { VStack } from '@astryxdesign/core/VStack'
import { useLang, useT, type MessageKey } from '../i18n/I18n'
import { SMALL } from '../buttonStyle'
import {
  AppToolsIcon,
  BotIcon,
  DetectIcon,
  EditIcon,
  EnvIcon,
  FolderIcon,
  FolderOpenIcon,
  FoldersIcon,
  MeteredIcon,
  PlusIcon,
  RefreshIcon,
  SessionIcon,
  SignInIcon,
  TestIcon,
  TrashIcon,
} from '../icons'
import { effortLevelsFor } from '../chat/chatLogic'
import type { AccountView, AgentRole, DetectedRunnerView, RoleDefault, SessionDefaultsView, WorkspaceFolderView } from '../types'

export interface AccountSettingsProps {
  accounts: AccountView[]
  /** Still loading the account list. */
  isLoading?: boolean
  /** A load or probe failure, shown at the top. */
  error?: string | null
  roleDefaults: Partial<Record<AgentRole, RoleDefault>>
  /** Roles this product uses; the screen-generation role is Ari Deck's. */
  roles?: AgentRole[]
  detected?: DetectedRunnerView[]
  probe?: { state: 'idle' | 'probing' | 'done' | 'failed' }
  session?: SessionDefaultsView
  folders?: WorkspaceFolderView[]
  /** What this target lets the page change; unset = everything. */
  can?: { editAccounts?: boolean; probe?: boolean; editSession?: boolean; pickFolder?: boolean; editFolders?: boolean }

  onAddAccount?: () => void
  onTestAccount?: (id: string) => void
  onEditModels?: (id: string) => void
  onEditEnv?: (id: string) => void
  onEditName?: (id: string) => void
  onEditCredential?: (id: string) => void
  onSignIn?: (id: string) => void
  /** Edit the per-model prices cost is worked out from (`AccountView.prices`). Shown only when given. */
  onEditPrices?: (id: string) => void
  onRemoveAccount?: (id: string) => void
  /** The tools switch of an HTTP account whose tools are opt-in (`tools` is `opt-in` when on, `none` when off). */
  onToolsChange?: (id: string, on: boolean) => void
  onRoleDefaultChange?: (role: AgentRole, value: RoleDefault) => void
  defaultAccountId?: string
  onDefaultAccountChange?: (id: string) => void
  onProbe?: () => void
  onAdopt?: (key: string) => void
  onSessionChange?: (patch: Partial<Pick<SessionDefaultsView, 'idleTimeoutMin' | 'connectMcp'>>) => void
  onPickDefaultFolder?: () => void
  onClearDefaultFolder?: () => void
  onAddFolder?: () => void
  onRepickFolder?: (id: string) => void
  /** A field absent from `patch` is left as stored; `''` clears it (`setWorkspaceDefaults`). */
  onFolderChange?: (id: string, patch: Partial<Pick<WorkspaceFolderView, 'defaultAccountId' | 'defaultModel' | 'defaultEffort' | 'extraPrompt'>>) => void
  onRemoveFolder?: (id: string) => void
  /** Drawn right under the account list: another way to add an agent, such as a built-in model. */
  afterAccounts?: ReactNode
}

/** The first few names of a list, and that there are more. */
/** How many of an account's models its row lists by name; the rest are counted. */
const MODELS_SHOWN = 6
const preview = (names: string[], n: number) => names.slice(0, n).join(', ') + (names.length > n ? ' …' : '')



export function AccountSettings(props: AccountSettingsProps) {
  const t = useT()
  const can = { editAccounts: true, probe: true, editSession: true, pickFolder: true, editFolders: true, ...props.can }
  const [removing, setRemoving] = useState<{ kind: 'account' | 'folder'; id: string; name: string } | null>(null)
  const [editingFolder, setEditingFolder] = useState<WorkspaceFolderView | null>(null)

  return (
    <VStack gap={5} data-testid="account-settings">
      {props.error ? (
        <div className="aui-row-error" role="alert">
          <Icon icon="error" size="sm" color="error" />
          <span>{props.error}</span>
        </div>
      ) : null}

      <SettingsSection
        icon={BotIcon}
        title={t('settings.accounts')}
        description={t('settings.accountsHint')}
        action={props.onAddAccount ? <Button label={t('settings.addAccount')} icon={<Icon icon={PlusIcon} />} size="sm" variant="primary" isDisabled={!can.editAccounts} onClick={props.onAddAccount} /> : null}
      >
        {props.isLoading ? (
          <HStack gap={2} vAlign="center">
            <Spinner size="sm" />
            <Text type="supporting">{t('common.loading')}</Text>
          </HStack>
        ) : props.accounts.length ? (
          <ul className="aui-list" style={{ listStyle: 'none', margin: 0, padding: 0 }}>
            {props.accounts.map((a) => (
              <AccountRow key={a.id} a={a} editable={can.editAccounts} {...props} onAskRemove={() => setRemoving({ kind: 'account', id: a.id, name: a.label })} />
            ))}
          </ul>
        ) : (
          <EmptyState icon={<span className="aui-empty-art" data-size="sm" aria-hidden="true"><Icon icon={BotIcon} color="inherit" /></span>} title={t('settings.noAccounts')} description={t('settings.noAccountsHint')} isCompact />
        )}
      </SettingsSection>

      {props.afterAccounts}

      {can.probe && props.detected ? <DetectedRunners {...props} /> : null}

      {props.session ? (
        <SettingsSection icon={SessionIcon} title={t('settings.session')} description={t('settings.sessionHint')}>
          <VStack gap={4}>
            <div className="aui-field-narrow">
              <NumberInput
                label={t('settings.idleTimeout')}
                description={t('settings.idleTimeoutHint')}
                value={props.session.idleTimeoutMin}
                min={0}
                max={1440}
                step={5}
                width="100%"
                isDisabled={!can.editSession}
                onChange={(n) => props.onSessionChange?.({ idleTimeoutMin: Math.floor(n) })}
              />
            </div>
            {props.onPickDefaultFolder ? <VStack gap={1}>
              <Text weight="semibold">{t('settings.defaultFolder')}</Text>
              <Text type="supporting">{t('settings.defaultFolderHint')}</Text>
              <HStack gap={2} vAlign="center" wrap="wrap">
                <span className="aui-folder-chip">
                  <Icon icon={FolderIcon} size="sm" />
                  {props.session.defaultFolderLabel ?? t('settings.defaultFolderNone')}
                </span>
                <Button label={t('settings.choose')} icon={<Icon icon={FolderOpenIcon} />} size="sm" isDisabled={!can.pickFolder || !props.onPickDefaultFolder} onClick={props.onPickDefaultFolder} />
                {props.session.defaultFolderLabel && props.onClearDefaultFolder ? <Button label={t('common.clear')} size="sm" variant="ghost" onClick={props.onClearDefaultFolder} /> : null}
              </HStack>
            </VStack> : null}
          </VStack>
        </SettingsSection>
      ) : null}

      {props.session ? (
        <SettingsSection icon={AppToolsIcon} title={t('settings.mcp')} description={t('settings.mcpHint')}>
          <VStack gap={2}>
            <Switch
              label={t('settings.connectMcp')}
              value={props.session.connectMcp}
              isDisabled={!can.editSession}
              onChange={(v) => props.onSessionChange?.({ connectMcp: v })}
            />
            <HStack gap={2} vAlign="center">
              <Badge
                variant={props.session.mcpConfigured == null ? 'neutral' : props.session.mcpConfigured ? 'success' : 'warning'}
                label={props.session.mcpConfigured == null ? t('settings.mcpChecking') : props.session.mcpConfigured ? t('settings.mcpReady') : t('settings.mcpMissing')}
              />
            </HStack>
          </VStack>
        </SettingsSection>
      ) : null}

      {props.folders ? (
        <SettingsSection
          icon={FoldersIcon}
          title={t('settings.folders')}
          description={t('settings.foldersHint')}
          action={props.onAddFolder ? <Button label={t('settings.addFolder')} icon={<Icon icon={PlusIcon} />} size="sm" isDisabled={!can.pickFolder || !can.editFolders} onClick={props.onAddFolder} /> : null}
        >
          {props.folders.length ? (
            <List hasDividers edge="bleed">
              {props.folders.map((f) => {
                const acc = props.accounts.find((a) => a.id === f.defaultAccountId)
                return (
                  <ListItem
                    key={f.id}
                    label={f.label ?? f.key}
                    startContent={<Icon icon={FolderIcon} />}
                    description={[
                      f.hasRoot ? t('settings.folderOnComputer') : t('settings.folderMissing'),
                      acc ? `${acc.label}${f.defaultModel ? ` · ${f.defaultModel}` : ''}` : t('settings.folderDefaultAccount'),
                      f.extraPrompt ? t('settings.hasInstructions') : null,
                    ]
                      .filter(Boolean)
                      .join(' · ')}
                    endContent={
                      <HStack gap={1}>
                        {props.onFolderChange ? <Button label={t('common.edit')} icon={<Icon icon={EditIcon} />} size="sm" variant="ghost" isDisabled={!can.editFolders} onClick={() => setEditingFolder(f)} /> : null}
                        <MoreMenu
                          size="sm"
                          alignment="end"
                          label={t('common.more')}
                          items={[
                            ...(props.onRepickFolder ? [{ label: t('settings.repickFolder'), icon: FolderOpenIcon, onClick: () => props.onRepickFolder?.(f.id), isDisabled: !can.pickFolder }] : []),
                            ...(props.onRemoveFolder ? [{ label: t('common.remove'), icon: TrashIcon, onClick: () => setRemoving({ kind: 'folder', id: f.id, name: f.label ?? f.key }) }] : []),
                          ]}
                        />
                      </HStack>
                    }
                  />
                )
              })}
            </List>
          ) : (
            <EmptyState icon={<span className="aui-empty-art" data-size="sm" aria-hidden="true"><Icon icon={FoldersIcon} color="inherit" /></span>} title={t('settings.noFolders')} description={t('settings.noFoldersHint')} isCompact />
          )}
        </SettingsSection>
      ) : null}

      <AlertDialog
        isOpen={!!removing}
        onOpenChange={(o) => !o && setRemoving(null)}
        title={t(removing?.kind === 'folder' ? 'settings.removeFolderTitle' : 'settings.removeAccountTitle', { name: removing?.name ?? '' })}
        description={t(removing?.kind === 'folder' ? 'settings.removeFolderHint' : 'settings.removeAccountHint')}
        actionLabel={t('common.remove')}
        cancelLabel={t('common.cancel')}
        onAction={() => {
          if (removing?.kind === 'account') props.onRemoveAccount?.(removing.id)
          if (removing?.kind === 'folder') props.onRemoveFolder?.(removing.id)
          setRemoving(null)
        }}
      />
      {editingFolder ? <FolderDialog folder={editingFolder} accounts={props.accounts} onClose={() => setEditingFolder(null)} onSave={(patch) => props.onFolderChange?.(editingFolder.id, patch)} /> : null}
    </VStack>
  )
}

function SettingsSection({ icon, title, description, action, children }: { icon?: IconType; title: string; description?: string; action?: ReactNode; children: ReactNode }) {
  return (
    <Card>
      <VStack gap={3}>
        <HStack gap={3} vAlign="start" hAlign="between" wrap="wrap">
          <VStack gap={1}>
            <HStack gap={2} vAlign="center">
              {icon ? <Icon icon={icon} color="secondary" /> : null}
              <Heading level={3}>{title}</Heading>
            </HStack>
            {description ? <Text type="supporting">{description}</Text> : null}
          </VStack>
          {action}
        </HStack>
        {children}
      </VStack>
    </Card>
  )
}

function SubscriptionQuota({ quota, lang }: { quota: AccountView['quota']; lang: string }) {
  const t = useT()
  const percent = (n: number | undefined) => typeof n === 'number' && Number.isFinite(n) && n >= 0 ? n : undefined
  const windows = (quota?.windows ?? []).map((window) => {
    const used = percent(window.usedPercent)
    const remaining = percent(window.remainingPercent)
    const date = typeof window.resetsAt === 'number' ? new Date(window.resetsAt) : null
    const reset = date && Number.isFinite(date.getTime()) ? date.toLocaleString(lang, { dateStyle: 'medium', timeStyle: 'short' }) : null
    return { ...window, used, remaining, reset }
  }).filter((window) => window.used !== undefined || window.remaining !== undefined || window.reset !== null)
  const updated = typeof quota?.updatedAt === 'number' ? new Date(quota.updatedAt) : null
  const asOf = updated && Number.isFinite(updated.getTime()) ? updated.toLocaleString(lang, { dateStyle: 'medium', timeStyle: 'short' }) : null
  // No usage-limit data: nothing is drawn, rather than a title over a line saying so.
  if (!windows.length) return null
  return <div className="aui-quota">
    <Text type="supporting">{t('settings.quotaTitle')}{asOf ? ` · ${t('settings.quotaAsOf', { time: asOf })}` : ''}</Text>
    {windows.map((window, i) => {
    const parts = [window.label, window.used !== undefined ? t('settings.quotaUsed', { percent: window.used.toLocaleString(lang) }) : null, window.remaining !== undefined ? t('settings.quotaRemaining', { percent: window.remaining.toLocaleString(lang) }) : null, window.reset ? t('settings.quotaResets', { time: window.reset }) : null].filter(Boolean)
    const used = window.used ?? (window.remaining !== undefined ? 100 - window.remaining : undefined)
    return <div className="aui-quota-window" key={`${window.label}:${i}`}>
      <Text type="supporting">{parts.join(' · ')}</Text>
      {used !== undefined ? <progress max={100} value={Math.max(0, Math.min(100, used))} aria-label={parts.join(' · ')} /> : null}
    </div>
  })}</div>
}

function AccountRow({ a, editable: can, onTestAccount, onEditModels, onEditEnv, onEditName, onEditCredential, onSignIn, onEditPrices, onRemoveAccount, onToolsChange, defaultAccountId, onDefaultAccountChange, roleDefaults, onAskRemove }: AccountSettingsProps & { a: AccountView; editable: boolean; onAskRemove: () => void }) {
  const t = useT()
  const lang = useLang()
  // Every HTTP account but Anthropic's API, Ollama and LM Studio gets tools by this switch alone.
  const switchable = onToolsChange && !a.fixed && a.kind === 'http' && (a.tools === 'opt-in' || a.tools === 'none')
  const priced = a.prices ? Object.keys(a.prices).length : 0
  // What it is, in one quiet line: kind, provider, who pays; the app's own care of it last.
  const kind = [a.kind === 'cli' ? 'CLI' : 'HTTP', a.provider, a.billing ? t(`billing.${a.billing}` as MessageKey) : null, a.managed || a.fixed ? t('settings.managed') : null].filter(Boolean) as string[]
  const meta = [
    a.endpoint,
    a.models.length ? t('settings.modelsCount', { n: a.models.length }) : t('settings.noModels'),
    a.kind === 'cli' && a.envCount ? t('settings.envCount', { n: a.envCount }) : null,
    a.hasCredential ? t('settings.credentialSet') : null,
    a.tools ? t(`settings.tools.${a.tools}` as MessageKey) : null,
    priced ? t('settings.pricesCount', { n: priced }) : null,
  ].filter(Boolean)
  const usage = a.billing !== 'subscription' && a.usage
    ? [
        t('settings.usageTokens', { input: a.usage.inputTokens.toLocaleString(), output: a.usage.outputTokens.toLocaleString() }),
        a.usage.costMicros !== undefined ? t('settings.usageCost', { cost: (a.usage.costMicros / 1_000_000).toFixed(2) }) : null,
        a.usage.range ?? null,
      ].filter(Boolean)
    : []
  // One state badge: a reached limit outranks a missing sign-in, which outranks being signed in.
  const state = a.limited
    ? <Badge variant="red" label={t('settings.limited')} />
    : a.signedIn === undefined
      ? null
      : <Badge variant={a.signedIn ? 'green' : 'orange'} label={t(a.signedIn ? 'settings.signedIn' : 'settings.signedOut')} />
  const modelsLabel = t(a.kind === 'cli' && (a.protocol === 'stream-json' || a.protocol === 'app-server') ? 'settings.modelsAndDefaults' : 'settings.models')
  const items: DropdownMenuOption[] = [
    ...(onDefaultAccountChange && (a.id !== defaultAccountId || Object.keys(roleDefaults).length > 0) ? [{ label: t('settings.makeDefaultAgent'), onClick: () => onDefaultAccountChange(a.id), isDisabled: !can }] : []),
    ...(!a.fixed && onEditName ? [{ label: t('settings.renameAccount'), icon: EditIcon, onClick: () => onEditName(a.id), isDisabled: !can }] : []),
    ...(onEditEnv && a.kind === 'cli' ? [{ label: t('settings.env'), icon: EnvIcon, onClick: () => onEditEnv(a.id), isDisabled: !can }] : []),
    ...(!a.fixed && onEditCredential && a.kind === 'http' ? [{ label: t('settings.editCredential'), onClick: () => onEditCredential(a.id), isDisabled: !can }] : []),
    ...(!a.fixed && onEditPrices && (a.billing === 'metered' || a.billing === 'local') ? [{ label: t('settings.prices'), icon: MeteredIcon, onClick: () => onEditPrices(a.id), isDisabled: !can }] : []),
    ...(onSignIn && a.billing === 'subscription' ? [{ label: t('settings.signIn'), icon: SignInIcon, onClick: () => onSignIn(a.id), isDisabled: !can }] : []),
    ...(!a.fixed && onRemoveAccount ? [{ type: 'divider' as const }, { label: t('common.remove'), icon: TrashIcon, variant: 'destructive' as const, onClick: onAskRemove, isDisabled: !can }] : []),
  ]
  const warnings = [a.oneshot === 'unrestricted' ? t('settings.unrestricted') : null, a.promptInArgv ? t('settings.promptInArgv') : null].filter(Boolean) as string[]
  return (
    <li className="aui-item" role="group" aria-label={a.label}>
      <div className="aui-item-main">
        <div className="aui-item-title">
          <Text weight="semibold">{a.label}</Text>
          {a.id === defaultAccountId ? <Badge variant="blue" label={t('settings.defaultAgent')} /> : null}
        </div>
        <div className="aui-item-meta">
          {kind.map((k, i) => <span key={i}>{k}</span>)}
        </div>
        <Text type="supporting" maxLines={1}>
          {meta.join(' · ')}
        </Text>
        {a.models.length ? (
          <ul className="aui-item-models" aria-label={t('settings.modelsCount', { n: a.models.length })}>
            {a.models.slice(0, MODELS_SHOWN).map((m) => <li key={m}>{a.modelLabels?.[m] ?? m}</li>)}
            {a.models.length > MODELS_SHOWN ? <li>{t('settings.modelsMore', { n: a.models.length - MODELS_SHOWN })}</li> : null}
          </ul>
        ) : null}
        {a.billing === 'subscription' ? <SubscriptionQuota quota={a.quota} lang={lang} /> : null}
        {usage.length ? (
          <Text type="supporting" maxLines={1}>
            {usage.join(' · ')}
          </Text>
        ) : null}
        {switchable ? (
          <>
            <Switch label={t('settings.useAppTools')} value={a.tools === 'opt-in'} isDisabled={!can} onChange={(on) => onToolsChange(a.id, on)} />
            <Text type="supporting">{t('settings.useAppToolsHint')}</Text>
          </>
        ) : null}
        {a.test?.state === 'done' ? (
          <Text type="supporting" maxLines={2}>
            <span className={a.test.ok ? 'aui-text-success' : 'aui-text-error'}>{a.test.detail}</span>
          </Text>
        ) : null}
        {warnings.length ? (
          <div className="aui-item-warn">
            {warnings.map((w) => <Badge key={w} variant="orange" label={w} />)}
          </div>
        ) : null}
      </div>
      <div className="aui-item-side">
        <div className="aui-cell aui-cell-state">{state}</div>
        <div className="aui-cell aui-cell-act">
          {!a.fixed && onEditModels ? <Button label={modelsLabel} size="sm" style={SMALL} variant="secondary" isDisabled={!can} onClick={() => onEditModels(a.id)} /> : null}
        </div>
        {onTestAccount ? <Button label={t('settings.test')} icon={<Icon icon={TestIcon} />} size="sm" style={SMALL} variant="ghost" isLoading={a.test?.state === 'testing'} isDisabled={!can} onClick={() => onTestAccount(a.id)} /> : null}
        {items.length ? <MoreMenu size="sm" alignment="end" label={t('common.more')} items={items} /> : null}
      </div>
    </li>
  )
}

/** The runners found on this computer that are not registered yet, each with its way in. */
export function DetectedRunners({ detected = [], probe, onProbe, onAdopt, can, adoptingKey, plain }: Pick<AccountSettingsProps, 'detected' | 'probe' | 'onProbe' | 'onAdopt' | 'can'> & { adoptingKey?: string | null; plain?: boolean }) {
  const t = useT()
  const fresh = detected.filter((d) => !d.registered || d.kind === 'cli')
  const probing = probe?.state === 'probing'
  const probeButton = onProbe ? <IconButton label={t('settings.probe')} tooltip={t('settings.probe')} icon={<Icon icon={RefreshIcon} />} size="sm" variant="ghost" isLoading={probing} isDisabled={can?.probe === false} onClick={onProbe} /> : null
  const body = probing && !fresh.length ? (
    <HStack gap={2} vAlign="center">
      <Spinner size="sm" />
      <Text type="supporting">{t('settings.probing')}</Text>
    </HStack>
  ) : fresh.length ? (
    <ul className="aui-list" style={{ listStyle: 'none', margin: 0, padding: 0 }}>
      {fresh.map((d) => (
        <li key={d.key} className="aui-item" role="group" aria-label={d.name}>
          <div className="aui-item-main">
            <Text weight="semibold">{d.name}</Text>
            <div className="aui-item-meta">
              {[d.kind === 'cli' ? 'CLI' : 'HTTP', d.provider, d.version].filter(Boolean).map((k) => <span key={k}>{k}</span>)}
            </div>
            <Text type="supporting" maxLines={1}>
              {[d.baseUrl, d.needsKey ? t('settings.needsKey') : d.models?.length ? `${t('settings.modelsCount', { n: d.models.length })} (${preview(d.models, 3)})` : null].filter(Boolean).join(' · ')}
            </Text>
          </div>
          {onAdopt ? (
            <div className="aui-item-side">
              <div className="aui-cell aui-cell-act">
                <Button label={t(d.needsKey ? 'settings.addWithKey' : 'settings.adopt')} icon={<Icon icon={PlusIcon} />} size="sm" style={SMALL} variant="secondary" isLoading={adoptingKey === d.key} isDisabled={can?.editAccounts === false} onClick={() => onAdopt(d.key)} />
              </div>
            </div>
          ) : null}
        </li>
      ))}
    </ul>
  ) : probe?.state === 'failed' ? null : detected.length ? (
    <Text type="supporting">{t('settings.allRegistered')}</Text>
  ) : (
    <Text type="supporting">{t('settings.noneDetected')}</Text>
  )
  // Inside the add dialog the found runners are the dialog's own list, not a card within it.
  if (plain)
    return (
      <VStack gap={2}>
        <HStack gap={2} vAlign="center" hAlign="between">
          <Text type="supporting">{t('settings.detectedHint')}</Text>
          {probeButton}
        </HStack>
        {body}
      </VStack>
    )
  return (
    <SettingsSection icon={DetectIcon} title={t('settings.detected')} description={t('settings.detectedHint')} action={probeButton}>
      {body}
    </SettingsSection>
  )
}

function FolderDialog({ folder, accounts, onClose, onSave }: { folder: WorkspaceFolderView; accounts: AccountView[]; onClose: () => void; onSave: (patch: Partial<WorkspaceFolderView>) => void }) {
  const t = useT()
  const [accountId, setAccountId] = useState(folder.defaultAccountId ?? '')
  const [model, setModel] = useState(folder.defaultModel ?? '')
  const [effort, setEffort] = useState(folder.defaultEffort ?? '')
  const [prompt, setPrompt] = useState(folder.extraPrompt ?? '')
  const account = accounts.find((a) => a.id === accountId)
  const efforts = effortLevelsFor(account?.protocol)
  return (
    <Dialog isOpen onOpenChange={(o) => !o && onClose()} width={520} aria-label={folder.label ?? folder.key}>
      <DialogHeader title={folder.label ?? folder.key} subtitle={t('settings.folderEditHint')} onOpenChange={(o) => !o && onClose()} />
      <VStack gap={4}>
        <Selector
          label={t('settings.folderAccount')}
          value={accountId}
          options={[{ value: '', label: t('settings.folderDefaultAccount') }, ...accounts.map((a) => ({ value: a.id, label: a.label }))]}
          onChange={(v) => {
            setAccountId(v)
            setModel('')
            setEffort('')
          }}
          width="100%"
        />
        <Selector
          label={t('settings.model')}
          value={model}
          options={[{ value: '', label: t('chat.modelDefault') }, ...(account?.models ?? []).map((m) => ({ value: m, label: m }))]}
          onChange={setModel}
          isDisabled={!account}
          width="100%"
        />
        {efforts.length ? (
          <Selector
            label={t('chat.effort')}
            value={effort}
            options={[{ value: '', label: t('chat.effortDefault') }, ...efforts.map((e) => ({ value: e, label: t(`effort.${e}` as MessageKey) }))]}
            onChange={setEffort}
            width="100%"
          />
        ) : null}
        <TextArea label={t('settings.instructions')} description={t('settings.instructionsHint')} value={prompt} onChange={setPrompt} rows={4} width="100%" />
        <HStack gap={2} hAlign="end">
          <Button
            label={t('common.save')}
            variant="primary"
            onClick={() => {
              // '' clears a stored value and an absent field keeps it (`setWorkspaceDefaults`). The
              // instructions are sent only when edited: a host that cannot read them shows the box
              // empty, and an untouched empty box must not wipe what it never showed.
              const edited = prompt.trim() !== (folder.extraPrompt ?? '').trim()
              onSave({ defaultAccountId: accountId, defaultModel: model, defaultEffort: effort, ...(edited ? { extraPrompt: prompt.trim() } : {}) })
              onClose()
            }}
          />
          <Button label={t('common.cancel')} variant="secondary" onClick={onClose} />
        </HStack>
      </VStack>
    </Dialog>
  )
}
