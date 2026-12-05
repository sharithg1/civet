# Porting the desktop app to GPUI

Plan and record of replacing `crates/civet-desktop` (Tauri 2 +
React / xterm.js in `crates/civet-desktop/ui`) with `crates/civet-app`, a
pure-Rust [GPUI](https://www.gpui.rs) app built on
[kit](https://github.com/sharithg1/kit) that looks and behaves the same.
This is a port for parity, not a redesign: the current app is the spec.

- **Ported from:** civet `c7fe0b9` (main, "Desktop: drop stale panes when
  the daemon restarts without leaving connected (#55)", v0.8.2 + 1).
  Changes to `crates/civet-desktop/ui` after that commit have to be carried
  over by hand. Diff `c7fe0b9..main -- crates/civet-desktop/ui` before
  each phase.
- **Status:** Phases 0–7 merged; `crates/civet-desktop` was deleted in
  `4acf8ab` (cut-over), and civet-app took over the desktop client id and
  log file. The parity audit is `docs/parity-audit.md`. The Tauri source
  is in history: `git show af24f8f:crates/civet-desktop/<path>`.
- **Pins:** `gpui-pre =0.3.14` (as `gpui`), `gpui-pre-platform =0.3.14` (as
  `gpui_platform`, `default-features = false`, `font-kit` +
  `runtime_shaders`), `gpui-component =0.11.0` (`default-features = false`),
  `gpui-kit-assets =0.11.0` (as `gpui-component-assets`), kit at
  `185ba5d`. The same set Boa ships with.
- **Licences:** dependencies must be MIT / Apache-2.0 / BSD / ISC /
  unmodified MPL-2.0. Zed's terminal crates (`terminal`, `terminal_view`)
  are GPL-3.0: read them for ideas, never copy code. The terminal element
  here is written from scratch against civet-term.

## Layout

| Crate | What |
|---|---|
| `civet-client` (new) | Everything the desktop needs that isn't Tauri, moved out of `civet-desktop` unchanged: `HostManager` (hosts), connect, pane attach + record batching, link state, prediction, port forwards, records codec, log file, wake poller. Both apps depend on it. |
| `civet-desktop` | The Tauri app, unchanged in behaviour during the port (re-exported `civet_client::*` under the old module paths, kept `commands`, `clipboard`, `updater` and the AppKit wake observer). Deleted at the cut-over (`4acf8ab`). |
| `civet-app` (new) | The GPUI app, bin `civet-app`. Follows Boa's `boa-app` layout: `models/` (entities, `AppState` global), `views/` (one per React component), `logic/` (pure), `terminal/` (custom element), `actions.rs`, `keymap.rs`, `theme.rs`, `assets.rs`. |
| `civet-term` | Gains read access to whole rows (`Row`, `Snapshot::rows`) and an opt-in history-row ring (`keep_history_rows`) so the app can keep scrollback cells next to its mirror. Off (cap 0) for every existing user. |

Both apps read and write the same files: the state dir
(`~/.civet`, `~/.civet-dev` in debug builds, `$CIVET_STATE_DIR`), the
daemons, saved hosts and prefs (imported from the Tauri app's WebKit
localStorage in Phase 1, see [Persisted data](#3-persisted-data-must-carry-over)).
During the port the GPUI app used its own client id (`client-id-gpui`)
so the two apps could be attached to the same daemons at once without
replacing each other's sessions; at the cut-over it switched to the Tauri
app's `client-id-desktop` (`civetd::paths::DESKTOP_CLIENT_ID_FILE`) and
log file (`logs/civet-desktop.log`).

## Running it

Every dev run is hidden and uses scratch state, so it never takes focus
from whoever is using the Mac and never touches real Civet state:

```sh
S=$(mktemp -d)
CIVET_STATE_DIR=$S/state CIVET_DEV_BACKGROUND=1 \
  cargo run -p civet-app --features screenshot
```

| Variable | Feature | Effect |
|---|---|---|
| `CIVET_DEV_BACKGROUND=1` | `dev-hooks` | Accessory app (no Dock icon, no menu bar), never activates, windows open hidden. Use it on every run. |
| `CIVET_STATE_DIR` | | State dir (client id, logs, local daemon). Always a scratch dir in dev. |
| `CIVET_DEV_INPUT=<file>` | `dev-hooks` | `kit::dev::input`: drive the app from a command file (keys, text, clicks, `shot <png>`). |
| `CIVET_SCREENSHOT=<png>` | `screenshot` | Offscreen capture of the main window after `CIVET_SCREENSHOT_DELAY_MS` (1500), then quit. |
| `CIVET_DEV_BENCH=<md>` | `screenshot` | The renderer benchmark below; writes a markdown table, quits. |
| `CIVET_DEV_STATS=1` | | Logs frame / input latency percentiles every 5 s. |
| `CIVET_LOG` | | `tracing` filter (default `info`), to stderr and `<state>/logs/civet-desktop.log`. |

The local daemon is started detached (`civetd serve --detach
--state-dir <state>`) and outlives the app: stop it by pid
(`pgrep -f "<state>"`) when done. Native chrome (traffic lights, menus,
dialogs) can only be checked in a visible run; ask first.

Tests: `cargo test -p civet-app`. The view tests (`src/tests.rs`) run the
real keymap, input handler and hit testing in `#[gpui::test]` windows,
including a test against an in-process daemon (`civetd` `server` feature).

## Working rules

For everyone working on the port, people and agents:

- **The spec is the TS at `c7fe0b9`** (`crates/civet-desktop/ui/src`;
  deleted at the cut-over, read it with `git show af24f8f:crates/civet-desktop/ui/src/<file>`). Port
  behaviour, copy (every label, tooltip, toast and error text), spacing,
  sizes, colours (`assets/main.css` tokens → `theme.rs`), icons (Lucide
  names → `gpui_kit_assets::IconName`) and keyboard shortcuts. Port the
  `*.test.ts` cases next to the code they test. Don't redesign, and don't
  act on `docs/ui-review/REVIEW.md` (it proposes changes; parity first).
- **Reference screenshots** of the Tauri UI (mock backend, 1400×900 at 2×)
  are in `docs/ui-review/tauri/screenshots/` of the main port worktree
  (gitignored; they were taken with the `run-civet-desktop` skill's
  `catalog.sh`, which went with the Tauri app: check out `af24f8f` in a
  scratch worktree to regenerate them; the screen list is its `tour.txt`). Take the
  GPUI app's shot of the same screen and compare.
- **Never take the user's focus or touch their Civet state.** Every run:
  `CIVET_DEV_BACKGROUND=1`, `CIVET_STATE_DIR=<new scratch dir>`, built with
  `--features screenshot` (or `dev-hooks`). Never `open` the app, never
  osascript / activate, never `screencapture`. Drive it with
  `CIVET_DEV_INPUT` (kit's command file: `key`, `type`, `click`, `move`,
  `wait`, `shot`), capture with `shot` / `CIVET_SCREENSHOT`. Don't read or
  write `~/.civet`, `~/.civet-dev` or `~/Library/WebKit`; copy fixtures into
  scratch.
- **Processes:** kill only the ones you started, by pid. The local daemon
  outlives the app (`civetd serve --detach --state-dir <scratch>/state`):
  find it with `pgrep -f "<scratch>/state"` and kill those pids.
- **Native chrome** (traffic lights, menus, native dialogs, notifications)
  needs a visible run: ask the user first; never do it on your own.
- **No `unsafe`** (denied workspace-wide). No kit changes (note wishes in
  the report instead). New dependencies only if MIT / Apache-2.0 / BSD /
  ISC / unmodified MPL-2.0; prefer gpui-component and kit. Zed is GPL:
  ideas only, no code.
- **Layout:** follow Boa (`../dbclient/crates/boa-app`): `app_state.rs`
  (global), `models/` (entities), `views/` (one per React component, a
  directory when it has parts), `logic/` (pure functions, unit tested),
  `terminal/` (the terminal element). Shared row / icon / dot helpers in
  `views/chrome.rs`.
- **Tests:** pure logic in unit tests; views in `#[gpui::test]` with
  `VisualTestContext` (see `src/tests.rs`); against a real daemon with the
  in-process `civetd` (`server` feature) as `a_live_pane_echoes_typing`.
- **Gates before every commit:** `cargo fmt --all`, `cargo clippy -p
  civet-app --all-targets --all-features -- -D warnings` (plus any other
  crate touched), `cargo test -p civet-app` (plus touched crates). Small
  commits, message trailer `Co-Authored-By: Claude Opus 5.5
  <noreply@anthropic.com>`. Don't push.
- `cargo` may not be on `PATH`: `export PATH="$HOME/.cargo/bin:$PATH"`.

## Phases

Each phase ends with tests, offscreen screenshots next to the Tauri app's
(`docs/ui-review/`, gitignored),
fmt, clippy `-D warnings`, and commits on the branch. Line counts are the
TS being ported (see [Totals](#6-totals)).

| # | Scope | Main pieces | TS lines |
|---|---|---|---|
| 0 | **Spike** (done) | A GPUI window on kit's theme with a live civet-term pane: typing, scrollback, resize, measured against xterm.js. | – |
| 1 | **Shell** | `views/root.rs` (App.tsx layout), title bar + status bar, `kit::theme` + Civet tokens, `kit::toasts`, settings view, prefs + saved hosts models with the one-time localStorage import, keymap / actions, menus, About window, shared chrome (`HostStateDot`, `FileIcon`, `SidebarToggle`, `RightPanelToggle`, `StatsIndicator` stub). | ≈ 3,140 |
| 2 | **Connect screen + hosts** | ConnectScreen, ConnectionBanner, bootstrap progress, the hosts part of `store.ts` (`models/hosts.rs`), wake / network hooks. | ≈ 315 + store |
| 3 | **Sidebar, worktrees, workspaces** | Sidebar (drag reorder, collapse, spend), WorktreeSwitcher, New worktree / workspace / remove dialogs, FolderPathInput, `models/workspaces.rs`. | ≈ 3,200 |
| 4 | **Terminal panes, splits, tabs** | The spike element finished: hyperlinks (OSC 8) + file links, find bar + highlights, box-drawing glyphs, IME preedit, paste-as-file / image paste / file drop, scrollback paging (`fetch_scrollback`) and HistoryView, prediction overlay, mouse modes, focus rules; `logic/pane_tree.rs` split layout, tabs, pane registry. | ≈ 2,900 |
| 5 | **Right panel** | Files (tree, fuzzy find), Changes (stage / discard / commit / push), DiffView, FileView, MarkdownView (`TextView::markdown`), syntax highlighting (gpui-component `highlighter`, `syntect`), Ports + forwards. | ≈ 5,110 |
| 6 | **Dialogs, prompts, usage / stats** | PromptDialog + queued prompts, AgentUsage, StatsView (sparklines), CleanupWorktreesDialog, worktree templates, UpdateFromMain. | ≈ 3,430 |
| 7 | **Updater, notifications, polish** | `kit::updater` (feed `https://github.com/sharithg1/civet/releases/latest/download/latest.json`, the minisign key from tauri.conf.json `plugins.updater.pubkey`), native notifications, app bundle + release workflow, switch to `client-id-desktop`, parity audit (`docs/parity-audit.md` as Boa's), then delete `civet-desktop`. | ≈ 445 |

`store.ts` (1,863 lines) is split across 1–4: prefs / saved hosts (1),
hosts (2), workspaces and worktrees (3), tabs and layout (4).

## Phase 0 results

**Go.** The renderer is faster than xterm.js on the CPU side, typing and
scrollback work against real daemons, and nothing found needs a change to
GPUI or new `unsafe`.

What works in the spike (`crates/civet-app`, `spike.rs` + `terminal/`):

- A 1280×820 window with Tauri's transparent title bar and traffic-light
  position, kit's theme and Geist fonts, a draggable 38 px title row, a
  `Root` from gpui-component, background mode, offscreen screenshots and
  command-file input.
- Connecting through `civet-client` (`HostManager`, local daemon over QUIC
  or an SSH host), listing / spawning a pane and attaching to it: the same
  record stream the Tauri app gets, applied to a local `civet-term` mirror
  (`terminal/screen.rs`). No xterm and no second VT parser.
- `terminal/element.rs`: a custom GPUI element that paints the mirror in
  Geist Mono 13 px with the Ghostty palette and xterm.js's options. Equal
  runs of cells are batched into one shaped line on the cell grid
  (`force_width`); wide and combining characters are placed alone. It
  handles 16 / 256 / truecolour, bold (Medium weight), italic, dim,
  inverse, hidden, underline, strike, a block / bar / underline cursor
  (outlined when unfocused), and the selection.
- Keyboard (`terminal/keys.rs`): xterm's encoding for named keys,
  modifiers, application cursor mode and Ctrl codes, plus Civet's ⇧↵ and
  ⌥← / ⌥→. Text goes through GPUI's input handler, so IME and ⌥ dead keys
  commit correctly (preedit isn't drawn yet). ⌘C / ⌘V / ⌘A / ⌘K, with
  bracketed paste.
- Mouse: click / double / triple-click selection with drag; SGR / X10
  mouse reporting; the wheel scrolls the viewport, sends arrows in the alt
  screen, or reports to the app.
- Scrollback: the last 10,000 lines replayed by the daemon stay in the
  mirror. ⇧PageUp / wheel scroll; the viewport stays on its text while
  output arrives; a Full record resets it.
- Resize: the grid fits the element (minus the scrollbar gutter), and
  resize requests are debounced (100 ms) as in pane-controller.ts.
- OSC 52 clipboard writes, window focus forwarded to the daemon, and
  wake / network change detection (`kit::platform::watch`).
- Tests: 14 (screen model, key encoding, theme, and `#[gpui::test]` view
  tests including one against an in-process daemon).

### Measurements

Same payloads and size (160×44) for both. GPUI: release build, `CIVET_DEV_BENCH`,
each record applied to the view and the hidden window then drawn with
`window.draw()`; that's layout + prepaint + paint on the CPU (GPU
execution and the wait for vsync not included). xterm.js 6.1.0-beta.304:
headless Chrome 158 on the same Mac (Apple M5 Pro), Civet's
`buildDefaultTerminalOptions()`, WebGL2 via ANGLE Metal, DPR 2, the
renderer's JS time (`_renderRows`; GPU execution not included). ms,
p50 / p95 / max.

| Payload | xterm.js parse | xterm.js render | **xterm.js work** | GPUI parse | GPUI frame | **GPUI work** |
|---|---|---|---|---|---|---|
| P1 keystroke echo (n=200) | 0.07 / 0.13 / 0.18 | 0.14 / 0.22 / 0.26 | **≈ 0.21** | 0.037 | 0.095 | **0.13 / 0.15** |
| P2 full-screen colour repaint (n=30) | 0.16 / 0.32 / 0.34 | 0.90 / 2.15 / 2.19 (0.9–1.6 p50 across runs) | **≈ 1.1** | 0.127 | 0.72 / 0.77 / 5.3 | **0.88** |
| P3 10,000-line flood (64 KiB chunks) | | | **430–535k lines/s** (one frame drawn) | | | **424k lines/s** (a frame per chunk, 23.6 ms) |

- **Rendering cost is lower than xterm.js and well inside a frame.** A
  keystroke costs ~0.13 ms of CPU; a full 160×44 repaint ~0.9 ms.
  The flood throughput is the same as xterm.js while drawing 11 frames to
  its one. The debug build's prepaint is 0.5–0.6 ms p50.
- **On-glass latency is dominated by frame pacing in both.** xterm.js
  renders on rAF: write → onRender is ~10 ms p50 and write → next rAF
  ~26.6 ms in headless Chrome, almost all waiting for the frame.
  GPUI draws on the display link, so expect the same one-frame bound. It
  can't be measured with hidden windows (they draw no frames); needs one
  visible run (with the user's permission) or the GPU timing of a
  presented frame.
- **Keystroke → echoed record applied** (live, release, local daemon over
  QUIC): p50 11.1 ms, p95 13 ms, max 14 ms (n ≈ 120). That's the
  shell, the PTY and the daemon's frame cadence; the GPUI app adds the
  0.13 ms above. The Tauri app goes through the same civet-client path,
  plus its IPC hops (not measured).
- First frame 375 ms after launch (debug).

The xterm.js harness (Puppeteer, `run.mjs` / `summarize.mjs`) and its raw
results are not committed; the GPUI side is `src/bench.rs`.

### Findings

- **Box-drawing characters** come from a fallback font and sit
  off the cell grid; xterm.js draws them itself (`customGlyphs`). Phase 4
  draws U+2500–U+259F and the Powerline / block glyphs procedurally.
- **Soft wraps of visible rows are lost** in the diff encoder (it repaints
  rows cell by cell). History lines keep them. Copying a wrapped line
  that's still on screen gives a newline at the wrap, as in xterm.js
  today. Fix in civetd's encoder later if wanted (both apps benefit).
- **A second emulator per pane.** The app keeps a civet-term mirror next
  to the daemon's, as the Tauri app keeps xterm.js. civet-term is the same
  code the daemon runs, so there's no parsing drift; memory is ~10k
  history rows per pane.
- **Hidden windows don't draw.** Background-mode frame stats are
  meaningless; the bench forces draws, and the stats log the echo-applied
  latency instead.
- **GPUI's test platform** drives the real keymap, IME input handler, and
  hit testing well enough for terminal view tests, including against an
  in-process daemon.

## Risks

| Risk | Impact | Plan |
|---|---|---|
| Markdown and syntax highlighting parity | shiki has 48 grammars and GitHub themes; react-markdown has custom renderers | gpui-component `TextView::markdown` + `highlighter` with `syntect` (two-face syntaxes); map the GitHub theme colours into theme.rs; screenshot diffs per file type. Check link click handling early in Phase 5. |
| Native notifications | GPUI has no API; it needs `UNUserNotificationCenter` (objc2, `unsafe`) | Ask for it in kit (`kit::platform`), not in the app. Until then, in-app toasts only. |
| IME preedit drawing | Marked text is tracked but not painted | Phase 4: draw it underlined at the cursor, as xterm.js does. |
| Terminal details that xterm.js did for free | Find (with regex / case / word), OSC 8 hyperlinks, file links, custom glyphs, mouse modes, focus reporting, scrollbar | Inventory them from terminal-options.ts and the addons; tests per behaviour; screenshot against the Tauri app. |
| Saved hosts / prefs import | Data lives in WebKit localStorage (UTF-16LE in SQLite, mostly in the `-wal`) | Reuse Boa's reader (`boa-core/src/state/local_storage.rs`); import once into JSON in the state dir and leave a marker. Test on a copy, never the live files. |
| Client identity | A separate id during the port means a different daemon-side client | Switch to `client-id-desktop` at cut-over. Don't run both apps with the same id (they'd replace each other's sessions). |
| UI drift during the port | `civet-desktop/ui` keeps changing on main | Diff from `c7fe0b9` before each phase; record the commit each phase is ported from. |
| Scale | ≈ 20k TS lines to port | Phases are independent after 1; parallel subagents in worktrees with narrow file scopes; I merge. |
| Linux | The GPUI app needs platform libs on Linux | Excluded from the Linux CI job, like the Tauri crate (neither ships for Linux). |
| GPUI pre-release | `gpui-pre` is a snapshot; API may change between pins | Pin exactly (`=0.3.14`), same as Boa; upgrade both together. |

## kit wishes

App-agnostic additions that Civet and Boa would both use (not built yet,
nothing pushed):

1. **Background-mode helper.** `kit::dev::background(env_var)` plus a
   `WindowOptions` adjustment (accessory policy, `focus` / `show` false).
   Boa and Civet both re-implement it.
2. **Native notifications** in `kit::platform` (`UNUserNotificationCenter`
   with permission request and click-to-focus), so apps stay free of
   `unsafe`.
3. **WebKit localStorage reader** (Boa's `local_storage.rs`) for any app
   migrating from a Tauri webview.
4. **A forced-draw frame timer** in `kit::dev` (apply, draw, time,
   percentiles) for hidden benchmarks like `bench.rs`.
5. **Updater compatibility check** with Tauri's `latest.json` and
   minisign keys, so the first GPUI release can update from (and to) the
   Tauri builds. Verify in Phase 7, probably already true.

## Inventory

Every file of the current UI with its Rust destination and phase
(`crates/civet-desktop/ui/src` at `c7fe0b9`, React 19 + zustand + xterm.js
6.1 beta + shadcn / radix; Tauri shell `crates/civet-desktop/src`). Line
counts are `wc -l`; "Test lines" are the sibling `*.test.ts`; `-` means no
test.

### 1. Inventory tables

#### 1a. Components (`components/*.tsx`, 40 files, 10,992 lines, no tests)

| File | Lines | Test lines | What it does | Rust destination | Phase |
|---|---|---|---|---|---|
| AboutWindow.tsx | 121 | - | Separate "about" window: version, commit date, update check, Copy version info | views/about.rs (own window, `Root(AboutView)`) | 1 |
| AgentLogo.tsx | 37 | - | Claude / Codex logo for agent tabs (`hasAgentLogo`) | views/chrome.rs (`agent_logo`) + SVGs in assets/ | 1 |
| AgentUsage.tsx | 378 | - | Usage panel (spend today/7/30d, per-day bars, by project/worktree, recent sessions) + sidebar `useWorktreeSpend` | views/agent_usage.rs | 6 |
| ChangesTab.tsx | 839 | - | Right-panel git status grouped Conflicts/Staged/Changes/Untracked, multi-select, stage/discard/commit/push, branch bar, `ChangesCount` | views/changes_tab.rs | 5 |
| ClaudeLogo.tsx | 14 | - | Claude brand-mark SVG | assets/ (svg) via assets.rs; drawn by views/chrome.rs | 1 |
| CleanupWorktreesDialog.tsx | 245 | - | "Clean up worktrees": stale list (merged / gone / PR closed), blockers, batch remove | views/cleanup_worktrees_dialog.rs | 6 |
| ConnectScreen.tsx | 182 | - | Connect-to-host form (SSH destination, port, transport switch, Local), bootstrap progress | views/connect_screen.rs | 2 |
| ConnectionBanner.tsx | 92 | - | One-line host state above terminal (reconnecting/failed/upgrade) + Reconnect / Restart daemon | views/connection_banner.rs | 2 |
| Dialogs.tsx | 266 | - | Add project dialog (host select, folder, native picker) + generic Confirm AlertDialog | views/dialogs.rs (`AddProjectDialog`; confirm → views/confirm.rs, needed from phase 1) | 3 |
| DiffView.tsx | 329 | - | Diff tab: one file's unified diff with line numbers, paging, highlight, refetch on status change | views/diff_view.rs | 5 |
| FileLinkMenu.tsx | 87 | - | Menu for a clicked file path in pane output: open in Civet / on this Mac / download | views/file_link_menu.rs | 4 |
| FileView.tsx | 179 | - | File tab: first 256 KB read-only, line numbers, highlight; Markdown toggle; reload | views/file_view.rs | 5 |
| FilesTab.tsx | 1061 | - | Right-panel file tree (lazy dirs, ignored toggle), quick-open fuzzy, file ops ctx menu, drop target, `FileIcon` | views/files_tab.rs | 5 |
| FolderPathInput.tsx | 209 | - | Folder path input with `list_dirs` completion popup, git repos marked | views/folder_path_input.rs | 3 |
| HighlightedText.tsx | 37 | - | Code text with Shiki tokens (plain until ready) | views/highlighted_text.rs (over gpui-component highlighter) | 5 |
| HistoryView.tsx | 184 | - | Read-only older-scrollback view above live xterm (second xterm instance), gap fetch | terminal/history.rs (may fold into the terminal element: GPUI can prepend history) | 4 |
| IconButton.tsx | 33 | - | Icon-only button + tooltip | dropped: `kit::chrome::icon_button` | 1 |
| MarkdownView.tsx | 162 | - | GFM render of a file tab; link routing (web / worktree file / #anchor), fenced-code highlight | views/markdown_view.rs (gpui-component `TextView::markdown`) | 5 |
| NewWorktreeDialog.tsx | 438 | - | New worktree: project chips, task → branch slug, base, ordered create steps, save default | views/new_worktree_dialog.rs | 3 |
| PanelResizeHandle.tsx | 65 | - | Drag handle for sidebar / right panel width, dbl-click reset | dropped: `kit::panel_resize` (+ views/panel_resize.rs glue like Boa) | 1 |
| PortsTab.tsx | 452 | - | Right-panel listening ports (this worktree / other) + forwards, pin, open URL | views/ports_tab.rs | 5 |
| PromptDialog.tsx | 354 | - | Broadcast / queued prompt to agent panes (targets grouped by worktree, When), edit queued | views/prompt_dialog.rs | 6 |
| RemoveWorktreeDialog.tsx | 109 | - | Remove worktree confirm; "Remove anyway" after git refusal; live sessions count | views/remove_worktree_dialog.rs | 6 |
| RightPanel.tsx | 230 | - | Right panel shell: header pills Files/Changes/Branch/Ports, branch/PR view, resize | views/right_panel.rs | 5 |
| SettingsView.tsx | 533 | - | Full-page Settings (General / Hosts / Projects / Keyboard), search, cards of rows | views/settings.rs (Projects page pieces phase 6) | 1 |
| Sidebar.tsx | 1237 | - | Hosts → projects → worktree rows (dot, label, age, spend), tabs under selected, nav, menus, reorder, multi-select; exports `HostStateDot`, `hostMeta`, `SidebarToggle` | views/sidebar.rs (+ views/sidebar/*.rs); `HostStateDot`/`hostMeta`/`SidebarToggle` → views/chrome.rs in phase 1 | 3 |
| SplitLayout.tsx | 87 | - | Renders a tab's pane split tree with draggable dividers | views/split_layout.rs (gpui-component `resizable` or own divider) | 4 |
| StatsView.tsx | 631 | - | btop-style host stats view (CPU history/cores, mem, net, disk, FS, GPU, per-worktree procs) + title-bar `StatsIndicator` sparkline | views/stats_view.rs (`StatsIndicator` stub in phase 1) | 6 |
| StatusBar.tsx | 192 | - | Footer: branch, host + latency (host popover), focused session, "Restart to update" pill, Keep Mac Awake cup (awake.rs) | views/status_bar.rs | 1 |
| StatusDot.tsx | 50 | - | Agent status dot (run/wait/err/ok/idle/disc) with tooltip | dropped: `kit::chrome::status_dot` (+ tooltip wrapper in views/chrome.rs) | 1 |
| TerminalFindBar.tsx | 279 | - | Cmd+F find bar: query, case/word/regex toggles, counter, next/prev | terminal/find_bar.rs (view) + search over mirror | 4 |
| TerminalPane.tsx | 239 | - | One leaf: PaneController mount, focus dim, exited state, strip/actions, file links, find, history, paste tip | views/terminal_pane.rs (hosts the terminal/ element) | 4 |
| TitleBar.tsx | 446 | - | Work-area header: worktree selector, tab pills (drag reorder), "+" menu, "…" worktree menu, stats indicator, right-panel toggle | views/title_bar.rs | 1 |
| Toasts.tsx | 100 | - | Bridges store toasts → sonner cards (attention / error / info + actions) | dropped: `kit::toasts::ToastsView` (Civet attention-toast styling on top) | 1 |
| UpdateFromMain.tsx | 79 | - | Branch-bar Rebase / Merge menu when behind default branch | views/update_from_main.rs | 6 |
| Workspace.tsx | 106 | - | Main area: banner + active tab (split layout / file / diff) or stats view; removing overlay | views/workspace.rs | 4 |
| WorkspaceDialog.tsx | 272 | - | New floating workspace / edit roots (name, host, roots with completion) | views/workspace_dialog.rs | 3 |
| WorktreeSwitcher.tsx | 284 | - | ⌘K switcher dialog (recent + fuzzy, sections, keyboard nav) | views/worktree_switcher.rs | 3 |
| WorktreeTemplateEditor.tsx | 180 | - | Settings → Projects worktree template form (setup, copy, agent, prompt) | views/worktree_template_editor.rs | 6 |
| chrome.tsx | 174 | - | ProjectTile, Kbd, panel/ring glyphs, `useWorktreeTabs`/`worktreeTabs`, `useWorktreeInfo` | views/chrome.rs (tab derivation → models/workspaces.rs; `kbd` from kit) | 1 |

#### 1b. `components/ui/` (shadcn/radix wrappers, 19 files, 1,468 lines)

| File | Lines | Test lines | What it does | Rust destination | Phase |
|---|---|---|---|---|---|
| alert-dialog.tsx | 179 | - | Radix AlertDialog styled | dropped: gpui-component `dialog::AlertDialog` | 1 |
| badge.tsx | 45 | - | Badge (UNUSED: no importer) | dropped: unused (gpui-component `badge`/`tag` if needed) | 1 |
| button.tsx | 66 | - | Button variants (cva) | dropped: gpui-component `button::Button` | 1 |
| checkbox.tsx | 26 | - | Radix Checkbox | dropped: `kit::checkbox` | 1 |
| context-menu.tsx | 86 | - | Radix ContextMenu | dropped: gpui-component `menu::ContextMenu` | 1 |
| dialog.tsx | 155 | - | Radix Dialog styled | dropped: gpui-component `dialog::Dialog` | 1 |
| dropdown-menu.tsx | 227 | - | Radix DropdownMenu | dropped: gpui-component `menu::DropdownMenu` / `PopupMenu` (+ `kit::chrome::menu_row`) | 1 |
| input.tsx | 29 | - | Text input | dropped: gpui-component `input::Input` | 1 |
| label.tsx | 18 | - | Radix Label | dropped: gpui-component `label::Label` | 1 |
| popover.tsx | 74 | - | Radix Popover (StatusBar host popover) | dropped: gpui-component `popover::Popover` | 1 |
| scroll-area.tsx | 72 | - | Radix ScrollArea (UNUSED) | dropped: unused (gpui-component `scroll`) | 1 |
| select.tsx | 174 | - | Radix Select | dropped: gpui-component `select::Select` | 1 |
| sonner.tsx | 52 | - | Sonner Toaster config | dropped: `kit::toasts` | 1 |
| spinner.tsx | 15 | - | Loader2 spinning icon | dropped: gpui-component `spinner::Spinner` | 1 |
| switch.tsx | 32 | - | Radix Switch | dropped: gpui-component `switch::Switch` | 1 |
| textarea.tsx | 17 | - | Textarea | dropped: gpui-component `input` (multi-line `InputState`) | 1 |
| toggle-group.tsx | 82 | - | Radix ToggleGroup (UNUSED: only imports toggle) | dropped: unused | 1 |
| toggle.tsx | 45 | - | Radix Toggle (find bar Aa / word / regex) | dropped: gpui-component `button::Toggle` | 1 |
| tooltip.tsx | 74 | - | Radix Tooltip + provider | dropped: `kit::chrome::tooltip` / gpui-component `tooltip` | 1 |

#### 1c. State (`state/*.ts`, zustand stores, 14 files, 4,547 lines + 2,651 test)

| File | Lines | Test lines | What it does | Rust destination | Phase |
|---|---|---|---|---|---|
| store.ts | 1863 | 1143 | Main store: hosts/repos/worktrees/PRs/panes mirror of daemons, event handlers, connect/disconnect, per-worktree tabs + split trees, active/mru/seen/unread, dialog requests, toasts, create/remove worktree, `parseCommand` | split: models/hosts.rs (hosts, repos, worktrees, PRs, panes, connect, daemon events) · models/workspaces.rs (tabs, splits, active, mru, unread) · models/layout.rs (panels, switcher, stats, settings, dialog requests) · toasts → `kit::toasts` · `parseCommand` → logic/command.rs | 1–4 (hosts 2, worktrees 3, tabs 4) |
| prefs.ts | 202 | 33 | Prefs type/defaults, load/save `civet.prefs.v1`, reset (keeps layout), panel width clamps, `applyOrder` | models/prefs.rs (prefs.json in state dir, one-time import of `civet.prefs.v1`) | 1 |
| saved-hosts.ts | 41 | - | `civet.hosts.v1` list of hosts to reconnect at launch | models/saved_hosts.rs (hosts.json, one-time import) | 2 |
| changes.ts | 174 | 147 | Polls `git_status` + `git_branch` per worktree while visible; shared pollers; diff epochs | models/changes.rs | 5 |
| fileops.ts | 433 | 149 | Files-tab ops: create/rename/move/dup/copy/cut/paste/delete+undo, upload, download, open host file | models/fileops.rs | 5 |
| files.ts | 313 | 160 | Lazy dir tree (`list_files`), quick-open list, open file contents (`read_file`), expanded dirs in prefs | models/files.rs | 5 |
| floating.ts | 82 | 145 | Floating workspaces dialog state + create / set roots | models/floating.rs | 3 |
| git-actions.ts | 218 | 160 | Stage/discard/commit/push… one per worktree, busy label, discard Undo snapshot | models/git_actions.rs | 5 |
| lifecycle.ts | 356 | 315 | ahead/behind vs default branch per repo (polled), Clean up candidates, Update from main | models/lifecycle.rs | 6 (sidebar counts 3) |
| ports.ts | 190 | - | Ports/forwards per host from events, pinned forwards re-created on connect | models/ports.rs | 5 |
| prompts.ts | 308 | 273 | Broadcast send + queued prompts mirror (list on connect, daemon events), dialog state | models/prompts.rs | 6 |
| stats.ts | 135 | - | Polls `host_stats` for active host, history merge, processes while view open | models/stats.rs | 6 |
| templates.ts | 117 | 43 | Worktree template fetch/save per project | models/templates.rs | 6 |
| usage.ts | 115 | 83 | Polls `agent_usage` per host while sidebar spend / stats view needs it | models/usage.rs | 6 |

#### 1d. Lib (`lib/*.ts`, 21 files, 2,004 lines + 1,251 test)

| File | Lines | Test lines | What it does | Rust destination | Phase |
|---|---|---|---|---|---|
| agent-status.ts | 50 | 17 | Daemon AgentStatus → indicator vocabulary | logic/agent_status.rs | 3 |
| branch-name.ts | 32 | 26 | Task → branch slug (same as `civet handoff`) | logic/branch_name.rs (could share civetd `handoff::slug`) | 3 |
| change-selection.ts | 41 | 33 | ⌘/⇧-click multi-select within one Changes group | logic/change_selection.rs | 5 |
| diff.ts | 123 | 116 | Unified / combined diff text → numbered hunks | logic/diff.rs (or gpui-component `diff::parser`) | 5 |
| file-drop.ts | 118 | - | OS file drop → pane under pointer (upload if remote) or Files-tree folder; outline | views/root.rs drop handling (GPUI `ExternalPaths`) + models/fileops.rs | 4 |
| folder-complete.ts | 44 | 53 | Typed path → dir to list + prefix filter (min daemon version) | logic/folder_complete.rs | 3 |
| fuzzy.ts | 48 | 31 | Quick-open fuzzy match + score + positions | logic/fuzzy.rs | 5 |
| highlight.ts | 199 | 60 | Shiki loader, 48 grammars, ext/filename → language, fence info → language, tokens | logic/highlight.rs (language map) over gpui-component highlighter | 5 |
| markdown.ts | 84 | 88 | isMarkdownPath, link classification (web/file/anchor), heading slugs | logic/markdown.rs | 5 |
| paste-as-file.ts | 43 | - | Menu ⇧⌘V: focused pane saves clipboard text as file on host, types path | actions.rs `PasteAsFile` + handler in views/terminal_pane.rs | 4 |
| prompts.ts | 112 | 121 | Prompt targets, When → trigger, broadcast outcome toast text | logic/prompts.rs | 6 |
| reorder.ts | 103 | 17 | Pointer drag-to-reorder hook + `moveTo` | logic/reorder.rs (`move_to`); drag via GPUI `on_drag`/`on_drop` in views/sidebar.rs | 3 |
| shell-words.ts | 55 | 21 | POSIX-ish word split for custom agent command | logic/shell_words.rs | 3 |
| stats.ts | 137 | 146 | Merge polled samples, formatting, group processes by worktree | logic/stats.rs | 6 |
| switcher.ts | 131 | 96 | ⌘K rows / ranking / sections | logic/switcher.rs | 3 |
| terminal-focus.ts | 26 | - | Refocus active tab's xterm after dialogs close | dropped: GPUI `FocusHandle`; small `focus_active_terminal` on models/workspaces.rs / views/root.rs | 4 |
| terminal-paths.ts | 117 | 119 | Path candidates in a terminal line (`file:line:col`) | logic/terminal_paths.rs | 4 |
| usage.ts | 177 | 132 | Usage roll-ups by day/worktree/project, money/token formatting | logic/usage.rs | 6 |
| utils.ts | 18 | - | `cn` (tailwind merge) + `basename` | dropped: `cn` is CSS-only; `basename` → logic/worktree_view.rs | 1 |
| window-chrome.ts | 56 | - | Overlay title bar inset for traffic lights, drag region | dropped: `kit::chrome::traffic_lights_inset` + `WindowDrag` | 1 |
| worktree-view.ts | 290 | 175 | Dots, labels, project tiles, relative time, cleared labels, worktree fuzzy | logic/worktree_view.rs | 1 |

#### 1e. Terminal (`terminal/*.ts`, 17 files incl. fixture, 1,797 lines + 1,263 test)

| File | Lines | Test lines | What it does | Rust destination | Phase |
|---|---|---|---|---|---|
| pane-controller.ts | 431 | - | Owns one xterm: attach channel → records → frame batch → stream; input queue; debounced resize; key handlers; paste/drop/upload; find; webgl | terminal/controller.rs (entity per pane: attach via HostManager, input, resize from element bounds, scrollback) | 4 |
| pane-registry.ts | 20 | - | Map (host, pane) → controller for app-level drops / paste | models/terminals.rs (registry of pane entities) | 4 |
| pane-stream.ts | 112 | 164 | Applies records to xterm sink; tracks which history lines are in xterm scrollback | terminal/scrollback.rs (simpler: element reads civet-term mirror + ScrollbackStore) | 4 |
| records.ts | 159 | 120 | Decode binary channel records (screen / ack / closed / predict) | civet-client (records.rs already decodes/encodes; GPUI element can read the pane mirror directly, skipping the byte channel) | 4 |
| records.fixture.json | 61 | 47 | Shared TS/Rust record fixture | civet-client (move: `civet-client/src/records.rs` `include_str!`s this path in civet-desktop/ui) | 4 |
| scrollback-pager.ts | 115 | 90 | Page older history via `fetch_scrollback` (before / range for gaps) | terminal/scrollback.rs | 4 |
| clipboard-keys.ts | 73 | 124 | Cmd+C copy via Rust (WKWebView), leave Cmd+V / ⇧⌘V to menu | actions.rs + keymap.rs (`Terminal` context); copy = GPUI `write_to_clipboard` | 4 |
| newline-keys.ts | 29 | 36 | Shift+Enter → ESC CR | terminal/keys.rs (key → bytes encoder; xterm did all VT key encoding, new work) | 4 |
| word-keys.ts | 40 | 41 | ⌥←/⌥→ → ESC b / ESC f | terminal/keys.rs | 4 |
| find-keys.ts | 84 | 105 | Cmd+F / Cmd+G / ⇧Cmd+G / Ctrl+Shift+F, find input Enter/Esc | keymap.rs bindings (`Terminal`, `TerminalFind` contexts) + actions.rs | 4 |
| input-queue.ts | 88 | 142 | One `write_input` invoke in flight per pane (Tauri reorders invokes), coalesce, throttled errors | mostly dropped (Tauri invoke reordering): one ordered per-pane mpsc in terminal/controller.rs; keep error throttle | 4 |
| file-drop.ts | 117 | 80 | Dropped files → bracketed-paste image paths / shell-escaped typed paths | logic/file_drop.rs | 4 |
| file-links.ts | 130 | 146 | xterm link provider: hover line → stat host → clickable file links | terminal/file_links.rs (hit-testing in the element) | 4 |
| terminal-options.ts | 84 | - | xterm theme (Ghostty palette), font, find decorations, 10k scrollback | terminal/theme.rs (palette/font/scrollback constants) | 4 |
| frame-batcher.ts | 82 | 93 | rAF batching of record writes into xterm | dropped (xterm-specific): GPUI paints once per frame from the mirror; `cx.notify()` coalesces | 4 |
| webgl.ts | 94 | - | xterm WebGL addon load / context-loss fallback | dropped (xterm-specific): GPUI renders on Metal | 4 |
| decoration-leak.ts | 78 | 75 | Workaround for xterm 6.1-beta find-decoration leak | dropped (xterm-specific): bug in xterm's DecorationService; own find highlights have no such state | 4 |

#### 1f. Layout (`layout/`, 1 file)

| File | Lines | Test lines | What it does | Rust destination | Phase |
|---|---|---|---|---|---|
| pane-tree.ts | 75 | 25 | Immutable split tree: leaves, split/remove/ratio, node paths | logic/pane_tree.rs | 4 |

#### 1g. Top-level files

| File | Lines | Test lines | What it does | Rust destination | Phase |
|---|---|---|---|---|---|
| App.tsx | 231 | - | Root layout (sidebar / main / right / dialogs / settings / connect), init, global shortcuts + ⌥ rule, file drop, paste-as-file | views/root.rs + actions.rs + keymap.rs | 1 |
| main.tsx | 39 | - | Fonts, wait for terminal font, mount App or AboutWindow by window label | main.rs / app.rs (`kit::assets::load_fonts`, open main + about windows) | 1 |
| backend.ts | 726 | 274 | `CivetBackend` interface + TauriBackend (invoke / Channel / listen / drag-drop), `CivetError`, mock selection | dropped (Tauri IPC): models call `civet_client::HostManager` directly; events via a `UiEvents` impl in app_state.rs; `CivetError` → `civet_client::error` | 1 |
| backend.mock.ts | 3079 | 810 | In-browser fake daemon for `pnpm dev` / UI tests | dropped: tests use in-process civetd (civetd `server` feature, as civet-client/tests/local_civetd.rs); screenshots via dev-hooks | 1 |
| civet.ts | 5 | - | Re-export of backend + types | dropped | 1 |
| types.ts | 682 | - | TS mirrors of Rust/proto JSON types (85 exports) | dropped: use `civet_client::events` / `civet_proto` types | 1 |
| updates.ts | 111 | 29 | Update status hook (`civet://update`), app_info, check / install | models/updates.rs over `kit::updater` | 7 |
| assets/main.css | 612 | - | Tailwind theme tokens (.dark), terminal host, markdown body, shiki token colours | theme.rs (`kit::theme` palette + Civet tokens: status, terminal, markdown, syntax) | 1 |
| assets/civet-icon.png | (binary) | - | App icon in About window | assets/ via assets.rs | 1 |

#### 1h. Rust desktop `crates/civet-desktop/src/` (1,769 lines)

| File | Lines | Test lines | What it does | Rust destination | Phase |
|---|---|---|---|---|---|
| commands.rs | 1040 | (inline) | 67 `#[tauri::command]` wrappers over HostManager (+4 updater commands registered here); `open_host_file` (download → quarantine → `/usr/bin/open`), URL validators (`is_pull_request_url`, `is_web_url`, `is_local_url`), `open_in_browser`, binary-string decode | dropped (Tauri wrappers); move `open_host_file`/`quarantine`/`is_executable`/URL validators/`open_in_browser` → civet-client (e.g. `civet-client/src/open.rs`) | 1 |
| updater.rs | 334 | - | tauri-plugin-updater checks (launch + every few hours), `civet://update`, app menu (About, Check for Updates, Edit → Paste as File ⇧⌘V), About window, `AppInfo` | `kit::updater` + models/updates.rs; menu → app.rs (GPUI `set_menus`); About → views/about.rs | 7 (About/menu 1) |
| lib.rs | 284 | - | Tauri builder: state dir (`~/.civet`, debug `~/.civet-dev`), logging, client id, `TauriUi` (`UiEvents` → emit + native notification + OSC52 clipboard on main thread), HostManager, wake hooks, detach on reload, shutdown on exit | app.rs + app_state.rs (`AppState` global holding HostManager; `UiEvents` impl that forwards to models on the foreground executor) | 1 |
| main.rs | 6 | - | Calls `civet_desktop::run()` | main.rs | 1 |
| clipboard.rs | 60 | - | AppKit pasteboard write/read on main thread | dropped: GPUI `cx.write_to_clipboard` / `read_from_clipboard` | 4 |
| wake.rs | 45 | - | `NSWorkspaceDidWakeNotification` observer (+ re-exports civet_client::wake) | dropped: `kit::platform::watch` + `civet_client::wake` | 2 |

(civet-client, moved out of civet-desktop unchanged: batch 266, connect 343, error 98, events 554, forwards 456, hosts 2081, linkstate 346, logfile 119, pane 404, predict 702, records 302, wake 161, lib 27.)

---

### 2. Component dependencies (state / lib / other; `ui/*` and react/lucide omitted)

- **AboutWindow**: updates.ts; direct `invoke('write_clipboard')`; asset civet-icon.png
- **AgentLogo**: lib utils · comp ClaudeLogo
- **AgentUsage**: state prefs, usage, store · lib usage, worktree-view, utils · comp AgentLogo
- **ChangesTab**: state store, changes, git-actions · lib change-selection, diff, utils · comp UpdateFromMain, DiffView, IconButton
- **ClaudeLogo**: lib utils
- **CleanupWorktreesDialog**: state store, lifecycle · lib terminal-focus, utils · backend (`CivetError`)
- **ConnectScreen**: state store · lib terminal-focus
- **ConnectionBanner**: state store
- **Dialogs**: state store · lib terminal-focus · `@tauri-apps/plugin-dialog` `open` (folder pick) · comp FolderPathInput
- **DiffView**: state store, changes · lib diff, highlight, utils · backend (`gitDiff` via store backend) · comp chrome, IconButton
- **FileLinkMenu**: state fileops, store · lib terminal-paths · terminal/file-links
- **FileView**: state store, files · lib highlight, markdown · comp chrome, HighlightedText, IconButton, MarkdownView
- **FilesTab**: state store, prefs, files, fileops · lib fuzzy, utils · comp FileView, IconButton
- **FolderPathInput**: state fileops, store · lib folder-complete, utils
- **HighlightedText**: lib highlight
- **HistoryView**: terminal pane-controller, pane-stream, scrollback-pager, terminal-options · `@xterm/xterm`, addon-fit · comp IconButton
- **IconButton**: lib utils
- **MarkdownView**: state files, store · lib highlight, markdown · react-markdown, remark-gfm · comp HighlightedText
- **NewWorktreeDialog**: state store, prefs, templates · lib branch-name, shell-words, worktree-view, terminal-focus, utils · comp chrome
- **PanelResizeHandle**: lib utils
- **PortsTab**: state store, prefs, ports · lib utils · comp IconButton
- **PromptDialog**: state store, prompts · lib prompts, worktree-view, terminal-focus, utils · comp chrome, StatusDot
- **RemoveWorktreeDialog**: state store · lib terminal-focus, worktree-view · comp chrome
- **RightPanel**: state store, prefs, ports · lib worktree-view, utils · comp chrome, IconButton, PanelResizeHandle, FilesTab, ChangesTab (+`ChangesCount`), PortsTab, TitleBar (`RightPanelToggle`)
- **SettingsView**: state store, prefs, templates · lib terminal-focus, utils · comp Sidebar (`HostStateDot`, `hostMeta`), chrome, WorktreeTemplateEditor
- **Sidebar**: state store, prefs, lifecycle, changes, floating, prompts · lib prompts, reorder, worktree-view, window-chrome, terminal-focus, utils · comp chrome, IconButton, PanelResizeHandle, StatusDot, AgentLogo, AgentUsage (`useWorktreeSpend`)
- **SplitLayout**: state store · layout pane-tree · comp TerminalPane
- **StatsView**: state prefs, stats, store · lib stats, worktree-view, utils · comp AgentUsage (`AgentUsagePanel`, `useWorktreeInfos`)
- **StatusBar**: state store · lib worktree-view, terminal-focus · updates.ts · comp chrome, Sidebar (`HostStateDot`, `hostMeta`)
- **StatusDot**: lib worktree-view, utils
- **TerminalFindBar**: terminal pane-controller, find-keys, clipboard-keys · lib utils · `@xterm/addon-search` · comp IconButton
- **TerminalPane**: state store, fileops, prefs · terminal pane-controller, pane-registry, pane-stream · lib worktree-view, utils · comp FileLinkMenu, HistoryView, IconButton, StatusDot, TerminalFindBar
- **TitleBar**: state store · lib worktree-view, window-chrome, terminal-focus, utils · comp chrome, IconButton, StatusDot, AgentLogo, FilesTab (`FileIcon`), Sidebar (`SidebarToggle`), StatsView (`StatsIndicator`)
- **Toasts**: state store · lib utils · sonner · comp StatusDot
- **UpdateFromMain**: state store, lifecycle
- **Workspace**: state store · layout pane-tree · comp chrome, ConnectionBanner, DiffView, FileView, SplitLayout, StatsView
- **WorkspaceDialog**: state floating, store · lib terminal-focus · comp FolderPathInput
- **WorktreeSwitcher**: state store, prefs, prompts · lib switcher, worktree-view, terminal-focus, utils · comp chrome, StatusDot
- **WorktreeTemplateEditor**: state templates, store · lib utils · backend (`CivetError`)
- **chrome**: state store · layout pane-tree · lib worktree-view, utils
- **App.tsx**: state store, ports, stats, prompts, usage · lib file-drop, paste-as-file · layout pane-tree · all top-level dialogs/views

Cross-phase extractions (do in phase 1 so later views don't depend backwards): `HostStateDot`/`hostMeta`/`SidebarToggle` (Sidebar), `FileIcon` (FilesTab), `StatsIndicator` (StatsView, stub), `RightPanelToggle` (TitleBar), `useWorktreeSpend` (AgentUsage, phase 3 or stub), `useWorktreeTabs`/`useWorktreeInfo` (chrome) → views/chrome.rs + models/workspaces.rs.

State → state deps (for model ordering): store ← prefs, saved-hosts, lib/agent-status, lib/worktree-view, lib/shell-words, layout/pane-tree · files ← prefs, store · fileops ← files, store · floating ← files, fileops, store · changes ← store · git-actions ← store, changes · lifecycle ← store, changes, git-actions · ports ← prefs, store · prompts ← fileops, store, lib/prompts · stats ← fileops, prefs, store, lib/stats · templates ← fileops, prefs, store · usage ← fileops, prefs, store.

---

### 3. Persisted data (must carry over)

#### WebView localStorage (the only UI persistence; no sessionStorage / IndexedDB use)

| Key | Owner | JSON shape |
|---|---|---|
| `civet.hosts.v1` | state/saved-hosts.ts | `SavedHost[]` = `[{ hostId: string, target: {kind:"ssh", destination: string, port?: number\|null, extraArgs?: string[]} \| {kind:"local"}, transport: "auto"\|"quic"\|"ssh" }]`; entries without `hostId`/`target` are dropped on load. Added on successful connect, removed on disconnect. |
| `civet.prefs.v1` | state/prefs.ts | Whole `Prefs` object, merged over defaults on load (`rightTab` not in files/changes/branch/ports → default `branch`). Fields: `worktreeLabel` "task"\|"branch"; `sidebarTabs` "selected"\|"all"\|"none"; `recentCount` num (5); `agentCommand` ("claude"); `codexCommand` ("codex"); `confirmCloseRunning` bool; `createSteps` `{ "<hostId>\0<repoId>": [{kind:"agent"\|"codex"\|"terminal", cmd}] }`; `prediction` "auto"\|"off"; `archivedWorktrees` `{wsKey: true}`; `clearedLabels` `{wsKey: {branch: string\|null, task: string\|null}}`; `hostOrder` string[]; `repoOrder` `{hostId: repoId[]}`; `collapsedHosts` `{hostId: true}`; `collapsedRepos` `{wtKey: true}`; `sidebarWidth` (260, 200–480); `rightPanelWidth` (360, 280–800); `sidebarOpen` / `rightPanelOpen` bool\|null; `rightTab`; `pinnedForwards` `{hostId: [{remote, local}]}`; `expandedDirs` `{wsKey: string[]}`; `showIgnoredFiles`; `pasteAsFileTipShown`; `showHostStats`; `hostStatsSparkline`; `sidebarSpend` (bools). Keys `wsKey`/`wtKey` = `` `${hostId}\u0000${id}` `` (NUL separator). |

Where it lives (macOS WKWebView, verified on this machine):
- Release app (identifier `dev.civet.desktop` in tauri.conf.json, origin `tauri://localhost`):
  `~/Library/WebKit/dev.civet.desktop/WebsiteData/Default/<salt>/<salt>/LocalStorage/localstorage.sqlite3` (+ `-wal`, `-shm`).
  Schema `ItemTable(key TEXT UNIQUE, value BLOB)`; values are **UTF-16LE** blobs. Here: keys `civet.hosts.v1` (306 B) and `civet.prefs.v1` (9110 B). Note the live data is mostly in the `-wal` (1.7 MB vs 24 KB main) — copy all three files before reading.
- Dev builds (`tauri dev`, origin `http://localhost:1420`) use `~/Library/WebKit/civet-desktop/WebsiteData/Default/<salt>/<salt>/LocalStorage/…` (binary name, not the identifier).
- Ready-made reader: Boa's `dbclient/crates/boa-core/src/state/local_storage.rs` (`find_local_storage_db` picks the newest salt dir, `read_items` copies db+wal+shm to a temp dir, decodes UTF-16LE; rusqlite). Boa's pattern: import once into its own JSON files, leave a `.localstorage-imported` marker.

#### Not persisted in the UI today
Tabs / split layouts per worktree, active worktree, MRU / `seen`, `unread`, `dismissedUpgrades`, toasts, window size/position (no tauri window-state plugin; window always opens 1280×820, min 720×480). Panes themselves live on the daemons and are re-listed on connect.

#### Rust-side files (state dir = `$CIVET_STATE_DIR`, else `~/.civet` release / `~/.civet-dev` debug; civetd::paths)
- `client-id-desktop` (civetd::paths::DESKTOP_CLIENT_ID_FILE): the desktop client's ClientId. Two apps with the same id replace each other's sessions, so during the port the GPUI app used `client-id-gpui`; it switched to `client-id-desktop` at the cut-over (see [Layout](#layout)).
- `logs/civet-desktop.log` (+ `.1` rotation) via civet-client logfile.rs; the GPUI app wrote `logs/civet-app.log` during the port and writes `logs/civet-desktop.log` since the cut-over.
- Daemon-side state in the same dir (`civetd.lock`, `daemon.json`, `civetd.sock`, `bin/`, `ssh/`, `dist/`) belongs to civetd/connect.rs, unchanged.
- Saved hosts and prefs are **not** in the state dir today; suggest `~/.civet/desktop/hosts.json` + `prefs.json` (or alongside `client-id-desktop`) with a one-time import from WebKit.

---

### 4. Tauri commands and events

#### Commands (commands.rs `generate_handler!`, 67 + 4 updater) → backend.ts method → callers

| Command | Called from |
|---|---|
| connect_host, reconnect_host, restart_daemon, disconnect_host, list_hosts, notify_network_change | state/store.ts |
| daemon_info, ping, set_agent_status | in backend.ts, **no UI caller** |
| pull_request_detail, create_pull_request | registered, **not in backend.ts** (unused) |
| list_repos, add_repo, remove_repo | state/store.ts |
| create_workspace, set_workspace_roots | state/floating.ts |
| list_dirs | components/FolderPathInput.tsx |
| host_stats | state/stats.ts |
| agent_usage | state/usage.ts |
| prepare_file_drop | lib/file-drop.ts |
| upload_file | terminal/pane-controller.ts (image paste / drop upload) |
| list_worktrees, list_pull_requests, create_worktree, setup_worktree, remove_worktree | state/store.ts |
| git_status, git_branch | state/changes.ts |
| git_diff | components/DiffView.tsx |
| git_action | state/git-actions.ts |
| worktree_lifecycle | state/lifecycle.ts, components/CleanupWorktreesDialog.tsx |
| update_worktree | state/lifecycle.ts |
| worktree_template, set_worktree_template | state/templates.ts |
| list_files, read_file, list_all_files | state/files.ts |
| file_op, upload_to_worktree, download_file, open_host_file | state/fileops.ts (download_file also uses plugin-dialog `save`) |
| stat_host_file | components/TerminalPane.tsx (file links) |
| list_panes, spawn_pane, launch_agent, kill_pane | state/store.ts |
| attach_pane (+ binary Channel), detach_pane, resize_pane, fetch_scrollback, write_input_binary, read_clipboard | terminal/pane-controller.ts |
| write_input | terminal/pane-controller.ts (via input-queue), state/store.ts |
| send_prompt, queue_prompt, edit_queued_prompt, cancel_queued_prompt, list_queued_prompts | state/prompts.ts |
| set_prediction | state/store.ts (on prefs change) |
| write_clipboard | terminal/pane-controller.ts, components/FileLinkMenu.tsx, components/AboutWindow.tsx (direct invoke) |
| list_ports, forward_port, stop_forward, list_forwards, open_local_url | state/ports.ts |
| open_pull_request | state/store.ts |
| open_web_url | components/MarkdownView.tsx, components/TerminalPane.tsx |
| app_info, check_for_updates, update_status, install_update (updater.rs) | updates.ts → AboutWindow.tsx, StatusBar.tsx |

#### Events

| Event | Emitted by | Listened in |
|---|---|---|
| `civet://host-state` (EV_HOST_STATE) | civet-client via TauriUi | state/store.ts `onHostState` (→ ConnectionBanner, Sidebar, StatusBar) |
| `civet://bootstrap-progress` (EV_BOOTSTRAP_PROGRESS) | civet-client | state/store.ts (→ ConnectScreen) |
| `civet://daemon-event` (EV_DAEMON_EVENT) | civet-client | state/store.ts, state/prompts.ts |
| `civet://agent-attention` (EV_AGENT_ATTENTION) | civet-client (+ native notification via `UiEvents::notify`) | state/store.ts (unread + attention toast) |
| `civet://clipboard` (EV_CLIPBOARD) | lib.rs after OSC 52 write | state/store.ts (toast) |
| `civet://ports` (EV_PORTS), `civet://forwards` (EV_FORWARDS) | civet-client | state/ports.ts |
| `civet://update` (updater.rs EV_UPDATE) | updater.rs | updates.ts (AboutWindow, StatusBar) |
| `civet://paste-as-file` (updater.rs EV_PASTE_AS_FILE, menu ⇧⌘V) | updater.rs menu | lib/paste-as-file.ts |
| Tauri webview drag-drop (`onDragDropEvent`) | Tauri | lib/file-drop.ts |
| per-pane binary Channel (`attach_pane` onOutput) | civet-client pane.rs | terminal/pane-controller.ts |

In GPUI all of these become calls into models from a `UiEvents` impl (`app_state.rs`) dispatched to the foreground (`cx.spawn` / channel), and `window.on_drop::<ExternalPaths>` for drops.

---

### 5. Third-party npm UI dependencies → GPUI replacement

gpui-component **0.11.0** (crates.io, `~/.cargo/registry/.../gpui-component-0.11.0/src`) modules: accordion, alert, badge, breadcrumb, button (Button, ButtonGroup, DropdownButton, Toggle), chart (area/bar/line/pie/…), checkbox, clipboard, collapsible, combobox, command (palette), description_list, **dialog** (Dialog, AlertDialog), **diff** (read-only virtualized patch view + parser), dock, form, **highlighter** (tree-sitter / syntect backends, feature-gated), hover_card, **input** (Input, textarea, number, otp, search), kbd, label, link, **list** / virtual_list, **menu** (PopupMenu, DropdownMenu, ContextMenu, app_menu_bar), native_menu, notification, pagination, plot, **popover**, progress, radio, resizable, **scroll**, searchable_list, **select**, separator, **setting** (settings pages), sheet, sidebar, skeleton, slider, **spinner**, status_bar, **switch**, **tab**, table, tag, **text** (TextView: markdown + html), theme, title_bar, toolbar, **tooltip**, **tree**. kit (`sharithg1/kit` @185ba5d) adds: theme (main.css palette, Geist fonts), chrome (icon, tooltip, icon_button, menu_row, status_dot, kbd, WindowDrag, traffic-lights inset), checkbox, toasts, panel_resize, platform (wake/network watch, terminate hook), updater, dev.

| npm dep (version) | Used for | GPUI port needs |
|---|---|---|
| react, react-dom (19.2) | everything | GPUI views/entities |
| zustand (5) | state/* stores | GPUI `Entity<T>` models + `AppState` global; observe/notify |
| @tauri-apps/api (2.12) | invoke, Channel, listen, isTauri, window label, webview drag-drop | direct `HostManager` calls; `UiEvents` bridge; `ExternalPaths` drop |
| @tauri-apps/plugin-dialog (2.7) | folder picker (Add project, Dialogs.tsx), save dialog (backend `downloadFile`) | GPUI `cx.prompt_for_paths` / `cx.prompt_for_new_path` |
| @xterm/xterm 6.1-beta + addon-fit, addon-search, addon-unicode11, addon-webgl | terminal rendering, fit, find, wide chars, GPU | custom terminal element in `terminal/` over civet-term mirror: cols/rows from bounds ÷ cell size (fit); own search over grid+scrollback (search); unicode-width (unicode11); n/a (webgl). Also: selection, mouse reporting, IME, key → VT encoding, cursor, links: all new |
| lucide-react (0.577) | ~45 icons: Activity, AlertTriangle/TriangleAlert, ArrowDownToLine, ArrowLeft/Right, ArrowRightLeft, Brush, CaseSensitive, Check, ChevronDown/Right/Up, CircleIcon, Code, Columns2, Copy, CornerDownLeft, Diff, Download, ExternalLink, Eye, FileText, Folder, FolderGit2, GitBranch, GitBranchPlus, GitMerge, History, ImageIcon, Keyboard, Laptop, Loader2, Pin, Plus, Regex, RotateCw, Rows2, Search, Server, Settings, WholeWord, XIcon | `gpui_kit_assets::IconName` (full Lucide 1.43 catalog, 1,818 icons) via `kit::chrome::icon`; renamed ones (Loader2 → LoaderCircle, AlertTriangle → TriangleAlert) map by Lucide 1.x name |
| radix-ui (1.8) via shadcn `components/ui` | AlertDialog, Checkbox, ContextMenu, Dialog, DropdownMenu, Label, Popover, ScrollArea (unused), Select, Slot, Switch, Toggle, ToggleGroup (unused), Tooltip | gpui-component Dialog/AlertDialog, Checkbox (kit::checkbox), ContextMenu, DropdownMenu/PopupMenu, Label, Popover, Select, Switch, button::Toggle, Tooltip (kit::chrome::tooltip) |
| class-variance-authority, clsx, tailwind-merge, tailwindcss 4, tw-animate-css | styling | dropped: GPUI style builders + `kit::theme` / theme.rs |
| sonner (2) | toasts | `kit::toasts` (`Toasts` model + `ToastsView`; keyed replace, TTL, max 5, actions) |
| react-markdown 10 + remark-gfm 4 | MarkdownView (GFM tables, task lists, strikethrough, autolinks; custom link + code renderers) | gpui-component `text::TextView::markdown` (markdown crate, non-optional; tables, task lists); link routing and fenced-code highlighting via its plugin hooks (`MarkdownPlugin` / `TextViewPlugin`) — verify custom link click handling |
| shiki 4.5 (JS regex engine, github-light/dark-default, 48 grammars: c cpp csharp css dart diff docker elixir fish go graphql haskell hcl html ini java javascript json json5 jsonc jsx kotlin less lua make markdown nix php powershell proto python ruby rust scala scss shellscript sql svelte swift terraform toml tsx typescript vue xml yaml zig) | FileView, DiffView, MarkdownView code | gpui-component `highlighter`: feature `syntect` (two-face extended syntaxes; broadest coverage, recommended) or per-language `tree-sitter-*` features (~35; lacks dart, docker, fish, haskell, hcl/terraform, ini, less, scss, nix, powershell, vue, xml). Boa builds gpui-component with `default-features = false`, so enable explicitly |
| @fontsource-variable/geist, geist-mono | fonts | `kit::assets::load_fonts` (Geist / Geist Mono TTFs) |
| (no chart lib) | StatsView sparkline (3 inline SVG shapes), AgentUsage bars (divs) | GPUI `canvas` + `PathBuilder`, or gpui-component `chart` (Line/Area/Bar) |

Other GPUI equivalents to note: native notifications (tauri-plugin-notification, `UiEvents::notify`) have no GPUI API → needs a macOS notification crate or objc2 `UNUserNotificationCenter` (phase 7); app menu (updater.rs) → GPUI `cx.set_menus` with actions; About window → second GPUI window (`Root(AboutView)`), like Boa.

---

### 6. Totals

| Area | Files | Lines | Test lines |
|---|---|---|---|
| components/ | 40 | 10,992 | 0 |
| components/ui/ | 19 | 1,468 | 0 |
| state/ | 14 | 4,547 | 2,651 |
| lib/ | 21 | 2,004 | 1,251 |
| terminal/ (incl. records.fixture.json 61) | 17 | 1,797 | 1,263 |
| layout/ | 1 | 75 | 25 |
| top-level (App, main, backend, backend.mock, civet, types, updates, main.css) | 8 | 5,485 | 1,113 |
| **UI total** | **120** | **26,368** | **6,303** |
| Rust `crates/civet-desktop/src` | 6 | 1,769 | (inline) |

Of the UI total, clearly dropped rather than ported: components/ui 1,468 + backend.mock 3,079 + backend 726 + types 682 + civet 5 + frame-batcher/webgl/decoration-leak 254 + utils/window-chrome/terminal-focus 100 ≈ **6,300 lines**; IconButton/StatusDot/PanelResizeHandle/Toasts (281) are replaced by kit. Real port surface ≈ 20k TS lines, of which the terminal (pane-controller + xterm replacement) is the largest net-new piece.

Per phase (non-test TS lines actually ported, by the Phase column; dropped files excluded): 1 ≈ 3,140 (components 1,765 + App/main/main.css 882 + prefs 202 + worktree-view 290) · 2 = 315 (+ hosts part of store.ts) · 3 ≈ 3,200 (components 2,706 + floating 82 + libs 415) · 4 ≈ 2,900 (components 982 + terminal 1,543 non-dropped + pane-tree 75 + libs 304) · 5 ≈ 5,110 (components 3,289 + state 1,328 + libs 495) · 6 ≈ 3,430 (components 1,976 + state 1,031 + libs 426) · 7 = 445 (updates.ts 111 + updater.rs 334) · store.ts 1,863 spread over 1–4.

## Release and cut-over

Phase 7. The release workflow builds the GPUI app (`scripts/bundle.sh`,
job `app` in `release.yml`) with everything an installed Tauri build checks
kept the same, so the first GPUI release is also the bridge: Tauri installs
update into it through their own updater, then it keeps updating itself with
`kit::updater` from the same feed. See `docs/RELEASING.md` for the pipeline.

**What must not change** (the Tauri updater, tauri-plugin-updater 2.14.0 as
shipped in 0.8.2, swaps the bundle in place, then tauri 2.12's restart runs
`open -n <bundle>`, falling back to `CFBundleExecutable`):

| | Value | Where |
|---|---|---|
| Bundle | `Civet.app` (first component of the tarball's paths is dropped; the rest replaces the installed bundle) | `scripts/bundle.sh` |
| Bundle id | `dev.civet.desktop` | `crates/civet-app/bundle/Info.plist`, `bundle::BUNDLE_ID` |
| Executable | `Contents/MacOS/civet-desktop` | same, `bundle::EXECUTABLE` |
| Version | newer than the installed one (> 0.8.2), signed into the `.sig` (`--app-version`) | root `Cargo.toml` |
| Updater key | key id 44AE40B86E006ADB, secrets `TAURI_SIGNING_PRIVATE_KEY(_PASSWORD)` | `updater::PRODUCTION_PUBKEY` (a test checks it equals `tauri.conf.json`'s while that exists) |
| Feed | `releases/latest/download/latest.json`, keys `darwin-aarch64` / `darwin-x86_64`, asset names `Civet_<v>_macos-<arch>.app.tar.gz` | `scripts/latest-json.sh` |
| Tarball | gzip tar, no AppleDouble `._*` entries, no xattrs | `scripts/bundle.sh` checks it |

The updater tests read the published 0.8.2 `latest.json` and (opt-in,
`CIVET_TEST_TAURI_BUNDLE`) verify and unpack the real 0.8.2 tarball against
the production key.

**Cutting the bridge release:**

1. Wire the app (the brief's "exact wiring"): `crate::updater::init(cx)` and
   `crate::notifications::init(cx)` at launch,
   `Client::ssh_connector(&state_dir, crate::bundle::resource_dir().as_deref())`,
   `UiEvent::Notify` → `crate::notifications::show`, the status-bar pill and
   About window on `updater::updates(cx)`, the menu's Check for Updates….
   `scripts/bundle.sh` refuses a build without the updater linked in.
2. Delete `crates/civet-desktop` (and its `ci.yml` job and `--exclude`s;
   `crates/civet-client/tests/local_civetd.rs` still names its `civet-dist`).
   `check-version.sh` and `release.sh` then only look at `Cargo.toml`.
3. Cut release → **minor** (0.8.2 → 0.9.0): any version above the installed
   one works, a minor marks the switch. Same secrets as today; nothing to add.
4. Signing: today's releases are ad-hoc (`ALLOW_UNSIGNED_RELEASES`). The
   bridge works either way (the Tauri updater checks only the minisign
   signature), but going from ad-hoc to Developer ID changes the app's
   designated requirement, so macOS may ask again for permissions it had
   granted (folder access, Local Network). Do that switch in its own release,
   not in the bridge: the checklist and what users see are in
   `docs/RELEASING.md` ("Switching to Developer ID", "What changes for
   installed apps").

**Rehearsed locally** (hidden, throwaway key, scratch copies):

- `scripts/rehearse-update.sh`: GPUI 0.8.2 refuses a tampered 0.8.3
  ("the update's signature is not valid"), then downloads, verifies and
  installs the real one, relaunches from the swapped bundle and finds itself
  up to date; `codesign --verify --strict` passes on the swapped bundle.
- `scripts/rehearse-bridge.sh <Tauri 0.8.2 Civet.app>`: tauri-plugin-updater
  2.14.0 installs GPUI 0.8.3 over a copy of the real 0.8.2 app; the result
  has the right version, id and executable, a valid signature, no leftovers,
  and runs (hidden) from the swapped bundle.

**Check by hand on the first release** (not covered by the rehearsals):

- An installed Tauri 0.8.2 shows "Restart to update" for it, and the restart
  (`open -n`) brings up the GPUI app with the same sessions reattached.
- The GPUI app's own "Restart to update" on the next release (release builds
  relaunch with `open -n`, which takes focus; the rehearsals start the
  swapped executable directly to stay hidden).
- A native notification: shown only while no Civet window is focused, its
  click brings Civet forward; check its title, body and icon.
- DMG: opens, `Civet.app` + Applications link (plain layout, no custom
  window layout).
- Signed builds: `spctl -a -vv` and `codesign -dv --verbose=4` on the
  installed app, `xcrun stapler validate`, and an update from the last
  ad-hoc build (`docs/RELEASING.md`, "Switching to Developer ID", step 9).
