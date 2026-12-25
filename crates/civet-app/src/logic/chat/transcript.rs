//! The part of a chat's log this client holds, kept current by the
//! daemon's pages.
//!
//! What is held is always the log's newest stretch without a hole: changes
//! to items older than it are left out (paging back brings them), so the
//! oldest id held is where [`Transcript::prepend`]'s next page ends.

use std::collections::BTreeMap;

use civet_proto::{ChatBody, ChatChange, ChatItem, ChatPage};

/// A page that doesn't fit what is held: read again from the start.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Mismatch;

/// What a page changed.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Applied {
    /// Everything held before is gone.
    pub reset: bool,
    /// Items that are new, replaced or gone.
    pub changed: Vec<u64>,
    /// Items whose text only grew at its end.
    pub grown: Vec<u64>,
}

/// The items held.
#[derive(Debug, Clone, Default)]
pub struct Transcript {
    items: BTreeMap<u64, ChatItem>,
    /// Newer contents of items older than the held ones, for the page that
    /// was already on its way when they changed.
    skipped: BTreeMap<u64, ChatItem>,
    more_before: bool,
}

impl Transcript {
    /// The items, oldest first.
    pub fn items(&self) -> impl DoubleEndedIterator<Item = &ChatItem> {
        self.items.values()
    }

    pub fn get(&self, id: u64) -> Option<&ChatItem> {
        self.items.get(&id)
    }

    pub fn len(&self) -> usize {
        self.items.len()
    }

    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    /// The oldest id held.
    pub fn oldest(&self) -> Option<u64> {
        self.items.keys().next().copied()
    }

    /// The newest id held.
    pub fn newest(&self) -> Option<u64> {
        self.items.keys().next_back().copied()
    }

    /// Whether the daemon has older items than the ones held.
    pub fn more_before(&self) -> bool {
        self.more_before
    }

    /// Applies a page read with `since` (0: it starts over).
    pub fn apply(&mut self, since: u64, page: &ChatPage) -> Result<Applied, Mismatch> {
        let mut out = Applied {
            reset: page.reset || since == 0,
            ..Applied::default()
        };
        if out.reset {
            self.items.clear();
            self.skipped.clear();
            self.more_before = page.more_before;
        }
        // Older than the held stretch, when there is more before it. A page
        // that starts over defines the stretch, so nothing is older then.
        let floor = (self.more_before && !out.reset)
            .then(|| self.oldest())
            .flatten()
            .unwrap_or(0);
        for change in &page.changes {
            match change {
                ChatChange::Item(item) if item.id < floor => {
                    self.skipped.insert(item.id, item.clone());
                }
                ChatChange::Item(item) => {
                    self.items.insert(item.id, item.clone());
                    out.changed.push(item.id);
                }
                ChatChange::Append { id, at, text } => {
                    if *id < floor {
                        if let Some(item) = self.skipped.get_mut(id)
                            && !append(item, *at, text)
                        {
                            self.skipped.remove(id);
                        }
                        continue;
                    }
                    let item = self.items.get_mut(id).ok_or(Mismatch)?;
                    if !append(item, *at, text) {
                        return Err(Mismatch);
                    }
                    if !out.changed.contains(id) && !out.grown.contains(id) {
                        out.grown.push(*id);
                    }
                }
                ChatChange::Removed { id } => {
                    self.skipped.remove(id);
                    if self.items.remove(id).is_some() {
                        out.changed.push(*id);
                    }
                }
            }
        }
        Ok(out)
    }

    /// Adds a page of older items (`ReadChatBefore`); how many it brought.
    pub fn prepend(&mut self, page: &ChatPage) -> usize {
        let oldest = self.oldest().unwrap_or(u64::MAX);
        let mut added = 0;
        for change in &page.changes {
            let ChatChange::Item(item) = change else {
                continue;
            };
            if item.id < oldest {
                let item = self
                    .skipped
                    .remove(&item.id)
                    .unwrap_or_else(|| item.clone());
                self.items.insert(item.id, item);
                added += 1;
            }
        }
        // A page without items is the end, whatever it says.
        self.more_before = page.more_before && added > 0;
        added
    }
}

