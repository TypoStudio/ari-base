// Types for modules.mjs, for the TypeScript that imports it (app/vite.config.ts).
export type Module = 'servers' | 'standalone' | 'localmodel'
export const MODULES: Record<Module, Module[]>
export const BASE_PAGES: string[]
export const MODULE_PAGES: Record<Module, string[]>
export function normalize(list: string[], from: string): Module[]
export function fromEnv(value: string | undefined): Module[] | null
export function resolve(env?: Record<string, string | undefined>, brandPath?: string): Module[]
export function featureProblem(name: unknown): string | null
export function appFeature(brandPath?: string): string
export function pages(modules: readonly Module[], feature?: string): string[]
export function serverChoices(modules: readonly Module[], brandPath?: string): { launch: 'feature' | 'servers'; pickerAgent: boolean }
