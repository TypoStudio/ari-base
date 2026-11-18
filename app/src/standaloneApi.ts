// The 단독버전 page's side of the IPC (IST-86-5). One wrapper per command the page is granted
// (`command_names::STANDALONE_PAGE`), held equal to that list by a test.

import { invoke } from '@tauri-apps/api/core'

export type StandaloneStatus =
  | { state: 'stopped' }
  /** `stage` is the server's latest step. Absent until the first, and always with package 0.1.0. */
  | { state: 'starting'; stage?: string }
  | { state: 'running'; origin: string; version: string }
  | { state: 'stopping' }
  | { state: 'failed'; code: string; message: string }
  | { state: 'crashed'; message: string }

export interface StandaloneProgress {
  phase: 'downloading' | 'verifying' | 'unpacking'
  done: number
  total: number
}

export interface StandaloneView {
  installed: boolean
  version: string | null
  status: StandaloneStatus
  /** The install in flight, if any. It answers once finished; this is what the bar reads. */
  installing: boolean
  progress: StandaloneProgress | null
  packageDir: string
  dataDir: string
  dataExists: boolean
  /** A first run has finished on the data folder. Until then the section asks for the account. */
  bootstrapped: boolean
  /** A debug build: a local package file may be installed. A release build has no such path. */
  localInstall: boolean
  /** What the release location last said. */
  release: StandaloneRelease
  /** The Microsoft runtime install in flight, if any. */
  runtimeInstall: StandaloneRuntimeProgress | null
  /** Why the Microsoft runtime is still in the way. Stays until an outcome replaces it. */
  runtimeProblem: StandaloneRuntimeProblem | null
  /** This computer's database needs that runtime, so the page carries its notice. */
  microsoftRuntime: boolean
  /** A deletion is under way. Held by the app, so it is true on a page opened again during one. */
  deleting: boolean
  /** Why the last install or deletion failed, until the next one. */
  lastFailure: StandaloneRuntimeProblem | null
}

export interface StandaloneRuntimeProgress {
  phase: 'checking' | 'downloading' | 'verifying' | 'installing'
  done: number
  total: number
}

export interface StandaloneRuntimeProblem {
  code: string
  detail: string
}

export interface StandaloneNote {
  version: string
  ko: string
  en: string
}

export interface StandaloneRelease {
  state: 'notChecked' | 'latest' | 'update' | 'available' | 'noRelease' | 'unknown'
  latestVersion: string | null
  /** The archive's size in bytes. */
  downloadSize: number | null
  /** False when this app cannot run the published package. */
  compatible: boolean
  /** Newest first: what changed since the installed version, or the latest version's entry. */
  notes: StandaloneNote[]
}

/** What the first start creates. Email is optional; the server has a local placeholder. */
export interface StandaloneFirstRun {
  name: string
  orgName: string
  email: string | null
}

export const standaloneStatus = (): Promise<StandaloneView> => invoke('standalone_status')

/** Installs from a local package file; its manifest is the same name with `.json` beside it. */
export const standaloneInstall = (archivePath: string): Promise<StandaloneView> =>
  invoke('standalone_install', { archivePath, manifestPath: null })

/** Gets the newest published package: a first install, or an update that keeps the data folder. */
export const standaloneInstallLatest = (): Promise<StandaloneView> => invoke('standalone_install_latest')

/** Asks the release what is newest. At most hourly unless `force`; a failure is just `unknown`. */
export const standaloneCheckUpdate = (force: boolean): Promise<StandaloneView> =>
  invoke('standalone_check_update', { force })

/** 내 컴퓨터 열기: connects this window to the running server; from settings, a server window. */
export const standaloneOpenServer = (): Promise<void> => invoke('standalone_open_server')

/** Shows the data folder in Finder or Explorer. */
export const standaloneRevealData = (): Promise<void> => invoke('standalone_reveal_data')

export const standaloneCancelInstall = (): Promise<void> => invoke('standalone_cancel_install')

/** 다시 확인: whether the Microsoft runtime is what is missing. Always false outside Windows. */
export const standaloneCheckRuntime = (): Promise<boolean> => invoke('standalone_check_runtime')

/** The retry: asks the package, and if it is still missing fetches Microsoft's installer again. */
export const standaloneInstallRuntime = (): Promise<StandaloneView> => invoke('standalone_install_runtime')

/** Opens one of two fixed Microsoft pages in the browser. */
export const standaloneOpenRuntimeLink = (link: 'license' | 'download'): Promise<void> =>
  invoke('standalone_open_runtime_link', { link })

/** 초기화: the data folder and everything that pointed at it. The package stays. */
export const standaloneDeleteData = (): Promise<StandaloneView> => invoke('standalone_delete_data')

/** The server program. The data stays and comes back with the next install. */
export const standaloneDeletePackage = (): Promise<StandaloneView> => invoke('standalone_delete_package')

export const standaloneStart = (firstRun: StandaloneFirstRun | null): Promise<StandaloneView> =>
  invoke('standalone_start', { firstRun })

export const standaloneStop = (): Promise<StandaloneView> => invoke('standalone_stop')
