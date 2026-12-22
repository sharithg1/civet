//! `#[gpui::test]`s of Phase 5a's views (the right panel, the Files tab,
//! file tabs, the Ports tab) over an in-memory worktree ([`FakeFs`]) and
//! fake forwards ([`FakePorts`]), clicking the drawn elements; and one live
//! run against the in-process daemon: list a worktree's files, open its
//! README, edit and save a file.

use std::rc::Rc;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use civet_client::events::{ForwardsEvent, HostState, HostTarget, RepoKind, TransportChoice};
use civet_client::hosts::ManagerConfig;
use civet_proto::{ClientId, ListeningPort};
use gpui::{
    AppContext as _, Entity, Modifiers, MouseButton, MouseDownEvent, MouseUpEvent, Point,
    TestAppContext, VisualTestContext, px, size,
};

use gpui_component::input::{EditorState, Position};

use super::file_view::FileView;
use super::files_tab::{Editing, FilesTab, MenuTarget};
use super::right_panel::RightPanel;
use crate::app_state::AppState;
use crate::client::Client;
use crate::models::files::editing::SAVE_FILE_MIN_DAEMON_VERSION;
use crate::models::files::tests::FakeFs;
use crate::models::files::{Conflict, Files, file_key};
use crate::models::ports::Ports;
use crate::models::ports::tests::{FakePorts, port};
use crate::models::prefs::{PrefValues, Prefs, RightTab};
use crate::models::saved_hosts::SavedHosts;
use crate::models::store::tests::{app, host_event, repo, settle, wt};
use crate::models::store::{Tab, ws_key, wt_key};
use crate::models::updates::Updates;
use crate::tests::DirConnector;
use crate::views::RootView;

const H: &str = "h";
const W: &str = "w";

/// The app over [`FakeFs::mock`] and `ports`, with host `h` connected (a
/// daemon that manages files) and its worktree `w` (at `/w`) selected.
fn env(cx: &mut TestAppContext, ports: Vec<ListeningPort>) -> (AppState, FakeFs, FakePorts) {
    cx.executor().allow_parking();
    crate::tests::init(cx);
    let mut state = app(cx);
    let fs = FakeFs::mock();
    let fake = FakePorts::default();
    fake.0.borrow_mut().ports = ports;
    cx.update(|cx| {
        state.files = Files::new_entity(
            Rc::new(fs.clone()),
            state.prefs.clone(),
            state.store.clone(),
            state.toaster.clone(),
            cx,
        );
        state.ports = Ports::new_entity(
            Rc::new(fake.clone()),
            state.store.clone(),
            state.prefs.clone(),
            state.toaster.clone(),
            cx,
        );
        cx.set_global(state.clone());
        state.store.update(cx, |s, cx| {
            s.on_host_state(host_event(HostState::Connected), cx);
            if let Some(h) = s.hosts.get_mut(H) {
                h.daemon_version = Some("0.9.0".into());
            }
            s.repos.insert(H.into(), vec![repo("r", RepoKind::Git)]);
            s.worktrees.insert(wt_key(H, "r"), vec![wt(W, "r", true)]);
            s.select_worktree(H, W, cx);
        });
        state
            .layout
            .update(cx, |l, cx| l.set_right_tab(RightTab::Files, cx));
    });
    (state, fs, fake)
}

/// Lets background work land, then draws a frame (twice: a frame's
/// effects can ask for another).
fn draw(vcx: &mut VisualTestContext) {
    for _ in 0..2 {
        vcx.run_until_parked();
        vcx.update(|window, cx| {
            window.refresh();
            window.draw(cx).clear(cx);
        });
    }
    vcx.run_until_parked();
}

/// The right panel filling a window (as root.rs's column holds it).
struct Frame(Entity<RightPanel>);

impl gpui::Render for Frame {
    fn render(
        &mut self,
        _: &mut gpui::Window,
        _: &mut gpui::Context<Self>,
    ) -> impl gpui::IntoElement {
        use gpui::{ParentElement as _, Styled as _};
        gpui::div()
            .size_full()
            .flex()
            .flex_col()
            .child(self.0.clone())
    }
}

fn open_panel(cx: &mut TestAppContext) -> (Entity<RightPanel>, &mut VisualTestContext) {
    let (frame, vcx) =
        cx.add_window_view(|window, cx| Frame(cx.new(|cx| RightPanel::new(window, cx))));
    vcx.simulate_resize(size(px(420.), px(800.)));
    draw(vcx);
    let panel = vcx.update(|_, cx| frame.read(cx).0.clone());
    (panel, vcx)
}

fn open_root(cx: &mut TestAppContext) -> (Entity<RootView>, &mut VisualTestContext) {
    let (root, vcx) = cx.add_window_view(RootView::new);
    vcx.simulate_resize(size(px(1400.), px(900.)));
    draw(vcx);
    (root, vcx)
}

fn center(vcx: &mut VisualTestContext, selector: &'static str) -> Point<gpui::Pixels> {
    vcx.debug_bounds(selector)
        .unwrap_or_else(|| panic!("{selector} is drawn"))
        .center()
}

fn click(vcx: &mut VisualTestContext, selector: &'static str) {
    let at = center(vcx, selector);
    vcx.simulate_click(at, Modifiers::none());
    draw(vcx);
}

fn right_click(vcx: &mut VisualTestContext, at: Point<gpui::Pixels>) {
    vcx.simulate_event(MouseDownEvent {
        button: MouseButton::Right,
        position: at,
        modifiers: Modifiers::none(),
        click_count: 1,
        first_mouse: false,
    });
    vcx.simulate_event(MouseUpEvent {
        button: MouseButton::Right,
        position: at,
        modifiers: Modifiers::none(),
        click_count: 1,
    });
    draw(vcx);
}

fn expanded(state: &AppState, vcx: &mut VisualTestContext) -> Vec<String> {
    vcx.update(|_, cx| {
        state
            .prefs
            .read(cx)
            .get()
            .expanded_dirs
            .get(&ws_key(H, W))
            .cloned()
            .unwrap_or_default()
    })
}

/// The active tab's file path (None: no file tab).
fn active_file(state: &AppState, vcx: &mut VisualTestContext) -> Option<(String, bool)> {
    vcx.update(|_, cx| {
        let s = state.store.read(cx);
        match s.workspaces.get(&ws_key(H, W))?.active()? {
            Tab::File(f) => Some((f.path.clone(), f.preview)),
            Tab::Panes(_) | Tab::Browser(_) | Tab::Server(_) => None,
        }
    })
}

fn files_tab(panel: &Entity<RightPanel>, vcx: &mut VisualTestContext) -> Entity<FilesTab> {
    vcx.update(|_, cx| panel.read(cx).files_tab().clone())
}

fn file_view(root: &Entity<RootView>, vcx: &mut VisualTestContext) -> Entity<FileView> {
    vcx.update(|_, cx| root.read(cx).workspace().read(cx).file_view().cloned())
        .expect("a file view is mounted")
}

