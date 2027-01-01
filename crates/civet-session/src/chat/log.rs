//! A chat's log: its items, state and catalog, each with the revision that
//! last changed it, so a reader can ask for what changed since the last one
//! it saw (docs/CHAT.md, "Log").
//!
//! Text that only grew is answered as the new tail. For that an entry
//! remembers where its text stood at each revision a reader may hold:
//! growth no reader has seen yet is merged into one mark, so a long answer
//! costs a mark per read, not per token.

use std::collections::{BTreeSet, VecDeque};

use civet_proto::{
    ChatBody, ChatCatalog, ChatChange, ChatItem, ChatPage, ChatState, ChatText, MAX_CHAT_ITEMS,
    MAX_CHAT_TEXT_BYTES,
};

/// Most items in one page.
const PAGE_ITEMS: usize = 200;
/// A page ends after the item that takes it past this many encoded bytes
/// (one item is far below the frame limit, see [`Clipper`]).
const PAGE_BYTES: usize = 2 * 1024 * 1024;
/// Removals remembered; readers further behind start over.
const MAX_REMOVED: usize = 1000;

#[derive(Debug)]
struct Entry {
    item: ChatItem,
    /// Last change of any kind.
    rev: u64,
    /// Last change that was not an append.
    body_rev: u64,
    /// Appends since `body_rev`: (revision, length of the text before it).
    marks: Vec<(u64, usize)>,
}

/// See the module docs.
#[derive(Debug)]
pub(crate) struct Log {
    epoch: u64,
    rev: u64,
    next_id: u64,
    /// By id.
    items: VecDeque<Entry>,
    /// (revision, item id), oldest first.
    removed: VecDeque<(u64, u64)>,
    /// Readers before this revision start over.
    floor: u64,
    /// Newest revision any reader was given.
    observed: u64,
    state: ChatState,
    state_rev: u64,
    catalog: ChatCatalog,
    catalog_rev: u64,
    /// Items changed since [`Self::take_dirty`].
    dirty: BTreeSet<u64>,
}

fn text_of(body: &mut ChatBody) -> Option<&mut String> {
    match body {
        ChatBody::Text { text, .. } | ChatBody::Thinking { text, .. } => Some(text),
        _ => None,
    }
}

fn is_streaming(body: &ChatBody) -> bool {
    matches!(
        body,
        ChatBody::Text {
            streaming: true,
            ..
        } | ChatBody::Thinking {
            streaming: true,
            ..
        }
    )
}

fn encoded_len(item: &ChatItem) -> usize {
    civet_proto::encode(item).map_or(0, |b| b.len())
}

impl Log {
    pub(crate) fn new(epoch: u64, state: ChatState, catalog: ChatCatalog) -> Self {
        Self {
            epoch,
            rev: 1,
            next_id: 1,
            items: VecDeque::new(),
            removed: VecDeque::new(),
            floor: 0,
            observed: 0,
            state,
            state_rev: 1,
            catalog,
            catalog_rev: 1,
            dirty: BTreeSet::new(),
        }
    }

    #[cfg(test)]
    pub(crate) fn rev(&self) -> u64 {
        self.rev
    }

    pub(crate) fn state(&self) -> &ChatState {
        &self.state
    }

    pub(crate) fn catalog(&self) -> &ChatCatalog {
        &self.catalog
    }

    pub(crate) fn items(&self) -> impl DoubleEndedIterator<Item = &ChatItem> + ExactSizeIterator {
        self.items.iter().map(|e| &e.item)
    }

    fn index(&self, id: u64) -> Option<usize> {
        self.items.binary_search_by_key(&id, |e| e.item.id).ok()
    }

    pub(crate) fn get(&self, id: u64) -> Option<&ChatItem> {
        self.index(id).map(|i| &self.items[i].item)
    }

    fn bump(&mut self) -> u64 {
        self.rev += 1;
        self.rev
    }

    /// Add an item at the end; returns its id.
    pub(crate) fn push(&mut self, parent: Option<String>, at_ms: u64, body: ChatBody) -> u64 {
        let id = self.next_id;
        self.insert(ChatItem {
            id,
            parent,
            at_ms,
            body,
        });
        id
    }

    /// Add an item with the id it had (loading a stored log).
    fn insert(&mut self, item: ChatItem) {
        let rev = self.bump();
        self.next_id = item.id + 1;
        self.dirty.insert(item.id);
        self.items.push_back(Entry {
            item,
            rev,
            body_rev: rev,
            marks: Vec::new(),
        });
        while self.items.len() > MAX_CHAT_ITEMS {
            let oldest = self.items[0].item.id;
            self.remove(oldest);
        }
    }

