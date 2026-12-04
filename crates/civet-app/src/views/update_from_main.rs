//! UpdateFromMain.tsx: "Update from main" in the Changes tab's branch bar,
//! shown while the worktree's branch is behind the default branch
//! (`models::lifecycle`). It opens a menu of Rebase / Merge, the one that
//! suits the branch first (rebase while it is unpushed, merge once it is
//! pushed; each item's tooltip says why); conflicts are reported by a
//! toast (see `update_from_main`).

use civet_proto::UpdateStrategy;
use gpui::prelude::*;
use gpui::{AnyElement, App, SharedString, div, px};
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::menu::{DropdownMenu as _, PopupMenuItem};
use gpui_component::{Disableable as _, Sizable as _};

use super::chrome::{IconName, icon};
use crate::app_state::AppState;
use crate::models::changes::git_models;
use crate::models::lifecycle::{default_update_strategy, update_from_main};
use crate::theme::{ActivePalette as _, MONO_FONT, text};

/// Each strategy's tooltip (`HINT`).
pub fn hint(s: UpdateStrategy) -> &'static str {
    match s {
        UpdateStrategy::Rebase => {
            "Replays your commits on top; a pushed branch then needs a force push"
        }
        UpdateStrategy::Merge => "Adds a merge commit; safe for a pushed branch",
    }
}

/// One menu item.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UpdateItem {
    pub strategy: UpdateStrategy,
    pub label: String,
    pub recommended: bool,
}

/// What the button shows, when it shows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UpdateMenu {
    pub branch: String,
    pub base: String,
    pub behind: u64,
    /// The trigger's tooltip.
    pub title: String,
    /// The menu's label.
    pub heading: String,
    /// The recommended strategy first.
    pub items: Vec<UpdateItem>,
}

/// The menu for a worktree, if its branch is behind the default branch
/// (not the main checkout, not the default branch itself).
pub fn update_menu(host: &str, worktree: &str, cx: &App) -> Option<UpdateMenu> {
    let store = AppState::global(cx).store.read(cx);
    let (repo, wt) = store.worktree_info(host, worktree)?;
    let branch = wt.branch.clone()?;
    if wt.is_main || Some(branch.as_str()) == repo.repo.default_branch.as_deref() {
        return None;
    }
    let lifecycle = cx.try_global::<crate::models::changes::GitModels>()?;
    let life = lifecycle.lifecycle.read(cx);
    let (base, info) = life.worktree(host, &repo.repo.id.0, worktree)?;
    let base = base?.to_owned();
    let behind = info.behind;
    if behind == 0 {
        return None;
    }
    let first = default_update_strategy(Some(info));
    let order = match first {
        UpdateStrategy::Rebase => [UpdateStrategy::Rebase, UpdateStrategy::Merge],
        UpdateStrategy::Merge => [UpdateStrategy::Merge, UpdateStrategy::Rebase],
    };
    Some(UpdateMenu {
        title: format!(
            "{behind} commit{} on {base} not in {branch}",
            if behind == 1 { "" } else { "s" }
        ),
        heading: format!("Update {branch} from {base}"),
        items: order
            .into_iter()
            .map(|s| UpdateItem {
                strategy: s,
                label: match s {
                    UpdateStrategy::Rebase => format!("Rebase onto {base}"),
                    UpdateStrategy::Merge => format!("Merge {base}"),
                },
                recommended: s == first,
            })
            .collect(),
        branch,
        base,
        behind,
    })
}

/// `UpdateFromMainButton`: the trigger and its menu, or None.
pub fn update_from_main_button(
    host: &str,
    worktree: &str,
    disabled: bool,
    cx: &mut App,
) -> Option<AnyElement> {
    // Make sure the models exist (the lifecycle is read above).
    git_models(cx);
    let menu = update_menu(host, worktree, cx)?;
    let p = cx.palette().clone();
    let (h, w) = (host.to_owned(), worktree.to_owned());
    let items = menu.items.clone();
    let heading = menu.heading.clone();
    let trigger = Button::new("update-from-main")
        .ghost()
        .xsmall()
        .h(px(24.))
        .px(px(6.))
        .disabled(disabled)
        .tooltip(menu.title.clone())
        .child(
            div()
                .flex()
                .items_center()
                .gap_1()
                .text_size(text::XS)
                .text_color(p.quiet)
                .child(icon(IconName::GitBranchPlus, 12., p.quiet))
                .child(
                    div()
                        .font_family(MONO_FONT)
                        .child(format!("↓{}", menu.behind)),
                )
                .child(menu.base.clone())
                .child(icon(IconName::ChevronDown, 12., p.quiet)),
        )
        .dropdown_menu_with_anchor(gpui::Anchor::TopRight, move |m, _, cx| {
            let quiet = cx.palette().quiet;
            let mut m = m
                .min_w(px(288.))
                .item(
                    PopupMenuItem::element({
                        let heading = heading.clone();
                        move |_, _| {
                            div()
                                .text_size(text::XS)
                                .text_color(quiet)
                                .child(heading.clone())
                        }
                    })
                    .disabled(true),
                )
                .separator();
            for it in &items {
                let (h, w, s) = (h.clone(), w.clone(), it.strategy);
                let label: SharedString = it.label.clone().into();
                let recommended = it.recommended;
                let name = match s {
                    UpdateStrategy::Rebase => IconName::GitBranchPlus,
                    UpdateStrategy::Merge => IconName::GitMerge,
                };
                m = m.item(
                    PopupMenuItem::element(move |_, cx| {
                        let p = cx.palette();
                        div()
                            .id(SharedString::from(format!("update-{s:?}")))
                            .flex_1()
                            .h(px(24.))
                            .flex()
                            .items_center()
                            .gap(px(10.))
                            .text_size(text::SM)
                            .child(icon(name, 16., p.quiet))
                            .child(label.clone())
                            .child(div().flex_1())
                            .when(recommended, |d| {
                                d.child(
                                    div()
                                        .text_size(text::XXS)
                                        .text_color(p.quiet)
                                        .child("recommended"),
                                )
                            })
                            .tooltip(super::chrome::tooltip(hint(s)))
                    })
                    .on_click(move |_, _, cx| update_from_main(&h, &w, s, cx).detach()),
                );
            }
            m
        });
    Some(trigger.into_any_element())
}