#[gpui::test]
fn folders_expand_and_collapse_and_stay_so_in_the_prefs(cx: &mut TestAppContext) {
    let (state, _fs, _) = env(cx, Vec::new());
    let (_panel, vcx) = open_panel(cx);
    assert!(vcx.debug_bounds("tree-row:crates").is_some());
    assert!(vcx.debug_bounds("tree-row:README.md").is_some());
    // Ignored files are hidden until the eye is on.
    assert!(vcx.debug_bounds("tree-row:debug.log").is_none());
    assert!(vcx.debug_bounds("tree-row:crates/civetd").is_none());

    click(vcx, "tree-row:crates");
    assert_eq!(expanded(&state, vcx), ["crates"]);
    assert!(vcx.debug_bounds("tree-row:crates/civetd").is_some());
    click(vcx, "tree-row:crates/civetd");
    assert_eq!(expanded(&state, vcx), ["crates", "crates/civetd"]);
    assert!(vcx.debug_bounds("tree-row:crates/civetd/src").is_some());

    click(vcx, "tree-row:crates");
    assert_eq!(expanded(&state, vcx), ["crates/civetd"]);
    assert!(vcx.debug_bounds("tree-row:crates/civetd").is_none());
    // Reopened, its remembered subfolder shows open again.
    click(vcx, "tree-row:crates");
    assert!(vcx.debug_bounds("tree-row:crates/civetd/src").is_some());
}

#[gpui::test]
fn keys_move_the_selection_and_open_folders(cx: &mut TestAppContext) {
    let (state, _fs, _) = env(cx, Vec::new());
    let (panel, vcx) = open_panel(cx);
    let tab = files_tab(&panel, vcx);
    // A click focuses the tree and selects the row.
    click(vcx, "tree-row:crates");
    vcx.simulate_keystrokes("down");
    vcx.update(|_, cx| assert_eq!(tab.read(cx).selection(), ["crates/civet-proto"]));
    vcx.simulate_keystrokes("right");
    draw(vcx);
    assert!(expanded(&state, vcx).contains(&"crates/civet-proto".to_owned()));
    vcx.simulate_keystrokes("left");
    draw(vcx);
    assert!(!expanded(&state, vcx).contains(&"crates/civet-proto".to_owned()));
    vcx.simulate_keystrokes("left");
    vcx.update(|_, cx| assert_eq!(tab.read(cx).selection(), ["crates"]));
    vcx.simulate_keystrokes("escape");
    vcx.update(|_, cx| assert!(tab.read(cx).selection().is_empty()));
}

#[gpui::test]
fn quick_open_filters_every_file_and_opens_the_pick(cx: &mut TestAppContext) {
    let (state, _fs, _) = env(cx, Vec::new());
    let (panel, vcx) = open_panel(cx);
    let tab = files_tab(&panel, vcx);
    vcx.update(|window, cx| {
        let q = tab.read(cx).query_input().clone();
        q.update(cx, |s, cx| s.focus(window, cx));
    });
    vcx.simulate_input("mainrs");
    draw(vcx);
    let first = vcx.update(|_, cx| {
        let t = tab.read(cx);
        assert!(!t.matches().is_empty());
        t.matches()[0].path.clone()
    });
    assert_eq!(first, "crates/civetd/src/main.rs");
    assert!(
        vcx.debug_bounds("quick-open:crates/civetd/src/main.rs")
            .is_some()
    );
    // The tree is hidden while searching.
    assert!(vcx.debug_bounds("files-tree").is_none());
    vcx.simulate_keystrokes("down up enter");
    draw(vcx);
    assert_eq!(
        active_file(&state, vcx),
        Some(("crates/civetd/src/main.rs".into(), true))
    );
    // The query is cleared, the tree back with the pick revealed and
    // selected.
    vcx.update(|_, cx| {
        assert_eq!(tab.read(cx).query_input().read(cx).value().as_ref(), "");
        assert_eq!(tab.read(cx).selection(), ["crates/civetd/src/main.rs"]);
    });
    assert!(
        vcx.debug_bounds("tree-row:crates/civetd/src/main.rs")
            .is_some()
    );
}

#[gpui::test]
fn a_click_opens_a_file_in_a_preview_tab_of_its_own(cx: &mut TestAppContext) {
    let (state, _fs, _) = env(cx, Vec::new());
    let (root, vcx) = open_root(cx);
    click(vcx, "tree-row:Cargo.toml");
    assert_eq!(active_file(&state, vcx), Some(("Cargo.toml".into(), true)));
    let view = file_view(&root, vcx);
    draw(vcx);
    vcx.update(|_, cx| {
        let v = view.read(cx);
        assert_eq!(v.path(), "Cargo.toml");
        assert!(v.showing_source(cx));
        let code = v.code().expect("the source shows").read(cx);
        assert_eq!(code.line_count(), 3);
        assert!(!code.wraps());
    });
    // Another file replaces the preview tab in place.
    click(vcx, "tree-row:README.md");
    assert_eq!(active_file(&state, vcx), Some(("README.md".into(), true)));
    vcx.update(|_, cx| {
        let tabs = state.store.read(cx).workspaces[&ws_key(H, W)].tabs.len();
        assert_eq!(tabs, 1);
    });
    let view = file_view(&root, vcx);
    vcx.update(|_, cx| assert_eq!(view.read(cx).path(), "README.md"));
}

#[gpui::test]
fn markdown_shows_its_preview_and_toggles_to_the_source(cx: &mut TestAppContext) {
    let (state, _fs, _) = env(cx, Vec::new());
    let (root, vcx) = open_root(cx);
    vcx.update(|_, cx| {
        state
            .store
            .update(cx, |s, cx| s.open_file_tab(H, W, "README.md", false, cx))
    });
    draw(vcx);
    let view = file_view(&root, vcx);
    vcx.update(|_, cx| {
        let v = view.read(cx);
        assert!(!v.showing_source(cx));
        assert!(v.preview().is_some());
    });
    click(vcx, "file-view-source");
    vcx.update(|_, cx| {
        let v = view.read(cx);
        assert!(v.showing_source(cx));
        // Markdown source soft-wraps, without line numbers.
        assert!(v.code().unwrap().read(cx).wraps());
    });
    click(vcx, "file-view-source");
    vcx.update(|_, cx| assert!(!view.read(cx).showing_source(cx)));
}