    /// Change an item in place. Nothing happens if `f` leaves it as it was.
    pub(crate) fn update(&mut self, id: u64, f: impl FnOnce(&mut ChatBody)) {
        let Some(i) = self.index(id) else { return };
        let mut body = self.items[i].item.body.clone();
        f(&mut body);
        if body == self.items[i].item.body {
            return;
        }
        let rev = self.bump();
        let e = &mut self.items[i];
        e.item.body = body;
        e.rev = rev;
        e.body_rev = rev;
        e.marks.clear();
        self.dirty.insert(id);
    }

    /// Append to a text or thinking item (up to [`MAX_CHAT_TEXT_BYTES`]).
    pub(crate) fn append(&mut self, id: u64, add: &str) {
        let Some(i) = self.index(id) else { return };
        let observed = self.observed;
        let Some(text) = text_of(&mut self.items[i].item.body) else {
            return;
        };
        let at = text.len();
        let add = &add[..floor_boundary(add, MAX_CHAT_TEXT_BYTES.saturating_sub(at))];
        if add.is_empty() {
            return;
        }
        text.push_str(add);
        let rev = self.bump();
        let e = &mut self.items[i];
        e.rev = rev;
        match e.marks.last_mut() {
            Some(m) if m.0 > observed => m.0 = rev,
            _ => e.marks.push((rev, at)),
        }
        self.dirty.insert(id);
    }

    /// Drop an item.
    pub(crate) fn remove(&mut self, id: u64) {
        let Some(i) = self.index(id) else { return };
        self.items.remove(i);
        let rev = self.bump();
        self.dirty.insert(id);
        self.removed.push_back((rev, id));
        if self.removed.len() > MAX_REMOVED
            && let Some((rev, _)) = self.removed.pop_front()
        {
            self.floor = rev;
        }
    }

    /// Change the state.
    pub(crate) fn update_state(&mut self, f: impl FnOnce(&mut ChatState)) {
        let mut s = self.state.clone();
        f(&mut s);
        if s != self.state {
            self.state = s;
            self.state_rev = self.bump();
        }
    }

    /// Change the catalog.
    pub(crate) fn update_catalog(&mut self, f: impl FnOnce(&mut ChatCatalog)) {
        let mut c = self.catalog.clone();
        f(&mut c);
        if c != self.catalog {
            self.catalog = c;
            self.catalog_rev = self.bump();
        }
    }

    /// Replace every item by `items` (their ids are assigned anew, after
    /// the old ones); every reader starts over.
    pub(crate) fn replace(&mut self, items: Vec<ChatItem>) {
        self.dirty.extend(self.items.iter().map(|e| e.item.id));
        self.items.clear();
        self.removed.clear();
        let skip = items.len().saturating_sub(MAX_CHAT_ITEMS);
        for item in items.into_iter().skip(skip) {
            self.push(item.parent, item.at_ms, item.body);
        }
        self.floor = self.bump();
    }

    /// Fill an empty log with stored items (ascending ids).
    pub(crate) fn restore(&mut self, items: Vec<ChatItem>) {
        for item in items {
            if item.id >= self.next_id {
                self.insert(item);
            }
        }
        self.removed.clear();
        self.dirty.clear();
    }

    /// Items changed (or removed: None) since the last call, without the
    /// ones still being written unless `all`.
    pub(crate) fn take_dirty(&mut self, all: bool) -> Vec<(u64, Option<ChatItem>)> {
        let mut out = Vec::new();
        let mut later = BTreeSet::new();
        for id in std::mem::take(&mut self.dirty) {
            let item = self.get(id);
            if !all && item.is_some_and(|i| is_streaming(&i.body)) {
                later.insert(id);
            } else {
                out.push((id, item.cloned()));
            }
        }
        self.dirty = later;
        out
    }

    /// What [`Self::take_dirty`] gave could not be stored: it gives it again.
    pub(crate) fn still_dirty(&mut self, ids: impl IntoIterator<Item = u64>) {
        self.dirty.extend(ids);
    }

    /// Whether [`Self::read`] would have something for `since`.
    pub(crate) fn has_news(&self, epoch: u64, since: u64) -> bool {
        epoch != self.epoch || since == 0 || since != self.rev
    }

    /// What changed after `since` (the newest items for a reader that holds
    /// nothing usable). A page that is full ends early: its `rev` says how
    /// far it got.
    pub(crate) fn read(&mut self, epoch: u64, since: u64) -> ChatPage {
        let page = if epoch != self.epoch || since == 0 || since < self.floor || since > self.rev {
            self.newest()
        } else {
            self.changes(since)
        };
        self.observed = self.observed.max(page.rev);
        page
    }

