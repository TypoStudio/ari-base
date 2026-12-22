// @ari/agent-ui — presentational agent UI on Astryx. Import './agent-ui.css' once, after Astryx's CSS.
export * from './types'
export { AgentUiI18nProvider, useT, useLang, type Lang, type MessageKey, type AgentUiI18nProviderProps } from './i18n/I18n'
export { astryxKoOverrides } from './i18n/astryxKo'
export { AgentMarkdown, AgentLinkPolicyProvider, type AgentLinkPolicy, type AgentMarkdownProps } from './markdown/AgentMarkdown'
export { safeLinkHref, imageDecision, type ImageDecision, type UrlPolicyContext } from './markdown/urlPolicy'
export { StickToBottom } from './follow/stickToBottom'
export { useStickToBottom } from './follow/useStickToBottom'
export { AgentChatWindow, suggestedMode, type AgentChatWindowProps } from './chat/AgentChatWindow'
export { VendorMark, vendorOf, type Vendor } from './chat/vendor'
export { AgentComposer, type AgentComposerProps } from './chat/AgentComposer'
export { ChatTimeline, type ChatTimelineProps } from './chat/ChatTimeline'
export { composerMode, effortLevelsFor, PERMISSION_MODES, HTTP_PERMISSION_MODES, permissionModesFor, buildBlocks, toolsSummary, toolKindOf, type ChatBlock, type AgentPart } from './chat/chatLogic'
export { localDocuments, newestArtifacts, isDocumentPath } from './artifact/localDocuments'
export { PermissionBox, type PermissionBoxProps } from './permission/PermissionBox'
export { DiffView, ChangeView, type DiffViewProps } from './permission/DiffView'
export { parseUnifiedDiff, diffTexts, diffStats, type DiffLine } from './permission/diff'
export { SessionList, type SessionListProps } from './sessions/SessionList'
export { groupSessions, groupOf, GROUP_ORDER } from './sessions/groupSessions'
export { AccountSettings, DetectedRunners, type AccountSettingsProps } from './settings/AccountSettings'
export { TargetStatusChip, isOffline, type TargetStatusChipProps } from './status/TargetStatusChip'
export { Toasts, type ToastsProps } from './status/Toasts'
export { FloatingWindow, useWindowStack, useViewport, type FloatingWindowProps } from './window/FloatingWindow'
export { stackReducer, placeWindows, emptyStack, type StackState, type StackAction, type PlacedWindow } from './window/windowStack'
export * from './window/geometry'
export { AgentLineButton, defaultLineOf, lineText, MAX_QUOTE_CHARS, type AgentLine, type AgentLineButtonProps } from './line/AgentLineButton'
export { AgentMiniChat, quoted, useAgentWorking, type AgentMiniChatProps, type MiniChatTopic } from './mini/AgentMiniChat'
// The id a host makes once for its subject's conversation and keeps with it (MiniChatTopic.id).
export { newConversationId } from '@ari/agent-client'
// The store adapter (P5): hooks over @ari/agent-client's stores, and the view-model mapping behind them.
export { translator, isMessageKey, type Translate } from './i18n/I18n'
export { useStoreSnapshot, useSessions, useRunnerOptions, useConversation, useTarget, useAsk, useToasts } from './adapter/hooks'
export { derive, sessionSummaries, conversationView } from './adapter/derive'
export {
  toTimelineItems,
  toPermissionView,
  findPermission,
  toRunnerOptions,
  toSessionSummaries,
  toChatSessionView,
  toConversationView,
  toTargetView,
  toToastViews,
  toAccountView,
  toRoleDefaults,
  rejectionText,
  type ConversationView,
  type TargetView,
} from './adapter/viewModels'
export * from './agentSide/index'
