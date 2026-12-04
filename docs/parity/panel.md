# Parity: the right panel

Files, the file view, Changes, Branch, diffs, Ports and Clean up, against the
TS in `crates/civet-desktop/ui/src` and the Tauri shots in
`docs/ui-review/tauri/screenshots/`. The GPUI shots are in
`docs/ui-review/gpui/` (19, 24, 26, 29, 32 and 33 are 720×1800 panel crops,
like their references; the rest are 2800×1800).

Every shot is from a hidden run (`CIVET_DEV_BACKGROUND=1`) with scratch state.
The fixture is `scripts/gpui-dev-fixtures.sh` plus backend.mock.ts's files and
changes in the demo repo (`MOCK_FILES`, `MOCK_FOLDER_FILES`, 2 staged, 3
unstaged, 1 untracked, a merge conflict in `feature/tabs`). Because of that,
names, hashes, counts and the order of rows differ from the reference. The
references come from the mock backend on a remote host (`devbox`) with a PR
and an upstream; the GPUI shots come from the local host.

## Commits

| Commit | What |
| --- | --- |
| 4e7b760 | The panel's Tailwind sizes in px (the app's rem is 13 px); Notes and the idle port dot are dashed; the quick-open input has no extra padding. |
| ca421e4 | Files lists without waiting for a frame. Changes polls only while the window is shown (`useChangesPolling`). |
| 9a7d9ad | Highlighting closer to Shiki's: shell commands and arguments, Rust operators, Markdown quotes, strikes and info strings, TOML `=`, link URLs. |
| 357f656 | Markdown list markers and tables as in `.markdown-body`. |
| da2dfd0 | A Rust type path is orange, `::` included. The commit box keeps the input's own padding. |
| 1682a2f | A pinned forward's pin is filled. |
| 16defd8 | Drops the `CIVET_DEV_CLEANUP` hook; the sidebar opens Clean up now. |

## Across the panel

- **Rem.** The app's rem is 13 px, so `px_2()`, `gap_1()` and the other rem helpers came out at 13/16 of Tailwind's size. Tabs sat 1.5 pt off Tauri's.
  - **Fixed** (4e7b760): Files, Changes, Branch, Ports, Clean up and the panel header now give Tailwind's sizes in px. Every Changes row now lines up with Tauri's to the pixel (shot 26).
  - **Left (medium):** the other areas (sidebar, dialogs, settings) likely have the same 13/16 offset wherever they use rem helpers.
- **Switching tabs keeps each tab's state.** Checked live:
  - A commit draft typed in Changes survives Files → Branch → Changes.
  - The selected row and Files' expanded folders survive too.
  - Drafts are per worktree: `feature/tabs` shows its own empty box.
- **Changes count pill:** live; it shows 6 on `main` and 1 on `feature/tabs`.
- **Slow first load in hidden runs.** It was ours.
  - A hidden window draws only on `shot`. FilesTab was pointed at the worktree only while drawing, so its first listing waited for the first shot ("Loading…").
  - **Fixed** (ca421e4): the right panel syncs Files from its layout and store observers too. Test: `switching_worktrees_lists_files_without_a_frame`.
  - **Left (low, shell):** `workspace.rs` still creates the diff tab (and the file view) during render, so in a hidden run they start loading at the first shot. A 1.5 s wait before the shot hides it. Visible windows are not affected.
- **Polling while hidden.** `useChangesPolling` skips ticks while `document.visibilityState` is hidden and ticks on `visibilitychange`; ChangesPoller polled regardless.
  - **Fixed** (ca421e4):
    - The right panel keeps a `WindowShown` global from the window's visibility (`observe_window_visibility`).
    - Pollers skip ticks while the window is hidden and tick when it shows again.
    - Background mode counts as shown, because it is driven and shot hidden.
  - Test: `a_poller_skips_ticks_while_the_window_is_hidden_and_ticks_when_shown`.

## 19 Files panel

