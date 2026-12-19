//! `#[gpui::test]`s of the Phase 6 views in the root window: settings
//! (sections, search, prefs, hosts, projects and the worktree setup
//! editor), the prompt dialog, the stats view and the agent usage panel.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use civet_client::error::CmdError;
use civet_client::events::{HostState, RepoKind};
use civet_proto::{
    AgentSessionUsage, AgentUsage, ModelPrice, PaneInfo, PromptTrigger, RepoId, TokenCounts,
    UsageAgent, WorktreeId, WorktreeTemplate, WorktreeTemplateInfo,
};
use civet_transport::TransportKind;
use futures::future::LocalBoxFuture;
use gpui::{Entity, Modifiers, TestAppContext, VisualTestContext};

use super::RootView;
use crate::app_state::AppState;
use crate::logic::prompts::PromptWhen;
use crate::models::layout::{SettingsPage, WorktreeRef};
use crate::models::prefs::Prediction;
use crate::models::prompts::PromptDialogRequest;
use crate::models::prompts::tests::{Fake as PromptsFake, agent_pane, queued};
use crate::models::stats::HostStatsView;
use crate::models::stats::tests::sample_stats;
use crate::models::store::tests::{app, host_event, repo, wt};
use crate::models::store::wt_key;
use crate::models::templates::TemplatesApi;
use crate::models::usage::UsageApi;

fn open(cx: &mut TestAppContext) -> (AppState, Entity<RootView>, &mut VisualTestContext) {
    crate::tests::init(cx);
    let state = app(cx);
    let (root, vcx) = cx.add_window_view(RootView::new);
    vcx.run_until_parked();
    (state, root, vcx)
}

fn redraw(vcx: &mut VisualTestContext) {
    vcx.update(|window, _| window.refresh());
    vcx.run_until_parked();
}

fn click(vcx: &mut VisualTestContext, selector: &str) {
    redraw(vcx);
    let bounds = vcx
        .debug_bounds(Box::leak(selector.to_owned().into_boxed_str()))
        .unwrap_or_else(|| panic!("{selector} is not drawn"));
    vcx.simulate_click(bounds.center(), Modifiers::none());
    vcx.run_until_parked();
}

fn drawn(vcx: &mut VisualTestContext, selector: &str) -> bool {
    redraw(vcx);
    vcx.debug_bounds(Box::leak(selector.to_owned().into_boxed_str()))
        .is_some()
}

/// Host `h` connected with civetd `version`, project `r` (worktree `a`
/// active) and `panes`.
fn seed(state: &AppState, version: &str, panes: Vec<PaneInfo>, vcx: &mut VisualTestContext) {
    let v = version.to_owned();
    vcx.update(|_, cx| {
        state.store.update(cx, |s, cx| {
            s.on_host_state(host_event(HostState::Connected), cx);
            s.hosts.get_mut("h").unwrap().daemon_version = Some(v);
            s.repos.insert("h".into(), vec![repo("r", RepoKind::Git)]);
            s.worktrees.insert(
                wt_key("h", "r"),
                vec![wt("main", "r", true), wt("a", "r", false)],
            );
            for p in panes {
                s.add_pane_snapshot("h", p, cx);
            }
            s.active = Some(WorktreeRef {
                host_id: "h".into(),
                worktree: "a".into(),
            });
            cx.notify();
        })
    });
    vcx.run_until_parked();
}

// ── Settings ────────────────────────────────────────────────────────────

#[gpui::test]
fn the_theme_picker_previews_saves_and_cancels(cx: &mut TestAppContext) {
    use crate::theme::ActivePalette as _;
    let (state, root, vcx) = open(cx);
    let theme = |vcx: &mut VisualTestContext| vcx.update(|_, cx| cx.palette().theme.id);
    let saved =
        |vcx: &mut VisualTestContext| vcx.update(|_, cx| state.prefs.read(cx).get().theme.clone());
    let picker_open =
        |vcx: &mut VisualTestContext| vcx.update(|_, cx| root.read(cx).theme_picker().is_some());
    assert_eq!(theme(vcx), kit::theme::DEFAULT_THEME);

    // ⇧⌘T opens it; ↓ previews the next theme without saving; Esc goes back.
    vcx.simulate_keystrokes("cmd-shift-t");
    assert!(picker_open(vcx));
    vcx.simulate_keystrokes("down");
    assert_eq!(theme(vcx), kit::theme::THEMES[1].id);
    assert_eq!(saved(vcx), kit::theme::DEFAULT_THEME);
    vcx.simulate_keystrokes("escape");
    assert!(!picker_open(vcx));
    assert_eq!(theme(vcx), kit::theme::DEFAULT_THEME);

    // Typing filters (and previews the match); ⏎ keeps and saves it.
    vcx.simulate_keystrokes("cmd-shift-t");
    vcx.simulate_input("light modern");
    vcx.simulate_keystrokes("enter");
    vcx.run_until_parked();
    assert!(!picker_open(vcx));
    assert_eq!(saved(vcx), "light-modern");
    assert_eq!(theme(vcx), "light-modern");
    vcx.update(|_, cx| {
        use gpui_component::ActiveTheme as _;
        assert!(!cx.theme().is_dark());
        assert!(!cx.palette().is_dark());
    });

    // The settings menu sets the pref, which applies the theme.
    vcx.simulate_keystrokes("cmd-,");
    let view = vcx.update(|_, cx| root.read(cx).settings().clone());
    vcx.update(|_, cx| view.update(cx, |v, cx| v.select("theme", "dracula", cx)));
    assert_eq!(saved(vcx), "dracula");
    assert_eq!(theme(vcx), "dracula");
    // An unknown id is no choice.
    vcx.update(|_, cx| view.update(cx, |v, cx| v.select("theme", "nope", cx)));
    assert_eq!(saved(vcx), "dracula");
}

