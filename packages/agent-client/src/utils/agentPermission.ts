// What a permission request is actually asking to do.
//
// Shared by the two places a request can appear — the live session dialog and the quick-chat
// palette. The palette used to print only `toolCall.title` ("Bash", "mysql_query"), which is the
// name of the thing rather than the thing: nobody can approve a command they cannot see.

import type { PermissionRequest } from '@/stores/agentSessionStore'

/**
 * The prompt can only be answered at the computer that raised it (RLY-4-7).
 *
 * Design §8's last line: "대상 컴퓨터의 네이티브 확인이 필요한 동작은 원격 승인으로 우회하지 않는다."
 * The app decides which prompts those are and says so with `native` on `permission.requested`; this
 * is only the reader. Nothing here guesses from the tool name — "which tools are dangerous" is a
 * different question from "which decisions cannot be delegated", and a guess would either hide
 * buttons that work or draw one that is guaranteed to be refused.
 *
 * The button being absent is *not* what enforces it — the app refuses such an answer with
 * `native_confirm_required` whichever transport it arrives on. This is what stops the user pressing
 * a button whose only possible outcome is a refusal.
 */
export function isNativeOnly(req: PermissionRequest): boolean {
  return req.params?.native === true
}

/**
 * The prompt's expiry has already passed (RLY-4-7).
 *
 * Relay latency makes this ordinary rather than exotic: a `permission.requested` that crossed a
 * server can be handed to the screen after `expiresAtMs`, and answering it earns
 * `permission_expired`. A prompt with no expiry — the desktop shell's, which has none — is never
 * expired, because "unknown" must not be drawn as "over".
 */
export function isExpired(req: PermissionRequest, now: number = Date.now()): boolean {
  const expiresAtMs = req.params?.expiresAtMs
  return typeof expiresAtMs === 'number' && expiresAtMs > 0 && expiresAtMs <= now
}

export function askDiff(req: PermissionRequest): string {
  const blocks = req.params?.toolCall?.content || []
  for (const b of blocks) {
    if (b?.type !== 'diff') continue
    const oldText = typeof b.oldText === 'string' ? b.oldText : ''
    const newText = typeof b.newText === 'string' ? b.newText : ''
    const path = typeof b.path === 'string' ? b.path : ''
    const body = [
      ...oldText.split('\n').filter((l) => l).map((l) => `- ${l}`),
      ...newText.split('\n').filter((l) => l).map((l) => `+ ${l}`),
    ].join('\n')
    return path ? `${path}\n${body}` : body
  }
  return ''
}

/**
 * The arguments the agent wants to run with.
 *
 * Without these the box says only `mysql_query` — which is not enough to answer with. The
 * decision is about *what* runs, so the payload is the part that has to be on screen: a query,
 * a shell command, a path.
 *
 * The one string that carries the substance is hoisted out first. JSON-escaping a multi-line SQL
 * statement turns the thing being judged into one unreadable line.
 */
const ASK_SUBJECT_KEYS = ['command', 'query', 'sql', 'script', 'file_path', 'path', 'pattern', 'url', 'prompt']

export function askInput(req: PermissionRequest): string {
  const input = req.params?.input
  // ACP states the call in content blocks instead of handing over the raw arguments. Same
  // question for the reader, so it gets the same box.
  if (!input || typeof input !== 'object') return askContentText(req)
  const o = input as Record<string, unknown>
  const parts: string[] = []
  let subject = ''
  for (const key of ASK_SUBJECT_KEYS) {
    const v = o[key]
    if (typeof v === 'string' && v.trim()) {
      subject = v
      break
    }
  }
  if (subject) parts.push(subject)
  // Everything else, so nothing is hidden — an argument left out of the box is one the user
  // approved without seeing.
  const rest = Object.fromEntries(
    Object.entries(o).filter(([, v]) => v !== subject),
  )
  if (Object.keys(rest).length) {
    try {
      parts.push(JSON.stringify(rest, null, 2))
    } catch {
      /* circular or otherwise unprintable — the subject above is still shown */
    }
  }
  const text = parts.join('\n\n')
  return text.length > 4000 ? `${text.slice(0, 4000)}…` : text
}

/** Text the agent supplied about the call, plus the paths it named. */
export function askContentText(req: PermissionRequest): string {
  const parts: string[] = []
  for (const b of req.params?.toolCall?.content || []) {
    const block = b as Record<string, any>
    const text =
      typeof block?.content?.text === 'string' ? block.content.text
      : typeof block?.text === 'string' ? block.text
      : ''
    if (text.trim()) parts.push(text)
  }
  const paths = (req.params?.toolCall?.locations || [])
    .map((l) => l?.path)
    .filter((p): p is string => !!p)
  if (paths.length) parts.push(paths.join('\n'))
  const out = parts.join('\n\n')
  return out.length > 4000 ? `${out.slice(0, 4000)}…` : out
}