#[gpui::test]
fn a_markdown_link_opens_the_other_file_at_its_heading(cx: &mut TestAppContext) {
    let (state, _fs, _) = env(cx, Vec::new());
    let (root, vcx) = open_root(cx);
    vcx.update(|_, cx| {
        state
            .store
            .update(cx, |s, cx| s.open_file_tab(H, W, "README.md", false, cx))
    });
    draw(vcx);
    let md = vcx
        .update(|_, cx| {
            root.read(cx)
                .workspace()
                .read(cx)
                .file_view()
                .and_then(|v| v.read(cx).preview().cloned())
        })
        .expect("the preview shows");
    vcx.update(|window, cx| {
        md.update(cx, |m, cx| {
            m.follow("docs/INTERFACES.md#crates", window, cx)
        })
    });
    draw(vcx);
    assert_eq!(
        active_file(&state, vcx),
        Some(("docs/INTERFACES.md".into(), false))
    );
    let view = file_view(&root, vcx);
    vcx.update(|_, cx| {
        assert_eq!(view.read(cx).path(), "docs/INTERFACES.md");
        assert!(view.read(cx).preview().is_some());
        // The heading was scrolled to (the pending anchor is used up).
        assert!(state.files.read(cx).pending_anchor.is_empty());
    });
}

#[gpui::test]
fn a_terminal_link_reveals_its_line(cx: &mut TestAppContext) {
    let (state, _fs, _) = env(cx, Vec::new());
    let (root, vcx) = open_root(cx);
    // What the workspace does for a `path:line` link (TerminalEvent::OpenFile).
    let reveal = |path: &str, line: u32, vcx: &mut VisualTestContext| {
        let key = file_key(H, W, path);
        vcx.update(|_, cx| {
            state
                .files
                .update(cx, |f, cx| f.set_pending_line(&key, Some(line), cx));
            state
                .store
                .update(cx, |s, cx| s.open_file_tab(H, W, path, false, cx));
        });
        draw(vcx);
    };
    reveal("crates/civetd/src/main.rs", 2, vcx);
    let view = file_view(&root, vcx);
    vcx.update(|_, cx| {
        let code = view.read(cx).code().unwrap().read(cx);
        assert_eq!(code.marked_line(), Some(1));
        assert!(state.files.read(cx).pending_line.is_empty());
    });
    // A Markdown file shows its source for it.
    reveal("README.md", 7, vcx);
    let view = file_view(&root, vcx);
    vcx.update(|_, cx| {
        let v = view.read(cx);
        assert!(v.showing_source(cx));
        assert_eq!(v.code().unwrap().read(cx).marked_line(), Some(6));
    });
}

#[gpui::test]
fn the_context_menu_offers_what_the_target_allows(cx: &mut TestAppContext) {
    let (_state, fs, _) = env(cx, Vec::new());
    let (panel, vcx) = open_panel(cx);
    let tab = files_tab(&panel, vcx);
    let at = center(vcx, "tree-row:Cargo.toml");
    right_click(vcx, at);
    let labels = vcx.update(|_, cx| {
        let t = tab.read(cx);
        assert_eq!(
            t.menu_target(),
            &MenuTarget {
                paths: vec!["Cargo.toml".into()],
                dir: false
            }
        );
        assert_eq!(t.selection(), ["Cargo.toml"]);
        t.menu_labels(t.menu_target(), cx)
    });
    assert_eq!(
        labels,
        [
            "Open",
            "-",
            "New File…",
            "New Folder…",
            "-",
            "Cut",
            "Copy",
            "Paste (disabled)",
            "Duplicate",
            "-",
            "Rename…",
            "Delete",
            "Download…",
            "-",
            "Copy Path",
            "Copy Relative Path",
            "-",
            "Open in Terminal Tab",
        ]
    );
    // Empty space: the root.
    let tree = vcx.debug_bounds("files-tree").unwrap();
    let below = gpui::point(tree.center().x, tree.bottom() - px(4.));
    right_click(vcx, below);
    vcx.update(|_, cx| {
        let t = tab.read(cx);
        assert_eq!(
            t.menu_target(),
            &MenuTarget {
                paths: vec![],
                dir: true
            }
        );
        assert!(t.selection().is_empty());
        assert_eq!(
            t.menu_labels(t.menu_target(), cx),
            [
                "New File…",
                "New Folder…",
                "-",
                "Paste (disabled)",
                "-",
                "Copy Path",
                "Copy Relative Path (disabled)",
                "-",
                "Open in Terminal Tab",
            ]
        );
        let two = MenuTarget {
            paths: vec!["Cargo.toml".into(), "README.md".into()],
            dir: false,
        };
        assert_eq!(
            t.menu_labels(&two, cx),
            ["Cut", "Copy", "-", "Delete 2 Items", "-"]
        );
    });

    // Rename… opens the name field on the name without its extension.
    let target = MenuTarget {
        paths: vec!["Cargo.toml".into()],
        dir: false,
    };
    vcx.update(|window, cx| {
        tab.update(cx, |t, cx| {
            assert!(t.run_menu_item(&target, "Rename…", window, cx))
        })
    });
    draw(vcx);
    vcx.update(|_, cx| {
        let t = tab.read(cx);
        assert_eq!(
            t.editing(),
            Some(&Editing::Rename {
                path: "Cargo.toml".into()
            })
        );
        let input = t.name_input().unwrap().read(cx);
        assert_eq!(input.selected_range(), 0..5);
    });
    vcx.simulate_input("Manifest");
    vcx.simulate_keystrokes("enter");
    draw(vcx);
    assert!(fs.has("Manifest.toml"));
    assert!(!fs.has("Cargo.toml"));
    vcx.update(|_, cx| assert_eq!(tab.read(cx).selection(), ["Manifest.toml"]));

    // A bad name says why and keeps the field open; Esc cancels.
    let target = MenuTarget {
        paths: vec![],
        dir: true,
    };
    vcx.update(|window, cx| {
        tab.update(cx, |t, cx| {
            assert!(t.run_menu_item(&target, "New Folder…", window, cx))
        })
    });
    draw(vcx);
    vcx.simulate_input("a/b");
    vcx.simulate_keystrokes("enter");
    draw(vcx);
    vcx.update(|_, cx| {
        assert_eq!(tab.read(cx).name_error(), Some("Names can’t contain “/”."));
    });
    vcx.simulate_keystrokes("escape");
    draw(vcx);
    vcx.update(|_, cx| assert!(tab.read(cx).editing().is_none()));
    assert!(!fs.has("a"));
}