#[gpui::test]
fn settings_lists_the_sections_and_search_filters_them(cx: &mut TestAppContext) {
    let (state, root, vcx) = open(cx);
    vcx.simulate_keystrokes("cmd-,");
    let view = vcx.update(|_, cx| root.read(cx).settings().clone());
    assert!(
        drawn(vcx, "settings-reset"),
        "General shows Reset to defaults"
    );
    let all = vcx.update(|_, cx| view.read(cx).shown_rows(cx));
    assert_eq!(all.len(), 12);
    assert_eq!(
        super::settings::SettingsView::pref_ids(),
        [
            "theme",
            "worktreeLabel",
            "sidebarTabs",
            "recentCount",
            "agentCommand",
            "codexCommand",
            "confirmCloseRunning",
            "showHostStats",
            "hostStatsSparkline",
            "sidebarSpend",
            "prediction",
            "threadsSidebar"
        ]
    );
    // Another page; ⌘F and typing go back to General, filtered.
    vcx.update(|_, cx| {
        state
            .layout
            .update(cx, |l, cx| l.set_settings(Some(SettingsPage::Keyboard), cx))
    });
    vcx.simulate_keystrokes("cmd-f");
    vcx.simulate_input("title bar");
    let shown = vcx.update(|_, cx| view.read(cx).shown_rows(cx));
    assert_eq!(
        shown,
        [
            "Show host stats in the title bar",
            "CPU graph in the title bar"
        ]
    );
    vcx.update(|_, cx| {
        assert_eq!(
            state.layout.read(cx).settings,
            Some(SettingsPage::General),
            "typing shows General"
        )
    });
    assert!(!drawn(vcx, "settings-reset"), "no Reset while searching");
    // Section titles match too, case-insensitive.
    vcx.update(|window, cx| {
        let s = view.read(cx).search().clone();
        s.update(cx, |s, cx| s.set_value("TERMINAL", window, cx))
    });
    let shown = vcx.update(|_, cx| view.read(cx).shown_rows(cx));
    // ("Worktree names" says "the agent's terminal title".)
    assert_eq!(shown, ["Worktree names", "Local echo prediction"]);
    // Esc in the search field with text keeps settings open; empty, closes.
    vcx.simulate_keystrokes("escape");
    vcx.update(|_, cx| assert!(state.layout.read(cx).settings.is_some()));
    vcx.update(|window, cx| {
        let s = view.read(cx).search().clone();
        s.update(cx, |s, cx| s.set_value("", window, cx))
    });
    vcx.simulate_keystrokes("escape");
    vcx.update(|_, cx| assert!(state.layout.read(cx).settings.is_none()));
}

#[gpui::test]
fn settings_switches_choices_and_fields_write_the_prefs(cx: &mut TestAppContext) {
    let (state, root, vcx) = open(cx);
    vcx.simulate_keystrokes("cmd-,");
    let view = vcx.update(|_, cx| root.read(cx).settings().clone());
    for id in [
        "confirmCloseRunning",
        "showHostStats",
        "hostStatsSparkline",
        "sidebarSpend",
    ] {
        click(vcx, &format!("pref-{id}"));
        assert!(vcx.update(|_, cx| view.read(cx).saved()), "Saved shows");
        let json = vcx.update(|_, cx| serde_json::to_value(state.prefs.read(cx).get()).unwrap());
        assert_eq!(json[id], false, "{id} off");
        click(vcx, &format!("pref-{id}"));
        let json = vcx.update(|_, cx| serde_json::to_value(state.prefs.read(cx).get()).unwrap());
        assert_eq!(json[id], true, "{id} on again");
    }
    // "Saved" goes after 1.6 s.
    vcx.executor()
        .advance_clock(std::time::Duration::from_millis(1700));
    vcx.run_until_parked();
    assert!(!vcx.update(|_, cx| view.read(cx).saved()));
    // Choices.
    vcx.update(|_, cx| {
        view.update(cx, |v, cx| {
            v.select("prediction", "off", cx);
            v.select("recentCount", "8", cx);
            v.select("sidebarTabs", "nonsense", cx);
        })
    });
    vcx.update(|_, cx| {
        let p = state.prefs.read(cx).get();
        assert_eq!(p.prediction, Prediction::Off);
        assert_eq!(p.recent_count, 8);
        assert_eq!(
            p.sidebar_tabs,
            crate::models::prefs::SidebarTabs::Selected,
            "unknown values are ignored"
        );
    });
    // A text field.
    vcx.update(|window, cx| {
        let input = view.read(cx).input("agentCommand").unwrap().clone();
        input.update(cx, |s, cx| s.focus(window, cx));
    });
    vcx.simulate_keystrokes("cmd-a");
    vcx.simulate_input("claude --model opus");
    vcx.run_until_parked();
    vcx.update(|_, cx| {
        assert_eq!(
            state.prefs.read(cx).get().agent_command,
            "claude --model opus"
        )
    });
    // Reset: the defaults, and the field shows them.
    // (Below the fold of the test window: scroll the page to it.)
    redraw(vcx);
    let reset = vcx.debug_bounds("settings-reset").expect("drawn");
    vcx.simulate_event(gpui::ScrollEvent {
        position: gpui::point(reset.center().x, gpui::px(400.)),
        delta: gpui::ScrollDelta::Pixels(gpui::point(gpui::px(0.), gpui::px(-2000.))),
        modifiers: Modifiers::none(),
        touch_phase: gpui::TouchPhase::Moved,
        source: Default::default(),
    });
    click(vcx, "settings-reset");
    vcx.update(|_, cx| {
        let p = state.prefs.read(cx).get();
        assert_eq!(p.prediction, Prediction::Auto);
        assert_eq!(p.agent_command, "claude");
        let input = view.read(cx).input("agentCommand").unwrap().clone();
        assert_eq!(input.read(cx).value().as_ref(), "claude");
    });
}

