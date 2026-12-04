# Parity: settings, Send prompt, host stats, agent usage

Area: screens 38, 39, 40, 43 and 48–53, compared against
`docs/ui-review/tauri/screenshots/NN-name.png` (main worktree, gitignored).
The fresh GPUI shots are in `docs/ui-review/gpui/` under the same names
(1400×900 logical, 2800×1800 pixels).

## How the shots were taken

- Fixtures: `scripts/gpui-dev-fixtures.sh` with a scratch state dir. I added
  extra panes over civet-cli:
  - a Codex "shell" in the fix worktree;
  - Claude and Codex panes in `feature/tabs`.
- The demo repo got a `.civet/worktree.toml` with setup, copy, agent and
  prompt.
- Every run was hidden (`CIVET_DEV_BACKGROUND=1`) and driven by a
  `CIVET_DEV_INPUT` command file.
- Agent usage (39, 40) needs session logs. The daemon reads them from
  `$CLAUDE_CONFIG_DIR/projects` and `$CODEX_HOME/sessions`. I pointed both at
  generated fake logs in the scratch dir, so no real user logs were read:
  - 14 Claude sessions over 16 days across four models, one of them
    unpriced;
  - one Codex thread.
- **Screen 40 (scrolled):** the kit input driver has no scroll command. A
  `dev-hooks`-only env var does it instead: `CIVET_DEV_STATS_SCROLL=bottom`
  makes the stats view call `ScrollHandle::scroll_to_bottom()` on render
  (`views/stats.rs`, 9343277). It isn't compiled into release builds.
- **Hidden windows draw no frames by themselves.** An async change, like a
  template loading after a dialog opened, shows up only after the next input
  event. Put a `move` before `shot` when a shot waits on async data.
- Data differs from the references: here it's the local host and the demo
  repo; the references use devbox/mock and civet/orca. That is expected and
  not listed below.

## Integration checks

- **Sidebar Send prompt → dialog with preselection: works.**
  - The nav item and ⇧⌘B open it on the active worktree's agents ("2 of 4
    agents").
  - ⌘-click picks are covered by `models::prompts` and the sidebar test
    `cmd_click_picks_worktrees_for_send_prompt`.
- **Queued prompts under agent tabs: works.** A prompt sent "When done" to
  two agents shows as "Claude 1 · Run the tests a…" and "Codex 1 · Run the
  tests a…" rows, with the queue icon, under the worktree in the sidebar.
  The "Queued for 2 agents" toast shows too.
- **Templates feed New worktree: fixed** (aa8f25a). The template loads on
  the dialog's first ask, but the dialog only re-rendered when the store
  changed and never re-read it. Opened before the load (always, the first
  time), it kept the plain defaults. It now re-reads the template when the
  store changes and fills steps and task unless the user edited them, as the
  TS effect on `template` does.
  - New test:
    `a_template_that_lands_after_new_worktree_opens_fills_its_steps_and_task`
    fails without the fix.
  - Verified live: the task prefills with "Read CONTRIBUTING.md before you
    start." and the agent step with the template's command.
- **Title-bar stats indicator: works.** It shows in the title bar, and
  clicking it opens the stats view (39).

## 38-host-status-popover

**matches:**
- Host header with state dot, name and state text.
- Details rows: address, transport, RTT and daemon version.
- Button row; width, radius, border and shadow.
- Trigger in the status bar.

**fixed** (41a33aa, `views/status_bar.rs`, popover only):
- Popover sits 6 px off its trigger (`sideOffset`), as the TS does.
- Details line height is 18 px (`leading-normal`); it was tighter.
- Buttons are the TS's soft outlined buttons:
  - 28 px tall with an `input` border and `card` background;
  - `soft` text that turns `body` on hover over `hover_strong`.

  They were gpui-component's default buttons.
- The trigger's host dot is dashed when the host is disconnected.

**left:**
- Button focus ring: shell agent's cross-cutting focus rings. Low.

## 39-host-stats

**matches:**
- Header line (host, uptime, load, cores, memory).
- CPU chart and per-core bars.
- Memory and swap meters.
- Network and disk I/O sparklines, the disks list.
- By-worktree table with group rows, agent labels and "this worktree".
- "Other processes" row.
- The Agent usage card starts below.

**fixed** (9343277):
- A process group's chevron turns 90° when it opens (`Icon::rotate`), as
  the TS rotates it. It swapped between two icons before.

**left:**
- Sparklines start empty and fill as samples arrive. The references come
  from a mock with a full history. Expected, not a bug.
- Geist Mono figures look slightly heavier than in WebKit (text
  rendering). Low.

## 40-host-stats-bottom

**matches:**
- Agent usage card:
  - "Estimates at list prices" link;
  - Today / 7 days / 30 days tiles;
  - per-day bars with the max label and date range;
  - the unpriced-tokens note.