#[gpui::test]
fn ports_forward_and_stop(cx: &mut TestAppContext) {
    let (state, _fs, fake) = env(cx, vec![port(3000, Some(W)), port(9000, None)]);
    let (_panel, vcx) = open_panel(cx);
    vcx.update(|_, cx| {
        state
            .layout
            .update(cx, |l, cx| l.set_right_tab(RightTab::Ports, cx))
    });
    draw(vcx);
    // Detected in this worktree, not forwarded.
    assert!(vcx.debug_bounds("port-3000-forward").is_some());
    // Elsewhere on host: folded.
    assert!(vcx.debug_bounds("port-9000-forward").is_none());
    click(vcx, "port-3000-forward");
    let forwards = fake.0.borrow().forwards.clone();
    assert_eq!(forwards.len(), 1);
    assert_eq!(forwards[0].remote_port, 3000);
    // The core reports it (civet://forwards).
    let report = |vcx: &mut VisualTestContext| {
        let forwards = fake.0.borrow().forwards.clone();
        vcx.update(|_, cx| {
            state.store.update(cx, |s, cx| {
                s.on_forwards(
                    ForwardsEvent {
                        host_id: H.into(),
                        forwards,
                    },
                    cx,
                )
            })
        });
        draw(vcx);
    };
    report(vcx);
    assert!(vcx.debug_bounds("port-3000-forward").is_none());
    // Pinned, its pin is filled (`fill-current`).
    assert!(vcx.debug_bounds("fwd-3000-pinned").is_none());
    click(vcx, "fwd-3000-pin");
    assert!(vcx.debug_bounds("fwd-3000-pinned").is_some());
    click(vcx, "fwd-3000-stop");
    assert!(fake.0.borrow().forwards.is_empty());
    report(vcx);
    assert!(vcx.debug_bounds("fwd-3000-stop").is_none());
    assert!(vcx.debug_bounds("port-3000-forward").is_some());
}

#[gpui::test]
fn ports_open_in_a_civet_tab_on_the_same_port(cx: &mut TestAppContext) {
    let (state, _fs, fake) = env(cx, vec![port(3000, Some(W))]);
    let (_panel, vcx) = open_panel(cx);
    vcx.update(|_, cx| {
        state
            .layout
            .update(cx, |l, cx| l.set_right_tab(RightTab::Ports, cx))
    });
    draw(vcx);
    click(vcx, "port-3000-civet");
    draw(vcx);
    assert_eq!(fake.0.borrow().forward_calls, [(3000, Some(3000))]);
    let browser = |vcx: &mut VisualTestContext| {
        vcx.update(|_, cx| {
            let store = state.store.read(cx);
            store
                .active_workspace()
                .and_then(|w| w.active())
                .and_then(|t| t.as_browser())
                .map(|b| b.url.clone())
        })
    };
    assert_eq!(browser(vcx).as_deref(), Some("http://localhost:3000/"));
}

#[gpui::test]
fn terminal_links_to_dev_servers_open_in_a_civet_tab(cx: &mut TestAppContext) {
    let (state, _fs, fake) = env(cx, Vec::new());
    let (root, vcx) = open_root(cx);
    let ws = vcx.update(|_, cx| root.read(cx).workspace().clone());
    // As the pane event handler does: nothing kept (a forward in flight
    // must still open its tab).
    let click = |url: &str, vcx: &mut VisualTestContext| {
        let opened = vcx.update(|_, cx| {
            ws.update(cx, |w, cx| {
                w.open_url_in_civet(H, civet_proto::PaneId(1), url, cx)
            })
        });
        draw(vcx);
        opened
    };
    let browser_tabs = |vcx: &mut VisualTestContext| {
        vcx.update(|_, cx| {
            state
                .store
                .read(cx)
                .browser_tabs()
                .map(|b| (b.id, b.url.clone()))
                .collect::<Vec<_>>()
        })
    };
    // Not a dev server: the system browser's.
    assert!(!click("https://example.com/docs", vcx));
    assert!(browser_tabs(vcx).is_empty());
    // A server printing its wildcard address: forwarded to the same port,
    // opened on localhost.
    assert!(click("http://0.0.0.0:3000/", vcx));
    assert_eq!(fake.0.borrow().forward_calls, [(3000, Some(3000))]);
    let tabs = browser_tabs(vcx);
    assert_eq!(tabs.len(), 1);
    assert_eq!(tabs[0].1, "http://localhost:3000/");
    // The core reports the forward; another link on that origin reuses the
    // tab (sent to the link) and the forward.
    vcx.update(|_, cx| {
        state.store.update(cx, |s, cx| {
            s.on_forwards(
                ForwardsEvent {
                    host_id: H.into(),
                    forwards: vec![crate::models::ports::tests::fwd(3000, 3000)],
                },
                cx,
            )
        })
    });
    assert!(click("http://localhost:3000/login/callback", vcx));
    assert_eq!(fake.0.borrow().forward_calls.len(), 1);
    let now = browser_tabs(vcx);
    assert_eq!(now.len(), 1);
    assert_eq!(
        now[0],
        (tabs[0].0, "http://localhost:3000/login/callback".into())
    );
    // Another port: a second tab.
    assert!(click("http://127.0.0.1:5173", vcx));
    assert_eq!(browser_tabs(vcx).len(), 2);
    // IPv6 loopback: the forward listens on 127.0.0.1, so the tab loads
    // localhost.
    assert!(click("http://[::1]:8080/x", vcx));
    assert_eq!(
        fake.0.borrow().forward_calls.last(),
        Some(&(8080, Some(8080)))
    );
    assert_eq!(
        browser_tabs(vcx).last().map(|t| t.1.as_str()),
        Some("http://localhost:8080/x")
    );
}

#[gpui::test]
fn a_restored_tab_forwards_its_port_before_it_loads(cx: &mut TestAppContext) {
    let (state, _fs, fake) = env(cx, Vec::new());
    let (root, vcx) = open_root(cx);
    let ws = vcx.update(|_, cx| root.read(cx).workspace().clone());
    // Kept by the last launch; forwards don't outlive the app.
    let key = ws_key(H, W);
    let tab = vcx.update(|_, cx| {
        state.prefs.update(cx, |p, cx| {
            p.update(cx, |v| {
                v.browser_tabs
                    .insert(key.clone(), vec!["http://localhost:3000/inbox#/a".into()]);
            })
        });
        state.store.update(cx, |s, cx| {
            s.restore_browser_tabs(cx);
            s.browser_tabs().next().map(|b| b.id).unwrap()
        })
    });
    draw(vcx);
    assert!(fake.0.borrow().forward_calls.is_empty(), "not shown yet");
    vcx.update(|_, cx| {
        state
            .store
            .update(cx, |s, cx| s.activate_tab(&key, tab, cx))
    });
    draw(vcx);
    assert_eq!(fake.0.borrow().forward_calls, [(3000, Some(3000))]);
    vcx.update(|_, cx| {
        let page = ws.read(cx).browser_view(tab).cloned().expect("loaded");
        assert_eq!(page.read(cx).url(), "http://localhost:3000/inbox#/a");
        let store = state.store.read(cx);
        assert!(!store.browser_tabs().any(|b| b.needs_forward));
    });
}

/// A hidden window draws no frames, so a listing that only started from
/// `render` waited for one: switching worktrees starts it by itself.
#[gpui::test]
fn switching_worktrees_lists_files_without_a_frame(cx: &mut TestAppContext) {
    let (state, _fs, _) = env(cx, Vec::new());
    let (_panel, vcx) = open_panel(cx);
    let listed = |vcx: &mut VisualTestContext, w: &str| {
        vcx.update(|_, cx| state.files.read(cx).dir(H, w, "").is_some())
    };
    assert!(listed(vcx, W));
    vcx.update(|_, cx| {
        state.store.update(cx, |s, cx| {
            s.worktrees
                .insert(wt_key(H, "r"), vec![wt(W, "r", true), wt("w2", "r", false)]);
            s.select_worktree(H, "w2", cx);
        })
    });
    // No draw.
    vcx.run_until_parked();
    assert!(listed(vcx, "w2"));
}

