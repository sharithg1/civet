# Parity audit: civet-app (GPUI) against the Tauri app

The GPUI app (`crates/civet-app`) was compared screen by screen with the
Tauri app it replaced, after every phase was merged. The detailed findings,
with the commits that fixed them, are per area:

- [shell, terminal and shared chrome](parity/shell.md)
- [sidebar, worktree switcher, project and worktree dialogs](parity/sidebar.md)
- [right panel: Files, file view, Changes, Branch, diffs, Ports, Clean up](parity/panel.md)
- [settings, Send prompt, host stats, agent usage](parity/settings.md)

This page is the summary as of the merge of all four passes. Some "left"
items in the area files were fixed later by another area's pass (tooltips,
danger buttons, focus rings, disabled buttons, confirm button sizes, the
diff tab's load); they are marked fixed here.

## How it was checked

- **References:** the Tauri UI against its mock backend, 1400×900 at 2×
  (`docs/ui-review/tauri/screenshots/`, gitignored; the screen list is in
  its `README.md`).
- **GPUI shots:** hidden runs (`CIVET_DEV_BACKGROUND=1`) at 1400×900 on
  scratch fixtures (`scripts/gpui-dev-fixtures.sh`), driven with
  `CIVET_DEV_INPUT`, saved under the same names in `docs/ui-review/gpui/`.
- The data differs (mock hosts and repos against a local daemon and a
  fixture repo): structure, sizes, spacing, colours, copy, icons and states
  were compared, not data.
- Every bug found was fixed with a test that fails without the fix.

## Cross-cutting findings

- **rem is 13 px.** gpui-component's `Root` sets rem to the theme font
  size, so rem helpers and gpui-component's own sizes came out at 13/16 of
  Tailwind's. Every area now uses explicit px.
- **gpui-component's medium Button and Input are 26 px**; the TS's are 30
  (dialog buttons) and 36 (default). The shell uses `chrome::ts_button` /
  `ts_input`, dialogs `dialogs::md_button`, and the areas above pin their
  heights. A view not covered by the four passes may still use the 26 px
  defaults.
- **Dashed borders exist** (`Styled::border_dashed()`); notes, the
  disconnected status dot, "+ Add step" and drop targets now use them as
  the TS does.
- **Shared chrome** now matches: light tooltips centred on their trigger
  with an arrow (none over an open menu), solid red danger buttons,
  disabled buttons at 50%, a 1 px focus border.
- **Hidden windows draw no frames by themselves.** Views that started
  loading only when drawn (Files, the diff tab, the file view, the git
  panels) now start from model observers, so hidden runs and the first
  frame of a visible window show data, not "Loading…".

## Screens

Match: same structure, sizes and states as the reference. Fixed: differed,
now matches (see the area file). Partial: what's left is listed below.

| Screen | Status |
|---|---|
| 01 connect, empty | Fixed (36 px fields, disabled Connect). Low: unchecked switch thumb |
| 02 connect, error | Match |
| 03 main, no tabs | Match |
| 04 sidebar | Fixed (insets, width, gaps) |
| 05 sidebar row hover | Match (spend not seen: no usage data in the fixture) |
| 06 tooltip | Fixed (shared tooltip) |
| 07 project context menu | Fixed (no tooltip over it, disabled items dimmed) |
| 08 host actions menu | Fixed. Low: button stays highlighted while open |
| 09 project collapsed | Match |
| 10 agent tab | Match |
| 11 worktree actions menu | Fixed (icon rows). Low: menu offset |
| 12 terminal tab | Match |
| 13 terminal find | Match |
| 14 split panes | Match |
| 15 Codex tab | Match |
| 16 terminal history | Match |
| 17, 18 worktree switcher | Fixed (input inset) |
| 19 Files | Match |
| 20 Markdown preview | Partial (medium): heading spacing, table sizing |
| 21 Markdown source | Match. Low: URL wrap point |
| 22 code file | Match (highlighting matched to Shiki) |
| 23 file context menu | Match. Low: separator spacing |
| 24 folder expanded | Match |
| 25 Changes | Match (commit box to the pixel) |
| 26 Changes row hover | Match |
| 27 diff | Match |
| 28 git actions menu | Match. Low: separators, offset |
| 29 commit message | Match |
| 31 Branch with PR | Match; the PR block needs a GitHub remote (not shot) |
| 32 Ports | Partial: local host only (forward controls need a remote; covered by tests) |
| 33 Branch, default checkout | Match |
| 34 conflict | Match |
| 35 agent needs input | Match |
| 36 terminal-only worktree | Match |
| 37 folder project | Match |
| 38 host status popover | Fixed |
| 39, 40 host stats | Fixed (chevron, ellipsis) |
| 41, 42 New worktree | Fixed (template loading bug, field sizes, dashed step). Low: underline style |
| 43 Send prompt | Fixed (checkboxes, mixed state, focus border) |
| 44 Add project | Fixed (field and button heights) |
| 45 Clean up worktrees | Match; populated list covered by tests (fixture has no merged branch) |
| 46 remove worktree | Fixed (solid danger button) |
| 47 remove project | Fixed (confirm button size) |
| 48–53 settings | Fixed or match (sidebar hover leaking through, select heights, dashed dots) |
| 54, 55 panels hidden | Match |
| 56 narrow window | Match |
| 57, 58 connection dropped / reconnected | Match. Low: title bar + not dimmed while reconnecting |
| 59 toast | Match |
| 60 daemon upgrade | Not shot (medium): needs an older civetd or a version hook |
| 61 old daemon, no git | Not shot live (medium); the Changes part is covered by `an_old_daemon_gets_a_note_and_no_controls` |
| 62 About | Match. Low: dev builds have no build date |

(There is no screen 30: the Tauri catalog has none.)

## Open items

**Medium**

- Markdown preview: about 10 px less space under h1/h2, and tables span
  the full width (Tauri sizes them to their content, centres `th`, stripes
  rows). Both are gpui-component `TextView` limits.
- Screens 60 and 61 were not seen live. A dev hook that fakes the
  daemon's version would let them be shot.
- Views outside the four passes may still use gpui-component's 26 px
  default Button / Input.

**Low**

- Menus: separators about 6 px (TS 9); menus open about 1 px closer to
  their trigger; gpui-component has no API for either.
- Line wrapping breaks long URLs and paths after `/` (Tauri: before `(` /
  `break-all`).
- Markdown preview: links always underlined, checkbox and bullet styles.
- The unchecked switch thumb is dark (gpui-component has one thumb colour).
- The title bar's + isn't dimmed while reconnecting.
- New worktree: the branch field's underline is dashed, not dotted; a
  project's template is cached until restart or a save in Settings.
- Glyphs render a little heavier than WebKit's.

**Not checkable here**

- Needs a visible run (ask first): native chrome (traffic lights, menu
  bar, native dialogs), notifications and their clicks, relaunch after an
  update, the DMG, on-glass latency.
- Needs a remote host or GitHub: the PR block, remote port forwarding.

## Wishes for kit / gpui-component

- PopupMenu separator spacing and an offset from the trigger.
- TextView: heading margins in scrollable mode, content-sized tables,
  hover-only link underline, checkbox and bullet styles.
- A line wrapper that can break before punctuation / anywhere.
- `kit::chrome::status_dot` with a dashed state; a switch thumb colour per
  state; a scroll command in `kit::dev::input`.
