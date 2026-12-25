//! The images of the conversation's messages, fetched from the host as they
//! come on screen.

use std::collections::{HashMap, VecDeque};

use civet_proto::ChatBody;
use gpui::{AppContext as _, Context};

use super::ChatView;
use crate::logic::attachments::{Attachment, AttachmentSource};
use crate::logic::chat::RowKind;
use crate::views::pictures::{Picture, picture};

/// Images kept; the oldest go first.
const KEPT: usize = 64;

/// One image.
#[derive(Debug, Clone)]
pub enum Shown {
    Loading,
    Ready(Picture),
    /// It is gone, too large or no image: its name shows.
    Failed,
}

/// Images by their path on the host, or by the name of one on its way.
#[derive(Default)]
pub struct Images {
    by_path: HashMap<String, Shown>,
    order: VecDeque<String>,
}

impl Images {
    fn put(&mut self, path: &str, shown: Shown) {
        if self.by_path.insert(path.to_owned(), shown).is_none() {
            self.order.push_back(path.to_owned());
        }
    }

    /// What was not there may be now.
    pub fn retry(&mut self) {
        self.by_path.retain(|_, s| !matches!(s, Shown::Failed));
        self.order.retain(|p| self.by_path.contains_key(p));
    }
}

impl ChatView {
    /// The image at `path`; asks the host for it the first time.
    pub(super) fn image(&mut self, path: &str, cx: &mut Context<Self>) -> Shown {
        if let Some(s) = self.images.by_path.get(path) {
            return s.clone();
        }
        let c = self.chat.read(cx);
        let data = c.api().read_file(c.host(), path);
        self.images.put(path, Shown::Loading);
        let path = path.to_owned();
        cx.spawn(async move |this, cx| {
            let shown = match data.await {
                Ok(d) => cx.background_spawn(async move { picture(&d) }).await,
                Err(e) => {
                    tracing::debug!(error = %e, "an image of a message");
                    None
                }
            };
            let _ = this.update(cx, |this, cx| this.image_came(&path, shown, cx));
        })
        .detach();
        Shown::Loading
    }

    /// Shows a file being sent as `name`, from this Mac.
    pub(super) fn image_from(&mut self, name: &str, file: &Attachment, cx: &mut Context<Self>) {
        if !file.is_image() {
            return;
        }
        self.images.put(name, Shown::Loading);
        let (name, source) = (name.to_owned(), file.source.clone());
        let decoded = cx.background_spawn(async move {
            match source {
                AttachmentSource::Bytes(data) => picture(&data),
                AttachmentSource::Local(path) => picture(&std::fs::read(path).ok()?),
            }
        });
        cx.spawn(async move |this, cx| {
            let shown = decoded.await;
            let _ = this.update(cx, |this, cx| this.image_came(&name, shown, cx));
        })
        .detach();
    }

    /// The file shown as `name` is at `path` on the host now.
    pub(super) fn image_is_at(&mut self, name: &str, path: &str) {
        if let Some(s @ Shown::Ready(_)) = self.images.by_path.get(name) {
            let s = s.clone();
            self.images.put(path, s);
        }
    }

    fn image_came(&mut self, path: &str, shown: Option<Picture>, cx: &mut Context<Self>) {
        self.images
            .put(path, shown.map_or(Shown::Failed, Shown::Ready));
        while self.images.order.len() > KEPT {
            let old = self.images.order.pop_front();
            if let Some(Shown::Ready(p)) = old.and_then(|o| self.images.by_path.remove(&o)) {
                cx.drop_image(p.image, None);
            }
        }
        // Its messages are higher now.
        let transcript = self.chat.read(cx).transcript();
        for (ix, row) in self.rows.iter().enumerate() {
            let has = match &row.kind {
                RowKind::Sending(_) => true,
                RowKind::User(id) => transcript.get(*id).is_some_and(|i| {
                    matches!(&i.body, ChatBody::User { input, .. }
                        if input.files.iter().any(|f| f == path))
                }),
                _ => false,
            };
            if has {
                self.list.remeasure_items(ix..ix + 1);
            }
        }
        cx.notify();
    }
}