#[gpui::test]
fn settings_hosts_page_lists_hosts_in_order_with_their_actions(cx: &mut TestAppContext) {
    let (state, _root, vcx) = open(cx);
    vcx.update(|_, cx| {
        state.store.update(cx, |s, cx| {
            s.on_host_state(host_event(HostState::Connected), cx);
            let mut e = host_event(HostState::Failed);
            e.host_id = "g".into();
            s.on_host_state(e, cx);
            let h = s.hosts.get_mut("h").unwrap();
            h.transport = Some(TransportKind::Quic);
            h.daemon_version = Some("0.4.5".into());
        });
        state
            .layout
            .update(cx, |l, cx| l.set_settings(Some(SettingsPage::Hosts), cx));
    });
    vcx.run_until_parked();
    // Connected: Restart daemon…, no Reconnect; failed: Reconnect.
    assert!(drawn(vcx, "host-restart-h"));
    assert!(!drawn(vcx, "host-reconnect-h"));
    assert!(drawn(vcx, "host-reconnect-g"));
    assert!(!drawn(vcx, "host-restart-g"));
    let y = |vcx: &mut VisualTestContext, s: &'static str| {
        redraw(vcx);
        vcx.debug_bounds(s).unwrap().origin.y
    };
    let order = vcx.update(|_, cx| state.store.read(cx).host_order.clone());
    let (first, second) = if order[0] == "h" {
        ("host-disconnect-h", "host-disconnect-g")
    } else {
        ("host-disconnect-g", "host-disconnect-h")
    };
    assert!(y(vcx, first) < y(vcx, second), "in host order");
    // Reordered: the list follows.
    vcx.update(|_, cx| {
        state.store.update(cx, |s, cx| {
            s.host_order.reverse();
            cx.notify();
        })
    });
    assert!(y(vcx, second) < y(vcx, first), "reordered");
    // Add project… opens that dialog for the host; Connect a host… the
    // connect dialog.
    click(vcx, "host-add-project-h");
    vcx.update(|_, cx| {
        let l = state.layout.read(cx);
        assert_eq!(
            l.add_project.as_ref().and_then(|r| r.host_id.as_deref()),
            Some("h")
        );
    });
    vcx.update(|_, cx| state.layout.update(cx, |l, cx| l.set_add_project(None, cx)));
    // Clear browser data: the host's store (its browser tabs' logins).
    click(vcx, "host-clear-browser-h");
    assert_eq!(
        super::browser::cleared_stores(),
        [super::browser::data_store_for("h")]
    );
    vcx.update(|_, cx| {
        let titles: Vec<String> = state
            .toaster
            .toasts
            .read(cx)
            .toasts()
            .iter()
            .map(|t| t.title.to_string())
            .collect();
        assert!(
            titles
                .iter()
                .any(|t| t.starts_with("Cleared browser data for")),
            "{titles:?}"
        );
    });
    click(vcx, "settings-connect-host");
    vcx.update(|_, cx| assert!(state.layout.read(cx).show_connect));
}

#[gpui::test]
fn settings_projects_page_stops_tracking_after_a_confirm(cx: &mut TestAppContext) {
    let (state, _root, vcx) = open(cx);
    seed(&state, "0.4.5", Vec::new(), vcx);
    vcx.update(|_, cx| {
        state
            .layout
            .update(cx, |l, cx| l.set_settings(Some(SettingsPage::Projects), cx))
    });
    vcx.run_until_parked();
    click(vcx, "project-remove-h:r");
    vcx.update(|_, cx| assert!(state.layout.read(cx).confirm.is_some()));
}

/// Answers `get` with `info`; `set` fails while `fail` is set.
struct TemplatesFake {
    info: RefCell<WorktreeTemplateInfo>,
    fail: Cell<bool>,
    sets: Cell<usize>,
}

impl TemplatesApi for TemplatesFake {
    fn get(
        &self,
        _: &str,
        _: &str,
    ) -> LocalBoxFuture<'static, Result<WorktreeTemplateInfo, CmdError>> {
        let info = self.info.borrow().clone();
        Box::pin(async move { Ok(info) })
    }

    fn set(
        &self,
        _: &str,
        _: &str,
        template: WorktreeTemplate,
    ) -> LocalBoxFuture<'static, Result<WorktreeTemplateInfo, CmdError>> {
        self.sets.set(self.sets.get() + 1);
        if self.fail.get() {
            return Box::pin(async {
                Err(CmdError::new("io", "cannot write ~/.civet/templates.json"))
            });
        }
        self.info.borrow_mut().host = template;
        let info = self.info.borrow().clone();
        Box::pin(async move { Ok(info) })
    }
}

#[gpui::test]
fn the_worktree_setup_editor_saves_and_shows_errors(cx: &mut TestAppContext) {
    let (state, root, vcx) = open(cx);
    let fake = Rc::new(TemplatesFake {
        info: RefCell::new(WorktreeTemplateInfo {
            repo: RepoId("r".into()),
            host: WorktreeTemplate {
                setup: Some("make".into()),
                copy: None,
                agent: None,
                prompt: None,
            },
            file_path: "/r/.civet/worktree.toml".into(),
            file: Some(WorktreeTemplate {
                setup: None,
                copy: Some(vec![".env".into()]),
                agent: Some("codex".into()),
                prompt: None,
            }),
            file_error: None,
            effective: crate::models::templates::EMPTY_TEMPLATE,
        }),
        fail: Cell::new(false),
        sets: Cell::new(0),
    });
    vcx.update(|_, cx| state.templates.update(cx, |t, _| t.set_api(fake.clone())));
    seed(&state, "9.9.9", Vec::new(), vcx);
    vcx.update(|_, cx| {
        state
            .layout
            .update(cx, |l, cx| l.set_settings(Some(SettingsPage::Projects), cx))
    });
    click(vcx, "project-setup-h:r");
    redraw(vcx);
    let view = vcx.update(|_, cx| root.read(cx).settings().clone());
    let editor = vcx.update(|_, cx| view.read(cx).setup_editor().cloned().unwrap());
    vcx.update(|_, cx| {
        let e = editor.read(cx);
        assert_eq!(e.draft(cx).setup, "make", "starts from the host template");
        assert!(!e.dirty(cx));
    });
    // Edited: dirty; saved: on the host, clean again.
    vcx.update(|window, cx| {
        editor.update(cx, |e, cx| {
            let mut d = e.draft(cx);
            d.agent = " claude --model opus ".into();
            e.set_draft(&d, window, cx);
        })
    });
    vcx.update(|_, cx| assert!(editor.read(cx).dirty(cx)));
    vcx.update(|window, cx| editor.update(cx, |e, cx| e.save(window, cx)));
    vcx.run_until_parked();
    vcx.update(|_, cx| {
        let e = editor.read(cx);
        assert_eq!(fake.sets.get(), 1);
        assert!(e.saved() && !e.dirty(cx), "Saved on the host");
        assert_eq!(e.draft(cx).agent, "claude --model opus");
    });
    // A failing save shows the error and keeps the edit.
    fake.fail.set(true);
    vcx.update(|window, cx| {
        editor.update(cx, |e, cx| {
            let mut d = e.draft(cx);
            d.copy = ".env.local".into();
            e.set_draft(&d, window, cx);
            e.save(window, cx);
        })
    });
    vcx.run_until_parked();
    vcx.update(|_, cx| {
        let e = editor.read(cx);
        assert_eq!(e.error(), Some("cannot write ~/.civet/templates.json"));
        assert!(e.dirty(cx));
    });
    // Toggled closed.
    click(vcx, "project-setup-h:r");
    vcx.update(|_, cx| assert!(view.read(cx).setup_editor().is_none()));
}

