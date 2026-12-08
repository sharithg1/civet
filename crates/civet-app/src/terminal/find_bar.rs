//! The ⌘F find bar of one pane (TerminalFindBar.tsx + `useTerminalFind`):
//! highlights every match in the loaded buffer, steps with ↩ / ⇧↩ or
//! ⌘G / ⇧⌘G, closes with Esc and hands focus back to the terminal. The
//! query and options outlive the bar, so reopening resumes the last search.

use crate::views::chrome::{IconName, TipSide, TooltipExt as _, icon};
use gpui::prelude::*;
use gpui::{
    App, BoxShadow, Context, Entity, EventEmitter, FocusHandle, Focusable, MouseButton,
    SharedString, Subscription, Window, div, point, px,
};
use gpui_component::input::{Input, InputEvent, InputState};
use kit::theme::hexa;

use super::search::{FindAction, FindOptions, find_query_error};
use super::view::{FindClose, FindNext, FindOpen, FindPrevious, TerminalView, ViewEvent};
use crate::theme::{ActivePalette as _, MONO_FONT, text};

/// What the bar tells its pane.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FindBarEvent {
    /// The bar closed: focus goes back to the terminal.
    Closed,
}

/// Find state and bar of one pane.
pub struct FindBar {
    terminal: Entity<TerminalView>,
    input: Entity<InputState>,
    pub open: bool,
    pub options: FindOptions,
    _subs: Vec<Subscription>,
}

impl EventEmitter<FindBarEvent> for FindBar {}

impl std::fmt::Debug for FindBar {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FindBar")
            .field("open", &self.open)
            .field("options", &self.options)
            .finish_non_exhaustive()
    }
}

impl FindBar {
    pub fn new(
        terminal: Entity<TerminalView>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let input = cx.new(|cx| InputState::new(window, cx).placeholder("Find"));
        let subs = vec![
            cx.subscribe_in(
                &input,
                window,
                |this, _, ev: &InputEvent, window, cx| match ev {
                    InputEvent::Change => this.rerun(cx),
                    InputEvent::PressEnter { shift, .. } => {
                        let dir = if *shift {
                            FindAction::Previous
                        } else {
                            FindAction::Next
                        };
                        this.step(dir, cx);
                        let _ = window;
                    }
                    _ => {}
                },
            ),
            cx.subscribe(&terminal, |_, _, ev: &ViewEvent, cx| {
                if *ev == ViewEvent::FindResults {
                    cx.notify();
                }
            }),
        ];
        Self {
            terminal,
            input,
            open: false,
            options: FindOptions::default(),
            _subs: subs,
        }
    }

    /// The query typed.
    pub fn query(&self, cx: &App) -> String {
        self.input.read(cx).value().to_string()
    }

    /// Set the query (tests, restoring).
    pub fn set_query(&mut self, query: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.input
            .update(cx, |i, cx| i.set_value(query.to_owned(), window, cx));
        self.rerun(cx);
    }

    /// The regex error of the query, if any.
    pub fn error(&self, cx: &App) -> Option<String> {
        find_query_error(&self.query(cx), self.options)
    }

    /// A find shortcut from the terminal or the bar (`shortcut`): ⌘F opens
    /// (or refocuses and selects the query); ⌘G / ⇧⌘G open if needed and
    /// step.
    pub fn shortcut(&mut self, action: FindAction, window: &mut Window, cx: &mut Context<Self>) {
        if action == FindAction::Open || !self.open {
            let was_open = self.open;
            self.open = true;
            self.input.update(cx, |i, cx| {
                i.focus(window, cx);
                i.select_all(window, cx);
            });
            if !was_open {
                self.rerun(cx);
            }
            cx.notify();
        }
        if action != FindAction::Open {
            self.step(action, cx);
        }
    }

