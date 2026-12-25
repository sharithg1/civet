//! The agent's Markdown in the transcript: gpui-base's text view, one per
//! stretch of text on screen, streamed into as the text grows.

use std::ops::Range;
use std::sync::Arc;

use gpui::prelude::*;
use gpui::{
    App, ClipboardItem, Context, Entity, FontWeight, HighlightStyle, StyleRefinement, Subscription,
    WeakEntity, Window, div, px, relative, rems,
};
use gpui_base::text::{CodeBlock, MarkdownExtensions, TextView, TextViewState, TextViewStyle};

use super::{ChatEvent, ChatView};
use crate::logic::chat::words::{ChatLink, chat_link};
use crate::theme::Palette;
use crate::views::chrome::{IconName, icon_button};
use crate::views::markdown_view::{ImagePlaceholders, highlight_fence, markdown_style};

/// Body text, px.
pub const BODY: f32 = 14.;
/// Text views kept past the ones on screen.
const KEEP: usize = 48;

pub type FenceHighlighter =
    Arc<dyn Fn(&CodeBlock) -> Vec<(Range<usize>, HighlightStyle)> + Send + Sync>;

/// Which text a view shows.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum TextKey {
    /// A stretch of the agent's words.
    Chunk(u64, usize),
    /// What an item has under it: thinking, a plan, a subagent's answer.
    Detail(u64),
    /// The plan that is asked about.
    Ask,
}

/// A text view, and the last frame that showed it.
pub struct TextSlot {
    state: Entity<TextViewState>,
    used: u64,
    _observe: Subscription,
}

/// The fences' highlighter: one for every frame, or each would highlight
/// all code again.
pub fn fence_highlighter(p: &Palette) -> FenceHighlighter {
    let syntax = p.syntax;
    Arc::new(move |block| highlight_fence(block, &syntax))
}

/// The Markdown preview's style at a conversation's scale.
fn chat_style(p: &Palette) -> TextViewStyle {
    let soft = p.soft;
    markdown_style(p)
        .with_dark(p.is_dark())
        .with_paragraph_gap(rems(12. / 13.))
        .with_heading(move |level| {
            let size = match level {
                1 => 17.,
                2 => 15.5,
                _ => BODY,
            };
            let s = StyleRefinement::default()
                .text_size(px(size))
                .line_height(relative(1.35))
                .font_weight(FontWeight::SEMIBOLD)
                .pb(px(if level <= 2 { 8. } else { 6. }));
            if level >= 5 { s.text_color(soft) } else { s }
        })
        .with_code_block(
            StyleRefinement::default()
                .font_family(crate::theme::MONO_FONT)
                .text_size(crate::theme::text::XS)
                .line_height(px(19.))
                .px(px(12.))
                .py(px(10.))
                .rounded(crate::theme::radius::LG)
                .border_1()
                .border_color(p.border)
                .bg(p.chrome),
        )
}

/// A fence's copy button.
fn copy_code(block: &CodeBlock, _: &mut Window, cx: &mut App) -> impl IntoElement + use<> {
    let code = block.code();
    div().child(
        icon_button("copy-code", IconName::Copy, 13., "Copy code", cx).on_click(move |_, _, cx| {
            cx.write_to_clipboard(ClipboardItem::new_string(code.to_string()));
        }),
    )
}

impl ChatView {
    /// `text` as Markdown, in the view kept for `key`.
    pub(super) fn markdown(
        &mut self,
        key: TextKey,
        text: &str,
        cx: &mut Context<Self>,
    ) -> TextView {
        let frame = self.frame;
        if !self.texts.contains_key(&key) {
            let state = cx.new(|cx| TextViewState::markdown(text, cx));
            let k = key.clone();
            // A longer text is parsed in the background: its row's height
            // is known only then.
            let observe = cx.observe(&state, move |this, _, cx| this.text_laid_out(&k, cx));
            self.texts.insert(
                key.clone(),
                TextSlot {
                    state,
                    used: frame,
                    _observe: observe,
                },
            );
        }
        let p = crate::theme::ActivePalette::palette(&**cx).clone();
        let slot = self.texts.get_mut(&key).expect("inserted above");
        slot.used = frame;
        slot.state.update(cx, |s, cx| s.set_text(text, cx));
        let view = cx.entity().downgrade();
        let images = ImagePlaceholders::new("", {
            let view = view.clone();
            move |file, _, cx| open_link(&view, file, cx)
        });
        TextView::new(&slot.state)
            .selectable(true)
            .markdown_extensions(MarkdownExtensions::default().raw_html(false).plugin(images))
            .style(chat_style(&p))
            .shared_code_block_highlighter(self.fences.clone())
            .code_block_actions(copy_code)
            .on_link_click(move |href, _, _, cx| open_link(&view, href, cx))
            .text_size(px(BODY))
            .line_height(relative(1.6))
    }

    /// Lets go of views that have been off screen for a while.
    pub(super) fn trim_texts(&mut self) {
        if self.texts.len() <= KEEP {
            return;
        }
        let mut used: Vec<u64> = self.texts.values().map(|t| t.used).collect();
        used.sort_unstable_by(|a, b| b.cmp(a));
        // Never one the last frame drew.
        let oldest = used[KEEP].min(self.frame.saturating_sub(2));
        self.texts.retain(|_, t| t.used > oldest);
    }
}

fn open_link(view: &WeakEntity<ChatView>, href: &str, cx: &mut App) {
    let _ = view.update(cx, |v, cx| match chat_link(href, &v.info.cwd) {
        Some(ChatLink::Web(url)) => cx.emit(ChatEvent::OpenWeb(url)),
        Some(ChatLink::File(path, line)) => cx.emit(ChatEvent::OpenFile { path, line }),
        None => {}
    });
}