/// Adds `text` at byte `at` of a text item; false if it doesn't end there.
fn append(item: &mut ChatItem, at: u64, text: &str) -> bool {
    match &mut item.body {
        ChatBody::Text { text: have, .. } | ChatBody::Thinking { text: have, .. }
            if have.len() as u64 == at =>
        {
            have.push_str(text);
            true
        }
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(id: u64, text: &str) -> ChatItem {
        ChatItem {
            id,
            parent: None,
            at_ms: id,
            body: ChatBody::Text {
                text: text.into(),
                streaming: true,
            },
        }
    }

    fn page(changes: Vec<ChatChange>) -> ChatPage {
        ChatPage {
            epoch: 1,
            rev: 1,
            reset: false,
            more_before: false,
            changes,
            state: None,
            catalog: None,
        }
    }

    fn append_at(id: u64, at: u64, text: &str) -> ChatChange {
        ChatChange::Append {
            id,
            at,
            text: text.into(),
        }
    }

    fn body(t: &Transcript, id: u64) -> &str {
        match &t.get(id).unwrap().body {
            ChatBody::Text { text, .. } => text,
            b => panic!("{b:?}"),
        }
    }

    #[test]
    fn items_come_in_order_replace_and_go() {
        let mut t = Transcript::default();
        let a = t
            .apply(
                0,
                &page(vec![
                    ChatChange::Item(text(2, "two")),
                    ChatChange::Item(text(1, "one")),
                ]),
            )
            .unwrap();
        assert!(a.reset, "since 0 starts over");
        assert_eq!(t.items().map(|i| i.id).collect::<Vec<_>>(), [1, 2]);
        let a = t
            .apply(
                1,
                &page(vec![
                    ChatChange::Item(text(2, "2")),
                    ChatChange::Removed { id: 1 },
                    ChatChange::Removed { id: 77 },
                ]),
            )
            .unwrap();
        assert_eq!((a.reset, a.changed), (false, vec![2, 1]));
        assert_eq!((t.len(), body(&t, 2)), (1, "2"));
    }

    #[test]
    fn text_grows_only_where_it_ended() {
        let mut t = Transcript::default();
        t.apply(0, &page(vec![ChatChange::Item(text(1, "né"))]))
            .unwrap();
        // Offsets are bytes.
        let a = t
            .apply(1, &page(vec![append_at(1, 3, "e"), append_at(1, 4, "!")]))
            .unwrap();
        assert_eq!((a.changed.len(), a.grown), (0, vec![1]));
        assert_eq!(body(&t, 1), "née!");
        assert_eq!(t.apply(1, &page(vec![append_at(1, 3, "x")])), Err(Mismatch));
        assert_eq!(t.apply(1, &page(vec![append_at(9, 0, "x")])), Err(Mismatch));
    }

    #[test]
    fn a_reset_drops_what_was_held() {
        let mut t = Transcript::default();
        t.apply(0, &page(vec![ChatChange::Item(text(1, "a"))]))
            .unwrap();
        let mut p = page(vec![ChatChange::Item(text(5, "b"))]);
        p.reset = true;
        p.more_before = true;
        assert!(t.apply(7, &p).unwrap().reset);
        assert_eq!((t.oldest(), t.len(), t.more_before()), (Some(5), 1, true));
    }

    #[test]
    fn older_pages_join_without_a_hole() {
        let mut t = Transcript::default();
        let mut p = page(vec![ChatChange::Item(text(10, "ten"))]);
        p.more_before = true;
        t.apply(0, &p).unwrap();
        // 4 changes while it isn't held: no hole between it and 10.
        let a = t
            .apply(
                1,
                &page(vec![
                    ChatChange::Item(text(4, "four, new")),
                    append_at(4, 9, "er"),
                    append_at(3, 1, "ignored"),
                ]),
            )
            .unwrap();
        assert_eq!(a, Applied::default());
        assert_eq!(t.oldest(), Some(10));
        // The page read before that change doesn't undo it.
        let mut p = page(vec![
            ChatChange::Item(text(3, "three")),
            ChatChange::Item(text(4, "four")),
            ChatChange::Item(text(10, "stale")),
        ]);
        p.more_before = true;
        assert_eq!(t.prepend(&p), 2);
        assert_eq!(body(&t, 4), "four, newer");
        assert_eq!(body(&t, 10), "ten");
        assert!(t.more_before());
        assert_eq!(t.prepend(&p), 0);
        assert!(!t.more_before(), "an empty page is the end");
    }
}
