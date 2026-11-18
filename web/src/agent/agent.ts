// The agent-side interface this app's screens talk to. It moved to @ari/agent-ui in P5, because the
// app's own bundled screens use it too; re-exported here so the screens' imports stay as they were.
export type {
  AgentSide,
  ConversationView,
  JsonSchema,
  ReadableStore,
  RunnerStatus,
  SendAttachments,
  StartConversation,
  TargetView,
  ToolDone,
} from '@ari/agent-ui'
