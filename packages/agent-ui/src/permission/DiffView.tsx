// A change drawn as numbered diff lines: old number | new number | sign | text.
// Plain text, no syntax highlighting (the Vue DiffLines used highlight.js; Astryx's CodeBlock does
// not number lines from hunk headers, which is the point here). Colours come from the theme's
// syntax-added / syntax-removed tokens.
import { useMemo, type ReactNode } from 'react'
import type { PermissionChange } from '../types'
import { diffTexts, parseUnifiedDiff, type DiffLine } from './diff'

export interface DiffViewProps {
  lines: readonly DiffLine[]
  path?: string
  /** Shown when there are no lines (binary or mode-only change). */
  empty?: ReactNode
  /** CSS max-height of the scrolling box: a number of pixels, or any CSS length. */
  maxHeight?: number | string
}

export function DiffView({ lines, path, empty = null, maxHeight = 320 }: DiffViewProps) {
  if (!lines.length) return <>{empty}</>
  return (
    <div className="aui-diff" style={{ maxHeight }} data-testid="diff-view">
      {path ? <div className="aui-diff-path">{path}</div> : null}
      <table className="aui-diff-table">
        <tbody>
          {lines.map((l, i) => (
            <tr key={i} className={`aui-diff-${l.kind}`}>
              {l.kind === 'hunk' || l.kind === 'meta' ? (
                <td colSpan={4} className="aui-diff-hunk-text">
                  {l.text}
                </td>
              ) : (
                <>
                  <td className="aui-diff-no">{l.oldNo ?? ''}</td>
                  <td className="aui-diff-no">{l.newNo ?? ''}</td>
                  <td className="aui-diff-sign">{l.kind === 'add' ? '+' : l.kind === 'del' ? '−' : ''}</td>
                  <td className="aui-diff-code">{l.text}</td>
                </>
              )}
            </tr>
          ))}
        </tbody>
      </table>
    </div>
  )
}

export function linesOfChange(change: PermissionChange): DiffLine[] {
  return change.kind === 'unified' ? parseUnifiedDiff(change.diff) : diffTexts(change.oldText ?? '', change.newText ?? '')
}

export function ChangeView({ change, empty, maxHeight }: { change: PermissionChange; empty?: ReactNode; maxHeight?: number | string }) {
  const lines = useMemo(() => linesOfChange(change), [change])
  return <DiffView lines={lines} path={change.path} empty={empty} maxHeight={maxHeight} />
}
