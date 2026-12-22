//! Settings → Projects → "Servers": what Run starts for a thread of a
//! project (`logic::servers::ServerConfig`, in this Mac's prefs, saved as it
//! is changed).

use gpui::prelude::*;
use gpui::{AnyElement, App, Context, Entity, SharedString, Subscription, Window, div, px};
use gpui_component::Sizable as _;
use gpui_component::input::{Input, InputEvent, InputState};
use gpui_component::menu::{DropdownMenu as _, PopupMenuItem};

use super::settings::{pref_switch, select_trigger};
use crate::app_state::AppState;
use crate::logic::servers::{Machine, RunsIn, ServerConfig, ServerKind};
use crate::models::store::{Store, wt_key};
use crate::theme::{ActivePalette as _, MONO_FONT, Palette, radius, text};

/// A menu's values and what they are called.
type Choices<T> = Vec<(T, String)>;

/// A typed field.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Field {
    Command(ServerKind),
    Port(ServerKind),
    Skip,
    SyncHost,
    Checkout,
}

const FIELDS: [Field; 7] = [
    Field::Command(ServerKind::Backend),
    Field::Port(ServerKind::Backend),
    Field::Command(ServerKind::Ui),
    Field::Port(ServerKind::Ui),
    Field::Skip,
    Field::SyncHost,
    Field::Checkout,
];

/// The editor of one project's servers.
pub struct ServersEditor {
    host_id: String,
    repo: String,
    inputs: Vec<(Field, Entity<InputState>)>,
    _subs: Vec<Subscription>,
}

impl std::fmt::Debug for ServersEditor {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ServersEditor")
            .field("host_id", &self.host_id)
            .field("repo", &self.repo)
            .finish_non_exhaustive()
    }
}

fn port_text(p: Option<u16>) -> String {
    p.map(|p| p.to_string()).unwrap_or_default()
}

impl ServersEditor {
    pub fn new(host_id: &str, repo: &str, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let state = AppState::global(cx).clone();
        let c = state.servers.read(cx).config(host_id, repo, cx);
        let mut subs = vec![
            cx.observe(&state.prefs, |_, _, cx| cx.notify()),
            cx.observe(&state.store, |_, _, cx| cx.notify()),
        ];
        let inputs = FIELDS
            .into_iter()
            .map(|f| {
                let (value, hint) = match f {
                    Field::Command(k) => (
                        c.spec(k).command.clone(),
                        match k {
                            ServerKind::Backend => "npm run api",
                            ServerKind::Ui => "npm run dev",
                        },
                    ),
                    Field::Port(k) => (port_text(c.spec(k).port), "none"),
                    Field::Skip => (c.skip.clone(), "node_modules, .env, dist"),
                    Field::SyncHost => (c.sync_host.clone(), "The thread's machine"),
                    Field::Checkout => (c.checkout.clone(), "The project of the same name there"),
                };
                let input = cx.new(|cx| {
                    let mut i = InputState::new(window, cx).placeholder(hint);
                    i.set_value(value, window, cx);
                    i
                });
                subs.push(
                    cx.subscribe(&input, move |this, input, e: &InputEvent, cx| {
                        if matches!(e, InputEvent::Change) {
                            let text = input.read(cx).value().to_string();
                            this.set_field(f, &text, cx);
                        }
                    }),
                );
                (f, input)
            })
            .collect();
        Self {
            host_id: host_id.to_owned(),
            repo: repo.to_owned(),
            inputs,
            _subs: subs,
        }
    }

    pub fn input(&self, f: Field) -> &Entity<InputState> {
        &self
            .inputs
            .iter()
            .find(|(k, _)| *k == f)
            .expect("every field has an input")
            .1
    }

    fn config(&self, cx: &App) -> ServerConfig {
        AppState::global(cx)
            .servers
            .read(cx)
            .config(&self.host_id, &self.repo, cx)
    }

    /// Changes the project's configuration.
    pub fn change(&mut self, f: impl FnOnce(&mut ServerConfig), cx: &mut Context<Self>) {
        let mut c = self.config(cx);
        let before = c.clone();
        f(&mut c);
        if c == before {
            return;
        }
        let key = wt_key(&self.host_id, &self.repo);
        AppState::global(cx).prefs.clone().update(cx, |p, cx| {
            p.update(cx, |v| {
                if c == ServerConfig::default() {
                    v.servers.remove(&key);
                } else {
                    v.servers.insert(key, c);
                }
            })
        });
        cx.notify();
    }