- By project and By worktree tables, with "Outside projects/worktrees" and
  "this worktree".
- Recent sessions with agent icons, model, spend, tokens and age, and the
  "and N more" footer.

**fixed** (9343277):
- A long model name ends in "…", as the TS truncates the cell. It was
  clipped mid-glyph: label and "+N" were separate children of a flex row.
  The cell is now one `StyledText` with "+N" highlighted in `dim`.
- The scroll hook for this shot (see above).

**left:**
- Bar colour and heights follow the data. Nothing structural left.

## 43-send-prompt

**matches:**
- Title, the prompt textarea and its placeholder.
- Host / project / worktree tree with group headers and counts.
- Pane rows with agent icons and status.
- "Now / When done" chips, the "N of M agents" footer, Cancel / Send.

**fixed** (1da4178):
- Checkboxes are 13 px with a 3 px radius, drawn locally (`fn check`):
  - checked is a filled `body` box with a `background` check;
  - mixed is radix's indeterminate: an unfilled `input` box with a check
    in the label's colour (`quiet` on group headers).

  gpui-component has `.indeterminate()`, but it draws a filled box with a
  dash, which isn't what radix shows.
- The prompt box border turns `border_strong` while focused.
- Unreachable hosts' dots are dashed (`border_dashed()`).

**left:**
- **Disabled primary button (Send with no text):** GPUI shows a dark grey
  button; the TS uses the primary white at 50% opacity. This comes from
  gpui-component's theme and is cross-cutting: shell agent. Medium.
- Textarea placeholder is `quiet`; the TS uses `text-faint`, a touch
  dimmer. Low.

## 48-settings-general

**matches:**
- Settings sidebar (Back, search, nav with icons and active state).
- Section titles and descriptions.
- Blocks with hairline dividers, label/description pairs.
- Switches, select triggers and number inputs.

**fixed** (65b566b):
- Select triggers are 36 px tall. select.tsx's `data-[size=default]:h-9`
  wins over the `h-7` class, so the TS renders 36 px; they were 28 px.
- The settings root occludes the sidebar under it. The sidebar's hover
  states and its "Click to collapse, drag to reorder" tooltip leaked
  through the settings page. Verified by screenshot; there is no automated
  test, because hover and tooltips aren't observable from tests without
  crate-private gpui APIs.

**left:**
- Focus rings on inputs and switches: shell agent. Low.

## 49-settings-hosts

**matches:**
- Page copy.
- Host block: state dot, name, and the mono line "local · connected ·
  RTT · QUIC · civetd version".
- "Restart daemon…", "Add project…" and "Disconnect" buttons.
- "Connect a host…" below.
- "Changes save automatically" footer.

**fixed** (65b566b):
- A disconnected host's dot is dashed (`border_dashed()`), as the TS's
  idle/unreachable dot.

**left:**
- Button focus rings: shell agent. Low.

## 50-settings-projects

**matches:**
- Project block with tile, name, host, path, "default steps" and
  "Worktree setup…" / "Stop tracking…".
- Description copy.

**fixed:** none needed beyond the shared select and occlusion fixes in
65b566b.

**left:** nothing.

## 51-settings-worktree-setup

**matches:**
- Expanded template editor:
  - intro copy with `civet handoff` and the repository file path;
  - Setup script, Copy, Agent command and First prompt fields, with the
    file's values greyed as placeholders;
  - help lines;
  - Save / Revert disabled until edited.

**fixed:** none needed.

**left:**
- Disabled Save / Revert use the same disabled-button treatment as 43: shell
  agent. Low.

## 52-settings-keyboard

**matches:**
- Intro copy.
- One block of action rows with hairline dividers and right-aligned mono
  key labels, including the "/" and "…" separators.
- Same actions and order as the TS.

**fixed** (65b566b):
- The sidebar tooltip that leaked over the Keyboard nav item, through the
  occlusion fix above.

**left:**
- Tooltip styling: shell agent. Low.

## 53-settings-search

**matches:**
- Search field with the query ("agent").
- The page keeps only the matching blocks under their section titles
  (Worktree names, Confirm before closing a running agent, Agent spend in
  the sidebar).
- Nav stays as is.

**fixed:** none needed.

**left:** nothing.

## Shared files touched

- `views/status_bar.rs`: popover only (offset, details line height, button
  style) plus the dashed trigger dot. 41a33aa.
- `views/new_worktree_dialog.rs`: template sync when it loads after the
  dialog opens. aa8f25a.

## Not mine, noted

- kit's `status_dot` Disc kind can't be dashed for everyone without a kit
  change. I dashed it locally in my views. The sidebar, the title bar and
  `chrome.rs`'s `host_state_dot` users still draw it solid.
