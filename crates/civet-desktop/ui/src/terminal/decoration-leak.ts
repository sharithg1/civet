// Workaround for an xterm.js 6.1 beta bug that leaves find-bar highlights
// painted after they are disposed (seen as stray amber cells in agent panes).
//
// DecorationService keeps decorations in a SortedList keyed by marker.line and
// in a per-line index (DecorationLineCache) that both renderers paint from
// without checking for disposal. A decoration leaves the line index only if it
// was first found in the SortedList. That lookup fails when a deleted line
// disposed the marker (Marker.dispose sets line = -1 before firing), and the
// -1 entries left in the list then throw off the binary search for live
// neighbours, so later disposals miss the line index too. Programs that redraw
// with insert/delete line (Claude Code, Codex) hit this on every find.
//
// purgeDisposedDecorations drops disposed decorations from both structures.
// It reaches into xterm internals, so every step is guarded and it does
// nothing if they change shape. Remove once xterm removes from the line index
// unconditionally (still present in 6.1.0-beta.340).

import type { Terminal } from '@xterm/xterm'

type Disposable = { readonly isDisposed?: boolean }

type DecorationInternals = {
  _decorations?: {
    values(): IterableIterator<Disposable>
    clear(): void
    insert(value: Disposable): void
  }
  _lineCache?: {
    _decorationsByLine?: Map<number, Disposable[]>
    _decorations?: Set<Disposable>
  }
}

function decorationService(term: Terminal): DecorationInternals | undefined {
  return (term as unknown as { _core?: { _decorationService?: DecorationInternals } })._core
    ?._decorationService
}

/**
 * Drop disposed decorations that xterm failed to unregister. Returns how many
 * painted entries were removed (the caller should repaint if any).
 */
export function purgeDisposedDecorations(term: Terminal): number {
  const service = decorationService(term)
  if (!service) return 0
  let purged = 0
  try {
    const byLine = service._lineCache?._decorationsByLine
    if (byLine instanceof Map) {
      for (const [line, bucket] of byLine) {
        if (!Array.isArray(bucket)) continue
        const live = bucket.filter((d) => !d.isDisposed)
        if (live.length === bucket.length) continue
        purged += bucket.length - live.length
        if (live.length) byLine.set(line, live)
        else byLine.delete(line)
      }
    }
    const set = service._lineCache?._decorations
    if (set instanceof Set) {
      for (const d of set) if (d.isDisposed) set.delete(d)
    }
    // Rebuild the SortedList without disposed entries so its binary search
    // (and so later removals) works again.
    const list = service._decorations
    if (list && typeof list.values === 'function') {
      const all = [...list.values()]
      const live = all.filter((d) => !d.isDisposed)
      if (live.length !== all.length) {
        list.clear()
        for (const d of live) list.insert(d)
      }
    }
  } catch {
    // xterm internals changed: leave them alone.
  }
  return purged
}
