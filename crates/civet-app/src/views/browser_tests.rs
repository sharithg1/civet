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

/// The shown tab's page view.
fn browser(
    root: &Entity<RootView>,
    tab: TabId,
    vcx: &mut VisualTestContext,
) -> Entity<super::browser::BrowserView> {
    vcx.update(|_, cx| {
        root.read(cx)
            .workspace()
            .read(cx)
            .browser_view(tab)
            .cloned()
            .expect("the tab has a page")
    })
}

/// The calls made to a tab's placeholder web view, cleared.
fn take_calls(b: &Entity<super::browser::BrowserView>, vcx: &mut VisualTestContext) -> Vec<String> {
    vcx.update(|_, cx| std::mem::take(&mut *b.read(cx).fake_web().unwrap().calls.borrow_mut()))
}

/// Sets what the page reports and tells the view, as WebKit's KVO would.
fn report(
    b: &Entity<super::browser::BrowserView>,
    page: super::browser::PageSnapshot,
    vcx: &mut VisualTestContext,
) {
    vcx.update(|_, cx| {
        let b = b.read(cx);
        *b.fake_web().unwrap().page.borrow_mut() = page;
        b.send_web_event(super::browser::WebEvent::Changed);
    });
    vcx.run_until_parked();
}

fn url_bar_text(b: &Entity<super::browser::BrowserView>, vcx: &mut VisualTestContext) -> String {
    vcx.update(|_, cx| b.read(cx).url_bar().read(cx).value().to_string())
}

fn tab_label(state: &AppState, vcx: &mut VisualTestContext) -> String {
    vcx.update(|_, cx| {
        let tabs = super::chrome::worktree_tabs(state.store.read(cx), "h", "main");
        tabs.iter()
            .find(|t| t.browser)
            .map(|t| t.label.to_string())
            .unwrap()
    })
}

#[gpui::test]
fn the_page_drives_the_url_bar_and_the_tab_title(cx: &mut TestAppContext) {
    let (state, root, vcx) = open(cx);
    vcx.simulate_keystrokes("cmd-shift-o");
    let tab = active_tab(&state, vcx).unwrap().id();
    let b = browser(&root, tab, vcx);
    assert_eq!(take_calls(&b, vcx), ["load http://localhost:3000"]);
    // Before the page has a title: host and port.
    assert_eq!(tab_label(&state, vcx), "localhost:3000");
    assert_eq!(url_bar_text(&b, vcx), "http://localhost:3000");
    report(
        &b,
        super::browser::PageSnapshot {
            url: Some("http://localhost:3000/login".into()),
            title: Some("Videa".into()),
            loading: true,
            progress: 0.4,
            ..Default::default()
        },
        vcx,
    );
    assert_eq!(tab_label(&state, vcx), "Videa");
    assert_eq!(url_bar_text(&b, vcx), "http://localhost:3000/login");
    vcx.update(|_, cx| {
        let t = state.store.read(cx).browser_tabs().next().cloned().unwrap();
        assert_eq!(t.page_url.as_deref(), Some("http://localhost:3000/login"));
        assert_eq!(t.title.as_deref(), Some("Videa"));
    });
    // Loading: a progress bar, and Stop instead of Reload.
    page(vcx);
    assert!(vcx.debug_bounds("browser-loading").is_some());
    let stop = vcx.debug_bounds("browser-stop").expect("a Stop button");
    assert!(vcx.debug_bounds("browser-reload").is_none());
    vcx.simulate_click(stop.center(), Modifiers::none());
    assert_eq!(take_calls(&b, vcx), ["stop"]);
}

#[gpui::test]
fn typing_in_the_url_bar_loads_the_normalised_url(cx: &mut TestAppContext) {
    let (state, root, vcx) = open(cx);
    vcx.simulate_keystrokes("cmd-shift-o");
    let tab = active_tab(&state, vcx).unwrap().id();
    let b = browser(&root, tab, vcx);
    take_calls(&b, vcx);
    // ⌘L from the page: the URL bar, its text selected (typing replaces it).
    assert!(page_focused(&root, tab, vcx));
    vcx.simulate_keystrokes("cmd-l");
    assert!(!page_focused(&root, tab, vcx));
    vcx.simulate_input("5173");
    assert_eq!(url_bar_text(&b, vcx), "5173");
    vcx.simulate_keystrokes("enter");
    assert_eq!(take_calls(&b, vcx), ["load http://localhost:5173"]);
    assert_eq!(url_bar_text(&b, vcx), "http://localhost:5173");
    assert!(
        page_focused(&root, tab, vcx),
        "Enter gives the page the keys"
    );
    // Text that isn't a URL loads nothing and puts the URL back.
    vcx.simulate_keystrokes("cmd-l");
    vcx.simulate_input("not a url");
    vcx.simulate_keystrokes("enter");
    assert!(take_calls(&b, vcx).is_empty());
    assert_eq!(url_bar_text(&b, vcx), "http://localhost:5173");
}

