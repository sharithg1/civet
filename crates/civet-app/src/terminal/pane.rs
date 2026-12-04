//! [`TerminalPane`]: one daemon pane as a view (TerminalPane.tsx). The
//! contract between the workspace (split layout, tabs: `views/`) and the
//! terminal (`terminal/`): the workspace creates a pane view for (host,
//! pane) and places it; everything inside (attach, records, input, header,
//! find, history, file links, drops) is the terminal's.
//!
//! Phase 0 stub: attaches and shows the [`TerminalView`]. Phase 4 fills it
//! in; keep `new` / `focus_handle` / `host` / `pane` / `terminal` stable for
//! the workspace views.

use civet_proto::{PaneId, TermSize};
use gpui::{
    AppContext as _, Context, Entity, FocusHandle, Focusable, IntoElement, ParentElement as _,
    Render, Styled as _, Window, div,
};

use crate::client::Client;
use crate::terminal::TerminalView;

/// One attached daemon pane.
pub struct TerminalPane {
    client: Client,
    host: String,
    pane: PaneId,
    terminal: Entity<TerminalView>,
}

impl std::fmt::Debug for TerminalPane {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TerminalPane")
            .field("host", &self.host)
            .field("pane", &self.pane)
            .finish_non_exhaustive()
    }
}

impl TerminalPane {
    /// A view of `pane` on `host`, attaching to it right away (the host must
    /// be connected). Detaches when dropped.
    pub fn new(
        client: Client,
        host: String,
        pane: PaneId,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let terminal = cx.new(|cx| TerminalView::new(TermSize::new(80, 24), cx));
        let this = Self {
            client,
            host,
            pane,
            terminal,
        };
        this.attach(cx);
        this
    }

    fn attach(&self, cx: &mut Context<Self>) {
        let client = self.client.clone();
        let (host, pane) = (self.host.clone(), self.pane);
        cx.spawn(async move |this, cx| {
            let c = client.clone();
            let h = host.clone();
            let rx = client
                .rt
                .spawn(async move { c.attach(&h, pane).await })
                .await;
            let _ = this.update(cx, |view, cx| match rx {
                Ok(Ok(rx)) => {
                    let io = view.client.pane_io(&view.host, view.pane);
                    view.terminal.update(cx, |t, cx| t.attach(io, rx, cx));
                }
                Ok(Err(e)) => tracing::warn!(pane = %pane, error = %e, "attach failed"),
                Err(e) => tracing::warn!(pane = %pane, error = %e, "attach task failed"),
            });
        })
        .detach();
    }

    pub fn host(&self) -> &str {
        &self.host
    }

    pub fn pane(&self) -> PaneId {
        self.pane
    }

    /// The terminal grid (focus target, selection, scrollback).
    pub fn terminal(&self) -> &Entity<TerminalView> {
        &self.terminal
    }
}

impl Drop for TerminalPane {
    fn drop(&mut self) {
        // The daemon keeps the pane; only this client stops receiving it.
        let _ = self.client.hosts.detach_pane(&self.host, self.pane);
    }
}

impl Focusable for TerminalPane {
    fn focus_handle(&self, cx: &gpui::App) -> FocusHandle {
        self.terminal.read(cx).focus_handle(cx)
    }
}

impl Render for TerminalPane {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div().size_full().child(self.terminal.clone())
    }
}