// ── Prompt dialog ───────────────────────────────────────────────────────

fn prompts_seeded(
    cx: &mut TestAppContext,
) -> (
    AppState,
    Entity<RootView>,
    Rc<PromptsFake>,
    &mut VisualTestContext,
) {
    let (state, root, vcx) = open(cx);
    let fake = Rc::new(PromptsFake::default());
    vcx.update(|_, cx| state.prompts.update(cx, |p, _| p.set_api(fake.clone())));
    let mut other = agent_pane(3, "main");
    other.title = "agent 3".into();
    seed(
        &state,
        "0.4.5",
        vec![agent_pane(1, "a"), agent_pane(2, "a"), other],
        vcx,
    );
    (state, root, fake, vcx)
}

#[gpui::test]
fn send_prompt_checks_the_active_worktrees_agents_and_sends_on_cmd_enter(cx: &mut TestAppContext) {
    let (state, root, fake, vcx) = prompts_seeded(cx);
    vcx.simulate_keystrokes("cmd-shift-b");
    let dialog = vcx.update(|_, cx| root.read(cx).prompt_dialog().clone());
    vcx.update(|_, cx| {
        let d = dialog.read(cx);
        assert!(d.is_open(cx));
        assert_eq!(d.all_targets(cx).len(), 3, "every live agent");
        let t: Vec<u64> = d.targets(cx).iter().map(|r| r.pane.0).collect();
        assert_eq!(t, [1, 2], "the active worktree's agents start checked");
        assert!(!d.can_submit(cx), "no text yet");
        assert_eq!(d.submit_label(cx), "Send to 2 agents");
    });
    // Typing goes to the prompt (it has the focus); Enter is a newline.
    vcx.simulate_input("fix the test");
    vcx.simulate_keystrokes("enter");
    vcx.simulate_input("then push");
    vcx.update(|_, cx| {
        assert_eq!(dialog.read(cx).text(cx), "fix the test\nthen push");
        assert!(fake.send.borrow().is_empty(), "Enter does not send");
    });
    // None / All.
    vcx.update(|_, cx| {
        dialog.update(cx, |d, cx| {
            let all = d.all_targets(cx);
            d.toggle(&all, false, cx);
            assert!(!d.can_submit(cx));
            assert_eq!(d.submit_label(cx), "Send to 0 agents");
            d.toggle(&all[..1], true, cx);
            assert_eq!(d.submit_label(cx), "Send to 1 agent");
            d.toggle(&all, true, cx);
        })
    });
    vcx.simulate_keystrokes("cmd-enter");
    vcx.run_until_parked();
    let sent: Vec<(u64, String)> = fake
        .send
        .borrow()
        .iter()
        .map(|(_, p, t)| (*p, t.clone()))
        .collect();
    assert_eq!(sent.len(), 3);
    assert!(sent.iter().all(|(_, t)| t == "fix the test\nthen push"));
    vcx.update(|_, cx| {
        assert!(
            state.prompts.read(cx).dialog().is_none(),
            "closed after sending"
        );
        assert!(!dialog.read(cx).is_open(cx));
    });
}

#[gpui::test]
fn send_prompt_queues_with_when_and_escape_closes(cx: &mut TestAppContext) {
    let (state, root, fake, vcx) = prompts_seeded(cx);
    vcx.simulate_keystrokes("cmd-shift-b");
    let dialog = vcx.update(|_, cx| root.read(cx).prompt_dialog().clone());
    vcx.simulate_input("review it");
    vcx.update(|_, cx| {
        dialog.update(cx, |d, cx| {
            d.set_when(PromptWhen::Queued(PromptTrigger::Done), cx);
            assert_eq!(d.submit_label(cx), "Queue for 2 agents");
        })
    });
    vcx.update(|window, cx| dialog.update(cx, |d, cx| d.submit(window, cx)));
    vcx.run_until_parked();
    let queued: Vec<(u64, PromptTrigger)> = fake
        .queue
        .borrow()
        .iter()
        .map(|(_, p, _, t)| (*p, *t))
        .collect();
    assert_eq!(queued, [(1, PromptTrigger::Done), (2, PromptTrigger::Done)]);
    vcx.update(|_, cx| {
        assert_eq!(
            state
                .prompts
                .read(cx)
                .queue("h", civet_proto::PaneId(1))
                .len(),
            1
        );
        assert!(state.prompts.read(cx).dialog().is_none());
    });
    // Opened again: a fresh form; Esc closes it without sending.
    vcx.simulate_keystrokes("cmd-shift-b");
    vcx.update(|_, cx| {
        assert!(dialog.read(cx).is_open(cx));
        assert_eq!(dialog.read(cx).text(cx), "");
        assert_eq!(dialog.read(cx).when(), Some(PromptWhen::Now));
    });
    vcx.simulate_input("never mind");
    vcx.simulate_keystrokes("escape");
    vcx.update(|_, cx| assert!(state.prompts.read(cx).dialog().is_none()));
    assert_eq!(fake.send.borrow().len(), 0);
}

