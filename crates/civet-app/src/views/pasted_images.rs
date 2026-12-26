//! Images pasted into a message being written: each stands in the text where
//! it was pasted, as one character would. In the text it is its
//! [`image_mark`], so moving, copying and undoing it are the field's own.

use std::path::Path;

use civet_proto::{image_mark, image_marks, without_image_marks};
use gpui::prelude::*;
use gpui::{
    App, ClipboardEntry, ClipboardItem, Context, Entity, IntoElement, ObjectFit, Subscription,
    Window, div, img, px,
};
use gpui_component::input::{
    InlineToken, InlineTokenContext, InputContent, InputEvent, TextareaState,
};

use super::pictures::{Picture, picture};
use crate::logic::attachments::{Attachment, AttachmentSource, renumbered};
use crate::logic::file_drop::{clipboard_image_name, is_image_path};
use crate::theme::{ActivePalette as _, radius, text};
use crate::views::chrome::{IconName, icon};

#[derive(Debug)]
struct Pasted {
    file: Attachment,
    picture: Option<Picture>,
}

/// The images of one field. Image `n` is the `n`th pasted since the field
/// was last emptied; one whose mark is gone stays, for undo.
#[derive(Debug)]
pub struct PastedImages {
    input: Entity<TextareaState>,
    images: Vec<Pasted>,
    _sub: Subscription,
}

/// What a paste is.
#[derive(Debug)]
pub enum Paste {
    /// Text: the field's.
    Text,
    /// Images, now in the text; and other files, to be attached.
    Taken(Vec<String>),
}

impl PastedImages {
    pub fn new(input: Entity<TextareaState>, cx: &mut Context<Self>) -> Self {
        let sub = cx.subscribe(&input, |this, _, e: &InputEvent, cx| {
            if matches!(e, InputEvent::Change) {
                this.sync(cx);
            }
        });
        Self {
            input,
            images: Vec::new(),
            _sub: sub,
        }
    }

