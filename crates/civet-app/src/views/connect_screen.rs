//! ConnectScreen.tsx: connect to a host over SSH (or This Mac). Full window
//! on first run (no hosts); with hosts, a modal over the workspace
//! ("Connect to a host"), closable with Escape / Cancel unless a connection
//! attempt is in flight. Bootstrap progress shows under the form.

use crate::theme::ButtonDisabledExt as _;
use civet_client::events::{HostTarget, ProgressStep, TransportChoice};
use gpui::prelude::*;
use gpui::{
    AnyElement, App, Context, Entity, FocusHandle, Focusable, FontWeight, KeyDownEvent, StyledText,
    Subscription, TextRun, Window, div, font, px,
};
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::input::{Input, InputEvent, InputState};
use gpui_component::spinner::Spinner;
use gpui_component::switch::Switch;
use gpui_component::{Disableable as _, Sizable as _};

use super::chrome::{IconName, button_icon, ts_button, ts_input};
use crate::app_state::AppState;
use crate::models::store::target_host_id;
use crate::theme::ActivePalette as _;

/// `STEP_LABEL`.
pub fn step_label(step: ProgressStep) -> &'static str {
    match step {
        ProgressStep::Probe => "Checking the remote daemon",
        ProgressStep::Upload => "Installing civetd",
        ProgressStep::Start => "Starting civetd",
        ProgressStep::Resolve => "Exchanging session key",
        ProgressStep::Dial => "Opening QUIC connection",
        ProgressStep::Fallback => "UDP unavailable, using SSH tunnel",
    }
}

/// The connect form.
pub struct ConnectScreen {
    input: Entity<InputState>,
    force_ssh: bool,
    /// The host id being connected.
    busy: Option<String>,
    error: Option<String>,
    focus: FocusHandle,
    _subs: Vec<Subscription>,
}

impl std::fmt::Debug for ConnectScreen {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ConnectScreen")
            .field("busy", &self.busy)
            .field("error", &self.error)
            .finish_non_exhaustive()
    }
}