#[gpui::test]
fn a_queued_prompt_is_edited_sent_now_or_cancelled(cx: &mut TestAppContext) {
    let (state, root, fake, vcx) = prompts_seeded(cx);
    let dialog = vcx.update(|_, cx| root.read(cx).prompt_dialog().clone());
    let edit = |vcx: &mut VisualTestContext| {
        vcx.update(|_, cx| {
            state.prompts.update(cx, |p, cx| {
                p.open_dialog(
                    PromptDialogRequest::Edit {
                        host_id: "h".into(),
                        prompt: queued(7, 1, "old text"),
                    },
                    cx,
                )
            })
        });
        vcx.run_until_parked();
        redraw(vcx);
    };
    edit(vcx);
    vcx.update(|_, cx| {
        let d = dialog.read(cx);
        assert_eq!(d.text(cx), "old text");
        assert_eq!(d.when(), Some(PromptWhen::Queued(PromptTrigger::Done)));
        assert_eq!(d.submit_label(cx), "Save");
    });
    // Save: edited in the queue.
    vcx.update(|window, cx| dialog.update(cx, |d, cx| d.set_text("new text", window, cx)));
    vcx.simulate_keystrokes("cmd-enter");
    vcx.run_until_parked();
    vcx.update(|_, cx| assert!(state.prompts.read(cx).dialog().is_none()));
    // Send now: off the queue, then sent.
    edit(vcx);
    vcx.update(|_, cx| {
        dialog.update(cx, |d, cx| {
            d.set_when(PromptWhen::Now, cx);
            assert_eq!(d.submit_label(cx), "Send now");
        })
    });
    vcx.simulate_keystrokes("cmd-enter");
    vcx.run_until_parked();
    assert_eq!(*fake.cancel.borrow(), [7]);
    assert_eq!(fake.send.borrow().len(), 1);
    // Cancel prompt.
    edit(vcx);
    vcx.update(|_, cx| dialog.update(cx, |d, cx| d.cancel_prompt(cx)));
    vcx.run_until_parked();
    assert_eq!(*fake.cancel.borrow(), [7, 7]);
    vcx.update(|_, cx| assert!(state.prompts.read(cx).dialog().is_none()));
}

// ── Stats and usage ─────────────────────────────────────────────────────

struct UsageFake(AgentUsage);

impl UsageApi for UsageFake {
    fn agent_usage(
        &self,
        _: &str,
        _: u64,
    ) -> LocalBoxFuture<'static, Result<AgentUsage, CmdError>> {
        let u = self.0.clone();
        Box::pin(async move { Ok(u) })
    }
}

/// A month of sessions: today in worktree `a`, earlier in `main`, one
/// outside any project.
pub(crate) fn sample_usage(now_ms: u64) -> AgentUsage {
    let day = 86_400_000;
    let tokens = TokenCounts {
        input: 12_000,
        output: 48_000,
        cache_write: 200_000,
        cache_read: 1_400_000,
    };
    let session = |id: &str, wt: Option<&str>, last_ms: u64, cost: u64, agent: UsageAgent| {
        AgentSessionUsage {
            agent,
            session_id: id.into(),
            cwd: wt.map_or_else(|| "/tmp/scratch".into(), |w| format!("/{w}")),
            worktree: wt.map(|w| WorktreeId(w.into())),
            repo: wt.map(|_| RepoId("r".into())),
            models: vec!["claude-opus-4-1".into()],
            first_ms: last_ms - 3_600_000,
            last_ms,
            tokens,
            cost_micros: cost,
            unpriced_tokens: 0,
            hours: vec![civet_proto::UsageHour {
                hour_ms: last_ms - last_ms % 3_600_000,
                tokens,
                cost_micros: cost,
            }],
        }
    };
    AgentUsage {
        since_ms: now_ms - 30 * day,
        scanned_at_ms: now_ms,
        sessions: vec![
            session(
                "s1",
                Some("a"),
                now_ms - 60_000,
                4_210_000,
                UsageAgent::Claude,
            ),
            session(
                "s2",
                Some("main"),
                now_ms - 3 * day,
                12_500_000,
                UsageAgent::Claude,
            ),
            session("s3", None, now_ms - 9 * day, 800_000, UsageAgent::Codex),
        ],
        prices: vec![ModelPrice {
            model: "claude-opus-4-1".into(),
            input: 15_000_000,
            output: 75_000_000,
            cache_write_5m: 18_750_000,
            cache_write_1h: 30_000_000,
            cache_read: 1_500_000,
        }],
        prices_as_of: "2026-11-01".into(),
    }
}

