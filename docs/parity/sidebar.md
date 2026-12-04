# Parity: sidebar, worktree switcher, project and worktree dialogs

The GPUI app compared with the Tauri reference screenshots
(`docs/ui-review/tauri/screenshots`, TS at c7fe0b9). The GPUI shots are in
`docs/ui-review/gpui`. The fixture repo had faked lifecycle data:

- `feature/tabs` is 2 ahead and 2 behind main;
- `old/merged-fix` is merged, so Clean up shows 1;
- a needs-input Claude pane, a Codex pane and a zsh pane;
- a `notes` folder project;
- a `.civet/worktree.toml` template.

Commits:

- `1006c58`: sidebar insets, menus and dots;
- `fa7ec1e`: dialog fields and buttons, switcher input;
- `eeb4898`: New worktree template and fields.

## Cross-cutting (affects every view, not only this area)

- **The rem is 13 px.** gpui-component's `Root` sets the rem to the
  theme's font size. GPUI's rem helpers (`px_2`, `gap_3`, `mb_1`…) therefore
  come out at 13/16 of the Tailwind value. gpui-component's rem-based sizes
  shrink the same way: a medium Button is 26 px with 11.4 px text.
  - This area now uses explicit px.
  - Other areas should check their rem helpers too.
- **`Input::h` sizes only multi-line inputs.** A single-line input keeps
  `input_h(Medium)` = 26 px. Pin the height with `.min_h(..).max_h(..)`.
  - Still affected: `settings.rs` and `worktree_template_editor.rs`
    (settings agent).
- **Glyph weight.** GPUI's text renders heavier than Chrome's, most
  visibly in Geist Mono. Low; not fixable per view.
- **`dialogs::md_button`.** This new helper gives Button.tsx's `md` size
  (30 px, 13 px text, 5 px corners). Other dialogs can use it.

## 04-sidebar

- **matches:**
  - nav rows, host header, project and worktree rows;
  - insets, positions and widths, measured at the app's rem;
  - the Clean up count from `lifecycle::stale_count` ("1").
- **fixed** (`1006c58`): every inset was 13/16 of the TS's because of the
  rem.
  - Row left inset is 8 px; the sidebar is 244 px wide.
  - The gap from the nav to the host header is 12 px.
  - Covered by test `rows_keep_the_ts_insets_at_the_apps_rem`.
- **left:** none.

## 05-sidebar-row-hover

- **matches:**
  - the hover background;
  - the row keeps its age, as the TS at c7fe0b9 does (the README's
    "replaces its age" is outdated);
  - ahead/behind is in the row's tooltip: "2 ahead of, 2 behind main".
- **fixed:** none needed.
- **left:**
  - The spend line was not seen: the fixture has no usage data. The code
    path is gated on the sidebar-spend setting. Low.

## 06-tooltip (sidebar part)

- **matches:** the trigger, the hover state and the text.
- **fixed:** none.
- **left:**
  - The tooltip styling is the shell agent's: TS is light, with an arrow,
    placed below; GPUI is dark. Medium, owned by shell.

## 07-project-context-menu

- **matches:** the items, icons and the 224 px width.
- **fixed** (`1006c58`):
  - The row's tooltip showed over the open context menu. Rows now track
    their open menu (`row_menu_open`) and drop the tooltip while it is
    open. Test: `an_open_row_menu_turns_the_rows_tooltip_off`.
  - Disabled items ("Clear label" with nothing to clear) were drawn at
    full strength. They now use `opacity-50`. Test:
    `disabled_menu_rows_are_drawn_at_half_opacity`.
- **left:** none.

## 08-host-actions-menu

- **matches:** the items, icons and width.
- **fixed** (`1006c58`):
  - The item pitch is 26 px. gpui-component's `gap_y_0p5` made it about
    27.6 px.
  - The FolderPlus button stays hidden while "…" is open, as the TS's
    `hidden group-hover:grid`.
- **left:**
  - The ghost "…" button shows a selected background while the menu is
    open. Low.
  - The menu's top padding is about 1–2 px off (gpui-component
    `PopupMenu`). Low.

## 09-sidebar-project-collapsed

- **matches:** the chevron, the badge and the hidden rows.
- **fixed:** none needed.
- **left:** none.

## 17-worktree-switcher, 18-worktree-switcher-query

- **matches:** the layout, row heights, the match highlight and the
  keyboard hints.
- **fixed** (`fa7ec1e`): the input's text sat 9.5 px too far right. The
  input now has no padding, as the TS's bare `<input>`.
- **left:**
  - The "default" badge cannot be seen on the selected row in either app
    (accent equals muted). This is the same in the TS, so there is
    nothing to fix.
  - Glyph weight (cross-cutting). Low.

## 35-agent-needs-input

- **matches:**
  - the amber needs-input dot;
  - tab sub-rows with the agent logos;
  - the row background.
