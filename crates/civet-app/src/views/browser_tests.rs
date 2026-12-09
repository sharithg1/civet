//! The browser tab prototype in the real root view: which tab paints its
//! page (GPUI hides an unpainted native view), where, and who has the keys.
//! The web view itself is a placeholder here (the test platform attaches
//! it without drawing anything); GPUI's own tests cover compositing,
//! hit-testing and reserved keys at the platform layer.

use std::rc::Rc;

use civet_client::events::{HostState, RepoKind};
use gpui::{
    Bounds, Entity, Modifiers, MouseButton, Pixels, TestAppContext, VisualTestContext, point, px,
    size,
};

use crate::app_state::AppState;
use crate::models::layout::ConfirmRequest;
use crate::models::store::tests::{app, host_event, repo, wt};
use crate::models::store::{Tab, TabId, ws_key, wt_key};
use crate::views::RootView;

/// Root view over host `h` (connected), project `r` with worktrees `main`
/// and `a`; `main` selected, both side panels closed.
fn open(cx: &mut TestAppContext) -> (AppState, Entity<RootView>, &mut VisualTestContext) {
    crate::tests::init(cx);
    let state = app(cx);
    let (root, vcx) = cx.add_window_view(RootView::new);
    vcx.run_until_parked();
    vcx.update(|_, cx| {
        state.store.update(cx, |s, cx| {
            s.on_host_state(host_event(HostState::Connected), cx);
            s.repos.insert("h".into(), vec![repo("r", RepoKind::Git)]);
            s.worktrees.insert(
                wt_key("h", "r"),
                vec![wt("main", "r", true), wt("a", "r", false)],
            );
            s.select_worktree("h", "main", cx);
        });
        state.layout.update(cx, |l, cx| {
            if l.sidebar_open {
                l.toggle_sidebar(cx);
            }
            if l.right_panel_open {
                l.toggle_right_panel(cx);
            }
        });
    });
    vcx.run_until_parked();
    (state, root, vcx)
}

/// Where the page was painted in a fresh frame (None: not painted, so its
/// web view is hidden).
fn page(vcx: &mut VisualTestContext) -> Option<Bounds<Pixels>> {
    vcx.update(|window, _| window.refresh());
    vcx.run_until_parked();
    vcx.debug_bounds("browser-page")
}

fn active_tab(state: &AppState, vcx: &mut VisualTestContext) -> Option<Tab> {
    vcx.update(|_, cx| {
        state
            .store
            .read(cx)
            .active_workspace()
            .and_then(|w| w.active())
            .cloned()
    })
}

/// Whether the tab's web view has the keys.
fn page_focused(root: &Entity<RootView>, tab: TabId, vcx: &mut VisualTestContext) -> bool {
    vcx.update(|window, cx| {
        let ws = root.read(cx).workspace().read(cx);
        ws.browser_view(tab)
            .is_some_and(|b| b.read(cx).page_focused(window, cx))
    })
}

fn has_page(root: &Entity<RootView>, tab: TabId, vcx: &mut VisualTestContext) -> bool {
    vcx.update(|_, cx| {
        root.read(cx)
            .workspace()
            .read(cx)
            .browser_view(tab)
            .is_some()
    })
}

#[gpui::test]
fn shift_cmd_o_opens_a_browser_tab_painted_only_while_shown(cx: &mut TestAppContext) {
    let (state, root, vcx) = open(cx);
    assert!(page(vcx).is_none());
    vcx.simulate_keystrokes("cmd-shift-o");
    let Some(Tab::Browser(tab)) = active_tab(&state, vcx) else {
        panic!("a browser tab is active");
    };
    assert_eq!(tab.url, super::browser::default_url());
    let shown = page(vcx).expect("the page is painted");
    assert!(shown.size.width > px(100.) && shown.size.height > px(100.));
    assert!(page_focused(&root, tab.id, vcx), "a new page gets the keys");

    // The stats view replaces the tab: nothing painted, the page lives on.
    vcx.update(|_, cx| state.layout.update(cx, |l, cx| l.set_stats_open(true, cx)));
    assert!(page(vcx).is_none());
    assert!(has_page(&root, tab.id, vcx));
    assert!(
        !page_focused(&root, tab.id, vcx),
        "a hidden page has no keys"
    );
    vcx.update(|_, cx| state.layout.update(cx, |l, cx| l.set_stats_open(false, cx)));
    assert_eq!(page(vcx), Some(shown));
    assert!(page_focused(&root, tab.id, vcx));

    // Another worktree: hidden, kept; back: shown again.
    vcx.update(|_, cx| {
        state
            .store
            .update(cx, |s, cx| s.select_worktree("h", "a", cx))
    });
    assert!(page(vcx).is_none());
    assert!(has_page(&root, tab.id, vcx));
    vcx.update(|_, cx| {
        state
            .store
            .update(cx, |s, cx| s.select_worktree("h", "main", cx))
    });
    assert_eq!(page(vcx), Some(shown));

    // The page follows the window's size.
    vcx.simulate_resize(size(px(900.), px(640.)));
    let resized = page(vcx).expect("still painted");
    assert_ne!(resized, shown);
    assert!(resized.right() <= px(900.) && resized.bottom() <= px(640.));

    // ⌘W from the page closes the tab and drops its web view.
    vcx.simulate_keystrokes("cmd-w");
    assert!(active_tab(&state, vcx).is_none());
    assert!(!has_page(&root, tab.id, vcx));
    assert!(page(vcx).is_none());
}