    fn newest(&self) -> ChatPage {
        let (changes, more_before) = self.page_before(self.items.len());
        ChatPage {
            epoch: self.epoch,
            rev: self.rev,
            reset: true,
            more_before,
            changes,
            state: Some(self.state.clone()),
            catalog: Some(self.catalog.clone()),
        }
    }

    /// The items before `before`, newest page.
    pub(crate) fn before(&self, before: u64) -> ChatPage {
        let end = self.items.partition_point(|e| e.item.id < before);
        let (changes, more_before) = self.page_before(end);
        ChatPage {
            epoch: self.epoch,
            rev: self.rev,
            reset: false,
            more_before,
            changes,
            state: None,
            catalog: None,
        }
    }

    /// The last page of `items[..end]`, oldest first, and whether there are
    /// more before it.
    fn page_before(&self, end: usize) -> (Vec<ChatChange>, bool) {
        let mut out = Vec::new();
        let mut bytes = 0;
        for e in self.items.range(..end).rev() {
            if out.len() >= PAGE_ITEMS || bytes > PAGE_BYTES {
                break;
            }
            bytes += encoded_len(&e.item);
            out.push(ChatChange::Item(e.item.clone()));
        }
        out.reverse();
        let more = out.len() < end;
        (out, more)
    }

    fn changes(&self, since: u64) -> ChatPage {
        // (revision, the entry; None: `id` was removed).
        let mut news: Vec<(u64, u64, Option<&Entry>)> = self
            .items
            .iter()
            .filter(|e| e.rev > since)
            .map(|e| (e.rev, e.item.id, Some(e)))
            .collect();
        news.extend(
            self.removed
                .iter()
                .filter(|(rev, _)| *rev > since)
                .map(|&(rev, id)| (rev, id, None)),
        );
        news.sort_by_key(|n| n.0);
        let mut changes = Vec::new();
        let (mut bytes, mut rev, mut full) = (0, since, false);
        for (r, id, entry) in news {
            if changes.len() >= PAGE_ITEMS || bytes > PAGE_BYTES {
                full = true;
                break;
            }
            rev = r;
            let Some(e) = entry else {
                changes.push(ChatChange::Removed { id });
                continue;
            };
            let grown_from = (e.body_rev <= since)
                .then(|| e.marks.iter().find(|(r, _)| *r > since))
                .flatten();
            changes.push(match (grown_from, &e.item.body) {
                (Some(&(_, at)), ChatBody::Text { text, .. } | ChatBody::Thinking { text, .. }) => {
                    bytes += text.len() - at;
                    ChatChange::Append {
                        id,
                        at: at as u64,
                        text: text[at..].to_owned(),
                    }
                }
                _ => {
                    bytes += encoded_len(&e.item);
                    ChatChange::Item(e.item.clone())
                }
            });
        }
        ChatPage {
            epoch: self.epoch,
            rev: if full { rev } else { self.rev },
            reset: false,
            more_before: false,
            changes,
            state: (!full && self.state_rev > since).then(|| self.state.clone()),
            catalog: (!full && self.catalog_rev > since).then(|| self.catalog.clone()),
        }
    }
}

/// The largest char boundary of `s` at or below `at`.
pub(crate) fn floor_boundary(s: &str, at: usize) -> usize {
    if at >= s.len() {
        return s.len();
    }
    (0..=at).rev().find(|&i| s.is_char_boundary(i)).unwrap_or(0)
}

/// `s` cut at its end to [`MAX_CHAT_TEXT_BYTES`].
pub(crate) fn clip(s: &str) -> ChatText {
    clip_to(s, MAX_CHAT_TEXT_BYTES)
}

fn clip_to(s: &str, max: usize) -> ChatText {
    let end = floor_boundary(s, max);
    ChatText {
        text: s[..end].to_owned(),
        clipped: (s.len() - end) as u64,
    }
}

/// `s` cut in its middle to [`MAX_CHAT_TEXT_BYTES`]: a tool's output says
/// the most at its ends.
pub(crate) fn clip_middle(s: &str) -> ChatText {
    if s.len() <= MAX_CHAT_TEXT_BYTES {
        return clip(s);
    }
    let half = (MAX_CHAT_TEXT_BYTES - 1) / 2;
    let head = floor_boundary(s, half);
    let mut tail = s.len() - half;
    while !s.is_char_boundary(tail) {
        tail += 1;
    }
    ChatText {
        text: format!("{}\n{}", &s[..head], &s[tail..]),
        clipped: (tail - head) as u64,
    }
}