    /// Next / previous match.
    pub fn step(&mut self, action: FindAction, cx: &mut Context<Self>) {
        let query = self.query(cx);
        if query.is_empty() || self.error(cx).is_some() {
            return;
        }
        let options = self.options;
        self.terminal
            .update(cx, |t, cx| t.find(&query, options, action, false, cx));
        cx.notify();
    }

    /// Typing (or toggling an option) re-runs the search, keeping the
    /// current match.
    fn rerun(&mut self, cx: &mut Context<Self>) {
        if !self.open {
            return;
        }
        let query = self.query(cx);
        let options = self.options;
        let bad = find_query_error(&query, options).is_some();
        self.terminal.update(cx, |t, cx| {
            if bad || query.is_empty() {
                t.clear_find(cx);
            } else {
                t.find(&query, options, FindAction::Next, true, cx);
            }
        });
        cx.notify();
    }

    fn set_option(
        &mut self,
        f: impl FnOnce(&mut FindOptions),
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        f(&mut self.options);
        self.input.update(cx, |i, cx| i.focus(window, cx));
        self.rerun(cx);
    }

    /// Close: drop the highlights (the match stays selected) and give the
    /// terminal its focus back.
    pub fn close(&mut self, cx: &mut Context<Self>) {
        if !self.open {
            return;
        }
        self.open = false;
        self.terminal.update(cx, |t, cx| t.clear_find(cx));
        cx.emit(FindBarEvent::Closed);
        cx.notify();
    }

    /// The counter's text.
    pub fn label(&self, cx: &App) -> String {
        if self.error(cx).is_some() {
            return "Bad regex".into();
        }
        self.terminal.read(cx).find_label()
    }

    fn toggle(
        &self,
        id: &'static str,
        name: IconName,
        label: &'static str,
        on: bool,
        cx: &Context<Self>,
        f: fn(&mut FindOptions),
    ) -> impl IntoElement + use<> {
        let p = cx.palette();
        let (fg, hover_fg, hover_bg) = (p.quiet, p.body, p.hover_strong);
        div()
            .id(id)
            .h(px(24.))
            .min_w(px(24.))
            .rounded(px(4.))
            .flex()
            .items_center()
            .justify_center()
            .cursor_pointer()
            .text_color(if on { hover_fg } else { fg })
            .when(on, |d| d.bg(hover_bg))
            .hover(move |s| s.bg(hover_bg).text_color(hover_fg))
            .tip_side(label, TipSide::Bottom)
            .child(icon(name, 14., if on { hover_fg } else { fg }))
            .on_click(cx.listener(move |this, _, window, cx| this.set_option(f, window, cx)))
    }

    fn button(
        &self,
        id: &'static str,
        name: IconName,
        label: &'static str,
        enabled: bool,
        cx: &Context<Self>,
        f: fn(&mut Self, &mut Window, &mut Context<Self>),
    ) -> impl IntoElement + use<> {
        let p = cx.palette();
        let (fg, hover_fg, hover_bg) = (p.quiet, p.body, p.hover_strong);
        div()
            .id(id)
            .size(px(24.))
            .flex_none()
            .rounded(px(4.))
            .flex()
            .items_center()
            .justify_center()
            .text_color(fg)
            .tip_side(label, TipSide::Bottom)
            .when(enabled, |d| {
                d.cursor_pointer()
                    .hover(move |s| s.bg(hover_bg).text_color(hover_fg))
                    .on_click(cx.listener(move |this, _, window, cx| f(this, window, cx)))
            })
            .when(!enabled, |d| d.opacity(0.5))
            .child(icon(name, 14., fg))
    }
}

impl Focusable for FindBar {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.input.read(cx).focus_handle(cx)
    }
}