#[gpui::test]
fn navigation_keys_and_buttons_follow_the_history(cx: &mut TestAppContext) {
    let (state, root, vcx) = open(cx);
    vcx.simulate_keystrokes("cmd-shift-o");
    let tab = active_tab(&state, vcx).unwrap().id();
    let b = browser(&root, tab, vcx);
    take_calls(&b, vcx);
    // No page yet: ⌘R loads the URL again; no history: ⌘[ / ⌘] do nothing.
    vcx.simulate_keystrokes("cmd-r cmd-[ cmd-]");
    assert_eq!(take_calls(&b, vcx), ["load http://localhost:3000"]);
    report(
        &b,
        super::browser::PageSnapshot {
            url: Some("http://localhost:3000/b".into()),
            can_go_back: true,
            ..Default::default()
        },
        vcx,
    );
    vcx.simulate_keystrokes("cmd-r cmd-[ cmd-]");
    assert_eq!(take_calls(&b, vcx), ["reload", "back"]);
    report(
        &b,
        super::browser::PageSnapshot {
            url: Some("http://localhost:3000/a".into()),
            can_go_forward: true,
            ..Default::default()
        },
        vcx,
    );
    page(vcx);
    let back = vcx.debug_bounds("browser-back").unwrap();
    let fwd = vcx.debug_bounds("browser-forward").unwrap();
    let reload = vcx.debug_bounds("browser-reload").unwrap();
    vcx.simulate_click(back.center(), Modifiers::none());
    vcx.simulate_click(fwd.center(), Modifiers::none());
    vcx.simulate_click(reload.center(), Modifiers::none());
    assert_eq!(take_calls(&b, vcx), ["forward", "reload"]);
    // The keys work from the URL bar too.
    vcx.simulate_keystrokes("cmd-l cmd-]");
    assert_eq!(take_calls(&b, vcx), ["forward"]);
}

#[gpui::test]
fn a_failed_load_shows_an_error_page_with_retry(cx: &mut TestAppContext) {
    let (state, root, vcx) = open(cx);
    vcx.simulate_keystrokes("cmd-shift-o");
    let tab = active_tab(&state, vcx).unwrap().id();
    let b = browser(&root, tab, vcx);
    take_calls(&b, vcx);
    page(vcx);
    assert!(vcx.debug_bounds("browser-web-view").is_some());
    let failure = |code| crate::logic::browser::LoadFailure {
        url: Some("http://localhost:3000/".into()),
        domain: crate::logic::browser::URL_ERROR_DOMAIN.into(),
        code,
        message: "Could not connect to the server.".into(),
    };
    // A cancelled load: nothing to show.
    vcx.update(|_, cx| {
        b.read(cx)
            .send_web_event(super::browser::WebEvent::Failed(failure(-999)))
    });
    vcx.run_until_parked();
    page(vcx);
    assert!(vcx.debug_bounds("browser-error").is_none());
    // Nothing listening: the error page replaces the (hidden) web view, and
    // the keys stay on the tab.
    vcx.update(|_, cx| {
        b.read(cx)
            .send_web_event(super::browser::WebEvent::Failed(failure(-1004)))
    });
    vcx.run_until_parked();
    page(vcx);
    assert!(vcx.debug_bounds("browser-error").is_some());
    assert!(vcx.debug_bounds("browser-web-view").is_none());
    assert!(!page_focused(&root, tab, vcx));
    vcx.update(|window, cx| assert!(b.read(cx).contains_focused(window, cx)));
    assert_eq!(url_bar_text(&b, vcx), "http://localhost:3000/");
    // Retry loads the failed URL and shows the page again.
    let retry = vcx.debug_bounds("browser-retry").unwrap();
    vcx.simulate_click(retry.center(), Modifiers::none());
    assert_eq!(take_calls(&b, vcx), ["load http://localhost:3000/"]);
    page(vcx);
    assert!(vcx.debug_bounds("browser-error").is_none());
    assert!(vcx.debug_bounds("browser-web-view").is_some());
    assert!(page_focused(&root, tab, vcx));
    // ⌘R retries too.
    vcx.update(|_, cx| {
        b.read(cx)
            .send_web_event(super::browser::WebEvent::Failed(failure(-1004)))
    });
    vcx.run_until_parked();
    vcx.simulate_keystrokes("cmd-r");
    assert_eq!(take_calls(&b, vcx), ["load http://localhost:3000/"]);
    // A new load clears the error by itself.
    vcx.update(|_, cx| {
        let b = b.read(cx);
        b.send_web_event(super::browser::WebEvent::Failed(failure(-1004)));
        b.send_web_event(super::browser::WebEvent::Started);
    });
    vcx.run_until_parked();
    page(vcx);
    assert!(vcx.debug_bounds("browser-error").is_none());
}