    /// A field as typed (a port that isn't one: none).
    pub fn set_field(&mut self, f: Field, text: &str, cx: &mut Context<Self>) {
        self.change(
            |c| match f {
                Field::Command(k) => c.spec_mut(k).command = text.to_owned(),
                Field::Port(k) => c.spec_mut(k).port = text.trim().parse().ok().filter(|p| *p != 0),
                Field::Skip => c.skip = text.to_owned(),
                Field::SyncHost => c.sync_host = text.to_owned(),
                Field::Checkout => c.checkout = text.to_owned(),
            },
            cx,
        );
    }

    /// Another machine: the thread's worktree is only on its own.
    pub fn set_machine(&mut self, kind: ServerKind, m: Machine, cx: &mut Context<Self>) {
        self.change(
            |c| {
                let s = c.spec_mut(kind);
                if m != Machine::Thread {
                    s.runs_in = RunsIn::Original;
                }
                s.machine = m;
            },
            cx,
        );
    }

    fn boxed(&self, f: Field, width: Option<f32>, p: &Palette) -> AnyElement {
        div()
            .debug_selector(move || format!("servers-field:{f:?}"))
            .map(|d| match width {
                Some(w) => d.flex_none().w(px(w)),
                None => d.flex_1().min_w_0(),
            })
            .rounded(radius::MD)
            .border_1()
            .border_color(p.border)
            .px(px(8.))
            .py(px(5.))
            .font_family(MONO_FONT)
            .child(
                Input::new(self.input(f))
                    .appearance(false)
                    .xsmall()
                    .text_size(text::XS)
                    .h(px(16.))
                    .px_0()
                    .py_0(),
            )
            .into_any_element()
    }

    fn select<T: Clone + PartialEq + 'static>(
        id: String,
        choices: Choices<T>,
        current: &T,
        set: impl Fn(&mut Self, T, &mut Context<Self>) + Clone + 'static,
        p: &Palette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let label = choices
            .iter()
            .find(|(v, _)| v == current)
            .map_or_else(|| "Unknown".to_owned(), |(_, l)| l.clone());
        let this = cx.entity().downgrade();
        let current = current.clone();
        select_trigger(SharedString::from(id), label, p)
            .h(px(28.))
            .dropdown_menu(move |mut menu, _, _| {
                for (value, label) in choices.clone() {
                    let (this, set) = (this.clone(), set.clone());
                    menu = menu.item(
                        PopupMenuItem::new(label)
                            .checked(value == current)
                            .on_click(move |_, _, cx| {
                                let value = value.clone();
                                let _ = this.update(cx, |this, cx| set(this, value, cx));
                            }),
                    );
                }
                menu
            })
            .into_any_element()
    }

    fn line(label: &'static str, control: AnyElement, p: &Palette) -> AnyElement {
        div()
            .flex()
            .items_center()
            .gap(px(12.))
            .min_h(px(32.))
            .child(
                div()
                    .flex_none()
                    .w(px(110.))
                    .text_size(text::XS)
                    .text_color(p.quiet)
                    .child(label),
            )
            .child(control)
            .into_any_element()
    }

    fn card(title: &'static str, rows: Vec<AnyElement>, p: &Palette) -> gpui::Div {
        div()
            .flex()
            .flex_col()
            .gap(px(4.))
            .p(px(12.))
            .rounded(radius::LG)
            .border_1()
            .border_color(p.border)
            .child(
                div()
                    .text_size(text::SM)
                    .line_height(text::SM_LINE)
                    .text_color(p.body)
                    .child(title),
            )
            .children(rows)
    }

    fn switch(
        id: &'static str,
        label: &'static str,
        hint: &'static str,
        on: bool,
        set: fn(&mut ServerConfig, bool),
        p: &Palette,
        cx: &mut Context<Self>,
    ) -> gpui::Div {
        div()
            .flex()
            .items_center()
            .gap(px(24.))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .text_size(text::SM)
                    .line_height(text::SM_LINE)
                    .text_color(p.body)
                    .child(label)
                    .child(div().text_size(text::XS).text_color(p.quiet).child(hint)),
            )
            .child(
                pref_switch(id.into(), on, p)
                    .debug_selector(move || id.into())
                    .on_click(cx.listener(move |this, _, _, cx| this.change(|c| set(c, !on), cx))),
            )
    }

    fn server(
        &self,
        kind: ServerKind,
        c: &ServerConfig,
        store: &Store,
        p: &Palette,
    ) -> (Choices<Machine>, Choices<RunsIn>, Vec<AnyElement>) {
        let mut machines = vec![
            (Machine::Thread, "The thread's machine".to_owned()),
            (Machine::ThisMac, "This Mac".to_owned()),
        ];
        for h in &store.host_order {
            if !crate::models::fileops::is_local_host(h) {
                machines.push((Machine::Host(h.clone()), store.host_label(h)));
            }
        }
        // One that is no longer connected to stays readable.
        if let Machine::Host(h) = &c.spec(kind).machine
            && !store.host_order.contains(h)
        {
            machines.push((Machine::Host(h.clone()), h.clone()));
        }
        let mut places = vec![(RunsIn::Original, "Original checkout".to_owned())];
        if c.spec(kind).machine == Machine::Thread || c.spec(kind).runs_in == RunsIn::Worktree {
            places.insert(0, (RunsIn::Worktree, "The thread's worktree".to_owned()));
        }
        let rows = vec![
            Self::line("Command", self.boxed(Field::Command(kind), None, p), p),
            Self::line("Port", self.boxed(Field::Port(kind), Some(90.), p), p),
        ];
        (machines, places, rows)
    }
}