#[gpui::test]
fn the_stats_view_draws_its_panels_processes_and_the_usage_panel(cx: &mut TestAppContext) {
    let (state, _root, vcx) = open(cx);
    let now = crate::logic::worktree_view::now_ms();
    vcx.update(|_, cx| {
        state.usage.update(cx, |u, cx| {
            u.set_api(Rc::new(UsageFake(sample_usage(now))), cx)
        })
    });
    let mut pane = agent_pane(1, "a");
    pane.title = "Fix the flaky test".into();
    seed(&state, "9.9.9", vec![pane], vcx);
    let mut stats = sample_stats(1, 40);
    stats.processes = vec![
        civet_proto::ProcessUsage {
            pid: 4242,
            name: "node".into(),
            command: "node server.js".into(),
            cpu: 350,
            mem: 300 << 20,
            pane: Some(civet_proto::PaneId(1)),
            worktree: Some(WorktreeId("a".into())),
        },
        civet_proto::ProcessUsage {
            pid: 1,
            name: "launchd".into(),
            command: "/sbin/launchd".into(),
            cpu: 10,
            mem: 20 << 20,
            pane: None,
            worktree: None,
        },
    ];
    vcx.update(|_, cx| {
        state.stats.update(cx, |s, cx| {
            s.set_view(
                "h",
                HostStatsView {
                    stats: Some(stats),
                    error: None,
                },
                cx,
            )
        });
        state.layout.update(cx, |l, cx| l.set_stats_open(true, cx));
    });
    vcx.run_until_parked();
    for panel in ["CPU", "Memory", "Network", "Disk I/O", "Disks"] {
        assert!(drawn(vcx, &format!("stats-panel-{panel}")), "{panel}");
    }
    assert!(!drawn(vcx, "stats-panel-GPU"), "no GPU panel without GPUs");
    // The active worktree's group starts open; the other one closed.
    assert!(drawn(vcx, "proc-group-0") && drawn(vcx, "proc-group-1"));
    assert!(drawn(vcx, "proc-4242"));
    assert!(!drawn(vcx, "proc-1"));
    click(vcx, "proc-group-1");
    assert!(drawn(vcx, "proc-1"), "opened by a click");
    click(vcx, "proc-group-0");
    assert!(!drawn(vcx, "proc-4242"), "closed by a click");
    // The usage panel (polled when the view opened).
    for tile in ["Today", "7 days", "30 days"] {
        assert!(drawn(vcx, &format!("usage-tile-{tile}")), "{tile}");
    }
    assert!(drawn(vcx, "usage-session-0") && drawn(vcx, "usage-session-2"));
    // The sidebar's spend line for the worktree.
    let spend = vcx.update(|_, cx| state.usage.read(cx).worktree_spend("h", "a", cx));
    assert_eq!(
        spend.as_deref(),
        Some("Agent spend, last 30 days: $4.21 (estimate) · 1.7M tokens")
    );
}

#[gpui::test]
fn the_stats_indicator_toggles_the_view(cx: &mut TestAppContext) {
    let (state, _root, vcx) = open(cx);
    seed(&state, "9.9.9", Vec::new(), vcx);
    assert!(!drawn(vcx, "stats-indicator"), "hidden until stats arrive");
    vcx.update(|_, cx| {
        state.stats.update(cx, |s, cx| {
            s.set_view(
                "h",
                HostStatsView {
                    stats: Some(sample_stats(1, 5)),
                    error: None,
                },
                cx,
            )
        })
    });
    click(vcx, "stats-indicator");
    vcx.update(|_, cx| assert!(state.layout.read(cx).stats_open));
    click(vcx, "stats-indicator");
    vcx.update(|_, cx| assert!(!state.layout.read(cx).stats_open));
    // Off in Settings: gone.
    vcx.update(|_, cx| {
        state
            .prefs
            .update(cx, |p, cx| p.update(cx, |v| v.show_host_stats = false))
    });
    assert!(!drawn(vcx, "stats-indicator"));
}

#[gpui::test]
fn the_stats_view_explains_an_old_daemon(cx: &mut TestAppContext) {
    let (state, root, vcx) = open(cx);
    seed(&state, "0.1.0", Vec::new(), vcx);
    vcx.update(|_, cx| state.layout.update(cx, |l, cx| l.set_stats_open(true, cx)));
    redraw(vcx);
    let _ = root;
    assert!(!drawn(vcx, "stats-panel-CPU"));
}

// ── Against the in-process daemon ─────────────────────────────────────

fn git(dir: &std::path::Path, args: &[&str]) {
    let ok = std::process::Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .status()
        .unwrap()
        .success();
    assert!(ok, "git {args:?}");
}

/// Polls `f` (running the app between tries) until it holds.
fn wait_for(
    cx: &mut VisualTestContext,
    what: &str,
    mut f: impl FnMut(&mut VisualTestContext) -> bool,
) {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(15);
    while !f(cx) {
        assert!(
            std::time::Instant::now() < deadline,
            "timed out waiting for {what}"
        );
        std::thread::sleep(std::time::Duration::from_millis(20));
        cx.run_until_parked();
    }
}

/// Resolves a GPUI task from a test (the result lands in the cell).
fn spawn_into<T: 'static>(
    vcx: &mut VisualTestContext,
    task: gpui::Task<T>,
) -> Rc<RefCell<Option<T>>> {
    let out = Rc::new(RefCell::new(None));
    let o = out.clone();
    vcx.update(|_, cx| {
        cx.spawn(async move |_| {
            let v = task.await;
            *o.borrow_mut() = Some(v);
        })
        .detach()
    });
    out
}

