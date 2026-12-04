//! DiffView.tsx's fetching half: a diff tab of the workspace. The
//! worktree's status is polled while the tab shows, and the diff is
//! fetched again whenever the file's entry changes (kind or line counts),
//! a git action runs in the worktree (`diff_epoch`), Reload is clicked or
//! the host connects again. [`DiffView`] draws it.

use std::time::Duration;

use civet_proto::{GitChangeKind, GitDiffInfo};
use gpui::prelude::*;
use gpui::{App, ClipboardItem, Context, Entity, SharedString, Subscription, Task, Window};

use super::diff_view::{DiffContent, DiffHeader, DiffView, change_kind};
use crate::app_state::AppState;
use crate::models::changes::{
    CHANGES_POLL, Changes, ChangesPoller, change_side, find_change, git_models, kind_of,
};
use crate::models::store::{DiffSide, DiffTarget, Store};

/// The header's label: "Staged", the change's kind, or "No longer
/// changed" once the file left its group.
pub fn diff_label(target: &DiffTarget, kind: Option<GitChangeKind>) -> &'static str {
    if target.side == DiffSide::Staged {
        return "Staged";
    }
    kind.map_or("No longer changed", |k| change_kind(k).1)
}

/// A diff tab: one file's diff on one side.
pub struct DiffTab {
    host: String,
    worktree: String,
    path: String,
    target: DiffTarget,
    view: Entity<DiffView>,
    changes: Entity<Changes>,
    store: Entity<Store>,
    /// What last triggered a fetch: the entry's signature and the epoch.
    sig: String,
    epoch: u64,
    connected: bool,
    /// The last answer (None until one came).
    answer: Option<Result<GitDiffInfo, SharedString>>,
    /// Fetches made (tests).
    fetches: usize,
    _fetch: Option<Task<()>>,
    _poller: ChangesPoller,
    _subs: Vec<Subscription>,
}

impl std::fmt::Debug for DiffTab {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DiffTab")
            .field("path", &self.path)
            .field("target", &self.target)
            .field("fetches", &self.fetches)
            .finish_non_exhaustive()
    }
}

impl DiffTab {
    pub fn new(
        host: &str,
        worktree: &str,
        path: &str,
        target: DiffTarget,
        cx: &mut Context<Self>,
    ) -> Self {
        let state = AppState::global(cx).clone();
        let changes = git_models(cx).changes;
        let weak = cx.entity().downgrade();
        let reload = weak.clone();
        let (h, w, p) = (host.to_owned(), worktree.to_owned(), path.to_owned());
        let view = cx.new(|cx| {
            DiffView::new(DiffHeader::new(path, ""), DiffContent::Loading, cx)
                .on_reload(move |_, cx| {
                    let _ = reload.update(cx, |t, cx| t.fetch(cx));
                })
                .on_copy_path(move |_, cx| copy_path(&h, &w, &p, cx))
        });
        let subs = vec![
            cx.observe(&changes, |this, _, cx| this.sync(false, cx)),
            cx.observe(&state.store, |this, _, cx| this.sync(false, cx)),
        ];
        let poller = ChangesPoller::new(host, worktree, CHANGES_POLL, cx);
        let mut this = Self {
            host: host.to_owned(),
            worktree: worktree.to_owned(),
            path: path.to_owned(),
            target,
            view,
            changes,
            store: state.store,
            sig: String::new(),
            epoch: 0,
            connected: false,
            answer: None,
            fetches: 0,
            _fetch: None,
            _poller: poller,
            _subs: subs,
        };
        this.sync(true, cx);
        this
    }

    pub fn view(&self) -> &Entity<DiffView> {
        &self.view
    }

    pub fn path(&self) -> &str {
        &self.path
    }

    pub fn target(&self) -> &DiffTarget {
        &self.target
    }

    /// Fetches made so far.
    pub fn fetches(&self) -> usize {
        self.fetches
    }

    /// Whether this tab shows `path` on `target` of the worktree.
    pub fn shows(&self, host: &str, worktree: &str, path: &str, target: &DiffTarget) -> bool {
        self.host == host
            && self.worktree == worktree
            && self.path == path
            && self.target == *target
    }

    /// The entry's signature (`kind:additions:deletions`, or `gone`).
    fn signature(&self, cx: &App) -> (String, Option<GitChangeKind>) {
        let side = change_side(self.target.side);
        let c = self.changes.read(cx);
        let entry = c.entry(&self.host, &self.worktree);
        let change = find_change(entry.and_then(|e| e.status.as_ref()), side, &self.path);
        let sig = change.map_or_else(
            || "gone".to_owned(),
            |c| format!("{:?}:{:?}:{:?}", c.kind, c.additions, c.deletions),
        );
        (sig, kind_of(change, side))
    }

    /// Follows the models: the header, and a fetch when the entry, the
    /// epoch or the link changed.
    fn sync(&mut self, first: bool, cx: &mut Context<Self>) {
        let (sig, kind) = self.signature(cx);
        let epoch = self.changes.read(cx).epoch(&self.host, &self.worktree);
        let connected = self.store.read(cx).is_connected(&self.host);
        let label = diff_label(&self.target, kind);
        let header = DiffHeader {
            path: self.path.clone(),
            old_path: self.target.old_path.clone(),
            label: label.into(),
        };
        self.view.update(cx, |v, cx| {
            v.set_header(header, cx);
            v.set_can_reload(connected, cx);
        });
        let changed =
            first || sig != self.sig || epoch != self.epoch || connected != self.connected;
        self.sig = sig;
        self.epoch = epoch;
        self.connected = connected;
        if changed {
            self.fetch(cx);
        }
    }

    /// Asks for the diff (when connected); the last answer shows meanwhile.
    pub fn fetch(&mut self, cx: &mut Context<Self>) {
        self.show(cx);
        if !self.connected {
            return;
        }
        self.fetches += 1;
        let call = self.changes.read(cx).api().diff(
            &self.host,
            &self.worktree,
            &self.path,
            self.target.old_path.as_deref(),
            self.target.side == DiffSide::Staged,
        );
        self._fetch = Some(cx.spawn(async move |this, cx| {
            let result = call.await;
            let _ = this.update(cx, |t, cx| {
                t.answer = Some(result.map_err(|e| e.message.into()));
                t.show(cx);
            });
        }));
    }

    fn show(&mut self, cx: &mut Context<Self>) {
        let content = match &self.answer {
            Some(Ok(d)) => DiffContent::Diff(d.clone()),
            Some(Err(e)) => DiffContent::Error(e.clone()),
            None if self.connected => DiffContent::Loading,
            None => DiffContent::NotConnected,
        };
        self.view.update(cx, |v, cx| v.set_content(content, cx));
    }
}

/// Copy path: the file's full path on the host (toast).
fn copy_path(host: &str, worktree: &str, path: &str, cx: &mut App) {
    let Some(state) = AppState::try_global(cx).cloned() else {
        return;
    };
    let root = state
        .store
        .read(cx)
        .worktree_info(host, worktree)
        .map(|(_, w)| w.path.trim_end_matches('/').to_owned());
    let text = match root {
        Some(r) => format!("{r}/{path}"),
        None => path.to_owned(),
    };
    cx.write_to_clipboard(ClipboardItem::new_string(text.clone()));
    state
        .toaster
        .info(cx, format!("Copied {text}"), Duration::from_millis(3200));
}

impl Render for DiffTab {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        self.view.clone()
    }
}
