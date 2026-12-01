import type { RelayMaskedRunner } from '@ari/agent-client'
import type { Account } from './api'

/** Native account commands return the same masked row as runners.list. No path or secret is copied. */
export function accountView(row: RelayMaskedRunner): Account {
  return {
    id: row.runnerId,
    provider: row.type,
    kind: row.kind,
    label: row.name,
    models: [...row.models],
    hasCredential: row.hasApiKey,
    envCount: row.envCount,
    protocol: row.protocol,
    defaultEffort: row.defaultEffort ?? undefined,
    defaultMode: row.defaultMode ?? undefined,
    defaultModel: row.defaultModel ?? undefined,
    billing: row.billing,
    managed: row.managed,
    // The built-in model's runner: the app keeps it (the localmodel module); the list offers it no edits.
    ...(row.type === 'localmodel' ? { fixed: true } : {}),
    signedIn: row.signedIn,
    limited: row.limited,
    quota: row.quota,
    tools: row.tools,
    oneshot: row.oneshot,
    promptInArgv: row.promptInArgv,
    ask: row.ask,
    // Absent when the app does not send the stored prices: not the same as none, see PricesDialog.
    ...(row.prices ? { prices: structuredClone(row.prices) } : {}),
  }
}
