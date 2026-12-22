# @ari/agent-ui

The base's agent conversation UI: React 19 components on Astryx, driven by props and callbacks,
and the one interface (`AgentSide`) a screen talks to the agent through. Part of the core a fork
takes from upstream; not published on its own.

```ts
import { AgentChatWindow, SessionList } from '@ari/agent-ui'
import '@ari/agent-ui/agent-ui.css' // once, after Astryx's CSS
```

`AgentUiI18nProvider` sets the language (ko · en) and the Astryx wording that goes with it.

## The pieces

| Export | What it is |
|---|---|
| `AgentChatWindow` | One conversation, laid out as Astryx's AI chat template: header bar, transcript (the person's bubbles on the right; each turn of the agent under one avatar — text, tool-call lists, how long it worked), permission box, composer, and a panel at its side for what the conversation made ("What the conversation made", below). `aboveComposer` puts something right above the message box; `folderLabel` shows a work folder in the bar without letting it be changed (`onPickFolder` and `onChooseFolder` make it a picker); the bar's pickers are always icons alone, the value in each one's tooltip and accessible name (`iconPickers` is deprecated and changes nothing); `onComposerGrow(extra)` says how many CSS px taller than at rest the message box is. |
| `localDocuments(items)`, `isDocumentPath`, `newestArtifacts` | The default artifact finder — the Markdown and text files the agent wrote with a file tool — and its parts, for a host that adds its own. |
| `SessionList` | The list of conversations, grouped by state (needs an answer · running · idle · ended). |
| `PermissionBox`, `AccountSettings`, `TargetStatusChip`, `Toasts` | The approval box, the account and runner settings, the connection chip, notices. |
| `AgentLineButton` | The way into the agent from a text: hovering a line tints it and shows a button in the text's left gutter, level with the line; selecting text shows the same button level with the selection's first row. `onAsk(line)` says what was pointed at (`AgentLine = { text, element, selected }`, `text` at most `MAX_QUOTE_CHARS`). Nothing is put into the text's DOM. The gutter is the host's — see below. |
| `AgentMiniChat` | The small chat: the conversation about one thing of the host's, as the content of a window. `topic = { id, title, context?, instructions?, workspaceId?, quote?, keepQuote? }` (`MiniChatTopic`). The conversation starts with the first message; one the store marks `lost` (removed in the conversation window) shows as not started, and the next message starts it again under the same id. Its bar has files, runner, model, work folder, thinking effort and permission mode as icons. `onGrow(extra)` asks the host's window to grow with the message box, up to 44 px (two lines). `onChangeFolder(choice: 'choose' \| 'default')` makes the work folder a picker — the host changes the folder and hands in a new `topic`; `folderChanging` holds sending while it does. |
| `useAgentWorking(agent, id)` | Whether the agent is at work in that conversation (a turn running or starting, or an approval waiting) — for a host that holds still what the agent is about to rewrite. |
| `newConversationId()` | A conversation id (`conv_` + 22 base64url characters), re-exported from `@ari/agent-client`. A host makes one once for its subject, keeps it with the subject, and names it at every call: one subject, one conversation. |
| `AgentSide` | What a screen needs of the agent: stores to read (`sessions`, `runners`, `target`, `conversation(id)`) and actions (`start`, `send`, `respond`, `ask`, `askJson`, `transcript`, `onToolDone`, …). |
| `createStoreAgent(deps)` | `AgentSide` over `@ari/agent-client`'s stores — the real one. |
| `createFakeAgent(opts)` from `@ari/agent-ui/fake` | `AgentSide` in memory, for tests and the gallery. Kept out of the main entry. It knows no host: the host hands in its part — `tools` (its functions the pretend agent may call, each behind a permission prompt), `reply` (its script for a turn: a `FakeTurn` with the user's `text` and `context`, `say(text)` to stream, `call(name, args)` to call a tool, `stopped()`) and `seed` (conversations to start with). Without `reply` it answers in words only. |

Hooks over the stores (`useSessions`, `useConversation`, `useTarget`, `useAsk`, `useToasts`) and
the view-model functions behind them are exported too; `src/index.ts` is the whole list. Those
hooks take `@ari/agent-client` stores (`SessionStore`, `TargetStore`, …), not `AgentSide`. A screen
that holds an `AgentSide` reads its stores with `useStoreSnapshot`:

```tsx
const id = await agent.start({ conversationId, context, instructions }) // → the conversation's id
await agent.send(id, text)
const view = useStoreSnapshot(useMemo(() => agent.conversation(id), [agent, id])) // { session, items, permissions } | null
```

## What the conversation made

Under the tool call that made something, the transcript draws a card; the card opens the thing in a
panel beside the conversation (a drag handle between them), or over the whole window when the
window has one column (under 768 px). A thing made while a turn runs opens by itself, beside the
conversation only. `AgentMiniChat` takes the same two props.

```tsx
<AgentChatWindow
  …
  // Which rows made what. Default: localDocuments. `false`: no cards, no panel.
  artifacts={findArtifacts}
  // A local file (`artifact.path`) as it is now. Without it the panel shows what the tool call
  // carried, and the app cuts a long argument, so a long document shows only its start.
  onReadArtifact={(artifact) => readMyFile(artifact.path!)} // → { text, partial? }
/>

// A stable function (module scope or useCallback), from the rows to `ChatArtifact`s:
const findArtifacts = (items: readonly TimelineItem[]): ChatArtifact[] => [
  ...localDocuments(items), // .md, .markdown, .mdx, .txt written by a file tool
  ...items.flatMap((it) =>
    it.kind === 'tool' && it.name === 'make_report' && it.resultOk !== false && it.result !== undefined
      ? [{ id: 'report', callKey: it.key, title: 'Report', label: 'Report', text: it.result }]
      : [],
  ),
]
```

| `ChatArtifact` field | |
|---|---|
| `id` | The same id is the same thing; the panel shows the newest entry of the one that is open. |
| `callKey` | The `key` of the tool row it came from: where its card goes. |
| `title`, `label` | The name, and the kind ("Document" by default). |
| `text`, `format`, `partial` | What to draw — Markdown (default) or plain `text` — and whether it is only the start. Markdown goes through `AgentMarkdown`: no raw HTML, links and images by the page's policy. |
| `path` | A local file as the tool call named it; with `onReadArtifact` the panel reads it, again for each newer entry. A failed read says so and falls back to `text`. |
| `render` | Draw the panel's body yourself. |

## Ask the agent from a line

Two windows take part. The screen with the text offers the button and says what the conversation
is about; the chat window holds the conversation.

```tsx
// The screen: `record` is what the text belongs to, `root` the element whose children are its blocks.
import { AgentLineButton, newConversationId, useAgentWorking, type AgentLine } from '@ari/agent-ui'

const ask = async (line: AgentLine) => {
  await save() // the agent reads the record from the store, not from the screen
  const chatId = record.chatId ?? (await keepChatId(record.id, newConversationId()))
  await openChat({
    id: chatId,
    title: record.title,
    context: { kind: 'record', id: record.id, title: record.title },
    instructions: instructionsFor(record.id), // the id and the tools to use — never the record's text
    ...(folder ? { workspaceId: folder.id } : {}), // the record's work folder, if it has one
    ...(line.text ? { quote: line.text } : {}),
  })
}
const held = useAgentWorking(agent, record.chatId) // read-only while the agent rewrites the record

<AgentLineButton container={root} onAsk={ask} />
```

```tsx
// The chat window: `topic` is what the screen handed over (a new object at each call).
import { AgentMiniChat } from '@ari/agent-ui'

<AgentMiniChat agent={agent} topic={topic} onGrow={(extra) => void growWindow(extra)} />
```

`save`, `keepChatId`, `openChat` and `growWindow` are the host's. In the app they are the memo
screen's `draft.save`, `notes.setNoteChat` and `api.openChat` (the command `open_chat_window`, which
checks the request in Rust and hands it to the chat window's page), and the chat page's
`api.growChatWindow` (the command `chat_window_grow`); `app/src/notes/Notes.tsx` and
`app/src/base/screens/Chat.tsx` are the working example.

The quote leads the user's next message as a Markdown quote (`quoted()`), shows above the message
box until then (up to three lines; the tooltip has all of it), and can be dropped. `context`,
`instructions` and `workspaceId` go once, with `conversation.start`, at the first message.

A conversation works in the folder it started in. So a folder change gives the subject a new
conversation id and a new workspace key together; the earlier conversation stays in the
conversation window's list, and the folder registered under the earlier key stays registered.
The app does this in one place for every window, `changeSubjectFolder`
(`app/src/base/platform/subjectFolder.ts`), which keeps the id and key with the subject through the
feature's `subject_chat` handler. The host then tells an open chat window with
`openChat(topic, true)` — a *retarget*: nothing is opened or brought forward, and the window takes
the call only while it shows the same subject (`context.kind` and `id`), keeping the quote it shows
(the page sets `keepQuote`). A retarget that reaches a chat window whose page has not loaded yet
is held (the last one) and handed over when it has. A CLI runner works in that folder with its own
file tools; an HTTP runner gets the app's tools plus the base's six folder tools there (list,
search and read; edits, writes and commands asked every time). Keying a folder to a
subject is the feature's own rule: the app does not check workspace keys per window. The page
neither chooses nor sends a path; the answers it gets carry the root, which the view model trims
to its last name.

### The gutter, and what picks a line

The button stands in a gutter the host gives the text: the start padding of `container`
(`padding-inline-start`), at least the button's 24 px — 40 px gives it air. Every button stands in
that one column, centred in it, whatever the line's own indent. Put the room in the container's own
padding, not around it: the pointer is followed over the container, so the gutter (and any end
padding) must be part of it. A text with no gutter has its button just outside its left edge. The
app's notes give the editor's root a start padding of `var(--note-gutter)`, 40 px
(`app/src/notes/notes.css`).

The line is picked by the pointer's height alone, across the container's whole width — in the
gutter, in a list's indent, past the end of a short line. So the pointer keeps its line on the way
to the button. `lineOf` decides what a line is for the innermost element at that height (default:
its list item or table row, else its block of the container), and it counts only if its own rows
span that height (a list item holding a list: the rows above that list). So there is no line in a
gap between list items, nested or not, nor for an item that holds only a nested list. When the text
scrolls under a still pointer, the line is picked again at the remembered height. A long quote is
cut at `MAX_QUOTE_CHARS` code points.

### The small chat's bar

`AgentMiniChat` draws `AgentChatWindow`, whose pickers are icons alone: files, runner, model, work
folder, thinking effort and permission mode, each with a tooltip and accessible name that say what
it is and what is chosen.
Before the first message the choices are kept per conversation id and go into `agent.start`
(runner, model, permission mode; a chosen effort is set with `setEffort` right after the start).
Once the conversation exists, a pick calls `setModel`, `setEffort` or `setMode`. Files are held
until the message is sent and uploaded then (`stageFile`), each once even if the send is retried.
A first message whose effort or files fail says so in the small chat (the effort: the message goes
anyway; a file: the text stays in the box), and a send that fails puts its text back in that
conversation's box. A conversation found gone while sending (`isConversationGone` from
`@ari/agent-client`: `scope`, `no_conversation` or a 404) is started again under its id and the
message sent.
The work folder is the host's choice (`topic.workspaceId`): its name comes from the started
conversation, or from `listWorkspaces()` before that; "default work folder" when the topic names
none. It is only shown unless the host passes `onChangeFolder`; then it is a picker, and a pick
calls `onChangeFolder('choose')` (a folder to be chosen) or `onChangeFolder('default')` (back to
the default folder).

### Growing with the message box

`onGrow(extra)` is told how many CSS px taller than at rest the message box is (0 to 44, two lines
of 22 px), only when that changes. A host whose window can grow by it keeps the transcript's
height. The app's chat window passes it to `chat_window_grow`, which grows the `chat` window by the
difference from what it added before, never past the screen's bottom edge nor below the window's
minimum height. Underneath it is `AgentChatWindow`'s `onComposerGrow`, which `AgentComposer`'s
`onInputGrow` measures with a `ResizeObserver`.

## The full flow

`docs/public/dev-guide-ari-base.md` §6.2, "Calling the agent from a screen": who does what from the button
to the approved write, the three ways context reaches the agent, the conversation id a subject
keeps and when to replace it, giving a subject a work folder (and which runners can read it), what
a new feature window needs on the Rust side, the API tables, and the known limits. §6.3 there,
"A conversation in your own screen": holding a conversation in a page of your own.
