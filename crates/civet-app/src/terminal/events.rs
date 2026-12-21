//! What a terminal pane tells the workspace: [`TerminalEvent`], emitted by
//! [`super::TerminalPane`]. The workspace subscribes
//! (`cx.subscribe(&pane, …)`) and acts: opens URLs and files, shows toasts,
//! splits and closes panes.

use std::time::Duration;

use civet_proto::PaneId;

/// store.ts `reportError`'s toast lifetime (and the drop-failure toast's).
pub const ERROR_TOAST_TTL: Duration = Duration::from_millis(9000);
/// The Paste as File tip's lifetime.
pub const TIP_TOAST_TTL: Duration = Duration::from_millis(9000);

/// A toast's kind (store.ts `Toast.kind`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToastKind {
    Info,
    Error,
}

/// A toast for the app's toast stack (store.ts `pushToast`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Toast {
    pub kind: ToastKind,
    pub title: String,
    pub body: Option<String>,
    /// How long it stays up.
    pub ttl: Duration,
}

impl Toast {
    /// `reportError(title, message)`: an error toast for 9 s.
    pub fn error(title: impl Into<String>, body: impl Into<String>) -> Self {
        Self {
            kind: ToastKind::Error,
            title: title.into(),
            body: Some(body.into()),
            ttl: ERROR_TOAST_TTL,
        }
    }

    /// An info toast without a body.
    pub fn info(title: impl Into<String>, ttl: Duration) -> Self {
        Self {
            kind: ToastKind::Info,
            title: title.into(),
            body: None,
            ttl,
        }
    }
}

/// Where a file link opens (FileLinkMenu.tsx's items).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OpenFileIn {
    /// "Open in Civet": a file tab of the pane's worktree (`openFileTab`).
    Civet {
        worktree: String,
        /// The path relative to the worktree.
        relative: String,
    },
    /// "Open in Default App" (local host) / "Download and Open" (remote):
    /// fileops.ts `openHostFile`.
    DefaultApp,
}

/// Something the workspace handles for a terminal pane.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TerminalEvent {
    /// An `http(s)` link in the output was clicked (OSC 8 or printed):
    /// open it in the default browser (`openWebUrl`); on failure toast
    /// "Could not open the link".
    OpenUrl(String),
    /// A file named in the output was chosen in its menu.
    OpenFile {
        host: String,
        /// Absolute path on the host (`stat_host_file`'s answer).
        path: String,
        /// The line printed after it (`src/a.ts:12`), if any.
        line: Option<u32>,
        open_in: OpenFileIn,
    },
    /// Show a toast. Errors are titled "Pane N" with the message as the
    /// body ("input: …", "paste image: …", "paste as file: …", "resize: …",
    /// "attach failed: …"); drop failures are "Could not drop N file(s)".
    Toast(Toast),
    /// A large plain paste (≥ 200 lines or 20 KB): show "Tip: ⇧⌘V saves big
    /// pastes as a file on the host and pastes its path." (info, 9 s), once
    /// ever (the `pasteAsFileTipShown` pref is the app's). See
    /// [`paste_as_file_tip`].
    LargePaste,
    /// The program set the window title (OSC 0 / 2). The workspace's tab
    /// title still comes from `PaneInfo.title` (the daemon's); this is for
    /// views that want it sooner.
    TitleChanged(String),
    /// The pane's terminal took focus (a click or the workspace focusing
    /// it): make it the focused pane of its tab (`focusPane`).
    Focused,
    /// The user typed into the pane (at most every 30 s): the worktree's
    /// last interaction, for the sidebar's Recent section.
    Input,
    /// The user sent the pane keys (every time), with whether they submit
    /// a line: the thread's last meaningful interaction
    /// (`Store::note_pane_keys`).
    Sent { submit: bool },
    /// The pane closed on the daemon (killed, or removed): its channel
    /// ended with a close record. The screen stays readable.
    Closed,
    /// "Split right" in the pane's actions (`splitFocused('row')` with this
    /// pane focused).
    SplitRight,
    /// "Split down" (`splitFocused('column')`).
    SplitDown,
    /// "Close pane" (`closePanes(host, [pane])`).
    ClosePane,
}

/// The Paste as File tip for [`TerminalEvent::LargePaste`].
pub fn paste_as_file_tip() -> Toast {
    Toast::info(
        "Tip: ⇧⌘V saves big pastes as a file on the host and pastes its path.",
        TIP_TOAST_TTL,
    )
}

/// The title of a pane's error toasts: `Pane N`.
pub fn pane_error_title(pane: PaneId) -> String {
    format!("Pane {}", pane.0)
}