impl Render for ServersEditor {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = cx.palette().clone();
        let state = AppState::global(cx).clone();
        let c = self.config(cx);
        let name = state
            .store
            .read(cx)
            .repo(&self.host_id, &self.repo)
            .map_or_else(|| self.repo.clone(), |r| r.repo.name.clone());
        let cards = [ServerKind::Backend, ServerKind::Ui].map(|kind| {
            let (machines, places, mut rows) = self.server(kind, &c, state.store.read(cx), &p);
            let label = kind.label();
            rows.push(Self::line(
                "Machine",
                Self::select(
                    format!("servers-machine:{label}"),
                    machines,
                    &c.spec(kind).machine,
                    move |this, m, cx| this.set_machine(kind, m, cx),
                    &p,
                    cx,
                ),
                &p,
            ));
            rows.push(Self::line(
                "Runs in",
                Self::select(
                    format!("servers-place:{label}"),
                    places,
                    &c.spec(kind).runs_in,
                    move |this, r, cx| this.change(|c| c.spec_mut(kind).runs_in = r, cx),
                    &p,
                    cx,
                ),
                &p,
            ));
            Self::card(label, rows, &p)
        });
        let [backend, ui] = cards;
        let sync = Self::switch(
            "servers-sync",
            "Sync files with Mutagen",
            "From the thread's worktree to the original checkout on This Mac, one way. What git ignores there stays.",
            c.sync,
            |c, on| c.sync = on,
            &p,
            cx,
        );
        let sync_rows = c.sync.then(|| {
            let mut rows = Vec::new();
            if !c.own_mutagen {
                rows.push(Self::line("Skip", self.boxed(Field::Skip, None, &p), &p));
            }
            rows.push(Self::line(
                "Session",
                Self::select(
                    "servers-session".into(),
                    vec![
                        (false, "Created by Civet".to_owned()),
                        (true, "Use my mutagen.yml".to_owned()),
                    ],
                    &c.own_mutagen,
                    |this, own, cx| this.change(|c| c.own_mutagen = own, cx),
                    &p,
                    cx,
                ),
                &p,
            ));
            if !crate::models::fileops::is_local_host(&self.host_id) {
                rows.push(Self::line(
                    "SSH host",
                    self.boxed(Field::SyncHost, None, &p),
                    &p,
                ));
            }
            rows
        });
        div()
            .debug_selector(|| "servers-editor".into())
            .flex()
            .flex_col()
            .gap(px(12.))
            .px(px(4.))
            .pb(px(14.))
            .child(
                div()
                    .text_size(text::SM)
                    .line_height(text::SM_LINE)
                    .text_color(p.body)
                    .child(format!("{name} servers"))
                    .child(
                        div()
                            .text_size(text::XS)
                            .text_color(p.quiet)
                            .child("What Run starts for a thread in this project."),
                    ),
            )
            .child(backend)
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(4.))
                    .p(px(12.))
                    .rounded(radius::LG)
                    .border_1()
                    .border_color(p.border)
                    .child(sync)
                    .children(sync_rows.into_iter().flatten()),
            )
            .child(ui)
            .when(!crate::models::fileops::is_local_host(&self.host_id), |d| {
                d.child(Self::line(
                    "Original checkout",
                    self.boxed(Field::Checkout, None, &p),
                    &p,
                ))
            })
            .child(Self::switch(
                "servers-ask",
                "Ask before switching threads",
                "Confirm when another thread is live.",
                c.ask_before_switch,
                |c, on| c.ask_before_switch = on,
                &p,
                cx,
            ))
            .child(Self::switch(
                "servers-auto",
                "Run when a new thread is ready",
                "You can also choose this for one thread at a time.",
                c.run_when_ready,
                |c, on| c.run_when_ready = on,
                &p,
                cx,
            ))
    }
}