- **Matches:** tab strip, quick-open box, toolbar icons, rows, indents, icons and the hidden-file eye.
- **Fixed:**
  - Tab positions (4e7b760).
  - "Go to file…" sat ~10 pt right of Tauri's because the input added its own padding (4e7b760).
  - First listing without a frame (ca421e4).
- **Left:** nothing.

## 20 Markdown preview

- **Matches:**
  - h1/h2 with rules, links, the dashed image fallback and inline code.
  - Bold, ~~strike~~, the blockquote bar and the fenced code box.
  - The fence's colours now match: `cargo` orange, `build --release` blue (9a7d9ad).
- **Fixed:**
  - List markers in the body colour, in a 2em column (357f656).
  - Table on the page background with a semibold head and 6/13 px cells (357f656).
  - Fence highlighting (9a7d9ad).
- **Left** (all gpui-base `TextView` limits, kit wishes):
  - **Medium:** less space under h1/h2, about 10 pt. TextView's scrollable mode lays blocks out in a gpui `list`, so a heading's `mb` is dropped.
  - **Medium:** tables are always full width (`w_full`). Tauri sizes them to their content, centres the `th` text and stripes the rows. Only head, cell and frame styles can be refined.
  - **Low:** links are always underlined; Tauri underlines on hover.
  - **Low:** task checkboxes are TextView's own: a link-coloured fill, and checked text is muted. Tauri shows grey native boxes, indented with the list.
  - **Low:** the bullet glyphs are TextView's (`•`, then a smaller `•`; Tauri: `•`, `◦`). Nested items sit ~7 pt left of Tauri's.

## 21 Markdown source

- **Matches:** headings, list markers, inline code and links.
- **Fixed** (9a7d9ad):
  - Blockquotes are `markup.quote` green, marker included.
  - `~~strike~~` is struck.
  - The fence info string `sh` is plain.
  - `cargo` is orange and `build --release` blue.
  - Link URLs are underlined in the foreground.
- **Left:**
  - **Low:** the line wrapper breaks a long link after a `/`. Tauri breaks before the `(`. GPUI's wrapper; kit wish.
  - **Low:** in `- [x]`, Tauri colours only the `x` blue. tree-sitter-md has one node for the whole marker.

## 22 Code file

- **Matches:** gutter, line numbers, colours. TOML `=` is now plain (9a7d9ad); it was red.
- **Fixed:** TOML `=` (9a7d9ad).
- **Left:** nothing.

## 23 File context menu

- **Matches:** items, icons, shortcuts, the disabled Paste and the groups.
- **Left:**
  - **Low (kit / gpui-component):** separators take ~6 pt; the TS's take 9 px. gpui-component's PopupMenu uses `my_0p5` and a 2 px border, and item rows have `min_h`.
  - The menu opens where the mouse is, so its position differs from the reference only by the click point.

## 24 Files, folder expanded

- **Matches** (shot).
- **Left:** nothing.

## 25 Changes

- **Matches:** commit box, Amend, Commit, branch row, the summary with counts, the groups, rows, badges and bin.
- **Fixed:**
  - Sizes (4e7b760).
  - The commit box is now 51 pt tall, as Tauri's (da2dfd0). An earlier attempt added `px-2 py-1.5` on top of the input's own padding.
- **Left:**
  - **Low:** the placeholder is a touch lighter than Tauri's, and sits 2 pt further right.
  - **Low (shell):** the disabled Commit button's look.
  - The branch row has no upstream or pull/push because the fixture repo has no remote.

## 26 Changes, row hover

- **Matches:** row positions to the pixel; hover bg, stage `+` and `…`.
- **Left:** nothing.

## 27 Diff

- **Matches:** header, path, counts, hunk header, gutters, row backgrounds, +/- marks.
- Rust colours now match Tauri's:
  - `.`, `=`, `->`, `?` are red.
  - `Error::NoToken` is orange, `::` included (9a7d9ad, da2dfd0).
- Double-clicking a change opens a diff tab: checked live.
- **Left (low, shell):** load delay in hidden runs (see above).

## 28 Git actions menu