/// `s` cut to [`MAX_CHAT_TEXT_BYTES`], saying so, for texts that have no
/// other way to.
pub(crate) fn clip_noting(s: &str) -> String {
    if s.len() <= MAX_CHAT_TEXT_BYTES {
        return s.to_owned();
    }
    let t = clip_to(s, MAX_CHAT_TEXT_BYTES - 64);
    format!("{}\n\n[{} more bytes not shown]", t.text, t.clipped)
}

/// Clips several texts of one item, so that together they stay far below a
/// frame.
#[derive(Debug)]
pub(crate) struct Clipper {
    left: usize,
}

impl Default for Clipper {
    fn default() -> Self {
        Self {
            left: 8 * MAX_CHAT_TEXT_BYTES,
        }
    }
}

impl Clipper {
    pub(crate) fn clip(&mut self, s: &str) -> ChatText {
        let t = clip_to(s, self.left.min(MAX_CHAT_TEXT_BYTES));
        self.left -= t.text.len();
        t
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn log() -> Log {
        Log::new(7, ChatState::default(), ChatCatalog::default())
    }

    fn text(t: &str, streaming: bool) -> ChatBody {
        ChatBody::Text {
            text: t.into(),
            streaming,
        }
    }

    /// What a client does with pages.
    #[derive(Default)]
    struct Reader {
        epoch: u64,
        rev: u64,
        items: std::collections::BTreeMap<u64, ChatItem>,
    }

    impl Reader {
        fn apply(&mut self, page: ChatPage) {
            if page.reset {
                self.items.clear();
            }
            (self.epoch, self.rev) = (page.epoch, page.rev);
            for c in page.changes {
                match c {
                    ChatChange::Item(i) => {
                        self.items.insert(i.id, i);
                    }
                    ChatChange::Append { id, at, text } => {
                        let t = text_of(&mut self.items.get_mut(&id).unwrap().body).unwrap();
                        assert_eq!(t.len() as u64, at);
                        t.push_str(&text);
                    }
                    ChatChange::Removed { id } => {
                        self.items.remove(&id);
                    }
                }
            }
        }

        fn poll(&mut self, log: &mut Log) {
            while log.has_news(self.epoch, self.rev) {
                self.apply(log.read(self.epoch, self.rev));
            }
            assert!(self.items.values().eq(log.items()), "reader differs");
        }
    }

    #[test]
    fn appends_are_tails_and_merge_until_read() {
        let mut l = log();
        let mut r = Reader::default();
        let id = l.push(None, 1, text("", true));
        r.poll(&mut l);
        for w in ["Hel", "lo", " wörld"] {
            l.append(id, w);
        }
        let old = r.rev;
        let page = l.read(7, r.rev);
        assert_eq!(
            page.changes,
            [ChatChange::Append {
                id,
                at: 0,
                text: "Hello wörld".into()
            }]
        );
        assert!(page.state.is_none() && page.catalog.is_none());
        r.apply(page);
        l.append(id, "!");
        l.append(id, "!");
        // Two readers at different revisions each get their own tail.
        assert!(matches!(&l.read(7, old).changes[..],
            [ChatChange::Append { at: 0, text, .. }] if text == "Hello wörld!!"));
        assert!(matches!(&l.read(7, r.rev).changes[..],
            [ChatChange::Append { at: 12, text, .. }] if text == "!!"));
        r.poll(&mut l);
        // The final text replaces the item, and is not sent as a tail.
        l.update(id, |b| *b = text("Hello", false));
        assert!(matches!(
            l.read(7, r.rev).changes[..],
            [ChatChange::Item(_)]
        ));
        r.poll(&mut l);
        assert!(!l.has_news(7, r.rev));
        // Another epoch, a future revision or none: start over.
        for (e, s) in [(8, r.rev), (7, r.rev + 5), (7, 0)] {
            assert!(l.read(e, s).reset);
        }
    }

    #[test]
    fn pages_are_bounded_and_add_up() {
        let mut l = log();
        let mut r = Reader::default();
        l.push(None, 0, text("x", false));
        r.poll(&mut l);
        for i in 0..150 {
            l.push(None, i, text("x", false));
        }
        r.poll(&mut l);
        for i in 0..250 {
            l.push(None, i, text("x", false));
        }
        let page = l.read(7, r.rev);
        assert_eq!(page.changes.len(), PAGE_ITEMS);
        assert!(page.rev < l.rev());
        r.poll(&mut l);
        // By size: 64 KiB each, so about 32 to a page.
        for _ in 0..100 {
            l.push(None, 0, text(&"y".repeat(MAX_CHAT_TEXT_BYTES), false));
        }
        let page = l.read(7, r.rev);
        assert!(page.changes.len() < 40, "{}", page.changes.len());
        assert!(civet_proto::encode(&page).unwrap().len() < 3 * 1024 * 1024);
        r.poll(&mut l);

        // From nothing: the newest, then back page by page.
        let first = l.read(0, 0);
        assert!(first.reset && first.more_before);
        let mut all = first.changes;
        loop {
            let Some(ChatChange::Item(oldest)) = all.first() else {
                panic!()
            };
            let page = l.before(oldest.id);
            assert!(!page.reset && page.state.is_none());
            let more = page.more_before;
            all.splice(0..0, page.changes);
            if !more {
                break;
            }
        }
        assert_eq!(all.len(), 501);
        assert!(l.before(1).changes.is_empty());
    }

    #[test]
    fn trimmed_and_replaced() {
        let mut l = log();
        let mut r = Reader::default();
        l.push(None, 0, text("first", false));
        r.poll(&mut l);
        for i in 0..(MAX_CHAT_ITEMS + 10) as u64 {
            l.push(None, i, text("x", false));
        }
        r.poll(&mut l);
        assert_eq!(l.items().count(), MAX_CHAT_ITEMS);
        // More removals than are remembered: a reader that far behind
        // starts over.
        let behind = r.rev;
        for i in 0..(MAX_REMOVED + 10) as u64 {
            l.push(None, i, text("y", false));
        }
        assert!(l.read(7, behind).reset);

        let last = l.items().last().unwrap().id;
        let before = l.rev();
        l.take_dirty(true);
        l.replace(vec![ChatItem {
            id: 1,
            parent: None,
            at_ms: 5,
            body: text("imported", false),
        }]);
        assert_eq!(l.items().next().unwrap().id, last + 1);
        let page = l.read(7, before);
        assert!(page.reset);
        assert_eq!(page.changes.len(), 1);
        // The stored log hears of what went.
        let dirty = l.take_dirty(true);
        assert_eq!(dirty.len(), MAX_CHAT_ITEMS + 1);
        assert!(dirty.contains(&(last, None)));
    }

    #[test]
    fn state_waits_for_the_last_page() {
        let mut l = log();
        l.read(7, 0);
        let since = l.rev();
        for i in 0..250 {
            l.push(None, i, text("x", false));
        }
        l.update_state(|s| s.cost_micros = 5);
        l.update_state(|_| {});
        let a = l.read(7, since);
        assert!(a.state.is_none());
        let b = l.read(7, a.rev);
        assert_eq!(b.state.unwrap().cost_micros, 5);
        assert_eq!(b.changes.len(), 50);
        assert!(!l.has_news(7, b.rev));
    }

    #[test]
    fn dirty_leaves_out_what_is_being_written() {
        let mut l = log();
        let a = l.push(None, 0, text("a", false));
        let b = l.push(None, 0, text("b", true));
        assert!(matches!(l.take_dirty(false)[..], [(i, Some(_))] if i == a));
        assert!(l.take_dirty(false).is_empty());
        assert!(matches!(l.take_dirty(true)[..], [(i, Some(_))] if i == b));
        l.remove(a);
        assert!(matches!(l.take_dirty(false)[..], [(i, None)] if i == a));
        l.still_dirty([a, b]);
        assert!(matches!(l.take_dirty(true)[..], [(i, None), (j, Some(_))] if (i, j) == (a, b)));
    }

    #[test]
    fn clipping_keeps_characters_whole() {
        let s = "é".repeat(MAX_CHAT_TEXT_BYTES);
        let c = clip(&s);
        assert_eq!(c.text.len(), MAX_CHAT_TEXT_BYTES);
        assert_eq!(c.clipped as usize, s.len() - c.text.len());
        let long = format!("start{s}end");
        let m = clip_middle(&long);
        assert!(m.text.len() <= MAX_CHAT_TEXT_BYTES);
        assert!(m.text.starts_with("start") && m.text.ends_with("end"));
        assert_eq!(m.text.len() - 1 + m.clipped as usize, long.len());
        assert_eq!(clip_middle("ok").clipped, 0);
        assert!(clip_noting(&s).len() <= MAX_CHAT_TEXT_BYTES);
        let mut l = log();
        let id = l.push(None, 0, text(&"a".repeat(MAX_CHAT_TEXT_BYTES - 1), true));
        l.append(id, "é");
        l.append(id, "bc");
        assert!(matches!(&l.get(id).unwrap().body,
            ChatBody::Text { text, .. } if text.len() == MAX_CHAT_TEXT_BYTES && text.ends_with('b')));
    }
}
