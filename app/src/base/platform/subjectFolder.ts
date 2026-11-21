import { newConversationId } from '@ari/agent-ui'
import type { ConversationContext } from '@ari/agent-ui'
import type { AppApi } from './api'

/** Give a subject a fresh workspace, so an older conversation keeps its original folder. */
export async function changeSubjectFolder(
  api: AppApi,
  subject: ConversationContext,
  currentId: string | undefined,
  choice: 'choose' | 'default',
  stillCurrent: () => boolean,
) {
  const subjectRef = { kind: subject.kind, id: subject.id }
  const current = await api.subjectChat(subjectRef)
  if ((current.chatId ?? undefined) !== currentId || !stillCurrent()) throw new Error('subject_chat_changed')
  // A session can start in another window while the picker is open. Always allocate a new id.
  const id = newConversationId()
  const base = current.workspaceKey.replace(/\/conv_[^/]+$/, '')
  const workspaceKey = `${base}/${newConversationId()}`
  let workspace: Awaited<ReturnType<AppApi['registerFolder']>> = null
  if (choice === 'choose') {
    try {
      workspace = await api.registerFolder(workspaceKey)
    } catch (e) {
      if ((e as { rejectionCode?: unknown } | null)?.rejectionCode !== 'native_confirm_required' && !String(e).includes('native_confirm_required')) throw e
    }
    if (!workspace) {
      const empty = (await api.agent.listWorkspaces().catch(() => [])).find((f) => f.key === workspaceKey && !f.hasRoot)
      if (empty) await api.removeFolder(empty.id).catch(() => {})
      return null
    }
  }
  if (!stillCurrent()) {
    if (workspace) await api.removeFolder(workspace.id).catch(() => {})
    return null
  }
  try {
    const changed = await api.subjectChat(subjectRef, { expectedChatId: currentId, chatId: id, workspaceKey })
    return { id, subject: { ...subject, title: changed.title }, title: changed.title, instructions: changed.instructions, workspaceId: workspace?.id }
  } catch (e) {
    if (workspace) await api.removeFolder(workspace.id).catch(() => {})
    throw e
  }
}
