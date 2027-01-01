//! What a turn changed, at its end: each file with its lines, opening its
//! diff. Only what the agent's edit tools changed is listed; the worktree,
//! which other sessions may share, is a click away.

use gpui::prelude::*;
use gpui::{Context, Div, div, px};

use super::parts::small_link;
use super::tools::counts;
use super::{ChatEvent, ChatView};
use crate::logic::chat::words::turn_files;
use crate::theme::{ActivePalette as _, MONO_FONT, radius, text};
use crate::views::chrome::{IconName, TooltipExt as _, file_icon, icon};

/// Files listed until all are asked for.
const FEW: usize = 6;

impl ChatView {
    /// The files changed in the turn that ended with item `id`.
    pub(super) fn files_changed(&mut self, id: u64, cx: &mut Context<Self>) -> Div {
        let p = cx.palette().clone();
        let known = &mut self.counts;
        let files = turn_files(
            self.chat.read(cx).transcript(),
            id,
            &self.info.cwd,
            &mut |id, t| super::tools::line_counts(known, id, t),
        );
        let n = files.len();
        let total = files
            .iter()
            .try_fold((0, 0), |t, f| f.counts.map(|c| (t.0 + c.0, t.1 + c.1)));
        let open = self.is_open(id);
        // One more isn't worth a button.
        let few = if open || n <= FEW + 1 { n } else { FEW };
        let hover = p.hover;
        let rows = files.into_iter().take(few).enumerate().map(|(i, f)| {
            let (dir, name) = f.path.rsplit_once('/').unwrap_or(("", &f.path));
            let (dir, name) = (dir.to_owned(), name.to_owned());
            let path = f.path.clone();
            div()
                .id(("chat-changed", i))
                .debug_selector(move || format!("chat-changed:{id}:{i}"))
                .role(gpui::Role::Button)
                .aria_label(format!("Show the changes of {path}"))
                .px(px(12.))
                .min_h(px(28.))
                .flex()
                .items_center()
                .gap(px(8.))
                .cursor_pointer()
                .hover(move |s| s.bg(hover))
                .on_click(cx.listener(move |_, _, _, cx| {
                    cx.emit(ChatEvent::OpenDiff(path.clone()));
                }))
                .child(icon(file_icon(&f.path), 13., p.quiet).flex_none())
                .child(div().flex_none().text_color(p.soft).child(name))
                .child(
                    div()
                        .min_w_0()
                        .flex_1()
                        .truncate()
                        .text_size(text::XS)
                        .text_color(p.faint)
                        .child(dir),
                )
                .children(f.counts.map(|c| counts(c, &p)))
        });
        let rows: Vec<_> = rows.collect();
        div()
            .debug_selector(move || format!("chat-files:{id}"))
            .w_full()
            .rounded(radius::LG)
            .border_1()
            .border_color(p.border)
            .overflow_hidden()
            .text_size(text::SM)
            .line_height(text::SM_LINE)
            .child(
                div()
                    .id(("chat-files", id))
                    .px(px(12.))
                    .min_h(px(34.))
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .border_b_1()
                    .border_color(p.border)
                    .child(icon(IconName::Diff, 14., p.quiet).flex_none())
                    .child(
                        div()
                            .id("title")
                            .flex_none()
                            .text_color(p.body)
                            .child(format!("Edited {n} file{}", if n == 1 { "" } else { "s" }))
                            .tip("With its edit tools, in this turn. What its commands changed isn't listed."),
                    )
                    .children(total.map(|c| counts(c, &p)))
                    .child(div().flex_1())
                    .when(self.info.worktree.is_some(), |d| {
                        d.child(
                            small_link("review", "Review worktree", cx)
                                .debug_selector(move || format!("chat-review:{id}"))
                                .tip("All changes in the worktree, also those of other sessions and yours")
                                .on_click(
                                    cx.listener(|_, _, _, cx| cx.emit(ChatEvent::ReviewChanges)),
                                ),
                        )
                    }),
            )
            .child(div().font_family(MONO_FONT).text_size(text::XS).py(px(4.)).children(rows))
            .when(n > FEW + 1, |d| {
                let label = if open {
                    "Show less".to_owned()
                } else {
                    format!("Show all {n} files")
                };
                d.child(
                    div().px(px(12.)).pb(px(8.)).child(
                        small_link("more", label, cx)
                            .debug_selector(move || format!("chat-files-more:{id}"))
                            .on_click(cx.listener(move |this, _, _, cx| this.toggle(id, cx))),
                    ),
                )
            })
    }
}