// ── Editing ──────────────────────────────────────────────────────────────

/// Host `h`'s daemon can save files.
fn can_save(state: &AppState, vcx: &mut VisualTestContext) {
    vcx.update(|_, cx| {
        state.store.update(cx, |s, cx| {
            if let Some(h) = s.hosts.get_mut(H) {
                h.daemon_version = Some(SAVE_FILE_MIN_DAEMON_VERSION.into());
            }
            cx.notify();
        })
    });
    draw(vcx);
}

/// Opens `path` in a pinned tab and returns its view.
fn open_file(
    state: &AppState,
    root: &Entity<RootView>,
    path: &str,
    vcx: &mut VisualTestContext,
) -> Entity<FileView> {
    vcx.update(|_, cx| {
        state
            .store
            .update(cx, |s, cx| s.open_file_tab(H, W, path, false, cx))
    });
    draw(vcx);
    file_view(root, vcx)
}

fn editor(view: &Entity<FileView>, vcx: &mut VisualTestContext) -> Entity<EditorState> {
    vcx.update(|_, cx| view.read(cx).editor().cloned())
        .expect("the file is editable")
}

fn editor_text(view: &Entity<FileView>, vcx: &mut VisualTestContext) -> String {
    let e = editor(view, vcx);
    vcx.update(|_, cx| e.read(cx).value().to_string())
}

/// Types `text` at the start of `row`, as the keyboard would.
fn type_at(view: &Entity<FileView>, row: u32, text: &str, vcx: &mut VisualTestContext) {
    let e = editor(view, vcx);
    vcx.update(|window, cx| {
        e.update(cx, |e, cx| {
            e.set_cursor_position(Position::new(row, 0), window, cx)
        })
    });
    vcx.simulate_input(text);
    draw(vcx);
}

fn buffer(
    state: &AppState,
    path: &str,
    vcx: &mut VisualTestContext,
) -> Option<(bool, Option<Conflict>)> {
    let key = file_key(H, W, path);
    vcx.update(|_, cx| {
        state
            .files
            .read(cx)
            .buffer(&key)
            .map(|b| (b.dirty, b.conflict))
    })
}

fn host_text(fs: &FakeFs, path: &str) -> String {
    fs.0.borrow().files[path].clone()
}

#[gpui::test]
fn edits_save_to_the_host_and_mark_the_tab(cx: &mut TestAppContext) {
    let (state, fs, _) = env(cx, Vec::new());
    let (root, vcx) = open_root(cx);
    can_save(&state, vcx);
    let view = open_file(&state, &root, "Cargo.toml", vcx);
    vcx.update(|_, cx| assert!(view.read(cx).code().is_none()));
    let original = host_text(&fs, "Cargo.toml");
    assert_eq!(editor_text(&view, vcx), original);
    assert_eq!(buffer(&state, "Cargo.toml", vcx), Some((false, None)));
    assert!(vcx.debug_bounds("title-tab-dirty").is_none());

    type_at(&view, 0, "# top", vcx);
    assert_eq!(editor_text(&view, vcx), format!("# top{original}"));
    assert_eq!(buffer(&state, "Cargo.toml", vcx), Some((true, None)));
    assert!(vcx.debug_bounds("title-tab-dirty").is_some());
    assert!(vcx.debug_bounds("file-view-edited").is_some());
    vcx.update(|_, cx| {
        assert!(
            state
                .store
                .read(cx)
                .is_file_dirty(&ws_key(H, W), "Cargo.toml")
        );
    });

    // Undo goes back to the host's text: nothing to save.
    vcx.simulate_keystrokes("cmd-z");
    draw(vcx);
    assert_eq!(editor_text(&view, vcx), original);
    assert_eq!(buffer(&state, "Cargo.toml", vcx), Some((false, None)));
    assert!(vcx.debug_bounds("title-tab-dirty").is_none());

    // ⌘S writes the edit to the host.
    type_at(&view, 1, "x", vcx);
    vcx.simulate_keystrokes("cmd-s");
    draw(vcx);
    let saved = host_text(&fs, "Cargo.toml");
    assert_eq!(saved, original.replacen("members", "xmembers", 1));
    assert_eq!(fs.0.borrow().saves, vec!["Cargo.toml".to_owned()]);
    assert_eq!(buffer(&state, "Cargo.toml", vcx), Some((false, None)));
    assert!(vcx.debug_bounds("title-tab-dirty").is_none());
    vcx.update(|_, cx| {
        assert!(state.store.read(cx).dirty_files.is_empty());
        let key = file_key(H, W, "Cargo.toml");
        let p = state.files.read(cx).previews[&key].ok().cloned().unwrap();
        assert_eq!(p.text, saved);
    });
    // Nothing more to save.
    vcx.simulate_keystrokes("cmd-s");
    draw(vcx);
    assert_eq!(fs.0.borrow().saves.len(), 1);
}

/// One trackpad gesture over `at`: a touch, `moves` drags of `delta`, a lift.
fn swipe(vcx: &mut VisualTestContext, at: Point<gpui::Pixels>, delta: (f32, f32), moves: usize) {
    use gpui::{ScrollDelta, ScrollEvent, TouchPhase, point};
    let event = |d: (f32, f32), touch_phase| ScrollEvent {
        position: at,
        delta: ScrollDelta::Pixels(point(px(d.0), px(d.1))),
        modifiers: Modifiers::none(),
        touch_phase,
        source: Default::default(),
    };
    vcx.simulate_event(event((0., 0.), TouchPhase::Started));
    for _ in 0..moves {
        vcx.simulate_event(event(delta, TouchPhase::Moved));
    }
    vcx.simulate_event(event((0., 0.), TouchPhase::Ended));
    draw(vcx);
}

#[gpui::test]
fn a_swipe_scrolls_the_editor_along_one_axis(cx: &mut TestAppContext) {
    let (state, fs, _) = env(cx, Vec::new());
    let (root, vcx) = open_root(cx);
    can_save(&state, vcx);
    let line = format!("let x = \"{}\";\n", "a".repeat(400));
    fs.add_file("wide.rs", &line.repeat(300));
    let view = open_file(&state, &root, "wide.rs", vcx);
    let e = editor(&view, vcx);
    let at = center(vcx, "file-view-editor");
    let offset = |vcx: &mut VisualTestContext| vcx.update(|_, cx| e.read(cx).scroll_offset());

    // Mostly down, drifting sideways: only down.
    swipe(vcx, at, (-4., -30.), 10);
    let down = offset(vcx);
    assert!(down.y < px(-100.), "scrolled down: {down:?}");
    assert_eq!(down.x, px(0.), "no sideways drift");

    // Mostly sideways, drifting down: only sideways.
    swipe(vcx, at, (-30., -4.), 10);
    let side = offset(vcx);
    assert!(side.x < px(-100.), "scrolled sideways: {side:?}");
    assert_eq!(side.y, down.y, "no vertical drift");
}

