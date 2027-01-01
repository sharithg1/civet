//! Rendered Markdown for a file tab (MarkdownView.tsx): GitHub-flavoured
//! (tables, task lists, strikethrough, autolinks) through gpui-base's
//! `TextView`; raw HTML shows as the text it is written as. Links route
//! through [`crate::logic::markdown::resolve_link`]: web links open in the
//! browser, other worktree files go to the `on_open_file` callback, and
//! `#heading` links scroll to the heading (slugged as GitHub does, see
//! [`Slugger`]). Images other than `data:` show as a placeholder (worktree
//! files aren't loaded); fenced code is highlighted by its info string.

use std::cell::Cell;
use std::ops::Range;
use std::rc::Rc;
use std::sync::Arc;

use gpui::prelude::FluentBuilder as _;
use gpui::{
    App, AppContext as _, Context, Entity, FontWeight, InteractiveElement as _, IntoElement,
    ParentElement as _, Pixels, Render, SharedString, StatefulInteractiveElement as _,
    StyleRefinement, Styled as _, Window, canvas, div, px, relative, rems, svg,
};
use gpui_base::text::{
    CodeBlock, MarkdownExtensions, MarkdownNode, MarkdownParseContext, MarkdownPlugin, TextView,
    TextViewState, TextViewStyle, markdown_ast as mdast,
};

use crate::logic::highlight::{highlight_runs, language_for_fence};
use crate::logic::markdown::{
    MarkdownLink, Slugger, is_data_image, is_markdown_path, resolve_link,
};
use crate::theme::{ActivePalette as _, MONO_FONT, Palette, radius, text};

/// The column the text keeps to (`max-w-[860px]`, padding included).
const MAX_WIDTH: f32 = 860.;
/// `px-8`.
const PAD_X: f32 = 32.;
/// `py-6`.
const PAD_Y: f32 = 24.;
/// Body text: 14 px, line height 1.6.
const BODY_SIZE: f32 = 14.;

/// What a click on a link did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LinkAction {
    /// Opened in the browser.
    Web(String),
    /// Went to `on_open_file`: the worktree-relative path, and the heading
    /// to scroll to once it shows (Markdown targets only).
    File {
        path: String,
        anchor: Option<String>,
    },
    /// Scrolled to a heading of this document.
    Anchor(String),
    /// Not a link we can follow (TS: the "Can't open …" toast).
    Unresolved(String),
}

type FileHandler = Rc<dyn Fn(&str, Option<&str>, &mut Window, &mut App)>;
type UrlHandler = Rc<dyn Fn(&str, &mut Window, &mut App)>;

/// The headings' anchors in document order: their GitHub-style ids (unique,
/// `-1`, `-2` for repeats) and source ranges.
pub fn heading_anchors(text: &str) -> Vec<(String, Range<usize>)> {
    fn walk(node: &mdast::Node, slugger: &mut Slugger, out: &mut Vec<(String, Range<usize>)>) {
        if let mdast::Node::Heading(h) = node {
            let id = slugger.slug(&node.to_string());
            // The heading's inline content (its text in the rendered view).
            let range = match (h.children.first(), h.children.last()) {
                (Some(first), Some(last)) => first
                    .position()
                    .zip(last.position())
                    .map(|(a, b)| a.start.offset..b.end.offset),
                _ => None,
            };
            if let Some(range) =
                range.or_else(|| node.position().map(|p| p.start.offset..p.end.offset))
            {
                out.push((id, range));
            }
        }
        for child in node.children().into_iter().flatten() {
            walk(child, slugger, out);
        }
    }
    let Ok(root) = markdown::to_mdast(text, &markdown::ParseOptions::gfm()) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    walk(&root, &mut Slugger::new(), &mut out);
    out
}

/// A Markdown document, rendered.
pub struct MarkdownView {
    /// The file's path in its worktree (links resolve against it).
    path: String,
    state: Entity<TextViewState>,
    anchors: Vec<(String, Range<usize>)>,
    /// A heading to scroll to once the text is laid out.
    pending_anchor: Option<String>,
    /// The view's width last frame, for the centred column.
    width: Rc<Cell<Pixels>>,
    on_open_file: Option<FileHandler>,
    on_open_web: Option<UrlHandler>,
    on_unresolved: Option<UrlHandler>,
    last_link: Option<LinkAction>,
}