#[gpui::test]
fn live_send_a_prompt_to_a_pane_then_queue_and_cancel_one(cx: &mut TestAppContext) {
    use std::sync::{Arc, Mutex};

    use civet_client::events::{HostTarget, TransportChoice};
    use civet_client::hosts::ManagerConfig;
    use civet_proto::ClientId;
    use gpui::AppContext as _;

    use crate::client::Client;
    use crate::models::prefs::{PrefValues, Prefs};
    use crate::models::saved_hosts::SavedHosts;
    use crate::tests::DirConnector;

    cx.executor().allow_parking();
    crate::tests::init(cx);
    let dir = tempfile::Builder::new()
        .prefix("cvp6")
        .tempdir_in("/tmp")
        .unwrap();
    let state_dir = dir.path().join("s");
    let repo_dir = dir.path().join("demo");
    std::fs::create_dir_all(&repo_dir).unwrap();
    git(&repo_dir, &["init", "-q", "-b", "main"]);
    std::fs::write(repo_dir.join("README.md"), "demo\n").unwrap();
    git(&repo_dir, &["add", "-A"]);
    git(
        &repo_dir,
        &[
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@t.invalid",
            "commit",
            "-q",
            "-m",
            "init",
        ],
    );
    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .unwrap();
    let mut opts = civetd::daemon::DaemonOptions::new(&state_dir);
    opts.bind_ip = std::net::IpAddr::from([127, 0, 0, 1]);
    opts.port_range = 0..=0;
    opts.shell = Some("/bin/sh".into());
    let daemon = rt.block_on(civetd::daemon::Daemon::start(opts)).unwrap();
    let connector = Arc::new(DirConnector {
        state_dir: state_dir.clone(),
        client_id: ClientId::generate().unwrap(),
        used: Mutex::new(Vec::new()),
    });
    let (client, mut events) =
        Client::new(rt.handle().clone(), connector, ManagerConfig::default());
    let state = cx.update(|cx| {
        let prefs = cx.new(|_| Prefs::in_memory(PrefValues::default()));
        let saved = cx.new(|_| SavedHosts::in_memory(Vec::new()));
        AppState::with_models(client.clone(), &state_dir, prefs, saved, 1400., cx)
    });
    let s = state.clone();
    cx.update(|cx| {
        cx.spawn(async move |cx| {
            use futures::StreamExt as _;
            while let Some(e) = events.next().await {
                cx.update(|cx| s.on_ui_event(e, cx));
            }
        })
        .detach()
    });
    let (root, vcx) = cx.add_window_view(RootView::new);
    vcx.run_until_parked();

    // Connect, add the repo, open a terminal in its worktree.
    let connect = vcx.update(|_, cx| {
        state.store.update(cx, |s, cx| {
            s.connect_host(HostTarget::Local, TransportChoice::Auto, cx)
        })
    });
    let done = spawn_into(vcx, connect);
    wait_for(vcx, "the connection", |_| done.borrow().is_some());
    let path = repo_dir.display().to_string();
    let add = vcx.update(|_, cx| {
        state
            .store
            .update(cx, |s, cx| s.add_repo("local", path, cx))
    });
    let added = spawn_into(vcx, add);
    wait_for(vcx, "the repo", |_| added.borrow().is_some());
    wait_for(vcx, "the worktree list", |cx| {
        cx.update(|_, cx| !state.store.read(cx).worktrees_of("local").is_empty())
    });
    let wt = vcx.update(|_, cx| state.store.read(cx).worktrees_of("local")[0].id.0.clone());
    vcx.update(|_, cx| {
        state
            .store
            .update(cx, |s, cx| s.select_worktree("local", &wt, cx))
    });
    vcx.simulate_keystrokes("cmd-t");
    wait_for(vcx, "the mounted pane", |cx| {
        cx.update(|_, cx| root.read(cx).workspace().read(cx).pane_views().count() == 1)
    });
    let pane = vcx.update(|_, cx| state.store.read(cx).focused_pane().unwrap().1);
    let screen = |cx: &mut VisualTestContext| {
        cx.update(|_, cx| {
            let ws = root.read(cx).workspace().read(cx);
            let view = ws
                .pane_view("local", pane)
                .unwrap()
                .read(cx)
                .terminal()
                .clone();
            view.read(cx).screen.snapshot().screen_text().join("\n")
        })
    };
    wait_for(vcx, "the shell prompt", |cx| !screen(cx).trim().is_empty());

    // Send now: typed into the pane and submitted; the shell runs it.
    let target = [crate::logic::prompts::PaneRef {
        host_id: "local".into(),
        pane,
    }];
    let sent = vcx.update(|_, cx| {
        state.prompts.update(cx, |p, cx| {
            p.broadcast(&target, "echo prompt-$((6*7))".into(), PromptWhen::Now, cx)
        })
    });
    let outcome = spawn_into(vcx, sent);
    wait_for(vcx, "the send", |_| outcome.borrow().is_some());
    assert_eq!(outcome.borrow().as_ref().unwrap().ok, 1);
    wait_for(vcx, "the prompt's output", |cx| {
        screen(cx).lines().any(|l| l.trim() == "prompt-42")
    });

    // Queued: listed for the pane; cancelled: gone, and never run.
    let queue = vcx.update(|_, cx| {
        state.prompts.update(cx, |p, cx| {
            p.broadcast(
                &target,
                "echo later-$((1+1))".into(),
                PromptWhen::Queued(PromptTrigger::Done),
                cx,
            )
        })
    });
    let queued_out = spawn_into(vcx, queue);
    wait_for(vcx, "the queue", |_| queued_out.borrow().is_some());
    wait_for(vcx, "the queued prompt", |cx| {
        cx.update(|_, cx| state.prompts.read(cx).queue("local", pane).len() == 1)
    });
    let q = vcx.update(|_, cx| state.prompts.read(cx).queue("local", pane)[0].clone());
    assert_eq!(q.text, "echo later-$((1+1))");
    let cancel = vcx.update(|_, cx| {
        state
            .prompts
            .update(cx, |p, cx| p.cancel_queued("local", &q, cx))
    });
    let cancelled = spawn_into(vcx, cancel);
    wait_for(vcx, "the cancel", |_| cancelled.borrow().is_some());
    assert_eq!(*cancelled.borrow(), Some(true));
    wait_for(vcx, "an empty queue", |cx| {
        cx.update(|_, cx| state.prompts.read(cx).queue("local", pane).is_empty())
    });
    assert!(
        !screen(vcx).lines().any(|l| l.trim() == "later-2"),
        "a cancelled prompt never runs"
    );

    vcx.update(|window, _| window.remove_window());
    rt.block_on(async {
        client.hosts.shutdown().await;
        daemon.shutdown("test done").await;
    });
    crate::models::store::tests::settle(cx);
}

