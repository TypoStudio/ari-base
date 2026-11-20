// Three routes do not need a router library: the path is read with useSyncExternalStore over the
// history API, and every Astryx link goes through RouterLink (installed with LinkProvider), which
// turns a plain click on a local link into navigate().
import { useMemo, useSyncExternalStore, type AnchorHTMLAttributes, type MouseEvent, type Ref } from 'react'

const listeners = new Set<() => void>()

function subscribe(listener: () => void) {
  listeners.add(listener)
  window.addEventListener('popstate', listener)
  return () => {
    listeners.delete(listener)
    window.removeEventListener('popstate', listener)
  }
}

export function navigate(to: string) {
  if (to === location.pathname + location.search) return
  history.pushState(null, '', to)
  for (const l of [...listeners]) l()
}

/** The current path and query. */
export function useLocation(): { pathname: string; query: URLSearchParams } {
  const href = useSyncExternalStore(subscribe, () => location.pathname + location.search)
  return useMemo(() => {
    const url = new URL(href, 'http://local')
    return { pathname: url.pathname, query: url.searchParams }
  }, [href])
}

type RouterLinkProps = AnchorHTMLAttributes<HTMLAnchorElement> & { ref?: Ref<HTMLAnchorElement>; to?: string }

export function RouterLink({ to: _to, onClick, ...props }: RouterLinkProps) {
  const local = (e: MouseEvent<HTMLAnchorElement>) => {
    onClick?.(e)
    const href = props.href
    if (e.defaultPrevented || e.button !== 0 || e.metaKey || e.ctrlKey || e.shiftKey || e.altKey) return
    if (!href?.startsWith('/') || href.startsWith('//') || (props.target && props.target !== '_self')) return
    e.preventDefault()
    navigate(href)
  }
  return <a {...props} onClick={local} />
}
