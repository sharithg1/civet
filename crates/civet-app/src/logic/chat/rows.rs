//! The transcript as rows of a list: one per message, stretch of text,
//! tool call, piece of code… Rows are small so that only what is on screen
//! is laid out, and equal when they draw the same thing at the same place,
//! so the list changes only where they differ.

use std::collections::{HashMap, HashSet};

use civet_proto::{ChatBody, ChatItem, ChatOutcome, ChatTool, ChatToolDetail, ChatToolState};

use super::words::changed_path;

use super::Transcript;

/// Bytes of Markdown after which a text is cut at the next place that
/// allows it: small enough to be parsed as it is first shown.
const CHUNK: usize = 1500;
/// Subagents inside subagents drawn at most.
const MAX_DEPTH: u8 = 3;

/// What a row draws.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum RowKind {
    /// Older items exist.
    Older,
    /// The user's message.
    User(u64),
    /// A stretch of the agent's words ([`text_cuts`]).
    Text {
        id: u64,
        chunk: usize,
    },
    Thinking(u64),
    /// Several tool calls in a row that need no look, as one line, with the
    /// thoughts between them.
    Group(Vec<u64>),
    /// A tool call's line.
    Tool(u64),
    /// Code under a tool call: a segment of it when open, else its preview.
    Code {
        id: u64,
        segment: usize,
    },
    /// What else is under a tool call (a plan, answers, to-dos, a
    /// subagent's result).
    Detail(u64),
    Notice(u64),
    /// The files changed in the turn that ended with this item.
    Files(u64),
    TurnEnd(u64),
    /// A message on its way, by its place in the view's list.
    Sending(usize),
    /// The agent works.
    Working,
}

/// A row, and where it is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Row {
    pub kind: RowKind,
    /// How deep in subagents.
    pub depth: u8,
    /// Space above, px.
    pub gap: u16,
}

impl Row {
    /// The items it draws.
    pub fn items(&self) -> &[u64] {
        match &self.kind {
            RowKind::User(id)
            | RowKind::Text { id, .. }
            | RowKind::Thinking(id)
            | RowKind::Tool(id)
            | RowKind::Code { id, .. }
            | RowKind::Detail(id)
            | RowKind::Notice(id)
            | RowKind::Files(id)
            | RowKind::TurnEnd(id) => std::slice::from_ref(id),
            RowKind::Group(ids) => ids,
            RowKind::Older | RowKind::Sending(_) | RowKind::Working => &[],
        }
    }
}

/// How much of a tool call shows under its line.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Fold {
    Nothing,
    /// The end of the output, the start of a diff.
    Part,
    All,
}

/// How much of `tool` shows: what the user chose for it (opened or closed),
/// else nothing once it went well, and a part while it runs, waits or after
/// it failed.
pub fn shown(tool: &ChatTool, choice: Option<bool>) -> Fold {
    match (choice, tool.state) {
        (Some(true), _) => Fold::All,
        (Some(false), _) | (None, ChatToolState::Done | ChatToolState::Denied) => Fold::Nothing,
        (None, _) => Fold::Part,
    }
}

/// Whether the group of `ids` is open: as the user left it. A call opened
/// before it was in a group opens the group it comes into.
pub fn group_open(ids: &[u64], groups: &HashMap<u64, bool>, open: &HashMap<u64, bool>) -> bool {
    ids.iter().any(|id| match groups.get(id) {
        Some(open) => *open,
        None => open.get(id) == Some(&true),
    })
}

/// What the rows depend on.
pub struct RowInput<'a> {
    pub transcript: &'a Transcript,
    /// Items, and groups by their items, that the user opened (true) or
    /// closed ([`shown`], [`group_open`]).
    pub open: &'a HashMap<u64, bool>,
    pub open_groups: &'a HashMap<u64, bool>,
    /// How many stretches a text has.
    pub chunks: &'a mut dyn FnMut(&ChatItem) -> usize,
    /// How many segments of code are under a tool call (0: none).
    pub segments: &'a mut dyn FnMut(&ChatItem, bool) -> usize,
    /// Messages on their way.
    pub sending: usize,
    /// Whether to say that the agent works.
    pub working: bool,
}

impl std::fmt::Debug for RowInput<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RowInput")
            .field("sending", &self.sending)
            .field("working", &self.working)
            .finish_non_exhaustive()
    }
}