impl MarkdownView {
    /// `text`, the contents of `path` (worktree-relative).
    pub fn new(path: impl Into<String>, text: &str, cx: &mut Context<Self>) -> Self {
        let state = cx.new(|cx| TextViewState::markdown(text, cx));
        // Parses land asynchronously: a pending anchor waits for one.
        cx.observe(&state, |this, _, cx| this.try_pending_anchor(cx))
            .detach();
        Self {
            path: path.into(),
            state,
            anchors: heading_anchors(text),
            pending_anchor: None,
            width: Rc::new(Cell::new(Pixels::ZERO)),
            on_open_file: None,
            on_open_web: None,
            on_unresolved: None,
            last_link: None,
        }
    }

    /// Called for a link to another file of the worktree: its path, and the
    /// heading to scroll to when it is Markdown (pass it to that view's
    /// [`Self::scroll_to_anchor`]).
    pub fn on_open_file(
        mut self,
        f: impl Fn(&str, Option<&str>, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.on_open_file = Some(Rc::new(f));
        self
    }

    /// Called for a web link instead of opening the browser.
    pub fn on_open_web(mut self, f: impl Fn(&str, &mut Window, &mut App) + 'static) -> Self {
        self.on_open_web = Some(Rc::new(f));
        self
    }

    /// Called for a link that can't be followed (show "Can't open …").
    pub fn on_unresolved(mut self, f: impl Fn(&str, &mut Window, &mut App) + 'static) -> Self {
        self.on_unresolved = Some(Rc::new(f));
        self
    }

    /// Replaces the text (the file changed on disk).
    pub fn set_text(&mut self, text: &str, cx: &mut Context<Self>) {
        self.anchors = heading_anchors(text);
        self.state.update(cx, |s, cx| s.set_text(text, cx));
        cx.notify();
    }

    /// The text view's state (selection, rendered text, scrolling).
    pub fn text_state(&self) -> &Entity<TextViewState> {
        &self.state
    }

    /// The heading ids, in document order.
    pub fn anchors(&self) -> impl Iterator<Item = &str> {
        self.anchors.iter().map(|(id, _)| id.as_str())
    }

    /// What the last link click did.
    pub fn last_link(&self) -> Option<&LinkAction> {
        self.last_link.as_ref()
    }

    /// Scrolls heading `id` (a slug, as in `#id`) to the top, now or once
    /// the text is laid out. Returns false if there is no such heading.
    pub fn scroll_to_anchor(&mut self, id: &str, cx: &mut Context<Self>) -> bool {
        if !self.anchors.iter().any(|(a, _)| a == id) {
            return false;
        }
        self.pending_anchor = Some(id.to_string());
        self.try_pending_anchor(cx);
        true
    }

    fn try_pending_anchor(&mut self, cx: &mut Context<Self>) {
        let Some(id) = self.pending_anchor.clone() else {
            return;
        };
        let Some((_, source)) = self.anchors.iter().find(|(a, _)| *a == id).cloned() else {
            self.pending_anchor = None;
            return;
        };
        let done = self.state.update(cx, |s, cx| {
            let rendered = s.rendered_text();
            match rendered.range_for_source(source) {
                Some(range) => s.reveal_range(range, cx).is_ok(),
                None => false,
            }
        });
        if done {
            self.pending_anchor = None;
        }
    }

    /// Follows a link's `href` as MarkdownView.tsx does.
    pub fn follow(&mut self, href: &str, window: &mut Window, cx: &mut Context<Self>) {
        let action = match resolve_link(&self.path, href) {
            None => LinkAction::Unresolved(href.to_string()),
            Some(MarkdownLink::Web { url }) => LinkAction::Web(url),
            Some(MarkdownLink::Anchor { id }) => LinkAction::Anchor(id),
            Some(MarkdownLink::File { path, hash }) => {
                let anchor = (!hash.is_empty() && is_markdown_path(&path)).then_some(hash);
                LinkAction::File { path, anchor }
            }
        };
        self.last_link = Some(action.clone());
        match action {
            LinkAction::Unresolved(href) => {
                if let Some(f) = self.on_unresolved.clone() {
                    f(&href, window, cx);
                }
            }
            LinkAction::Web(url) => match self.on_open_web.clone() {
                Some(f) => f(&url, window, cx),
                None => cx.open_url(&url),
            },
            LinkAction::Anchor(id) => {
                self.scroll_to_anchor(&id, cx);
            }
            LinkAction::File { path, anchor } => {
                if let Some(f) = self.on_open_file.clone() {
                    f(&path, anchor.as_deref(), window, cx);
                }
            }
        }
    }

    fn open_image(&mut self, path: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.last_link = Some(LinkAction::File {
            path: path.to_string(),
            anchor: None,
        });
        if let Some(f) = self.on_open_file.clone() {
            f(path, None, window, cx);
        }
    }
}

impl std::fmt::Debug for MarkdownView {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MarkdownView")
            .field("path", &self.path)
            .finish_non_exhaustive()
    }
}

