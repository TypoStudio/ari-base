// The one shape every store in this package has (design §6.1): `subscribe` and `getSnapshot`, read
// with React's `useSyncExternalStore`, Vue's `shallowRef` + `subscribe`, or by hand.
//
// A snapshot is replaced, never mutated, so "did anything change" is `===`. Both members are bound
// arrow properties: React calls them unbound.

export interface ReadableStore<T> {
  subscribe(onChange: () => void): () => void
  getSnapshot(): T
}

export class Store<T extends object> implements ReadableStore<T> {
  private readonly listeners = new Set<() => void>()

  constructor(private state: T) {}

  readonly subscribe = (onChange: () => void): (() => void) => {
    this.listeners.add(onChange)
    return () => void this.listeners.delete(onChange)
  }

  readonly getSnapshot = (): T => this.state

  /** Replaces the snapshot with `patch` applied, and tells every listener once. */
  protected set(patch: Partial<T>): void {
    this.state = { ...this.state, ...patch }
    for (const listener of [...this.listeners]) listener()
  }
}

/** A copy of `map` with `key` set to `value`, or removed when `value` is undefined. The same map when nothing is removed. */
export function withEntry<K, V>(map: ReadonlyMap<K, V>, key: K, value: V | undefined): ReadonlyMap<K, V> {
  // Removing what is not there changes nothing, and must not look like a change to a reader.
  if (value === undefined && !map.has(key)) return map
  const next = new Map(map)
  if (value === undefined) next.delete(key)
  else next.set(key, value)
  return next
}

/** A copy of `set` with `key` in it or out of it. The same object when nothing changes. */
export function withMember<K>(set: ReadonlySet<K>, key: K, on: boolean): ReadonlySet<K> {
  if (set.has(key) === on) return set
  const next = new Set(set)
  if (on) next.add(key)
  else next.delete(key)
  return next
}