#[gpui::test]
fn an_old_daemon_or_a_truncated_file_stays_read_only(cx: &mut TestAppContext) {
    let (state, fs, _) = env(cx, Vec::new());
    let (root, vcx) = open_root(cx);
    // env's daemon (0.9.0) predates SaveFile.
    let view = open_file(&state, &root, "Cargo.toml", vcx);
    vcx.update(|_, cx| {
        assert!(view.read(cx).editor().is_none());
        assert!(view.read(cx).code().is_some());
    });
    assert!(vcx.debug_bounds("file-view-read-only").is_some());
    assert!(vcx.debug_bounds("file-view-save").is_none());
    assert_eq!(buffer(&state, "Cargo.toml", vcx), None);

    // A daemon that can save makes it editable…
    can_save(&state, vcx);
    vcx.update(|_, cx| assert!(view.read(cx).editor().is_some()));
    assert!(vcx.debug_bounds("file-view-read-only").is_none());

    // …but not a file too big to read whole.
    fs.0.borrow_mut()
        .truncated
        .insert("crates/civetd/src/main.rs".into());
    let view = open_file(&state, &root, "crates/civetd/src/main.rs", vcx);
    vcx.update(|_, cx| {
        assert!(view.read(cx).editor().is_none());
        assert!(view.read(cx).code().is_some());
    });
    assert_eq!(buffer(&state, "crates/civetd/src/main.rs", vcx), None);
}

#[gpui::test]
fn a_reload_keeps_edits_and_a_host_change_is_a_conflict(cx: &mut TestAppContext) {
    const P: &str = "crates/civetd/src/main.rs";
    let (state, fs, _) = env(cx, Vec::new());
    let (root, vcx) = open_root(cx);
    can_save(&state, vcx);
    let view = open_file(&state, &root, P, vcx);
    let reload = |vcx: &mut VisualTestContext| {
        vcx.update(|_, cx| view.update(cx, |v, cx| v.reload(cx)));
        draw(vcx);
    };

    // Without edits, the editor follows the host.
    fs.add_file(P, "fn main() {}\n");
    reload(vcx);
    assert_eq!(editor_text(&view, vcx), "fn main() {}\n");
    assert_eq!(buffer(&state, P, vcx), Some((false, None)));

    // A reload (as on focus) keeps the edits.
    type_at(&view, 0, "// mine\n", vcx);
    let mine = "// mine\nfn main() {}\n";
    reload(vcx);
    assert_eq!(editor_text(&view, vcx), mine);
    assert_eq!(buffer(&state, P, vcx), Some((true, None)));
    assert!(vcx.debug_bounds("file-view-conflict").is_none());

    // The host's copy changes underneath them: a conflict, edits kept.
    fs.add_file(P, "fn main() { theirs() }\n");
    reload(vcx);
    assert_eq!(editor_text(&view, vcx), mine);
    assert_eq!(
        buffer(&state, P, vcx),
        Some((true, Some(Conflict::Changed)))
    );
    assert!(vcx.debug_bounds("file-view-conflict").is_some());

    // A plain save refuses to write over the host's change…
    vcx.update(|_, cx| view.update(cx, |v, cx| v.save(false, cx)));
    draw(vcx);
    assert_eq!(host_text(&fs, P), "fn main() { theirs() }\n");
    assert!(fs.0.borrow().saves.is_empty());
    assert_eq!(
        buffer(&state, P, vcx),
        Some((true, Some(Conflict::Changed)))
    );

    // …Overwrite does.
    click(vcx, "file-view-conflict-overwrite");
    assert_eq!(host_text(&fs, P), mine);
    assert_eq!(buffer(&state, P, vcx), Some((false, None)));
    assert!(vcx.debug_bounds("file-view-conflict").is_none());

    // Again, and this time take the host's copy.
    type_at(&view, 0, "x", vcx);
    fs.add_file(P, "fn main() { again() }\n");
    reload(vcx);
    assert_eq!(
        buffer(&state, P, vcx),
        Some((true, Some(Conflict::Changed)))
    );
    click(vcx, "file-view-conflict-reload");
    assert_eq!(editor_text(&view, vcx), "fn main() { again() }\n");
    assert_eq!(buffer(&state, P, vcx), Some((false, None)));
    assert!(vcx.debug_bounds("file-view-conflict").is_none());

    // Deleted on the host under edits: a conflict; Overwrite recreates it.
    type_at(&view, 0, "y", vcx);
    fs.0.borrow_mut().files.remove(P);
    reload(vcx);
    assert_eq!(
        buffer(&state, P, vcx),
        Some((true, Some(Conflict::Deleted)))
    );
    click(vcx, "file-view-conflict-overwrite");
    assert_eq!(host_text(&fs, P), "yfn main() { again() }\n");
    assert_eq!(buffer(&state, P, vcx), Some((false, None)));
}

#[gpui::test]
fn closing_a_tab_with_edits_asks_first(cx: &mut TestAppContext) {
    let (state, _fs, _) = env(cx, Vec::new());
    let (root, vcx) = open_root(cx);
    can_save(&state, vcx);
    let tab_of = |vcx: &mut VisualTestContext| {
        vcx.update(|_, cx| {
            state.store.read(cx).workspaces[&ws_key(H, W)]
                .active()
                .map(|t| t.id())
        })
    };
    let close = |vcx: &mut VisualTestContext| {
        let tab = tab_of(vcx).expect("a tab");
        vcx.update(|_, cx| {
            state
                .store
                .update(cx, |s, cx| s.close_tab(&ws_key(H, W), tab, cx))
        });
        draw(vcx);
    };

    // Without edits a file tab just closes.
    open_file(&state, &root, "Cargo.toml", vcx);
    close(vcx);
    assert_eq!(tab_of(vcx), None);
    vcx.update(|_, cx| assert!(state.layout.read(cx).confirm.is_none()));

    // A click-opened (preview) tab is pinned by its first edit, so another
    // click can't replace it.
    click(vcx, "tree-row:Cargo.toml");
    assert_eq!(active_file(&state, vcx), Some(("Cargo.toml".into(), true)));
    let view = file_view(&root, vcx);
    type_at(&view, 0, "x", vcx);
    assert_eq!(active_file(&state, vcx), Some(("Cargo.toml".into(), false)));

    close(vcx);
    let req = vcx
        .update(|_, cx| state.layout.read(cx).confirm.clone())
        .expect("asks first");
    assert_eq!(req.title, "Discard changes to Cargo.toml?");
    assert_eq!(active_file(&state, vcx), Some(("Cargo.toml".into(), false)));
    vcx.update(|window, cx| (req.on_confirm)(window, cx));
    draw(vcx);
    assert_eq!(tab_of(vcx), None);
    assert_eq!(buffer(&state, "Cargo.toml", vcx), None);
    vcx.update(|_, cx| assert!(state.store.read(cx).dirty_files.is_empty()));
}