/// `main.css`'s `.markdown-body` on gpui-base's text view style.
pub(crate) fn markdown_style(p: &Palette) -> TextViewStyle {
    let border = p.border;
    let soft = p.soft;
    TextViewStyle::default()
        .with_dark(true)
        .with_foreground(p.body)
        .with_muted_foreground(p.soft)
        .with_link(p.link)
        .with_selection(p.selection)
        .with_code_background(p.muted)
        .with_border(p.border)
        // 16 px between blocks (the rem is 13 px).
        .with_paragraph_gap(rems(16. / 13.))
        .with_heading(move |level| {
            let em = match level {
                1 => 1.85,
                2 => 1.4,
                3 => 1.2,
                4 => 1.,
                _ => 0.9,
            };
            let size = px(BODY_SIZE * em);
            let mut s = StyleRefinement::default()
                .text_size(size)
                .line_height(relative(1.25))
                .font_weight(FontWeight::SEMIBOLD);
            if level <= 2 {
                s = s
                    .pb(size * 0.3)
                    .mb(px(12.))
                    .border_b_1()
                    .border_color(border);
            } else {
                s = s.pb(px(12.));
            }
            if level >= 5 {
                s = s.text_color(soft);
            }
            s
        })
        .with_code_block(
            StyleRefinement::default()
                .font_family(MONO_FONT)
                .text_size(text::SM)
                .line_height(text::SM_LINE)
                .px(px(16.))
                .py(px(12.))
                .rounded(radius::MD)
                .border_0()
                .bg(p.muted),
        )
        .with_inline_code_style(
            StyleRefinement::default()
                .font_family(MONO_FONT)
                .text_size(px(BODY_SIZE * 0.86))
                .px(px(BODY_SIZE * 0.35))
                .py(px(BODY_SIZE * 0.15))
                .rounded(px(4.))
                .bg(p.muted),
        )
        .with_blockquote_style(
            StyleRefinement::default()
                .text_color(p.soft)
                .border_l(px(3.))
                .border_color(p.border_strong)
                .pl(px(BODY_SIZE)),
        )
        // `ul { padding-left: 2em }` with the marker outside, in the item's
        // colour (gpui-base's default is a 1.4em column in the muted colour).
        .with_list_style(
            StyleRefinement::default()
                .text_color(p.body)
                .min_w(px(BODY_SIZE * 2.))
                .pr(px(BODY_SIZE * 0.75)),
        )
        // Rows on the page's background, the header unfilled (`th` has no
        // background; the TS's every-other-row stripe has no hook here).
        .with_table(StyleRefinement::default().bg(p.background))
        .with_table_cell(StyleRefinement::default().px(px(13.)).py(px(6.)))
        .with_table_head(
            StyleRefinement::default()
                .bg(p.background)
                .font_weight(FontWeight::SEMIBOLD),
        )
}

/// Fenced code in the theme's colours (plain for an unknown info string).
pub(crate) fn highlight_fence(
    block: &CodeBlock,
    syntax: &kit::theme::Syntax,
) -> Vec<(Range<usize>, gpui::HighlightStyle)> {
    let Some(lang) = block.lang().and_then(|l| language_for_fence(&l)) else {
        return Vec::new();
    };
    highlight_runs(&block.code(), lang, syntax).unwrap_or_default()
}

/// An image that isn't shown: what to label it, and the worktree file it
/// opens, if it is one.
#[derive(Debug, Clone)]
struct ImagePlaceholder {
    label: String,
    file: Option<String>,
}

type OpenImage = Arc<dyn Fn(&str, &mut Window, &mut App) + Send + Sync>;

/// Turns non-`data:` images into [`ImagePlaceholder`]s: nothing is fetched
/// because a text names it.
pub(crate) struct ImagePlaceholders {
    /// What relative paths are relative to (a file of the worktree).
    path: String,
    open: OpenImage,
}

impl ImagePlaceholders {
    pub(crate) fn new(
        path: impl Into<String>,
        open: impl Fn(&str, &mut Window, &mut App) + Send + Sync + 'static,
    ) -> Self {
        Self {
            path: path.into(),
            open: Arc::new(open),
        }
    }
}

