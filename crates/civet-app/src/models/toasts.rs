//! Toasts: store.ts `pushToast` / `dismissToast` / `reportError` over
//! `kit::toasts::Toasts` (TTL, the 5-toast cap, actions), plus what Civet's
//! toasts have beyond kit's: an attention toast's status (its dot: finished
//! or waiting for you) and its target pane, revealed on click
//! ([`ToastExtras`]; drawn by `views::toasts`).
//!
//! Use the [`Toaster`] (from `AppState::global(cx).toaster`):
//! `toaster.info(cx, "Copied …", INFO_SHORT)`,
//! `toaster.error(cx, "Could not open a terminal", &err)`.

use std::collections::HashMap;
use std::time::Duration;

use civet_proto::{AgentStatus, PaneId};
use gpui::{App, AppContext as _, Entity};
pub use kit::toasts::{NewToast, ToastId, ToastKind, Toasts};

/// pushToast's default TTL (6 s).
pub const DEFAULT_TTL: Duration = kit::toasts::DEFAULT_TTL;
/// `reportError`'s 9 s.
pub const ERROR_TTL: Duration = Duration::from_millis(9000);

/// Where an attention toast leads (`target`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToastTarget {
    pub host_id: String,
    pub worktree: Option<String>,
    pub pane: PaneId,
}

/// Civet's part of a toast.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ToastExtra {
    /// An attention toast (`kind: 'attention'`) with the agent's status.
    pub attention: Option<AgentStatus>,
    pub target: Option<ToastTarget>,
}

/// Toast id → its Civet part. Entries of dismissed toasts are dropped by
/// the view (they are tiny).
#[derive(Debug, Default)]
pub struct ToastExtras {
    pub map: HashMap<ToastId, ToastExtra>,
}

/// Pushes toasts. Cheap to clone.
#[derive(Debug, Clone)]
pub struct Toaster {
    pub toasts: Entity<Toasts>,
    pub extras: Entity<ToastExtras>,
}

impl Toaster {
    pub fn new(cx: &mut App) -> Self {
        Self {
            toasts: cx.new(|_| Toasts::new()),
            extras: cx.new(|_| ToastExtras::default()),
        }
    }

    /// `pushToast(t, ttl)`; `ttl` None: until dismissed.
    pub fn push(&self, cx: &mut App, toast: NewToast, ttl: Option<Duration>) -> ToastId {
        self.toasts.update(cx, |t, cx| t.push_for(toast, ttl, cx))
    }

    /// An info toast (no dot, plain title).
    pub fn info(
        &self,
        cx: &mut App,
        title: impl Into<gpui::SharedString>,
        ttl: Duration,
    ) -> ToastId {
        self.push(cx, NewToast::info(title), Some(ttl))
    }

    /// `reportError(title, err)`: logged, then an error toast with the
    /// message for 9 s.
    pub fn error(
        &self,
        cx: &mut App,
        title: impl Into<gpui::SharedString>,
        err: &dyn std::fmt::Display,
    ) -> ToastId {
        let title = title.into();
        tracing::error!("[civet] {title}: {err}");
        self.push(
            cx,
            NewToast::error(title).body(err.to_string()),
            Some(ERROR_TTL),
        )
    }

    /// A toast with Civet's extras (attention status, target).
    pub fn push_with(
        &self,
        cx: &mut App,
        toast: NewToast,
        ttl: Option<Duration>,
        extra: ToastExtra,
    ) -> ToastId {
        let id = self.push(cx, toast, ttl);
        self.extras.update(cx, |e, cx| {
            e.map.insert(id, extra);
            cx.notify();
        });
        id
    }

    pub fn dismiss(&self, cx: &mut App, id: ToastId) {
        self.toasts.update(cx, |t, cx| t.dismiss(id, cx));
    }
}