#[gpui::test]
fn closing_the_window_with_edits_asks_first(cx: &mut TestAppContext) {
    let (state, _fs, _) = env(cx, Vec::new());
    let (root, vcx) = open_root(cx);
    can_save(&state, vcx);
    let view = open_file(&state, &root, "Cargo.toml", vcx);
    // Nothing to lose: the window just closes.
    assert!(vcx.simulate_close());
    vcx.update(|_, cx| assert!(state.layout.read(cx).confirm.is_none()));

    type_at(&view, 0, "x", vcx);
    assert!(!vcx.simulate_close());
    let req = vcx
        .update(|_, cx| state.layout.read(cx).confirm.clone())
        .expect("asks first");
    assert_eq!(req.title, "Close with unsaved changes?");
    assert_eq!(req.confirm_label, "Close");
    vcx.update(|window, cx| (req.on_confirm)(window, cx));
    vcx.run_until_parked();
    assert!(cx.update(|cx| cx.windows().is_empty()));
}

#[gpui::test]
fn a_crlf_file_saves_with_crlf_and_comes_back_clean(cx: &mut TestAppContext) {
    let (state, fs, _) = env(cx, Vec::new());
    fs.add_file("win.txt", "a\r\nb\r\n");
    let (root, vcx) = open_root(cx);
    can_save(&state, vcx);
    let view = open_file(&state, &root, "win.txt", vcx);
    // Enter types a bare LF; the save gives it the file's CRLF…
    type_at(&view, 1, "x\n", vcx);
    assert_eq!(buffer(&state, "win.txt", vcx), Some((true, None)));
    vcx.simulate_keystrokes("cmd-s");
    draw(vcx);
    assert_eq!(host_text(&fs, "win.txt"), "a\r\nx\r\nb\r\n");
    // …and the buffer is clean, though the editor still holds the LF.
    assert_eq!(buffer(&state, "win.txt", vcx), Some((false, None)));
    assert!(vcx.debug_bounds("title-tab-dirty").is_none());
    let reload = |vcx: &mut VisualTestContext| {
        vcx.update(|_, cx| view.update(cx, |v, cx| v.reload(cx)));
        draw(vcx);
    };
    reload(vcx);
    assert_eq!(buffer(&state, "win.txt", vcx), Some((false, None)));
}

#[gpui::test]
fn a_rename_during_a_save_does_not_strand_it(cx: &mut TestAppContext) {
    let (state, fs, _) = env(cx, Vec::new());
    let (root, vcx) = open_root(cx);
    can_save(&state, vcx);
    let view = open_file(&state, &root, "Cargo.toml", vcx);
    type_at(&view, 0, "x", vcx);
    // The save goes out, then the file is renamed before its reply lands.
    vcx.update(|_, cx| {
        view.update(cx, |v, cx| v.save(false, cx));
        state.files.update(cx, |f, cx| {
            f.move_buffers(H, W, "Cargo.toml", "Renamed.toml", cx)
        });
        state.store.update(cx, |s, cx| {
            s.retarget_file_tabs(H, W, "Cargo.toml", "Renamed.toml", cx)
        });
    });
    {
        let mut s = fs.0.borrow_mut();
        let body = s.files.remove("Cargo.toml").unwrap();
        s.files.insert("Renamed.toml".into(), body);
    }
    draw(vcx);
    let key = file_key(H, W, "Renamed.toml");
    vcx.update(|_, cx| {
        let f = state.files.read(cx);
        let b = f.buffer(&key).expect("the buffer moved");
        assert!(!b.saving && !b.dirty && b.conflict.is_none());
    });
    // The next edit saves to the new name.
    let view = file_view(&root, vcx);
    type_at(&view, 0, "y", vcx);
    vcx.simulate_keystrokes("cmd-s");
    draw(vcx);
    assert!(host_text(&fs, "Renamed.toml").starts_with("yx[workspace]"));
    assert_eq!(buffer(&state, "Renamed.toml", vcx), Some((false, None)));
}

#[gpui::test]
fn deleting_a_file_with_edits_asks_first(cx: &mut TestAppContext) {
    let (state, fs, _) = env(cx, Vec::new());
    let (root, vcx) = open_root(cx);
    can_save(&state, vcx);
    let view = open_file(&state, &root, "crates/civetd/src/main.rs", vcx);
    type_at(&view, 0, "x", vcx);
    // Deleting a folder without edits under it just goes to the trash.
    click(vcx, "tree-row:docs");
    vcx.simulate_keystrokes("delete");
    draw(vcx);
    assert!(!fs.has("docs"));
    vcx.update(|_, cx| assert!(state.layout.read(cx).confirm.is_none()));

    // The folder holding the edited file asks first.
    click(vcx, "tree-row:crates");
    vcx.simulate_keystrokes("delete");
    draw(vcx);
    let req = vcx
        .update(|_, cx| state.layout.read(cx).confirm.clone())
        .expect("asks first");
    assert_eq!(req.title, "Delete crates?");
    assert!(fs.has("crates/civetd/src/main.rs"));
    assert_eq!(
        buffer(&state, "crates/civetd/src/main.rs", vcx),
        Some((true, None))
    );
    vcx.update(|window, cx| (req.on_confirm)(window, cx));
    draw(vcx);
    assert!(!fs.has("crates"));
    assert_eq!(buffer(&state, "crates/civetd/src/main.rs", vcx), None);
    vcx.update(|_, cx| assert!(state.store.read(cx).dirty_files.is_empty()));
}

#[gpui::test]
fn restarting_to_update_with_edits_asks_first(cx: &mut TestAppContext) {
    let (state, _fs, _) = env(cx, Vec::new());
    let (root, vcx) = open_root(cx);
    can_save(&state, vcx);
    let updates = vcx.update(|_, cx| cx.new(|_| Updates::with("0.11.0", None)));
    vcx.update(|_, cx| crate::app::restart_to_update(&updates, cx));
    vcx.update(|_, cx| assert!(state.layout.read(cx).confirm.is_none()));

    let view = open_file(&state, &root, "Cargo.toml", vcx);
    type_at(&view, 0, "x", vcx);
    vcx.update(|_, cx| crate::app::restart_to_update(&updates, cx));
    let req = vcx
        .update(|_, cx| state.layout.read(cx).confirm.clone())
        .expect("asks first");
    assert_eq!(req.title, "Restart with unsaved changes?");
    assert_eq!(req.confirm_label, "Restart");
}