impl Render for FindBar {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let mac = cfg!(target_os = "macos");
        let error = self.error(cx);
        let query_empty = self.query(cx).is_empty();
        let label: SharedString = self.label(cx).into();
        let no_results = self
            .terminal
            .read(cx)
            .find_results()
            .is_some_and(|(_, n)| n == 0);
        let can_step = !query_empty && error.is_none();
        let opts = self.options;
        let p = cx.palette();
        let err_color = p.status_err_text;
        let (border, popover, body, faint) = (p.border, p.popover, p.body, p.faint);
        // main.css `--shadow-menu`; on a light theme a softer drop and a
        // dark hairline instead of the white one.
        let (drop, ring) = if p.is_dark() {
            (hexa(0x0000_0073), hexa(0xffff_ff0f))
        } else {
            (hexa(0x0000_0026), hexa(0x0000_000f))
        };
        let case = self.toggle(
            "find-case",
            IconName::CaseSensitive,
            "Match case",
            opts.case_sensitive,
            cx,
            |o| o.case_sensitive = !o.case_sensitive,
        );
        let word = self.toggle(
            "find-word",
            IconName::WholeWord,
            "Match whole word",
            opts.whole_word,
            cx,
            |o| o.whole_word = !o.whole_word,
        );
        let regex = self.toggle(
            "find-regex",
            IconName::Regex,
            "Use regular expression",
            opts.regex,
            cx,
            |o| o.regex = !o.regex,
        );
        div()
            .id("terminal-find")
            .key_context("TerminalFind")
            .h(px(28.))
            .flex()
            .flex_none()
            .items_center()
            .gap(px(2.))
            .rounded(px(6.))
            .border_1()
            .border_color(border)
            .bg(popover)
            .text_color(body)
            .pl(px(8.))
            .pr(px(2.))
            // main.css `--shadow-menu`.
            .shadow(vec![
                BoxShadow {
                    color: drop,
                    offset: point(px(0.), px(8.)),
                    blur_radius: px(28.),
                    spread_radius: px(0.),
                    inset: false,
                },
                BoxShadow {
                    color: ring,
                    offset: point(px(0.), px(0.)),
                    blur_radius: px(0.),
                    spread_radius: px(1.),
                    inset: false,
                },
            ])
            // Keep clicks from refocusing the pane's terminal.
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_action(cx.listener(|this, _: &FindNext, _, cx| this.step(FindAction::Next, cx)))
            .on_action(
                cx.listener(|this, _: &FindPrevious, _, cx| this.step(FindAction::Previous, cx)),
            )
            .on_action(cx.listener(|this, _: &FindOpen, window, cx| {
                this.shortcut(FindAction::Open, window, cx)
            }))
            .on_action(cx.listener(|this, _: &FindClose, _, cx| this.close(cx)))
            .child(
                div()
                    .w(px(160.))
                    .min_w(px(80.))
                    .h(px(24.))
                    .flex()
                    .items_center()
                    .font_family(MONO_FONT)
                    .text_size(text::XS)
                    .when(error.is_some(), |d| d.text_color(err_color))
                    .child(Input::new(&self.input).appearance(false)),
            )
            .child(
                div()
                    .w(px(76.))
                    .min_w(px(0.))
                    .pr(px(4.))
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_right()
                    .font_family(MONO_FONT)
                    .text_size(text::XXS)
                    .text_color(if error.is_some() || no_results {
                        err_color
                    } else {
                        faint
                    })
                    .child(label),
            )
            .child(case)
            .child(word)
            .child(regex)
            .child(div().mx(px(2.)).h(px(16.)).w(px(1.)).bg(border))
            .child(self.button(
                "find-prev",
                IconName::ChevronUp,
                if mac {
                    "Previous match (⇧↩)"
                } else {
                    "Previous match (Shift+Enter)"
                },
                can_step,
                cx,
                |this, _, cx| this.step(FindAction::Previous, cx),
            ))
            .child(self.button(
                "find-next",
                IconName::ChevronDown,
                if mac {
                    "Next match (↩)"
                } else {
                    "Next match (Enter)"
                },
                can_step,
                cx,
                |this, _, cx| this.step(FindAction::Next, cx),
            ))
            .child(self.button(
                "find-close",
                IconName::X,
                "Close (Esc)",
                true,
                cx,
                |this, _, cx| this.close(cx),
            ))
    }
}
