//! What a pane leaf of the work area shows: a terminal, or an agent chat.

use gpui::{AnyElement, App, Entity, FocusHandle, Focusable as _, IntoElement as _};

use crate::terminal::TerminalPane;
use crate::views::chat::ChatView;

/// A mounted pane.
#[derive(Debug, Clone)]
pub enum PaneView {
    Terminal(Entity<TerminalPane>),
    Chat(Entity<ChatView>),
}

impl PaneView {
    pub fn terminal(&self) -> Option<&Entity<TerminalPane>> {
        match self {
            Self::Terminal(v) => Some(v),
            Self::Chat(_) => None,
        }
    }

    pub fn chat(&self) -> Option<&Entity<ChatView>> {
        match self {
            Self::Chat(v) => Some(v),
            Self::Terminal(_) => None,
        }
    }

    pub fn focus_handle(&self, cx: &App) -> FocusHandle {
        match self {
            Self::Terminal(v) => v.read(cx).focus_handle(cx),
            Self::Chat(v) => v.read(cx).focus_handle(cx),
        }
    }

    pub fn element(&self) -> AnyElement {
        match self {
            Self::Terminal(v) => v.clone().into_any_element(),
            Self::Chat(v) => v.clone().into_any_element(),
        }
    }
}