#[gpui::test]
fn markdown_edits_in_the_source_and_the_preview_follows(cx: &mut TestAppContext) {
    let (state, _fs, _) = env(cx, Vec::new());
    let (root, vcx) = open_root(cx);
    can_save(&state, vcx);
    let view = open_file(&state, &root, "docs/INTERFACES.md", vcx);
    vcx.update(|_, cx| assert!(!view.read(cx).showing_source(cx)));
    assert!(vcx.debug_bounds("file-view-editor").is_none());
    click(vcx, "file-view-source");
    assert!(vcx.debug_bounds("file-view-editor").is_some());
    type_at(&view, 0, "# New title\n\n", vcx);
    click(vcx, "file-view-source");
    let md = vcx
        .update(|_, cx| view.read(cx).preview().cloned())
        .expect("the preview shows");
    vcx.update(|_, cx| assert_eq!(md.read(cx).anchors().next(), Some("new-title")));
}

// ── Live ─────────────────────────────────────────────────────────────────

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

/// Polls `f` (running the app and drawing between tries) until it holds.
fn wait_for(
    vcx: &mut VisualTestContext,
    what: &str,
    mut f: impl FnMut(&mut VisualTestContext) -> bool,
) {
    let deadline = Instant::now() + Duration::from_secs(15);
    while !f(vcx) {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(20));
        draw(vcx);
    }
}

#[gpui::test]
fn live_lists_a_worktrees_files_and_opens_its_readme(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    crate::tests::init(cx);
    let dir = tempfile::Builder::new()
        .prefix("cvfi")
        .tempdir_in("/tmp")
        .unwrap();
    let state_dir = dir.path().join("s");
    let repo_dir = dir.path().join("demo");
    std::fs::create_dir_all(repo_dir.join("src")).unwrap();
    std::fs::write(
        repo_dir.join("README.md"),
        "# Demo\n\nSee [main](src/main.rs).\n",
    )
    .unwrap();
    std::fs::write(repo_dir.join("src/main.rs"), "fn main() {}\n").unwrap();
    git(&repo_dir, &["init", "-q", "-b", "main"]);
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
    let (root, vcx) = open_root(cx);

    let connect = vcx.update(|_, cx| {
        state.store.update(cx, |s, cx| {
            s.connect_host(HostTarget::Local, TransportChoice::Auto, cx)
        })
    });
    let done = Rc::new(std::cell::Cell::new(None));
    let d = done.clone();
    vcx.update(|_, cx| {
        cx.spawn(async move |_| d.set(Some(connect.await.is_ok())))
            .detach()
    });
    wait_for(vcx, "the connection", |_| done.get().is_some());
    assert_eq!(done.get(), Some(true));
    let path = repo_dir.display().to_string();
    let add = vcx.update(|_, cx| {
        state
            .store
            .update(cx, |s, cx| s.add_repo("local", path, cx))
    });
    let added = Rc::new(std::cell::Cell::new(None));
    let a = added.clone();
    vcx.update(|_, cx| {
        cx.spawn(async move |_| a.set(Some(add.await.is_ok())))
            .detach()
    });
    wait_for(vcx, "the repo", |_| added.get().is_some());
    assert_eq!(added.get(), Some(true));
    wait_for(vcx, "the worktree list", |vcx| {
        vcx.update(|_, cx| !state.store.read(cx).worktrees_of("local").is_empty())
    });
    let wt_id = vcx.update(|_, cx| state.store.read(cx).worktrees_of("local")[0].id.0.clone());
    vcx.update(|_, cx| {
        state.layout.update(cx, |l, cx| {
            if !l.right_panel_open {
                l.toggle_right_panel(cx)
            }
            l.set_right_tab(RightTab::Files, cx)
        });
        state
            .store
            .update(cx, |s, cx| s.select_worktree("local", &wt_id, cx));
    });

    // The tree lists the worktree's root.
    wait_for(vcx, "the tree", |vcx| {
        vcx.debug_bounds("tree-row:README.md").is_some()
    });
    assert!(vcx.debug_bounds("tree-row:src").is_some());
    click(vcx, "tree-row:src");
    wait_for(vcx, "src's files", |vcx| {
        vcx.debug_bounds("tree-row:src/main.rs").is_some()
    });

    // README.md opens in a tab, rendered.
    click(vcx, "tree-row:README.md");
    wait_for(vcx, "the README", |vcx| {
        vcx.update(|_, cx| {
            root.read(cx)
                .workspace()
                .read(cx)
                .file_view()
                .and_then(|v| v.read(cx).preview().cloned())
                .is_some()
        })
    });
    let key = file_key("local", &wt_id, "README.md");
    vcx.update(|_, cx| {
        let f = state.files.read(cx);
        let p = f.previews[&key].ok().expect("read");
        assert_eq!(p.text, "# Demo\n\nSee [main](src/main.rs).\n");
        assert!(!p.binary && !p.truncated);
    });

    // src/main.rs opens in an editor; ⌘S writes the edit to the disk.
    click(vcx, "tree-row:src/main.rs");
    let main = repo_dir.join("src/main.rs");
    let editor_of = |vcx: &mut VisualTestContext| {
        vcx.update(|_, cx| {
            let v = root.read(cx).workspace().read(cx).file_view()?.read(cx);
            (v.path() == "src/main.rs").then(|| v.editor().cloned())?
        })
    };
    wait_for(vcx, "the editor", |vcx| editor_of(vcx).is_some());
    let editor = editor_of(vcx).unwrap();
    let type_first = |text: &str, vcx: &mut VisualTestContext| {
        vcx.update(|window, cx| {
            editor.update(cx, |e, cx| {
                e.set_cursor_position(Position::new(0, 0), window, cx)
            })
        });
        vcx.simulate_input(text);
        draw(vcx);
    };
    type_first("// edited\n", vcx);
    vcx.simulate_keystrokes("cmd-s");
    wait_for(vcx, "the save", |_| {
        std::fs::read_to_string(&main).unwrap() == "// edited\nfn main() {}\n"
    });
    let key = file_key("local", &wt_id, "src/main.rs");
    wait_for(vcx, "the saved state", |vcx| {
        vcx.update(|_, cx| state.files.read(cx).buffer(&key).is_some_and(|b| !b.dirty))
    });

    // The file changes on the host: the next save is refused, and kept.
    std::fs::write(&main, "fn main() { theirs() }\n").unwrap();
    type_first("x", vcx);
    vcx.simulate_keystrokes("cmd-s");
    wait_for(vcx, "the conflict", |vcx| {
        vcx.debug_bounds("file-view-conflict").is_some()
    });
    assert_eq!(
        std::fs::read_to_string(&main).unwrap(),
        "fn main() { theirs() }\n"
    );
    click(vcx, "file-view-conflict-overwrite");
    wait_for(vcx, "the overwrite", |_| {
        std::fs::read_to_string(&main).unwrap() == "x// edited\nfn main() {}\n"
    });

    vcx.update(|window, _| window.remove_window());
    rt.block_on(async {
        client.hosts.shutdown().await;
        daemon.shutdown("test done").await;
    });
    settle(cx);
}
