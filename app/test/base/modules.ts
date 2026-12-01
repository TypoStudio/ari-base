// The optional modules a test runs with. `__MODULES__` is the build's (Vitest defines it on
// globalThis); setup.ts puts it back after every test.
export const BUILT_MODULES = __MODULES__
export function setModules(list: readonly ('servers' | 'standalone' | 'localmodel')[]) {
  ;(globalThis as { __MODULES__?: unknown }).__MODULES__ = list
}