- **Matches:** items, icons, disabled states and the destructive Discard.
- **Left:**
  - **Low (kit):** separator spacing, as in 23.
  - **Low:** the menu sits ~3 pt closer to its button and has a little less top padding.

## 29 Commit message

- **Matches** (shot): typed text, the focused border and Commit enabled.
- **Left:**
  - **Shell:** the focused textarea has a double ring (the shell agent's focus-ring fix).
  - **Low:** typed text is a little brighter than `text-soft`.

## 31 Branch with PR

- **Matches** (shot, `feature/tabs`): badge, branch → base, name and hash, copy, "In demo on This Mac", remote path.
- **Left:**
  - No PR can be shown locally (no `gh` remote), so the PR block was not shot. The code follows BranchTab.tsx.
  - **Low:** the remote path wraps at `/` (GPUI's wrapper); Tauri uses `break-all`.
  - **Low:** the hash's baseline is ~1.5 pt high.

## 32 Ports

- No remote host can be reached from a hidden run.
  - The shot is the local host instead: the dashed "already reachable at localhost" Note.
  - It also shows a real listener started from a Civet pane (`python3 -m http.server 5871` in Terminal 2), attributed to this worktree with "shell · pane 3", and the dashed idle ring.
- **Matches:** sections, counts, the Note, the row and the folded "Elsewhere on host".
- **Fixed:**
  - Dashed Note and idle dot (4e7b760).
  - The pin is filled when pinned, as `fill-current` (1682a2f). Test: in `ports_forward_and_stop`.
- **Left:**
  - Forward / Forward a port… only show for remote hosts, so they could not be shot. FakePorts tests cover them.
  - **Low:** the process name ("Framewo") is what the daemon reports for Python.framework.

## 33 Branch, default checkout

- **Matches** (shot): "Default" badge, `main`, "Default checkout" with hash and copy, "Tracks main on This Mac", remote path.
- **Left:** the hash baseline and path wrapping, as in 31.

## 34 Conflict

- **Matches** (shot): `!` badge, "Conflicts · 1", the base row with "↓1 main".
- **Left:** nothing.

## 37 Folder project (panel)

- **Matches** (shot):
  - Added through Add project.
  - Only Files and Ports show.
  - No eye toggle; ignored files (debug.log) are listed.
  - Rows match Tauri's.
- **Left:** nothing.

## 45 Clean up worktrees

- **Opened from the sidebar:** right-click a worktree, then "Clean up worktrees…". In Sidebar.tsx that item is in the worktree menu, not the project menu.
- `CIVET_DEV_CLEANUP` is no longer needed and was dropped (16defd8).
- **Matches:** header, description, empty state, the gh note and Close.
- **Left:**
  - The populated list needs a merged or upstream-gone branch. The fixture has none, so only the empty state was shot; the list is covered by `cleanup_preselects_what_landed_and_skips_blocked_rows`.
  - **Shell / sidebar:** the worktree row's tooltip stays up over the open context menu.

## 61 Old daemon, no git

- This can't be reproduced live: the bundled civetd supports git actions.
- The code matches ChangesTab.tsx: when actions are `unsupported`, the commit box and the git actions are replaced by the dashed Note. Covered by `an_old_daemon_gets_a_note_and_no_controls`.
- **Fixed:** the Note is dashed (4e7b760).

## For kit / gpui-component

- PopupMenu separator spacing (9 px in the TS).
- TextView:
  - Heading bottom margin in scrollable mode.
  - Tables that fit their content, with centred `th` and zebra rows.
  - Links underlined only on hover.
  - Checkbox style.
  - Bullet glyphs by depth.
- The line wrapper breaks URLs and paths after `/`.
- `kit::chrome::status_dot`'s idle / disconnected ring is still solid ("GPUI has no dashed borders"); `border_dashed()` exists now.

## For the shell agent

- Focused textarea double ring (29).
- Disabled button look (25).
- Menu offset from its trigger (28).
- Diff tab and file view are created during render in `workspace.rs` (hidden-run load delay).
- A dark box at the top right of the terminal pane in every shot (outside the panel).
- The sidebar's tooltip over an open context menu (45).