impl MarkdownPlugin for ImagePlaceholders {
    fn name(&self) -> &str {
        "civet-image"
    }

    fn parse(&self, node: &mdast::Node, _: &MarkdownParseContext<'_>) -> Option<MarkdownNode> {
        let mdast::Node::Image(img) = node else {
            return None;
        };
        if is_data_image(&img.url) {
            return None;
        }
        let file = match resolve_link(&self.path, &img.url) {
            Some(MarkdownLink::File { path, .. }) => Some(path),
            _ => None,
        };
        let label = if !img.alt.is_empty() {
            img.alt.clone()
        } else if let Some(f) = &file {
            f.clone()
        } else if !img.url.is_empty() {
            img.url.clone()
        } else {
            "image".to_string()
        };
        Some(
            MarkdownNode::new(
                "civet-image",
                ImagePlaceholder {
                    label: label.clone(),
                    file,
                },
            )
            .text(label),
        )
    }

    fn render(&self, node: &MarkdownNode, _: &mut Window, cx: &mut App) -> impl IntoElement {
        let p = cx.palette();
        let data = node.data::<ImagePlaceholder>().cloned();
        let (label, file) = data.map_or((String::new(), None), |d| (d.label, d.file));
        let open = self.open.clone();
        div()
            .id(SharedString::from(format!("md-image-{label}")))
            .flex()
            .items_center()
            .gap(px(6.))
            .px(px(8.))
            .py(px(2.))
            .text_size(text::XS)
            .line_height(text::XS_LINE)
            .text_color(p.soft)
            .border_1()
            .border_dashed()
            .border_color(p.border_strong)
            .rounded(px(4.))
            .child(
                svg()
                    .path("icons/image.svg")
                    .size(px(14.))
                    .text_color(p.soft),
            )
            .child(
                div()
                    .when(file.is_some(), |s| s.text_color(p.link).cursor_pointer())
                    .child(label),
            )
            .when_some(file, move |s, file| {
                s.on_click(move |_, window, cx| open(&file, window, cx))
            })
    }
}

impl Render for MarkdownView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = cx.palette().clone();
        let width = self.width.get();
        let pad_x = px(PAD_X).max((width - px(MAX_WIDTH)) / 2. + px(PAD_X));
        let view = cx.entity().downgrade();
        let images = ImagePlaceholders::new(self.path.clone(), {
            let view = view.clone();
            move |file, window, cx| {
                view.update(cx, |v, cx| v.open_image(file, window, cx)).ok();
            }
        });
        let measured = self.width.clone();
        let entity = cx.entity().downgrade();
        div()
            .relative()
            .size_full()
            .min_h_0()
            .bg(p.background)
            .text_size(px(BODY_SIZE))
            .line_height(relative(1.6))
            .text_color(p.body)
            .child(
                TextView::new(&self.state)
                    .scrollable(true)
                    .selectable(true)
                    .markdown_extensions(
                        MarkdownExtensions::default().raw_html(false).plugin(images),
                    )
                    .style(markdown_style(&p))
                    .code_block_highlighter({
                        let syntax = p.syntax;
                        move |block| highlight_fence(block, &syntax)
                    })
                    // An empty corner: no language label (the TS shows none).
                    .code_block_actions(|_, _, _| div())
                    .on_link_click(move |href, _, window, cx| {
                        let href = href.to_string();
                        view.update(cx, |v, cx| v.follow(&href, window, cx)).ok();
                    })
                    .px(pad_x)
                    .py(px(PAD_Y)),
            )
            .child(
                canvas(
                    move |bounds, _, cx| {
                        if measured.get() != bounds.size.width {
                            measured.set(bounds.size.width);
                            entity.update(cx, |_, cx| cx.notify()).ok();
                        }
                    },
                    |_, _, _, _| {},
                )
                .absolute()
                .size_full(),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slugs_headings_in_order_with_repeats() {
        let text = "# Civet\n\nhi\n\n## Usage `x`\n\n- a\n\n## Usage x\n\n### Ünïcode & more!\n";
        let ids: Vec<String> = heading_anchors(text)
            .into_iter()
            .map(|(id, _)| id)
            .collect();
        assert_eq!(ids, ["civet", "usage-x", "usage-x-1", "ünïcode--more"]);
        let (_, range) = &heading_anchors(text)[0];
        assert_eq!(&text[range.clone()], "Civet");
    }
}
