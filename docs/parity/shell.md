# Parity: the shell

The connect screen, the title bar and tabs, the terminal panes, the status
bar, banners, toasts and About, compared against the TS in
`crates/civet-desktop/ui/src` (read from `af24f8f`) and the Tauri shots in
`docs/ui-review/tauri/screenshots/`. The GPUI shots are in
`docs/ui-review/gpui/`, at 2800×1800, except 56, which is 2000×1400.

Every shot comes from a hidden run (`CIVET_DEV_BACKGROUND=1`) with scratch
state:
- **Fixture:** `scripts/gpui-dev-fixtures.sh`, with the local host and the `demo` repo.
- **Empty state:** for 01 and 02, a state dir with no hosts.
- **Differences from the references:** the references use the mock backend on `devbox`, so names, counts, scrollback and the disk warning differ from them.

## Commits

| Commit | What |
| --- | --- |
| bb3c0fe | Solid red danger buttons, as in button.tsx, and a 1 px blue focus border in place of gpui-component's ring. |
| fdb3b3f | tooltip.tsx's light tooltip with an arrow, centred on its trigger (`TooltipExt::tip`/`tip_side`). |
| e24ca1b | When a closed menu or popup leaves focus nowhere, focus goes back to the pane, so ⌘O / ⌥N and the other window shortcuts work again. |
| c18e574 | The title bar: the Terminal glyph, quiet + and … buttons, and the icon rows in the worktree actions menu. |
| 40c150a | Disabled primary and danger buttons fade to half, as button.tsx's do (`ButtonDisabledExt`). A disconnected host's dot is dashed. |
| 5217887 | The connect form uses button.tsx's default size (36 px) and input.tsx's `h-9`. Disabled buttons fade as one layer: the fill at 50% and the label at its own colour, because GPUI applies opacity to each primitive separately. |
| ba82016 | Merge of the lead branch. Conflicts are resolved with `md_button` and `primary_disabled` together. |
| 438399a | Spacing is set in explicit px (kit's rem is 13 px, the TS's 16 px) for the connect screen, title bar, status bar, workspace and About. About and the confirm dialog use `md_button`. The pane's dot is `chrome::status_dot`. The diff tab is mounted from the observers, not from render. |

## Lead's items

| # | Item | State |
| --- | --- | --- |
| 1 | Use explicit px in place of rem in the shell area. | **Fixed** in 5217887 and 438399a (connect screen, title bar, status bar, workspace and About). The banner and toast code already used px. |
| 2 | `confirm.rs` buttons at 30 px / 13 px. | **Fixed** in 438399a, which uses `dialogs::md_button`. About's buttons use it too. |
| 3 | Disabled primary buttons (Commit, Send). | **Fixed** in 40c150a and 5217887: `ButtonDisabledExt::primary_disabled` in theme.rs, used at every primary site. The test is `disabled_buttons_keep_their_colours_at_half_opacity`. |
| 4 | Menus sit about 3 px too close to their trigger. | **Left** (low). `DropdownMenuPopover` has no offset API and `PopupMenu` isn't `Styled`. The popover's built-in offset is rem × 0.25 = 3.25 px against the TS's `sideOffset={4}`, so the gap is short by under 1 px; the rest of what is seen comes from the 30 px trigger against the TS's 28 px. This needs a kit or gpui-component change. |
| 5 | `workspace.rs` creates the diff tab during render. | **Fixed** in 438399a. `sync_diff_tab` runs from `sync()`, which the store and layout observers call. The test `a_diff_tab_loads_without_a_frame` fails without the fix. The file view was already synced from `sync_file_view`. |
| 6 | `terminal/pane.rs` uses kit's solid `status_dot`. | **Fixed** in 438399a: it now uses `chrome::status_dot`. |
| 7 | A row's tooltip must not cover an open context menu. | **Kept.** The sidebar still gates `.tooltip(..)` on `!menu_open`. `chrome::tooltip`, now the light pointer-anchored tooltip, behaves the same. |
| – | Dashed disconnected host dots in `views/chrome.rs`. | **Fixed** in 40c150a: `host_state_dot` goes through `status_dot`, which dashes `Disc` with `border_dashed()`. The test is `only_a_disconnected_host_dot_is_dashed`. No kit changes. |
| – | ⌘O / ⌥N after a popup closes. | **Fixed** in e24ca1b, with a test in `shell_tests.rs`. |
| – | ⌘K as ClearScrollback. | Not added back. |

## 01-connect-empty

- **Matches:**
  - the card, title and description;
  - the SSH destination field, the Force SSH fallback switch, and Connect / This Mac / Cancel.
- **Fixed** (5217887, 40c150a):
  - The buttons are button.tsx's default h-9 with a 16 px icon, and the input is 36 px. They were gpui-component's 26 px.
  - A disabled Connect (empty field) is the light primary at half, not a grey tint.