    /// Puts what was pasted in the text at the cursor, if it is images:
    /// files copied in the Finder, or an image with no text (a screenshot).
    pub fn paste(
        &mut self,
        item: &ClipboardItem,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Paste {
        let paths: Vec<String> = item
            .entries()
            .iter()
            .filter_map(|e| match e {
                ClipboardEntry::ExternalPaths(p) => Some(p.paths()),
                _ => None,
            })
            .flatten()
            .map(|p| p.display().to_string())
            .collect();
        if !paths.is_empty() {
            let (images, others): (Vec<_>, Vec<_>) =
                paths.into_iter().partition(|p| is_image_path(p));
            for path in images {
                self.insert(Attachment::local(0, &path), window, cx);
            }
            return Paste::Taken(others);
        }
        if item.text().is_some_and(|t| !t.is_empty()) {
            return Paste::Text;
        }
        let image = item.entries().iter().find_map(|e| match e {
            ClipboardEntry::Image(i) if !i.bytes.is_empty() => Some(i.clone()),
            _ => None,
        });
        let Some(image) = image else {
            return Paste::Text;
        };
        let name = clipboard_image_name(image.format.mime_type(), std::time::SystemTime::now());
        self.insert(Attachment::bytes(0, name, image.bytes), window, cx);
        Paste::Taken(Vec::new())
    }

    /// Puts `file` in the text in place of the selection.
    pub fn insert(&mut self, file: Attachment, window: &mut Window, cx: &mut Context<Self>) {
        self.add(file, cx);
        let mark = image_mark(self.images.len());
        self.input.update(cx, |i, cx| {
            let (value, at) = (i.value(), i.selected_range());
            let before = value[..at.start].chars().next_back();
            let after = value[at.end..].chars().next();
            let space = |c: Option<char>| match c {
                Some(c) if !c.is_whitespace() => " ",
                _ => "",
            };
            // Typing goes on after a space, also at the end.
            let end = if after.is_none() { " " } else { space(after) };
            i.replace(format!("{}{mark}{end}", space(before)), window, cx);
        });
        self.sync(cx);
    }

    fn add(&mut self, file: Attachment, cx: &mut Context<Self>) {
        let source = file.source.clone();
        let decoded = cx.background_spawn(async move {
            match source {
                AttachmentSource::Bytes(data) => picture(&data),
                AttachmentSource::Local(path) => picture(&std::fs::read(Path::new(&path)).ok()?),
            }
        });
        let of = file.clone();
        self.images.push(Pasted {
            file,
            picture: None,
        });
        let ix = self.images.len() - 1;
        cx.spawn(async move |this, cx| {
            let decoded = decoded.await;
            let _ = this.update(cx, |this, cx| {
                // Sent meanwhile, there may be another in its place.
                if let Some(i) = this.images.get_mut(ix).filter(|i| i.file == of) {
                    i.picture = decoded;
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// Makes one unit of each mark in the text that is an image's. After
    /// the text was set, too: that is no change the field tells of.
    pub fn sync(&mut self, cx: &mut Context<Self>) {
        let known = self.images.len();
        self.input.update(cx, |i, cx| {
            if known == 0 && i.tokens().is_empty() {
                return;
            }
            let value = i.value();
            let mut content = InputContent::new(value.clone());
            for (range, n) in image_marks(&value) {
                if n > known {
                    continue;
                }
                let token =
                    InlineToken::new(n.to_string(), image_mark(n)).with_label(format!("Image {n}"));
                match content.clone().with_token(range, token) {
                    Ok(c) => content = c,
                    Err(e) => tracing::debug!(error = %e, "an image in the text"),
                }
            }
            // Refused while text is composed or selected across a mark:
            // the next change tries again.
            if let Err(e) = i.set_tokens(content, cx) {
                tracing::debug!(error = %e, "images in the text");
            }
        });
    }

    /// `text` with its images numbered as they come in it, and those images,
    /// then `others`: the files of a message.
    pub fn message(&self, text: &str, others: Vec<Attachment>) -> (String, Vec<Attachment>) {
        let mut order: Vec<usize> = Vec::new();
        let text = renumbered(text, self.images.len(), |n| {
            let at = order.iter().position(|o| *o == n).unwrap_or_else(|| {
                order.push(n);
                order.len() - 1
            });
            at + 1
        });
        let mut files: Vec<Attachment> = order
            .iter()
            .map(|n| self.images[n - 1].file.clone())
            .collect();
        files.extend(others);
        (text, files)
    }

    /// Takes a message of [`Self::message`] back, before the text written
    /// since: the whole text, to be set, and the files that aren't in it.
    pub fn give_back(
        &mut self,
        text: &str,
        newer: &str,
        mut files: Vec<Attachment>,
        cx: &mut Context<Self>,
    ) -> (String, Vec<Attachment>) {
        let marked = image_marks(text).into_iter().map(|m| m.1);
        let inline = marked.filter(|n| *n <= files.len()).max().unwrap_or(0);
        let others = files.split_off(inline);
        let since = std::mem::take(&mut self.images);
        let newer = renumbered(newer, since.len(), |n| n + inline);
        for file in files.into_iter().chain(since.into_iter().map(|p| p.file)) {
            self.add(file, cx);
        }
        let text = if newer.trim().is_empty() {
            text.to_owned()
        } else {
            format!("{text}\n\n{newer}")
        };
        (text, others)
    }

    /// Forgets the images: their text is gone for good.
    pub fn clear(&mut self) {
        self.images.clear();
    }

    /// Whether one of the images is in `text`.
    pub fn any_in(&self, text: &str) -> bool {
        let known = self.images.len();
        known > 0 && image_marks(text).iter().any(|(_, n)| *n <= known)
    }

    /// `text` as it can be kept without the images.
    pub fn text_only(&self, text: &str) -> String {
        if self.images.is_empty() {
            text.to_owned()
        } else {
            without_image_marks(text)
        }
    }

    /// How an image looks in the text: a small picture and its number.
    pub fn render_token(
        this: &Entity<Self>,
        token: &InlineTokenContext,
        cx: &App,
    ) -> impl IntoElement + use<> {
        let p = cx.palette();
        let shown = token
            .token()
            .id()
            .parse::<usize>()
            .ok()
            .and_then(|n| this.read(cx).images.get(n.checked_sub(1)?)?.picture.clone());
        let label = token.token().label().clone();
        let sel = format!("pasted-image:{}", token.token().id());
        div()
            .debug_selector(move || sel)
            .h(token.line_height())
            .max_w(token.available_width())
            .py(px(1.))
            .child(
                div()
                    .size_full()
                    .pl(px(2.))
                    .pr(px(6.))
                    .flex()
                    .items_center()
                    .gap(px(5.))
                    .rounded(radius::SM)
                    .bg(if token.is_selected() {
                        p.selection
                    } else {
                        p.hover_strong
                    })
                    .text_size(text::XS)
                    .text_color(p.soft)
                    .child(
                        div()
                            .w(px(22.))
                            .h(px(15.))
                            .flex()
                            .flex_none()
                            .items_center()
                            .justify_center()
                            .map(|d| match shown {
                                Some(s) => d.child(
                                    img(s.image)
                                        .size_full()
                                        .rounded(px(2.))
                                        .object_fit(ObjectFit::Cover),
                                ),
                                None => d.child(icon(IconName::FileImage, 12., p.quiet)),
                            }),
                    )
                    .child(div().min_w_0().truncate().child(label)),
            )
    }
}