/// The transcript's rows, top to bottom.
pub fn build_rows(mut input: RowInput<'_>) -> Vec<Row> {
    let transcript = input.transcript;
    let mut calls = HashSet::new();
    let mut children: HashMap<&str, Vec<&ChatItem>> = HashMap::new();
    let mut rows = Rows::default();
    // Of a turn that began before what is held, not every change is known.
    let (mut whole, mut changed) = (!transcript.more_before(), false);
    for item in transcript.items() {
        match &item.body {
            ChatBody::Tool(t) => {
                calls.insert(t.call.as_str());
                changed |= changed_path(t).is_some();
            }
            ChatBody::TurnEnd { .. } if item.parent.is_none() => {
                if whole && changed {
                    rows.changed.insert(item.id);
                }
                (whole, changed) = (true, false);
            }
            _ => {}
        }
        if let Some(p) = &item.parent {
            children.entry(p).or_default().push(item);
        }
    }
    let top: Vec<&ChatItem> = transcript
        .items()
        .filter(|i| match &i.parent {
            None => true,
            // Its subagent's call isn't here: an older page has it, or it
            // was trimmed and never comes.
            Some(p) => !calls.contains(p.as_str()) && !transcript.more_before(),
        })
        .collect();
    if transcript.more_before() {
        rows.push(RowKind::Older, 0);
    }
    level(&mut rows, &top, &children, 0, &mut input);
    for i in 0..input.sending {
        rows.push(RowKind::Sending(i), 0);
    }
    if input.working {
        rows.push(RowKind::Working, 0);
    }
    rows.list
}

#[derive(Default)]
struct Rows {
    list: Vec<Row>,
    /// Ends of turns that changed files.
    changed: HashSet<u64>,
}

impl Rows {
    fn push(&mut self, kind: RowKind, depth: u8) {
        let gap = self.list.last().map_or(0, |prev| gap(&prev.kind, &kind));
        self.list.push(Row { kind, depth, gap });
    }
}

/// The space between two rows.
fn gap(prev: &RowKind, next: &RowKind) -> u16 {
    use RowKind as R;
    let quiet = |k: &R| matches!(k, R::Tool(_) | R::Group(_) | R::Thinking(_));
    match (prev, next) {
        (R::Older, _) => 8,
        (R::Code { id: a, .. }, R::Code { id: b, .. }) if a == b => 0,
        (R::Tool(_), R::Code { .. } | R::Detail(_)) => 4,
        (R::Text { id: a, .. }, R::Text { id: b, .. }) if a == b => 12,
        (_, R::User(_) | R::Sending(_)) => 28,
        (R::User(_) | R::Sending(_), _) => 18,
        (_, R::Files(_)) => 16,
        (_, R::TurnEnd(_)) => 8,
        (a, b) if quiet(a) && quiet(b) => 2,
        (R::Code { .. } | R::Detail(_), b) if quiet(b) => 10,
        _ => 12,
    }
}

fn level(
    rows: &mut Rows,
    items: &[&ChatItem],
    children: &HashMap<&str, Vec<&ChatItem>>,
    depth: u8,
    input: &mut RowInput<'_>,
) {
    let mut i = 0;
    while i < items.len() {
        let run = run_of_calls(&items[i..]);
        if run > 0 {
            let ids: Vec<u64> = items[i..i + run].iter().map(|x| x.id).collect();
            let open = group_open(&ids, input.open_groups, input.open);
            rows.push(RowKind::Group(ids), depth);
            if open {
                for x in &items[i..i + run] {
                    item_rows(rows, x, children, depth + 1, input);
                }
            }
            i += run;
        } else {
            item_rows(rows, items[i], children, depth, input);
            i += 1;
        }
    }
}

/// How many of `items`, from the first, make one group: from a call to the
/// last one before anything else than calls that [`folds`] and thoughts. 0
/// for fewer than two calls.
fn run_of_calls(items: &[&ChatItem]) -> usize {
    let (mut calls, mut run) = (0, 0);
    for (i, item) in items.iter().enumerate() {
        match &item.body {
            ChatBody::Tool(t) if folds(t) => (calls, run) = (calls + 1, i + 1),
            ChatBody::Thinking {
                streaming: false, ..
            } if calls > 0 => {}
            _ => break,
        }
    }
    if calls >= 2 { run } else { 0 }
}