- **Left:** the unchecked switch thumb is dark where the TS's is light (low). gpui-component has one `switch_thumb` colour for both states, and kit sets it.

## 02-connect-error

- **Matches:**
  - the inline red error under the form, which the TS's ConnectScreen also shows;
  - the failed host in the sidebar and status bar with a red dot;
  - the "Could not connect" toast.
- **Fixed:** the same sizes as 01.
- **Left:** none.

## 03-main-no-tabs

- **Matches:**
  - "No tabs open" with the ⌥C / ⌥X / ⌥T hints;
  - the title bar's branch picker, + and …, and the status bar's branch, host and latency.
- **Fixed:** title bar and status bar gaps in px (438399a).
- **Left:** none.

## 10-agent-tab

- **Matches:**
  - the Claude tab with its glyph and close button;
  - the terminal colours (#282c34);
  - "Claude · idle · 49m" in the status bar.
- **Left:** none.

## 11-worktree-actions-menu

- **Matches:**
  - Copy remote path and Branch details, a separator, then a red "Remove worktree…", each with its icon (c18e574);
  - the right-aligned menu.
- **Left:** the menu offset (lead item 4, low).

## 12-terminal-tab

- **Matches:**
  - the terminal pill tab;
  - the background;
  - the raw command (`/bin/sh -l · 0m`) at the status bar's right, as the TS's `tab.command`;
  - the hover actions' empty wrapper at the top right, a dark pill that the TS draws too (`bg-background/80` around opacity-0 actions).
- **Left:** none.

## 13-terminal-find

- **Matches:**
  - the find bar at the top right with the match count and arrows;
  - the matches highlighted in the terminal.
- **Left:** none.

## 14-split-panes

- **Matches:**
  - ⌘D splits right inside the same tab (the tab shows "2");
  - each pane has a 22 px title strip with its command;
  - the unfocused pane is dimmed.
- **Fixed:** the pane's state dot is dashed when disconnected (438399a).
- **Left** (medium): in the fixture, a split from an earlier run came back as a separate "Terminal 3" tab after a restart. The split layout may not survive a reattach. I haven't chased it; it's the terminal owner's or the lead's.

## 15-codex-tab

- **Matches:** the Codex glyph and title; the "new session" hint in the sidebar.
- **Left:** none.

## 16-terminal-history

- **Matches:**
  - the "Scrollback history" header with its close button over the top 45%;
  - the live pane below;
  - the lone-pane actions moved under the history (`top-[calc(45%+6px)]`).
- **Left:** none. The fixture's shell has no older output, so the history view is empty.

## 36-terminal-only-worktree

- **Matches:** `main` with a terminal and an agent tab; the prompt colours; the status bar.
- **Left:** none.

## 54-sidebar-hidden / 55-right-panel-hidden

- **Matches:**
  - ⌥B and ⌥E toggle the sidebar and the right panel;
  - the title bar keeps the toggles and the traffic-light inset;
  - the tabs take the width.
- **Left:** none.

## 56-narrow-window (1000×700)

- **Matches:**
  - the tab strip clips the last tab ("Cl…") before + and the actions;
  - the status bar's command truncates with an ellipsis;
  - the right panel's tabs fit.
- **Left:** none.

## 57-connection-dropped / 58-reconnected

The drop is simulated by sending SIGSTOP and then SIGCONT to the scratch civetd.

- **Matches:**
  - the reconnecting banner;
  - orange host dots;
  - hollow worktree dots while the host is down;
  - the reconnect through the SSH fallback, after which the banner goes and the dots turn green again.
- **Left:** the title bar's + isn't dimmed while reconnecting (low). The TS disables it once `connected` is false.

## 59-toast

- **Matches:** the bottom-right toast with a coloured dot, title and wrapped body (also visible in 02).
- **Left:** none.

## 60-daemon-upgrade / 61-old-daemon-no-git

- **Left** (medium, not verified): the title bar and status bar shapes need an older civetd, or a hook that fakes its version. Neither exists in the tree, so I took no shots. The banner code is unchanged by this pass.

## 62-about

- **Matches:**
  - the icon, name and version line;
  - the outline "Check for Updates…" and the primary "Copy version info ↵", both now md (30 px / 13 px, 438399a);
  - the spacing in px.
- **Left:** dev builds show no build date, where the TS mock does (low). The date comes from the release build's env.

## Notes for the lead

- gpui-component's medium Button and Input are 26 px, and the TS default is 36 px (button.tsx and input.tsx `h-9`). The shell uses `chrome::ts_button` / `ts_input` and the dialogs use `md_button`. Other sites still use the 26 px default.
- In the fixture, the daemon's agent hook shim runs from `~/.civet/hooks/bin/claude` even with a scratch `CIVET_STATE_DIR`, so a scratch daemon touches the real `~/.civet`.