- **fixed:** none needed.
- **left:** none.

## 37-folder-project (sidebar part)

- **matches:** the Folder icon row, its selected state and its position.
- **fixed:** none needed.
- **left:** none.

## 41-new-worktree, 42-new-worktree-filled

- **matches:**
  - chips, the branch preview, the "from" base and the On create box;
  - the Setup row from the template ("pnpm install (+1) · copies .env");
  - the dashed "+ Add step";
  - the buttons.
- **fixed** (`eeb4898`, `fa7ec1e`):
  - **Bug: the template was missing the first time a project's dialog
    opened.** `templates::effective` only starts the load, and the dialog
    read the template once, so there was no Setup row and no template
    agent or prompt. The dialog now applies the template when it lands,
    to the steps and prompt that are not yet touched. Test:
    `new_worktree_takes_the_template_when_it_lands_after_opening`.
  - The task text was 11.4 px on 16.25 px lines; it is now 13 px on
    19.5 px lines. The textarea is about 76 px tall, as in the TS.
  - The branch and base fields:
    - they had no underline (gpui-component's Input ignores text
      decoration); a dashed `decoration-dim` bottom border stands in for
      the TS's dotted one;
    - the value was the foreground colour; it is now muted.
  - Step commands use FIELD's faint border, the field background and an
    8 px inset.
  - "+ Add step" is dashed (Phase 3 open item).
  - The buttons are `md` (30 px, 13 px text).
- **left:**
  - The underline is dashed, not dotted, and spans the field width rather
    than only the text. Low.
  - The "On create" heading sits about 2 px lower. Low.
  - A project's template is cached after the first load, while the TS
    reloads it on every open. An edit to `.civet/worktree.toml` shows
    only after a restart or a save in Settings. Low.

## 44-add-project

- **matches:** the layout, the copy and the Location select.
- **fixed** (`fa7ec1e`):
  - The path input was 26 px; it is now 32 px.
  - The Location select is 36 px.
  - The buttons are 30 px with 13 px text.
  - Test: `add_project_fields_and_buttons_have_the_ts_heights`.
- **left:** "Choose…" shows only for the local host. The reference is a
  remote host, so its shot has no Choose button. This is expected.

## 46-remove-worktree

- **matches:**
  - the title, the path text and the "kept" line;
  - the busy-agent warning ("! 1 agent session is still working…") and
    "Remove anyway";
  - the spacing.
- **fixed** (`fa7ec1e`): the buttons are `md`.
- **left:**
  - The danger button is a soft red (red text on a dark red background).
    The TS has a solid red background. Medium, owned by the shell agent
    (danger style).

## 47-remove-project

- **matches:**
  - the title and copy, including "Its N open panes will be closed";
  - "Stop tracking (closes N panes)".
- **fixed:** none. The dialog is the shell's `ConfirmDialog`.
- **left:**
  - `confirm.rs` buttons use gpui-component's default size: about 26 px
    with 11.4 px text, where the TS has 30 px with 13 px text.
    `dialogs::md_button` fixes it. Medium, owned by shell.
  - The danger style is as in 46. Medium, owned by shell.

## Newly wired items

- **Row hover ahead/behind:** verified in the tooltip.
- **Spend:** not seen; the fixture has no usage data.
- **Clean up count** (`lifecycle::stale_count`): verified ("1").
- **Update from main:** verified. A worktree behind main shows "Rebase
  onto main" and "Merge main".
- **⌘-click picks:** verified.
  - Picked rows get the 1 px `status-run/70` inset ring.
  - The selection bar shows "2 selected · Send prompt… · ×" (30 px, 8 px
    margins).
- **Queued prompt rows:** not seen in the fixture. Covered by the
  sidebar tests.
- **New worktree templates:** verified after the fix above.

## Phase 3 open items

- **Tab sub-rows during removal:** the TS keeps them, dimmed and without
  pointer events, and hides only the queued prompts. GPUI matches.
- **Title bar "…" menu icons** (`title_bar.rs`, shared; `1006c58`):
  - The menu now uses `menus::menu_row`: 16 px muted icons, 26 px pitch
    and a destructive "Remove worktree…".
  - It matches 11-worktree-actions-menu.
- **Dashed borders:**
  - The TS's StatusDot dashes only `disc` (host unreachable). `idle` is a
    solid ring, and a filled ghost dot in sidebar rows.
  - `chrome::status_dot` now dashes Disc. kit draws it solid.
  - `terminal/pane.rs` calls kit's `status_dot` directly and is not
    changed.
  - "+ Add step" is dashed.

## Shared files touched

- `views/chrome.rs`: `status_dot` wrapper (dashed Disc).
- `views/title_bar.rs`: the "…" menu rows use `menus::menu_row`.
- `views/dialogs.rs`: the `md_button` helper.
- `views/phase6_tests.rs`: one appended test, which uses its templates
  fake.