/// A call that says enough as one of several: it went well, or only looks
/// at something. Not one that failed, was refused or waits for the user.
fn folds(t: &ChatTool) -> bool {
    use ChatToolDetail as D;
    match t.state {
        ChatToolState::Done => {
            !matches!(t.detail, D::Agent { .. } | D::Question(_) | D::Plan { .. })
        }
        ChatToolState::Running | ChatToolState::Preparing => {
            matches!(t.detail, D::Read { .. } | D::Search { .. } | D::Web { .. })
        }
        _ => false,
    }
}

fn item_rows(
    rows: &mut Rows,
    item: &ChatItem,
    children: &HashMap<&str, Vec<&ChatItem>>,
    depth: u8,
    input: &mut RowInput<'_>,
) {
    let id = item.id;
    match &item.body {
        ChatBody::User { .. } => rows.push(RowKind::User(id), depth),
        ChatBody::Text { text, .. } => {
            if !text.trim().is_empty() {
                for chunk in 0..(input.chunks)(item) {
                    rows.push(RowKind::Text { id, chunk }, depth);
                }
            }
        }
        ChatBody::Thinking {
            text, streaming, ..
        } => {
            if *streaming || !text.trim().is_empty() {
                rows.push(RowKind::Thinking(id), depth);
            }
        }
        ChatBody::Tool(t) => tool_rows(rows, item, t, children, depth, input),
        ChatBody::Notice(_) => rows.push(RowKind::Notice(id), depth),
        // A subagent's turns are its own business.
        ChatBody::TurnEnd {
            outcome,
            duration_ms,
        } => {
            if depth == 0 && rows.changed.contains(&id) {
                rows.push(RowKind::Files(id), depth);
            }
            if depth == 0 && (*outcome != ChatOutcome::Completed || *duration_ms > 0) {
                rows.push(RowKind::TurnEnd(id), depth);
            }
        }
    }
}

fn tool_rows(
    rows: &mut Rows,
    item: &ChatItem,
    tool: &ChatTool,
    children: &HashMap<&str, Vec<&ChatItem>>,
    depth: u8,
    input: &mut RowInput<'_>,
) {
    let id = item.id;
    let shown = shown(tool, input.open.get(&id).copied());
    let open = shown == Fold::All;
    rows.push(RowKind::Tool(id), depth);
    match &tool.detail {
        ChatToolDetail::Agent { .. } if open => {
            let own = children.get(tool.call.as_str());
            match own {
                Some(own) if depth < MAX_DEPTH => level(rows, own, children, depth + 1, input),
                _ if tool.output.as_ref().is_some_and(|o| !o.text.is_empty()) => {
                    rows.push(RowKind::Detail(id), depth + 1);
                }
                _ => {}
            }
        }
        ChatToolDetail::Todos(_) if open => rows.push(RowKind::Detail(id), depth),
        // While it asks, it is asked below.
        ChatToolDetail::Plan { .. } | ChatToolDetail::Question(_)
            if tool.state != ChatToolState::Asking =>
        {
            rows.push(RowKind::Detail(id), depth);
        }
        _ if shown == Fold::Nothing => {}
        _ => {
            let n = (input.segments)(item, open);
            for segment in 0..if open { n } else { n.min(1) } {
                rows.push(RowKind::Code { id, segment }, depth);
            }
        }
    }
}

/// Where a Markdown text is cut into stretches that render the same apart
/// (byte offsets, without the start and end): at blank lines outside code
/// fences and lists. Text that grew only adds cuts, so `cuts` are those of
/// what was there before.
pub fn text_cuts(text: &str, cuts: &mut Vec<usize>) {
    let start = cuts.last().copied().unwrap_or(0);
    let mut last = start;
    let mut at = start;
    let mut blank = false;
    let mut fence: Option<(char, usize)> = None;
    // A line that isn't whole yet may still turn into a list or a fence.
    for line in text[start..]
        .split_inclusive('\n')
        .filter(|l| l.ends_with('\n'))
    {
        let body = line.trim_end();
        if fence.is_none() && blank && at - last >= CHUNK && starts_block(body) {
            cuts.push(at);
            last = at;
        }
        let mark = body.trim_start();
        if let Some(c) = mark.chars().next().filter(|c| matches!(c, '`' | '~')) {
            let n = mark.chars().take_while(|x| *x == c).count();
            match fence {
                None if n >= 3 => fence = Some((c, n)),
                Some((f, m)) if f == c && n >= m && mark.len() == n => fence = None,
                _ => {}
            }
        }
        blank = body.is_empty();
        at += line.len();
    }
}