#[gpui::test]
fn only_the_active_browser_tab_is_painted(cx: &mut TestAppContext) {
    let (state, root, vcx) = open(cx);
    vcx.simulate_keystrokes("cmd-shift-o");
    let first = active_tab(&state, vcx).unwrap().id();
    vcx.simulate_keystrokes("cmd-shift-o");
    let second = active_tab(&state, vcx).unwrap().id();
    assert_ne!(first, second);
    page(vcx).expect("the second page is painted");
    assert!(page_focused(&root, second, vcx));
    // ⌥1 (left by the page) activates the first tab.
    vcx.simulate_keystrokes("alt-1");
    assert_eq!(active_tab(&state, vcx).unwrap().id(), first);
    page(vcx).expect("the first page is painted");
    assert!(page_focused(&root, first, vcx));
    assert!(!page_focused(&root, second, vcx));
    // Both pages stay loaded; closing one keeps the other's.
    assert!(has_page(&root, first, vcx) && has_page(&root, second, vcx));
    let key = ws_key("h", "main");
    vcx.update(|_, cx| state.store.update(cx, |s, cx| s.close_tab(&key, first, cx)));
    vcx.run_until_parked();
    assert!(!has_page(&root, first, vcx));
    assert!(has_page(&root, second, vcx));
    page(vcx).expect("the remaining page is painted");
}

#[gpui::test]
fn app_shortcuts_reach_gpui_from_the_page(cx: &mut TestAppContext) {
    let (state, root, vcx) = open(cx);
    vcx.simulate_keystrokes("cmd-shift-o");
    let tab = active_tab(&state, vcx).unwrap().id();
    assert!(page_focused(&root, tab, vcx));
    // A key the page leaves goes up the Workspace bindings (⌘K is also
    // reserved: on macOS it never reaches the page).
    vcx.simulate_keystrokes("cmd-k");
    vcx.update(|_, cx| assert!(state.layout.read(cx).switcher_open));
    vcx.simulate_keystrokes("escape");
    vcx.update(|_, cx| assert!(!state.layout.read(cx).switcher_open));
    vcx.simulate_keystrokes("alt-b");
    vcx.update(|_, cx| assert!(state.layout.read(cx).sidebar_open));
}

#[gpui::test]
fn a_press_outside_the_page_takes_the_keys_back(cx: &mut TestAppContext) {
    let (state, root, vcx) = open(cx);
    vcx.simulate_keystrokes("cmd-shift-o");
    let tab = active_tab(&state, vcx).unwrap().id();
    let shown = page(vcx).unwrap();
    assert!(page_focused(&root, tab, vcx));
    // The status bar, below the page.
    let below = point(shown.center().x, shown.bottom() + px(4.));
    vcx.simulate_mouse_down(below, MouseButton::Left, Modifiers::none());
    vcx.simulate_mouse_up(below, MouseButton::Left, Modifiers::none());
    vcx.run_until_parked();
    // The page lost the keys (GPUI's click-to-focus gave them to the
    // root); the Workspace bindings have them.
    assert!(!page_focused(&root, tab, vcx));
    vcx.simulate_keystrokes("alt-e");
    vcx.update(|_, cx| assert!(state.layout.read(cx).right_panel_open));
    // A press on the page itself: GPUI leaves the focus alone (the
    // platform gives the web view the keys and tells GPUI, which the test
    // platform doesn't do).
    vcx.update(|window, cx| {
        let ws = root.read(cx).workspace().read(cx);
        let b = ws.browser_view(tab).unwrap().clone();
        b.update(cx, |b, cx| b.focus_page(window, cx));
    });
    vcx.simulate_mouse_down(shown.center(), MouseButton::Left, Modifiers::none());
    vcx.run_until_parked();
    assert!(page_focused(&root, tab, vcx));
}

#[gpui::test]
fn a_dialog_over_the_page_takes_the_keys_from_it(cx: &mut TestAppContext) {
    let (state, root, vcx) = open(cx);
    vcx.simulate_keystrokes("cmd-shift-o");
    let tab = active_tab(&state, vcx).unwrap().id();
    assert!(page_focused(&root, tab, vcx));
    let confirmed = Rc::new(std::cell::Cell::new(false));
    let c = confirmed.clone();
    vcx.update(|_, cx| {
        state.layout.update(cx, |l, cx| {
            l.set_confirm(
                Some(ConfirmRequest {
                    title: "Sure?".into(),
                    body: "Over a page".into(),
                    confirm_label: "Yes".into(),
                    on_confirm: Rc::new(move |_, _| c.set(true)),
                    focus_cancel: false,
                    safe: false,
                }),
                cx,
            )
        })
    });
    // Still painted (the dialog covers it), but without the keys.
    assert!(page(vcx).is_some());
    assert!(!page_focused(&root, tab, vcx));
    vcx.simulate_keystrokes("enter");
    assert!(confirmed.get(), "the dialog took the key, not the page");
}
