import { describe, expect, it } from 'vitest'
import { Terminal } from '@xterm/xterm'
import { SearchAddon } from '@xterm/addon-search'
import { purgeDisposedDecorations } from './decoration-leak'
import { FIND_DECORATIONS } from './terminal-options'

type Internals = {
  _core: {
    _decorationService: {
      _lineCache: { _decorationsByLine: Map<number, { isDisposed: boolean }[]> }
    }
  }
}

/** Decorations the renderers would paint (the per-line index), disposed or not. */
function painted(term: Terminal): { isDisposed: boolean }[] {
  const byLine = (term as unknown as Internals)._core._decorationService._lineCache
    ._decorationsByLine
  return [...byLine.values()].flat()
}

const write = (term: Terminal, s: string) => new Promise<void>((r) => term.write(s, r))
const tick = () => new Promise((r) => setTimeout(r, 0))

async function findThenInsertLines(): Promise<{ term: Terminal; search: SearchAddon }> {
  const term = new Terminal({ cols: 40, rows: 10, scrollback: 20, allowProposedApi: true })
  // The selection service needs a DOM (term.open); find selects its match.
  ;(term as unknown as { select: () => void }).select = () => {}
  const search = new SearchAddon()
  term.loadAddon(search)
  for (let i = 0; i < 40; i++) await write(term, `line ${i} rrr\r\n`)
  search.findNext('r', { decorations: FIND_DECORATIONS })
  // Insert two lines near the top (CSI L), as TUIs do when redrawing.
  await write(term, '\x1b[3;1H\x1b[2L')
  await tick()
  return { term, search }
}

describe('purgeDisposedDecorations', () => {
  it('reproduces the xterm leak: cleared find highlights stay in the paint index', async () => {
    const { term, search } = await findThenInsertLines()
    search.clearDecorations()
    await tick()
    // If this starts failing, xterm fixed the bug: drop decoration-leak.ts.
    expect(painted(term).length).toBeGreaterThan(0)
    expect(painted(term).every((d) => d.isDisposed)).toBe(true)
  })

  it('drops the leaked highlights', async () => {
    const { term, search } = await findThenInsertLines()
    search.clearDecorations()
    await tick()
    const leaked = painted(term).length
    expect(purgeDisposedDecorations(term)).toBe(leaked)
    expect(painted(term)).toEqual([])
  })

  it('keeps live highlights and lets later clears succeed', async () => {
    const { term, search } = await findThenInsertLines()
    // A fresh search replaces (disposes) the old highlights.
    search.findNext('rrr', { decorations: FIND_DECORATIONS })
    purgeDisposedDecorations(term)
    const live = painted(term)
    expect(live.length).toBeGreaterThan(0)
    expect(live.every((d) => !d.isDisposed)).toBe(true)
    search.clearDecorations()
    await tick()
    purgeDisposedDecorations(term)
    expect(painted(term)).toEqual([])
  })

  it('does nothing on a terminal without the internals', () => {
    expect(purgeDisposedDecorations({} as Terminal)).toBe(0)
  })
})
