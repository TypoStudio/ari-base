// STUB — the real agent side, to be written over @ari/agent-client's stores (design §6.1) once they
// exist: sessionStore → sessions / conversation, targetStore → inApp and the connection, askStore →
// askJson, runners.probe → runners, the tool rows of the event stream → onToolDone.
//
// Until then it only knows where it runs. In an ordinary browser that is all the page needs (it shows
// "open this in the app"); in an app window the lists stay empty and every action fails with
// `agent_not_connected`.
import { appInvoke } from '../shell'
import type { AgentSide, ReadableStore } from './agent'

const fixed = <T>(value: T): ReadableStore<T> => ({ subscribe: () => () => {}, getSnapshot: () => value })
const notYet = () => Promise.reject(new Error('agent_not_connected'))
const noConversation = fixed(null)

export function createAppAgent(): AgentSide {
  return {
    inApp: appInvoke() !== null,
    sessions: fixed([]),
    conversation: () => noConversation,
    runners: fixed([]),
    start: notYet,
    send: notYet,
    interrupt: notYet,
    end: notYet,
    respond: notYet,
    probeRunners: () => Promise.resolve(),
    askJson: notYet,
    onToolDone: () => () => {},
    // The app has no command for a server page to open its settings window yet (CONNECTED_SERVER).
    openSettings: notYet,
  }
}