#[gpui::test]
fn a_page_keeps_its_hosts_cookies(cx: &mut TestAppContext) {
    let (state, root, vcx) = open(cx);
    vcx.simulate_keystrokes("cmd-shift-o");
    let first = active_tab(&state, vcx).unwrap().id();
    vcx.simulate_keystrokes("cmd-shift-o");
    let second = active_tab(&state, vcx).unwrap().id();
    let store = |tab, vcx: &mut VisualTestContext| {
        let b = browser(&root, tab, vcx);
        vcx.update(|_, cx| b.read(cx).fake_web().unwrap().store)
    };
    vcx.simulate_keystrokes("alt-1");
    let (a, b) = (store(first, vcx), store(second, vcx));
    // One store per host, shared by its tabs; another host has its own.
    assert_eq!(a, b);
    assert_eq!(a, super::browser::data_store_for("h"));
    assert_ne!(a.id, super::browser::data_store_for("g").id);
}

#[gpui::test]
fn an_error_without_a_url_names_the_url_asked_for(cx: &mut TestAppContext) {
    let (state, root, vcx) = open(cx);
    vcx.simulate_keystrokes("cmd-shift-o");
    let tab = active_tab(&state, vcx).unwrap().id();
    let b = browser(&root, tab, vcx);
    report(
        &b,
        super::browser::PageSnapshot {
            url: Some("http://localhost:3000/".into()),
            ..Default::default()
        },
        vcx,
    );
    vcx.simulate_keystrokes("cmd-l");
    vcx.simulate_input("3001");
    vcx.simulate_keystrokes("enter");
    // WebKit's error often has no failing URL; the page still shows the
    // last one.
    vcx.update(|_, cx| {
        b.read(cx).send_web_event(super::browser::WebEvent::Failed(
            crate::logic::browser::LoadFailure {
                url: None,
                domain: crate::logic::browser::URL_ERROR_DOMAIN.into(),
                code: -1004,
                message: "Could not connect to the server.".into(),
            },
        ))
    });
    vcx.run_until_parked();
    assert_eq!(url_bar_text(&b, vcx), "http://localhost:3001");
    vcx.update(|_, cx| {
        let e = b.read(cx).error().cloned().unwrap();
        assert_eq!(e.url.as_deref(), Some("http://localhost:3001"));
    });
}

#[gpui::test]
fn a_window_the_page_opens_becomes_a_tab_beside_it(cx: &mut TestAppContext) {
    let (state, root, vcx) = open(cx);
    vcx.simulate_keystrokes("cmd-shift-o");
    let tab = active_tab(&state, vcx).unwrap().id();
    let b = browser(&root, tab, vcx);
    // about:blank (a window the page writes into) is not a tab.
    vcx.update(|_, cx| {
        let b = b.read(cx);
        b.send_web_event(super::browser::WebEvent::OpenWindow("about:blank".into()));
        b.send_web_event(super::browser::WebEvent::OpenWindow(
            "http://localhost:3000/docs".into(),
        ));
    });
    vcx.run_until_parked();
    let Some(Tab::Browser(opened)) = active_tab(&state, vcx) else {
        panic!("a browser tab is active");
    };
    assert_ne!(opened.id, tab);
    assert_eq!(opened.url, "http://localhost:3000/docs");
    vcx.update(|_, cx| {
        let ws = state.store.read(cx).active_workspace().unwrap();
        let ids: Vec<_> = ws.tabs.iter().map(|t| t.id()).collect();
        let at = ids.iter().position(|i| *i == tab).unwrap();
        assert_eq!(ids.get(at + 1), Some(&opened.id), "right after it");
        assert_eq!(
            ws.tabs.iter().filter(|t| t.as_browser().is_some()).count(),
            2
        );
    });
}