/// Whether a line after a blank one starts a block of its own (not a list's
/// next item, or something inside one).
fn starts_block(line: &str) -> bool {
    let Some(first) = line.chars().next() else {
        return false;
    };
    if first.is_whitespace() || first == '|' {
        return false;
    }
    let rest = line.trim_start_matches(|c: char| c.is_ascii_digit());
    let ordered = rest.len() < line.len() && rest.starts_with(['.', ')']);
    let bullet = matches!(first, '-' | '*' | '+') && line[1..].starts_with([' ', '\t']);
    !ordered && !bullet
}

/// The stretch of `text` from cut `chunk`.
pub fn text_chunk<'a>(text: &'a str, cuts: &[usize], chunk: usize) -> &'a str {
    let from = match chunk {
        0 => 0,
        n => cuts.get(n - 1).copied().unwrap_or(text.len()),
    };
    let to = cuts.get(chunk).copied().unwrap_or(text.len());
    text.get(from..to).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use civet_proto::{ChatChange, ChatInput, ChatPage, ChatText};

    use super::*;

    fn item(id: u64, body: ChatBody) -> ChatItem {
        ChatItem {
            id,
            parent: None,
            at_ms: 0,
            body,
        }
    }

    fn tool(id: u64, detail: ChatToolDetail) -> ChatItem {
        item(
            id,
            ChatBody::Tool(ChatTool {
                call: format!("c{id}"),
                name: "T".into(),
                detail,
                state: ChatToolState::Done,
                output: Some(ChatText {
                    text: "out".into(),
                    clipped: 0,
                }),
                duration_ms: None,
            }),
        )
    }

    fn read(id: u64) -> ChatItem {
        tool(
            id,
            ChatToolDetail::Read {
                path: "a".into(),
                offset: None,
                limit: None,
            },
        )
    }

    fn text(id: u64) -> ChatItem {
        item(
            id,
            ChatBody::Text {
                text: "hi".into(),
                streaming: false,
            },
        )
    }

    fn agent(id: u64) -> ChatItem {
        tool(
            id,
            ChatToolDetail::Agent {
                description: "look".into(),
                kind: None,
                prompt: ChatText::default(),
            },
        )
    }

    fn child(mut i: ChatItem, of: u64) -> ChatItem {
        i.parent = Some(format!("c{of}"));
        i
    }

    fn rows(items: Vec<ChatItem>, more_before: bool, open: &[u64], groups: &[u64]) -> Vec<Row> {
        let mut t = Transcript::default();
        t.apply(
            0,
            &ChatPage {
                epoch: 1,
                rev: 1,
                reset: true,
                more_before,
                changes: items.into_iter().map(ChatChange::Item).collect(),
                state: None,
                catalog: None,
            },
        )
        .unwrap();
        build_rows(RowInput {
            transcript: &t,
            open: &open.iter().map(|id| (*id, true)).collect(),
            open_groups: &groups.iter().map(|id| (*id, true)).collect(),
            chunks: &mut |_| 1,
            segments: &mut |i, open| {
                crate::logic::chat::Body::of(
                    match &i.body {
                        ChatBody::Tool(t) => t,
                        b => panic!("{b:?}"),
                    },
                    open,
                )
                .map_or(0, |b| b.segments())
            },
            sending: 0,
            working: false,
        })
    }

    fn kinds(rows: &[Row]) -> Vec<(RowKind, u8)> {
        rows.iter().map(|r| (r.kind.clone(), r.depth)).collect()
    }

    #[test]
    fn quiet_calls_in_a_row_are_one_line_until_opened() {
        let items = vec![text(1), read(2), read(3), text(4), read(5)];
        assert_eq!(
            kinds(&rows(items.clone(), false, &[], &[])),
            [
                (RowKind::Text { id: 1, chunk: 0 }, 0),
                (RowKind::Group(vec![2, 3]), 0),
                (RowKind::Text { id: 4, chunk: 0 }, 0),
                (RowKind::Tool(5), 0),
            ]
        );
        // Opened by any of its calls; one of those opened too.
        assert_eq!(
            kinds(&rows(items, false, &[3], &[3]))[1..5],
            [
                (RowKind::Group(vec![2, 3]), 0),
                (RowKind::Tool(2), 1),
                (RowKind::Tool(3), 1),
                (RowKind::Code { id: 3, segment: 0 }, 1),
            ]
        );
    }

    #[test]
    fn a_call_that_asks_stands_alone() {
        let mut ask = read(2);
        if let ChatBody::Tool(t) = &mut ask.body {
            t.state = ChatToolState::Asking;
        }
        assert_eq!(
            kinds(&rows(vec![read(1), ask, read(3)], false, &[], &[])),
            [
                (RowKind::Tool(1), 0),
                (RowKind::Tool(2), 0),
                (RowKind::Tool(3), 0)
            ]
        );
    }

    fn command(id: u64, state: ChatToolState) -> ChatItem {
        let mut c = tool(
            id,
            ChatToolDetail::Command {
                command: "ls".into(),
                description: None,
                background: false,
            },
        );
        if let ChatBody::Tool(t) = &mut c.body {
            t.state = state;
        }
        c
    }

    fn thought(id: u64) -> ChatItem {
        item(
            id,
            ChatBody::Thinking {
                text: "hm".into(),
                streaming: false,
                duration_ms: None,
            },
        )
    }

    fn turn_end(id: u64) -> ChatItem {
        item(
            id,
            ChatBody::TurnEnd {
                outcome: ChatOutcome::Completed,
                duration_ms: 5,
            },
        )
    }

    #[test]
    fn what_went_well_is_closed_and_the_rest_shows() {
        use ChatToolState as S;
        for (state, code) in [
            (S::Done, false),
            (S::Denied, false),
            (S::Running, true),
            (S::Asking, true),
            (S::Failed, true),
            (S::Interrupted, true),
        ] {
            let n = rows(vec![command(1, state)], false, &[], &[]).len();
            assert_eq!(n == 2, code, "{state:?}");
            let ChatBody::Tool(t) = command(1, state).body else {
                unreachable!()
            };
            // What the user chose stays, whatever becomes of the call.
            assert_eq!(shown(&t, Some(true)), Fold::All);
            assert_eq!(shown(&t, Some(false)), Fold::Nothing);
        }
    }

    #[test]
    fn calls_group_over_thoughts_but_not_over_what_matters() {
        use ChatToolState as S;
        let items = vec![
            thought(1),
            command(2, S::Done),
            thought(3),
            read(4),
            thought(5),
            text(6),
            command(7, S::Done),
            command(8, S::Failed),
            command(9, S::Done),
            command(10, S::Done),
            command(11, S::Running),
        ];
        assert_eq!(
            kinds(&rows(items.clone(), false, &[], &[])),
            [
                RowKind::Thinking(1),
                RowKind::Group(vec![2, 3, 4]),
                RowKind::Thinking(5),
                RowKind::Text { id: 6, chunk: 0 },
                RowKind::Tool(7),
                RowKind::Tool(8),
                RowKind::Code { id: 8, segment: 0 },
                RowKind::Group(vec![9, 10]),
                RowKind::Tool(11),
                RowKind::Code { id: 11, segment: 0 },
            ]
            .map(|k| (k, 0))
        );
        // Opened, everything is there in order.
        assert_eq!(
            kinds(&rows(items, false, &[], &[4]))[2..5],
            [
                (RowKind::Tool(2), 1),
                (RowKind::Thinking(3), 1),
                (RowKind::Tool(4), 1)
            ]
        );
    }

    #[test]
    fn a_call_opened_before_it_was_grouped_stays_open() {
        let (open, none) = (HashMap::from([(3, true)]), HashMap::new());
        assert!(group_open(&[2, 3], &none, &open));
        assert!(!group_open(&[2, 4], &none, &open));
        // Until the group is closed; one that joins later is seen again.
        let closed = HashMap::from([(2, false), (3, false)]);
        assert!(!group_open(&[2, 3], &closed, &open));
        let open = HashMap::from([(3, true), (4, true)]);
        assert!(group_open(&[2, 3, 4], &closed, &open));
    }

    #[test]
    fn a_turn_that_changed_files_ends_with_them() {
        let write = |id| {
            tool(
                id,
                ChatToolDetail::Write {
                    path: "a".into(),
                    content: ChatText::default(),
                },
            )
        };
        let ends = |items, more| -> Vec<RowKind> {
            rows(items, more, &[], &[])
                .into_iter()
                .map(|r| r.kind)
                .filter(|k| matches!(k, RowKind::Files(_) | RowKind::TurnEnd(_)))
                .collect()
        };
        let items = vec![
            write(1),
            turn_end(2),
            read(3),
            turn_end(4),
            agent(5),
            child(write(6), 5),
            turn_end(7),
        ];
        let later = [RowKind::TurnEnd(4), RowKind::Files(7), RowKind::TurnEnd(7)];
        let mut all = vec![RowKind::Files(2), RowKind::TurnEnd(2)];
        all.extend(later.clone());
        assert_eq!(ends(items.clone(), false), all);
        // The first turn's start isn't held: its list would lack some.
        assert_eq!(ends(items, true)[1..], later);
    }

    #[test]
    fn a_subagents_items_are_under_its_call() {
        let items = vec![
            agent(1),
            child(text(2), 1),
            child(agent(3), 1),
            child(text(4), 3),
        ];
        assert_eq!(
            kinds(&rows(items.clone(), false, &[], &[])),
            [(RowKind::Tool(1), 0)]
        );
        assert_eq!(
            kinds(&rows(items, false, &[1, 3], &[])),
            [
                (RowKind::Tool(1), 0),
                (RowKind::Text { id: 2, chunk: 0 }, 1),
                (RowKind::Tool(3), 1),
                (RowKind::Text { id: 4, chunk: 0 }, 2),
            ]
        );
        // Without steps of its own it shows what it answered.
        assert_eq!(
            kinds(&rows(vec![agent(1)], false, &[1], &[]))[1],
            (RowKind::Detail(1), 1)
        );
    }

    #[test]
    fn items_of_an_absent_subagent_wait_for_the_page_with_it() {
        let items = vec![child(text(5), 1), text(6)];
        assert_eq!(
            kinds(&rows(items.clone(), true, &[], &[])),
            [(RowKind::Older, 0), (RowKind::Text { id: 6, chunk: 0 }, 0)]
        );
        assert_eq!(kinds(&rows(items, false, &[], &[])).len(), 2, "trimmed");
    }

    #[test]
    fn nothing_to_show_is_no_row() {
        let empty = |id, streaming| {
            item(
                id,
                ChatBody::Thinking {
                    text: String::new(),
                    streaming,
                    duration_ms: None,
                },
            )
        };
        assert_eq!(
            kinds(&rows(
                vec![empty(1, false), empty(2, true)],
                false,
                &[],
                &[]
            )),
            [(RowKind::Thinking(2), 0)]
        );
        let user = item(
            3,
            ChatBody::User {
                input: ChatInput::default(),
                state: civet_proto::ChatDelivery::Delivered,
            },
        );
        assert_eq!(rows(vec![user], false, &[], &[])[0].items(), [3]);
    }

    fn cuts(text: &str) -> Vec<usize> {
        let mut c = Vec::new();
        text_cuts(text, &mut c);
        c
    }

    #[test]
    fn long_text_is_cut_between_blocks() {
        let para = format!("{}\n\n", "word ".repeat(400));
        let text = format!("{para}{para}end\n");
        assert_eq!(cuts(&text), [para.len(), para.len() * 2]);
        assert_eq!(text_chunk(&text, &cuts(&text), 2), "end\n");
        assert_eq!(text_chunk("short", &[], 0), "short");
        // Not inside a fence, nor before a list's next item.
        let fenced = format!("```\n{para}{para}```\n\nafter\n");
        assert_eq!(cuts(&fenced), [fenced.len() - "after\n".len()]);
        let list = format!("1. {para}2. {para}   more\n\nafter\n");
        assert_eq!(cuts(&list), [list.len() - "after\n".len()]);
    }

    #[test]
    fn growing_text_keeps_its_cuts() {
        let para = format!("{}\n\n", "word ".repeat(350));
        let text = format!("{para}```rs\n{para}```\n\n{para}1. a\n\n{para}tail");
        let whole = cuts(&text);
        assert!(whole.len() >= 2);
        let mut grown = Vec::new();
        for end in (0..=text.len()).step_by(7).chain([text.len()]) {
            text_cuts(&text[..end], &mut grown);
        }
        assert_eq!(grown, whole);
    }
}