#[gpui::test]
fn the_effective_template_loads_on_first_ask_and_notifies_the_store(cx: &mut TestAppContext) {
    let (state, _root, vcx) = open(cx);
    let t = WorktreeTemplate {
        setup: Some("pnpm install".into()),
        copy: Some(vec![".env".into()]),
        agent: Some("claude".into()),
        prompt: Some("Read CONTRIBUTING.md".into()),
    };
    let fake = Rc::new(TemplatesFake {
        info: RefCell::new(WorktreeTemplateInfo {
            repo: RepoId("r".into()),
            host: crate::models::templates::EMPTY_TEMPLATE,
            file_path: "/r/.civet/worktree.toml".into(),
            file: None,
            file_error: None,
            effective: t.clone(),
        }),
        fail: Cell::new(false),
        sets: Cell::new(0),
    });
    vcx.update(|_, cx| state.templates.update(cx, |t, _| t.set_api(fake.clone())));
    seed(&state, "9.9.9", Vec::new(), vcx);
    let notified = Rc::new(Cell::new(0));
    let n = notified.clone();
    let _sub = vcx.update(|_, cx| cx.observe(&state.store, move |_, _| n.set(n.get() + 1)));

    let first = vcx.update(|_, cx| crate::models::templates::effective("h", "r", cx));
    assert_eq!(first, None, "not loaded yet");
    vcx.run_until_parked();
    assert!(notified.get() > 0, "the store's observers hear it landed");
    let loaded = vcx.update(|_, cx| crate::models::templates::effective("h", "r", cx));
    assert_eq!(
        loaded,
        Some(crate::models::templates::TemplateDefaults {
            agent: Some("claude".into()),
            prompt: Some("Read CONTRIBUTING.md".into()),
            summary: crate::models::templates::describe_template(&t),
        })
    );
    // Without templates (an old daemon): nothing.
    seed(&state, "0.1.0", Vec::new(), vcx);
    let old = vcx.update(|_, cx| crate::models::templates::effective("h", "r", cx));
    assert_eq!(old, None);
}

#[gpui::test]
fn a_template_that_lands_after_new_worktree_opens_fills_its_steps_and_task(
    cx: &mut TestAppContext,
) {
    let (state, root, vcx) = open(cx);
    let fake = Rc::new(TemplatesFake {
        info: RefCell::new(WorktreeTemplateInfo {
            repo: RepoId("r".into()),
            host: crate::models::templates::EMPTY_TEMPLATE,
            file_path: "/r/.civet/worktree.toml".into(),
            file: None,
            file_error: None,
            effective: WorktreeTemplate {
                setup: Some("pnpm install".into()),
                copy: None,
                agent: Some("codex --full-auto".into()),
                prompt: Some("Read CONTRIBUTING.md".into()),
            },
        }),
        fail: Cell::new(false),
        sets: Cell::new(0),
    });
    vcx.update(|_, cx| state.templates.update(cx, |t, _| t.set_api(fake.clone())));
    seed(&state, "9.9.9", Vec::new(), vcx);
    // Opened before the template is loaded: the first ask starts the load.
    vcx.update(|_, cx| {
        state.layout.update(cx, |l, cx| {
            l.set_new_worktree(
                Some(crate::models::layout::NewWorktreeRequest {
                    host_id: "h".into(),
                    repo: Some("r".into()),
                }),
                cx,
            )
        })
    });
    redraw(vcx);
    let d = vcx.update(|_, cx| {
        root.read(cx)
            .dialogs()
            .read(cx)
            .new_worktree()
            .cloned()
            .expect("the dialog is open")
    });
    vcx.run_until_parked();
    redraw(vcx);
    vcx.update(|_, cx| {
        let d = d.read(cx);
        let steps = d.steps();
        assert_eq!(steps.len(), 1);
        assert_eq!(steps[0].cmd, "codex --full-auto", "the template's agent");
        assert_eq!(
            d.prompt_input().read(cx).value().to_string(),
            "Read CONTRIBUTING.md",
            "the template's task"
        );
        // The prefilled task names no branch.
        assert_eq!(d.branch(cx).0, "");
    });
}

#[gpui::test]
fn the_threads_view_switch_swaps_the_sidebar_live(cx: &mut TestAppContext) {
    let (state, _root, vcx) = open(cx);
    // Tall enough for the last settings row (Experimental).
    vcx.simulate_resize(gpui::size(gpui::px(1200.), gpui::px(2400.)));
    seed(&state, "9.9.9", Vec::new(), vcx);
    assert!(drawn(vcx, "host-head:h"), "the tree by default");
    assert!(!drawn(vcx, "threads-filter-row"));
    vcx.simulate_keystrokes("cmd-,");
    click(vcx, "pref-threadsSidebar");
    vcx.update(|_, cx| assert!(state.prefs.read(cx).get().threads_sidebar));
    vcx.simulate_keystrokes("escape");
    vcx.update(|_, cx| assert!(state.layout.read(cx).settings.is_none()));
    assert!(drawn(vcx, "threads-filter-row"), "the threads view");
    assert!(drawn(vcx, "threads-empty"), "no agent panes yet");
    assert!(!drawn(vcx, "host-head:h"));
    // Off again: the tree is back.
    vcx.simulate_keystrokes("cmd-,");
    click(vcx, "pref-threadsSidebar");
    vcx.simulate_keystrokes("escape");
    vcx.update(|_, cx| assert!(!state.prefs.read(cx).get().threads_sidebar));
    assert!(drawn(vcx, "host-head:h"));
    assert!(!drawn(vcx, "threads-filter-row"));
}

#[gpui::test]
fn option_n_in_the_threads_view_follows_its_project_filter(cx: &mut TestAppContext) {
    let (state, root, vcx) = open(cx);
    seed(&state, "9.9.9", Vec::new(), vcx);
    vcx.update(|_, cx| {
        state.store.update(cx, |s, cx| {
            s.repos.get_mut("h").unwrap().push(repo("q", RepoKind::Git));
            s.worktrees
                .insert(wt_key("h", "q"), vec![wt("qmain", "q", true)]);
            cx.notify();
        });
        state
            .prefs
            .update(cx, |p, cx| p.update(cx, |v| v.threads_sidebar = true));
        let sidebar = root.read(cx).sidebar_view().clone();
        sidebar.update(cx, |s, cx| {
            s.set_thread_filter(Some(("h".into(), "q".into())), cx)
        });
    });
    redraw(vcx);
    // The selection is in r; the filter says q: ⌥N opens the composer on
    // q, like the button.
    vcx.dispatch_action(crate::actions::NewWorktree);
    vcx.run_until_parked();
    vcx.update(|_, cx| {
        let req = state
            .layout
            .read(cx)
            .new_thread
            .clone()
            .expect("the composer opens");
        assert_eq!(
            (req.host_id.as_str(), req.repo.as_deref()),
            ("h", Some("q"))
        );
    });
}