impl ConnectScreen {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let input = cx.new(|cx| {
            InputState::new(window, cx).placeholder("user@devbox or a Host from ~/.ssh/config")
        });
        let store = AppState::global(cx).store.clone();
        let subs = vec![
            cx.subscribe_in(
                &input,
                window,
                |this, _, e: &InputEvent, window, cx| match e {
                    InputEvent::PressEnter { .. } => this.connect_ssh(window, cx),
                    InputEvent::Change => cx.notify(),
                    _ => {}
                },
            ),
            cx.observe(&store, |_, _, cx| cx.notify()),
        ];
        Self {
            input,
            force_ssh: false,
            busy: None,
            error: None,
            focus: cx.focus_handle(),
            _subs: subs,
        }
    }

    /// Focuses the destination field.
    pub fn focus_input(&self, window: &mut Window, cx: &mut App) {
        self.input.update(cx, |i, cx| i.focus(window, cx));
    }

    pub fn is_busy(&self) -> bool {
        self.busy.is_some()
    }

    fn destination(&self, cx: &App) -> String {
        self.input.read(cx).value().to_string()
    }

    fn connect_ssh(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let destination = self.destination(cx);
        if destination.trim().is_empty() || self.busy.is_some() {
            return;
        }
        self.connect(
            HostTarget::Ssh {
                destination,
                port: None,
                extra_args: Vec::new(),
            },
            window,
            cx,
        );
    }

    fn connect(&mut self, target: HostTarget, _window: &mut Window, cx: &mut Context<Self>) {
        let id = target_host_id(&target);
        if id.is_empty() {
            return;
        }
        self.busy = Some(id.clone());
        self.error = None;
        cx.notify();
        let choice = if self.force_ssh {
            TransportChoice::Ssh
        } else {
            TransportChoice::Auto
        };
        let state = AppState::global(cx).clone();
        let task = state
            .store
            .update(cx, |s, cx| s.connect_host(target, choice, cx));
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |this, cx| {
                this.busy = None;
                if let Err(err) = result {
                    this.error = Some(err.message.clone());
                    state
                        .toaster
                        .error(cx, format!("Could not connect to {id}"), &err);
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn cancel(&mut self, cx: &mut Context<Self>) {
        if self.busy.is_some() {
            return;
        }
        let layout = AppState::global(cx).layout.clone();
        layout.update(cx, |l, cx| l.cancel_connect(cx));
    }

    fn intro(&self, cx: &App) -> AnyElement {
        let p = cx.palette();
        // One paragraph that wraps as text: `civetd` is a mono run inside it.
        let (before, code, after) = (
            "Civet bootstraps ",
            "civetd",
            " over SSH, then switches to QUIC so sessions survive sleep and network changes.",
        );
        let run = |len, family| TextRun {
            len,
            font: font(family),
            color: p.quiet,
            background_color: None,
            underline: None,
            strikethrough: None,
        };
        let text = StyledText::new(format!("{before}{code}{after}")).with_runs(vec![
            run(before.len(), kit::theme::UI_FONT),
            run(code.len(), kit::theme::MONO_FONT),
            run(after.len(), kit::theme::UI_FONT),
        ]);
        div()
            .text_size(kit::theme::text::SM)
            .line_height(kit::theme::text::SM_LINE)
            .child(text)
            .into_any_element()
    }

    fn form(&self, dialog: bool, cx: &mut Context<Self>) -> AnyElement {
        let p = cx.palette().clone();
        let busy = self.busy.is_some();
        let empty = self.destination(cx).trim().is_empty();
        let progress = self.busy.as_ref().map(|id| {
            let store = AppState::global(cx).store.read(cx);
            let text = match store.host(id).and_then(|h| h.bootstrap.as_ref()) {
                Some(b) => match &b.message {
                    Some(m) => format!("{} — {m}", step_label(b.step)),
                    None => step_label(b.step).to_owned(),
                },
                None => format!("Connecting to {id}…"),
            };
            div()
                .flex()
                .items_center()
                .gap(px(8.))
                .text_size(kit::theme::text::XS)
                .text_color(p.quiet)
                .child(Spinner::new().xsmall().color(p.quiet))
                .child(text)
        });
        div()
            .flex()
            .flex_col()
            .gap(px(20.))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(4.))
                    .child(
                        div()
                            .text_size(kit::theme::text::LG)
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(p.body)
                            .child("Connect to a host"),
                    )
                    .child(self.intro(cx)),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(6.))
                    .child(
                        div()
                            .text_size(kit::theme::text::XS)
                            .text_color(p.quiet)
                            .child("SSH destination"),
                    )
                    .child(ts_input(Input::new(&self.input).disabled(busy))),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(12.))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .child(
                                div()
                                    .text_size(kit::theme::text::XS)
                                    .text_color(p.body)
                                    .child("Force SSH fallback"),
                            )
                            .child(
                                div()
                                    .text_size(kit::theme::text::XXS)
                                    .text_color(p.quiet)
                                    .child("Skip QUIC and tunnel through SSH (for hosts where UDP is blocked)."),
                            ),
                    )
                    .child(
                        Switch::new("force-ssh")
                            .checked(self.force_ssh)
                            .disabled(busy)
                            .on_click(cx.listener(|this, on: &bool, _, cx| {
                                this.force_ssh = *on;
                                cx.notify();
                            })),
                    ),
            )
            .children(progress)
            .when_some(self.error.clone().filter(|_| !busy), |d, e| {
                d.child(
                    div()
                        .text_size(kit::theme::text::XS)
                        .text_color(p.destructive)
                        .child(e),
                )
            })
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .child(
                        ts_button(Button::new("connect-ssh"), true)
                            .primary_disabled(busy || empty, cx)
                            .child(button_icon(IconName::Server))
                            .child("Connect")
                            .on_click(cx.listener(|this, _, window, cx| this.connect_ssh(window, cx))),
                    )
                    .child(
                        // `title=`: the native tooltip, at the pointer.
                        div()
                            .id("connect-local-tip")
                            .flex_none()
                            .tooltip(crate::views::chrome::tooltip("Run civetd on this machine"))
                            .child(
                                ts_button(Button::new("connect-local"), true)
                                    .outline()
                                    .child(button_icon(IconName::Laptop))
                                    .child("This Mac")
                                    .disabled(busy)
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.connect(HostTarget::Local, window, cx)
                                    })),
                            ),
                    )
                    .when(dialog, |d| {
                        d.child(div().flex_1()).child(
                            ts_button(Button::new("connect-cancel"), false)
                                .ghost()
                                .label("Cancel")
                                .disabled(busy)
                                .on_click(cx.listener(|this, _, _, cx| this.cancel(cx))),
                        )
                    }),
            )
            .into_any_element()
    }

    /// The modal over the workspace.
    pub fn render_dialog(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let p = cx.palette().clone();
        let form = self.form(true, cx);
        div()
            .id("connect-dialog-scrim")
            .absolute()
            .inset_0()
            .flex()
            .items_center()
            .justify_center()
            .bg(p.scrim)
            .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(
                div()
                    .id("connect-dialog")
                    .track_focus(&self.focus)
                    .on_key_down(cx.listener(|this, e: &KeyDownEvent, _, cx| {
                        if e.keystroke.key == "escape" {
                            this.cancel(cx);
                        }
                    }))
                    .w(px(448.))
                    .rounded(kit::theme::radius::XL)
                    .border_1()
                    .border_color(p.border)
                    .bg(p.popover)
                    .p(px(24.))
                    .shadow_lg()
                    .child(form),
            )
            .into_any_element()
    }

    /// The first-run screen.
    pub fn render_full(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let p = cx.palette().clone();
        let form = self.form(false, cx);
        div()
            .size_full()
            .flex()
            .items_center()
            .justify_center()
            .bg(p.background)
            .p(px(24.))
            .child(
                div()
                    .w_full()
                    .max_w(px(448.))
                    .rounded(kit::theme::radius::LG)
                    .border_1()
                    .border_color(p.border)
                    .bg(p.card)
                    .p(px(24.))
                    .shadow_lg()
                    .child(form),
            )
            .into_any_element()
    }
}

impl Focusable for ConnectScreen {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for ConnectScreen {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let hosts = !AppState::global(cx).store.read(cx).host_order.is_empty();
        if hosts {
            self.render_dialog(cx)
        } else {
            self.render_full(cx)
        }
    }
}
