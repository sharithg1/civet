//! `#[gpui::test]`s of the terminal pane: find bar keys, links, Paste as
//! File, image paste, drops, input errors, focus reports and ⌥-click with a
//! recording I/O; scrollback paging and a gap fill against an in-process
//! daemon.

use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use civet_client::error::CmdError;
use civet_client::events::{HostTarget, ScrollbackPageView, TransportChoice};
use civet_client::hosts::{HostFile, ManagerConfig};
use civet_client::records::{RecordHeader, RecordKind, encode};
use civet_proto::{ClientId, PaneId, ScrollbackQuery, SpawnPaneRequest, TermSize};
use futures::channel::mpsc;
use gpui::{
    AppContext as _, ClipboardItem, Entity, Focusable as _, Image, ImageFormat, Modifiers,
    MouseButton, TestAppContext, VisualTestContext, point,
};

use super::events::{TerminalEvent, ToastKind};
use super::history::HistoryView;
use super::pane::TerminalPane;
use super::view::RecordingIo;
use crate::client::Client;
use crate::tests::{DirConnector, init};

/// A client that never connects (the pane's own attach fails quietly in
/// the background; tests attach a [`RecordingIo`]).
fn offline_client() -> (Client, tokio::runtime::Runtime) {
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(1)
        .enable_all()
        .build()
        .unwrap();
    let connector = Arc::new(DirConnector {
        state_dir: PathBuf::from("/nonexistent-civet-test"),
        client_id: ClientId::generate().unwrap(),
        used: Mutex::new(Vec::new()),
    });
    let (client, _events) = Client::new(rt.handle().clone(), connector, ManagerConfig::default());
    (client, rt)
}

struct Harness<'a> {
    pane: Entity<TerminalPane>,
    io: Rc<RecordingIo>,
    tx: mpsc::UnboundedSender<Vec<u8>>,
    events: Rc<RefCell<Vec<TerminalEvent>>>,
    vcx: &'a mut VisualTestContext,
    _rt: tokio::runtime::Runtime,
}

/// A focused pane in a window, its terminal attached to a recording I/O.
fn open_pane(cx: &mut TestAppContext) -> Harness<'_> {
    init(cx);
    let (client, rt) = offline_client();
    let io = Rc::new(RecordingIo::default());
    let (tx, rx) = mpsc::unbounded();
    let io2 = io.clone();
    let (pane, vcx) = cx.add_window_view(|window, cx| {
        let p = TerminalPane::detached(client, "local".into(), PaneId(3), window, cx);
        p.terminal().update(cx, |t, cx| t.attach(io2, rx, cx));
        p
    });
    let events = Rc::new(RefCell::new(Vec::new()));
    let ev = events.clone();
    vcx.update(|window, cx| {
        window.activate_window();
        cx.subscribe(&pane, move |_, e: &TerminalEvent, _| {
            ev.borrow_mut().push(e.clone())
        })
        .detach();
        let focus = pane.read(cx).focus_handle(cx);
        window.focus(&focus, cx);
    });
    vcx.run_until_parked();
    Harness {
        pane,
        io,
        tx,
        events,
        vcx,
        _rt: rt,
    }
}

fn screen_record(payload: &[u8]) -> Vec<u8> {
    let mut h = RecordHeader::new(RecordKind::Screen);
    (h.cols, h.rows, h.state) = (60, 10, 2);
    encode(&h, payload)
}

impl Harness<'_> {
    fn show(&mut self, payload: &[u8]) {
        self.tx.unbounded_send(screen_record(payload)).unwrap();
        self.vcx.run_until_parked();
    }

    /// The centre of a cell of the viewport.
    fn cell(&mut self, row: f32, col: f32) -> gpui::Point<gpui::Pixels> {
        let pane = self.pane.clone();
        let g = self
            .vcx
            .update(|_, cx| pane.read(cx).terminal().read(cx).geometry());
        point(
            g.origin.x + g.cell.width * (col + 0.5),
            g.origin.y + g.cell.height * (row + 0.5),
        )
    }

    fn click(&mut self, at: gpui::Point<gpui::Pixels>, m: Modifiers) {
        self.vcx.simulate_mouse_move(at, None, m);
        self.vcx.simulate_mouse_down(at, MouseButton::Left, m);
        self.vcx.simulate_mouse_up(at, MouseButton::Left, m);
        self.vcx.run_until_parked();
    }

    fn find_label(&mut self) -> String {
        let pane = self.pane.clone();
        self.vcx
            .update(|_, cx| pane.read(cx).find_bar().read(cx).label(cx))
    }

    fn selection(&mut self) -> Option<String> {
        let pane = self.pane.clone();
        self.vcx
            .update(|_, cx| pane.read(cx).terminal().read(cx).screen.selection_text())
    }
}

#[gpui::test]
fn the_find_bar_finds_steps_and_closes(cx: &mut TestAppContext) {
    let mut h = open_pane(cx);
    h.show(b"one apple\r\ntwo Apple\r\nthree apple pie");
    h.vcx.simulate_keystrokes("cmd-f");
    let pane = h.pane.clone();
    assert!(h.vcx.update(|_, cx| pane.read(cx).find_bar().read(cx).open));
    h.vcx.simulate_input("apple");
    h.vcx.run_until_parked();
    assert_eq!(h.find_label(), "1 of 3");
    assert_eq!(h.selection().as_deref(), Some("apple"));
    // ↩ / ⇧↩ in the input, ⌘G / ⇧⌘G.
    h.vcx.simulate_keystrokes("enter");
    assert_eq!(h.find_label(), "2 of 3");
    h.vcx.simulate_keystrokes("enter");
    assert_eq!(h.find_label(), "3 of 3");
    h.vcx.simulate_keystrokes("cmd-g");
    assert_eq!(h.find_label(), "1 of 3", "wraps");
    h.vcx.simulate_keystrokes("shift-enter");
    assert_eq!(h.find_label(), "3 of 3");
    h.vcx.simulate_keystrokes("cmd-shift-g");
    assert_eq!(h.find_label(), "2 of 3");
    // Match case.
    let bar = h.vcx.update(|_, cx| pane.read(cx).find_bar().clone());
    h.vcx.update(|window, cx| {
        bar.update(cx, |b, cx| {
            b.options.case_sensitive = true;
            b.set_query("Apple", window, cx);
        })
    });
    assert_eq!(h.find_label(), "1 of 1");
    // A bad regex.
    h.vcx.update(|window, cx| {
        bar.update(cx, |b, cx| {
            b.options.regex = true;
            b.set_query("(", window, cx);
        })
    });
    assert_eq!(h.find_label(), "Bad regex");
    // Esc closes and gives the terminal its focus back; the highlights go.
    h.vcx.update(|window, cx| {
        bar.update(cx, |b, cx| {
            b.options.regex = false;
            b.set_query("pie", window, cx);
        })
    });
    assert_eq!(h.find_label(), "1 of 1");
    h.vcx.simulate_keystrokes("escape");
    let (open, focused, searched) = h.vcx.update(|window, cx| {
        let p = pane.read(cx);
        let t = p.terminal().read(cx);
        (
            p.find_bar().read(cx).open,
            t.focus_handle(cx).is_focused(window),
            t.find_results().is_some(),
        )
    });
    assert!(!open && focused && !searched);
    assert_eq!(
        h.selection().as_deref(),
        Some("pie"),
        "the match stays selected"
    );
    // ⌘F again: the last query is back.
    h.vcx.simulate_keystrokes("cmd-f");
    assert_eq!(h.find_label(), "1 of 1");
}

#[gpui::test]
fn clicking_a_url_or_an_osc8_link_opens_it(cx: &mut TestAppContext) {
    let mut h = open_pane(cx);
    h.show(b"see https://example.com/x now\r\n\x1b]8;;https://github.com/o/r/pull/7\x1b\\PR #7\x1b]8;;\x1b\\");
    let at = h.cell(0., 8.);
    h.click(at, Modifiers::none());
    let at = h.cell(1., 2.);
    h.click(at, Modifiers::none());
    // Not a link.
    let at = h.cell(0., 1.);
    h.click(at, Modifiers::none());
    let urls: Vec<_> = h
        .events
        .borrow()
        .iter()
        .filter_map(|e| match e {
            TerminalEvent::OpenUrl(u) => Some(u.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(
        urls,
        ["https://example.com/x", "https://github.com/o/r/pull/7"]
    );
}

#[gpui::test]
fn a_file_link_opens_its_menu_once_the_host_knows_the_file(cx: &mut TestAppContext) {
    let mut h = open_pane(cx);
    h.io.files.borrow_mut().insert(
        "src/app.rs".into(),
        HostFile {
            path: "/w/src/app.rs".into(),
            size: 2048,
        },
    );
    h.show(b"error at src/app.rs:12");
    let at = h.cell(0., 12.);
    // The first hover asks the host; the answer makes it a link.
    h.vcx.simulate_mouse_move(at, None, Modifiers::none());
    h.vcx.run_until_parked();
    assert_eq!(h.io.stats.borrow().len(), 1);
    h.click(at, Modifiers::none());
    let pane = h.pane.clone();
    assert!(h.vcx.update(|_, cx| pane.read(cx).file_menu_open()));
    assert_eq!(h.io.stats.borrow().len(), 1, "asked once");
}

#[gpui::test]
fn a_resting_pointer_keeps_its_link_while_output_changes(cx: &mut TestAppContext) {
    let mut h = open_pane(cx);
    h.io.files.borrow_mut().insert(
        "src/app.rs".into(),
        HostFile {
            path: "/w/src/app.rs".into(),
            size: 2048,
        },
    );
    h.show(b"error at src/app.rs:12\r\n\r\ntick 1");
    let at = h.cell(0., 12.);
    h.vcx.simulate_mouse_move(at, None, Modifiers::none());
    h.vcx.run_until_parked();
    let pane = h.pane.clone();
    let hovered = |h: &mut Harness<'_>| {
        h.vcx
            .update(|_, cx| pane.read(cx).terminal().read(cx).hover_link.is_some())
    };
    assert!(hovered(&mut h));
    // An agent's spinner redraws another row while the pointer rests.
    for (state, tick) in [(3, "2"), (4, "3")] {
        let mut rec = RecordHeader::new(RecordKind::Screen);
        (rec.cols, rec.rows, rec.state) = (60, 10, state);
        let payload = format!("\x1b[3;1Htick {tick}");
        h.tx.unbounded_send(encode(&rec, payload.as_bytes()))
            .unwrap();
        h.vcx.run_until_parked();
        assert!(hovered(&mut h), "still underlined after tick {tick}");
    }
    // A click that comes with no pointer move still opens the menu.
    h.vcx
        .simulate_mouse_down(at, MouseButton::Left, Modifiers::none());
    h.vcx
        .simulate_mouse_up(at, MouseButton::Left, Modifiers::none());
    h.vcx.run_until_parked();
    assert!(h.vcx.update(|_, cx| pane.read(cx).file_menu_open()));
}

#[gpui::test]
fn paste_as_file_uploads_the_clipboard_and_types_its_path(cx: &mut TestAppContext) {
    let h = open_pane(cx);
    h.vcx
        .write_to_clipboard(ClipboardItem::new_string("a long paste".into()));
    h.vcx.simulate_keystrokes("cmd-shift-v");
    h.vcx.run_until_parked();
    let uploads = h.io.uploads.borrow().clone();
    assert_eq!(uploads.len(), 1);
    let (name, data) = &uploads[0];
    assert!(
        name.starts_with("paste-") && name.ends_with(".txt"),
        "{name}"
    );
    assert_eq!(data, b"a long paste");
    assert_eq!(h.io.sent_text(), format!("/tmp/up/{name} "));
    // Nothing on the clipboard: an error toast titled after the pane.
    h.vcx
        .write_to_clipboard(ClipboardItem::new_string(String::new()));
    h.vcx.simulate_keystrokes("cmd-shift-v");
    h.vcx.run_until_parked();
    let toast = h.events.borrow().iter().find_map(|e| match e {
        TerminalEvent::Toast(t) => Some(t.clone()),
        _ => None,
    });
    let toast = toast.expect("a toast");
    assert_eq!(toast.kind, ToastKind::Error);
    assert_eq!(toast.title, "Pane 3");
    assert_eq!(
        toast.body.as_deref(),
        Some("paste as file: the clipboard has no text")
    );
}

#[gpui::test]
fn an_image_paste_uploads_it_and_pastes_its_path(cx: &mut TestAppContext) {
    let mut h = open_pane(cx);
    h.show(b"$ \x1b[?2004h");
    let image = Image::from_bytes(ImageFormat::Png, vec![0x89, b'P', b'N', b'G']);
    h.vcx.write_to_clipboard(ClipboardItem::new_image(&image));
    h.vcx.simulate_keystrokes("cmd-v");
    h.vcx.run_until_parked();
    let uploads = h.io.uploads.borrow().clone();
    assert_eq!(uploads.len(), 1);
    let name = &uploads[0].0;
    assert!(
        name.starts_with("clipboard-") && name.ends_with(".png"),
        "{name}"
    );
    // An image goes in as a bracketed paste (agents attach it).
    assert_eq!(
        h.io.sent_text(),
        format!("\x1b[200~/tmp/up/{name}\x1b[201~")
    );
}

#[gpui::test]
fn large_pastes_suggest_paste_as_file(cx: &mut TestAppContext) {
    let h = open_pane(cx);
    h.vcx
        .write_to_clipboard(ClipboardItem::new_string("x\n".repeat(300)));
    h.vcx.simulate_keystrokes("cmd-v");
    assert!(h.events.borrow().contains(&TerminalEvent::LargePaste));
}

#[gpui::test]
fn dropped_files_are_prepared_then_typed(cx: &mut TestAppContext) {
    let h = open_pane(cx);
    let pane = h.pane.clone();
    h.vcx.update(|_, cx| {
        pane.update(cx, |p, cx| {
            p.drop_files(vec!["/Users/me/My File.txt".into()], cx)
        })
    });
    h.vcx.run_until_parked();
    assert_eq!(h.io.drops.borrow().len(), 1);
    assert_eq!(h.io.sent_text(), "'/Users/me/My File.txt' ");
}

#[gpui::test]
fn input_errors_toast_once_per_interval(cx: &mut TestAppContext) {
    let h = open_pane(cx);
    *h.io.write_error.borrow_mut() = Some("host not connected".into());
    h.vcx.simulate_input("abc");
    h.vcx.run_until_parked();
    assert_eq!(h.io.writes_failed.get(), 3);
    let toasts: Vec<_> = h
        .events
        .borrow()
        .iter()
        .filter_map(|e| match e {
            TerminalEvent::Toast(t) => t.body.clone(),
            _ => None,
        })
        .collect();
    assert_eq!(toasts, ["input: host not connected"]);
}

#[gpui::test]
fn resize_errors_are_reported_only_while_connected(cx: &mut TestAppContext) {
    let h = open_pane(cx);
    *h.io.resize_error.borrow_mut() = Some("connection lost before response".into());
    let t = h.vcx.update(|_, cx| h.pane.read(cx).terminal().clone());
    let toasts = |h: &Harness<'_>| -> Vec<String> {
        h.events
            .borrow()
            .iter()
            .filter_map(|e| match e {
                TerminalEvent::Toast(t) => t.body.clone(),
                _ => None,
            })
            .collect()
    };
    // Sent on a stalled link (reconnecting): its failure is not news.
    let before = h.io.resizes.borrow().len();
    h.vcx.update(|_, cx| {
        t.update(cx, |t, cx| {
            t.set_host_connected(false, cx);
            t.refit(cx);
        })
    });
    h.vcx.run_until_parked();
    assert!(h.io.resizes.borrow().len() > before, "a resize was sent");
    assert!(toasts(&h).is_empty(), "{:?}", toasts(&h));
    // Connected again: the refit's failure is reported.
    h.vcx
        .update(|_, cx| t.update(cx, |t, cx| t.set_host_connected(true, cx)));
    h.vcx.run_until_parked();
    assert_eq!(toasts(&h), ["resize: connection lost before response"]);
}

#[gpui::test]
fn focus_reports_when_the_program_asks(cx: &mut TestAppContext) {
    let mut h = open_pane(cx);
    h.show(b"\x1b[?1004h");
    let pane = h.pane.clone();
    // Focus elsewhere, then back.
    h.vcx.update(|window, cx| {
        let bar = pane.read(cx).find_bar().read(cx).focus_handle(cx);
        window.focus(&bar, cx);
    });
    h.vcx.run_until_parked();
    h.vcx.update(|window, cx| {
        let t = pane.read(cx).focus_handle(cx);
        window.focus(&t, cx);
    });
    h.vcx.run_until_parked();
    assert_eq!(h.io.sent_text(), "\x1b[O\x1b[I");
    assert!(h.events.borrow().contains(&TerminalEvent::Focused));
}

#[gpui::test]
fn alt_click_moves_the_shell_cursor(cx: &mut TestAppContext) {
    let mut h = open_pane(cx);
    h.show(b"$ echo hello");
    // The cursor is at column 12; ⌥-click column 7.
    let at = h.cell(0., 7.);
    h.click(at, Modifiers::alt());
    assert_eq!(h.io.sent_text(), "\x1b[D".repeat(5));
}

#[gpui::test]
fn the_closed_record_shows_the_exited_badge(cx: &mut TestAppContext) {
    let h = open_pane(cx);
    let close = encode(&RecordHeader::new(RecordKind::PaneClosed), b"");
    h.tx.unbounded_send(close).unwrap();
    h.vcx.run_until_parked();
    let pane = h.pane.clone();
    assert!(h.vcx.update(|_, cx| pane.read(cx).exited()));
    assert!(h.events.borrow().contains(&TerminalEvent::Closed));
    // No more input.
    h.vcx.simulate_input("x");
    assert_eq!(h.io.sent_text(), "");
}

#[gpui::test]
fn scrolling_to_the_top_opens_the_history_and_pages_it(cx: &mut TestAppContext) {
    let mut h = open_pane(cx);
    // Every page answers with lines numbered from its start.
    *h.io.scrollback.borrow_mut() = Some(Box::new(|q: &ScrollbackQuery| {
        let (start, end) = match *q {
            ScrollbackQuery::Before { end, limit } => {
                let end = end.unwrap_or(0);
                (end.saturating_sub(u64::from(limit)), end)
            }
            ScrollbackQuery::Range { start, end } => (start, end),
        };
        let lines: Vec<String> = (start..end).map(|i| format!("old {i}")).collect();
        Ok(ScrollbackPageView {
            start,
            oldest_available: 0,
            end_available: 5000,
            wrapped: vec![false; lines.len()],
            lines,
        })
    }));
    // A Full that replayed history 4000..4003 (the local scrollback).
    let mut hd = RecordHeader::new(RecordKind::Screen);
    (hd.cols, hd.rows, hd.state) = (60, 10, 2);
    hd.flags = civet_client::records::flags::FULL;
    (hd.history_start, hd.history_lines) = (4000, 4003);
    h.tx.unbounded_send(encode(
        &hd,
        b"a\r\nb\r\nc\r\n\r\n\r\n\r\n\r\n\r\n\r\n\r\n\r\n\r\nlive",
    ))
    .unwrap();
    h.vcx.run_until_parked();
    let at = h.cell(2., 2.);
    h.vcx.simulate_event(gpui::ScrollEvent {
        position: at,
        delta: gpui::ScrollDelta::Lines(point(0., 20.)),
        modifiers: Modifiers::none(),
        touch_phase: gpui::TouchPhase::Moved,
        source: Default::default(),
    });
    h.vcx.run_until_parked();
    let pane = h.pane.clone();
    let (history, first) = h.vcx.update(|_, cx| {
        let p = pane.read(cx);
        let t = p.terminal().read(cx);
        (p.history().cloned(), t.pager.oldest_loaded())
    });
    let history: Entity<HistoryView> = history.expect("history open");
    assert_eq!(first, Some(3500), "one page before the local scrollback");
    assert_eq!(
        h.io.queries.borrow().first(),
        Some(&ScrollbackQuery::Before {
            end: Some(4000),
            limit: 500
        })
    );
    let shown = h.vcx.update(|_, cx| {
        let t = history.read(cx).terminal().read(cx);
        t.screen.selection_text();
        t.screen.history_len() + usize::from(t.screen.size().rows)
    });
    assert!(shown >= 500, "{shown}");
}

#[gpui::test]
fn scrolling_to_the_top_with_no_older_history_keeps_the_history_closed(cx: &mut TestAppContext) {
    let mut h = open_pane(cx);
    // A Full whose replayed history starts at line 0: nothing older exists.
    let mut hd = RecordHeader::new(RecordKind::Screen);
    (hd.cols, hd.rows, hd.state) = (60, 10, 2);
    hd.flags = civet_client::records::flags::FULL;
    (hd.history_start, hd.history_lines) = (0, 3);
    h.tx.unbounded_send(encode(
        &hd,
        b"a\r\nb\r\nc\r\n\r\n\r\n\r\n\r\n\r\n\r\n\r\n\r\n\r\nlive",
    ))
    .unwrap();
    h.vcx.run_until_parked();
    let at = h.cell(2., 2.);
    h.vcx.simulate_event(gpui::ScrollEvent {
        position: at,
        delta: gpui::ScrollDelta::Lines(point(0., 20.)),
        modifiers: Modifiers::none(),
        touch_phase: gpui::TouchPhase::Moved,
        source: Default::default(),
    });
    h.vcx.run_until_parked();
    let pane = h.pane.clone();
    let open = h.vcx.update(|_, cx| pane.read(cx).history().is_some());
    assert!(!open, "no empty history view");
    assert!(h.io.queries.borrow().is_empty(), "nothing to fetch");
}

// ── Against a real daemon ─────────────────────────────────────────────

#[gpui::test]
fn a_live_pane_pages_older_history_and_fills_a_gap(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    init(cx);
    let dir = tempfile::Builder::new()
        .prefix("cvth")
        .tempdir_in("/tmp")
        .unwrap();
    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .unwrap();
    let mut opts = civetd::daemon::DaemonOptions::new(dir.path());
    opts.bind_ip = std::net::IpAddr::from([127, 0, 0, 1]);
    opts.port_range = 0..=0;
    opts.shell = Some("/bin/sh".into());
    let daemon = rt.block_on(civetd::daemon::Daemon::start(opts)).unwrap();
    let connector = Arc::new(DirConnector {
        state_dir: dir.path().to_path_buf(),
        client_id: ClientId::generate().unwrap(),
        used: Mutex::new(Vec::new()),
    });
    let (client, _events) = Client::new(rt.handle().clone(), connector, ManagerConfig::default());
    let c = client.clone();
    // 3000 lines before anyone attaches: the Full replays the newest ones.
    let pane = rt
        .block_on(async move {
            c.hosts
                .connect_host(HostTarget::Local, TransportChoice::Auto)
                .await?;
            let req = SpawnPaneRequest {
                worktree: None,
                cwd: None,
                command: Some(civet_proto::CommandSpec::new(
                    "/bin/sh",
                    [
                        "-c",
                        "i=0; while [ $i -lt 3000 ]; do echo line-$i; i=$((i+1)); done; sleep 30",
                    ],
                )),
                env: Vec::new(),
                size: TermSize::new(60, 12),
                title: None,
                agent: None,
            };
            Ok::<_, CmdError>(c.hosts.spawn_pane("local", req).await?.id)
        })
        .unwrap();
    // Wait for the output to be on the daemon.
    let deadline = std::time::Instant::now() + Duration::from_secs(20);
    loop {
        let c = client.clone();
        let page = rt.block_on(async move {
            c.hosts
                .fetch_scrollback(
                    "local",
                    pane,
                    ScrollbackQuery::Before {
                        end: None,
                        limit: 1,
                    },
                )
                .await
        });
        if page.as_ref().is_ok_and(|p| p.end_available >= 2900) {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "no output: {:?}",
            page.map(|p| (p.start, p.end_available, p.lines))
        );
        std::thread::sleep(Duration::from_millis(50));
    }
    let c = client.clone();
    let rx = rt
        .block_on(async move { c.attach("local", pane).await })
        .unwrap();
    let io = client.pane_io("local", pane);
    let (pane_view, vcx) = cx.add_window_view(|window, cx| {
        let p = TerminalPane::detached(client.clone(), "local".into(), pane, window, cx);
        p.terminal().update(cx, |t, cx| t.attach(io, rx, cx));
        p
    });
    // Until the Full is applied.
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    let oldest = loop {
        vcx.run_until_parked();
        let (len, oldest) = vcx.update(|_, cx| {
            let t = pane_view.read(cx).terminal().read(cx);
            (t.screen.history_len(), t.screen.oldest_local_line())
        });
        if len > 0 {
            break oldest;
        }
        assert!(std::time::Instant::now() < deadline, "no Full");
        std::thread::sleep(Duration::from_millis(20));
    };
    assert!(oldest > 0, "the Full replays only the newest lines");
    // Page older history from the daemon.
    vcx.update(|_, cx| {
        pane_view.update(cx, |p, cx| {
            p.toggle_history(cx);
            p.terminal().update(cx, |t, cx| t.load_older_history(cx));
        })
    });
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    let lines = loop {
        vcx.run_until_parked();
        let (loading, lines) = vcx.update(|_, cx| {
            let t = pane_view.read(cx).terminal().read(cx);
            (t.pager.loading, t.pager.lines.clone())
        });
        if !loading && !lines.is_empty() {
            break lines;
        }
        assert!(std::time::Instant::now() < deadline, "no page");
        std::thread::sleep(Duration::from_millis(20));
    };
    let last = lines.last().unwrap();
    assert_eq!(last.line, oldest - 1);
    assert!(
        last.vt.contains(&format!("line-{}", oldest - 1)),
        "{last:?}"
    );
    assert_eq!(lines.len() as u64, 500.min(oldest));
    // A gap: lines 10..20, fetched with a range.
    let history = vcx
        .update(|_, cx| pane_view.read(cx).history().cloned())
        .unwrap();
    vcx.update(|_, cx| history.update(cx, |h, cx| h.show_gap(10..20, cx)));
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    loop {
        vcx.run_until_parked();
        let text = vcx.update(|_, cx| {
            let t = history.read(cx).terminal().read(cx);
            let s = &t.screen;
            (s.first_line()..s.end_line())
                .map(|l| s.line_cells(l).text)
                .collect::<Vec<_>>()
                .join("\n")
        });
        if text.contains("line-10") && text.contains("line-19") {
            assert!(!text.contains("line-20"), "{text}");
            break;
        }
        assert!(std::time::Instant::now() < deadline, "no gap; {text}");
        std::thread::sleep(Duration::from_millis(20));
    }
    drop(pane_view);
    rt.block_on(async {
        client.hosts.shutdown().await;
        daemon.shutdown("test done").await;
    });
}

/// Tab and ⇧Tab go to the program (shell completion), not to focus
/// navigation: the window's gpui-component `Root` binds them to focus
/// next / previous, and bindings run before the terminal's key handler.
#[gpui::test]
fn tab_reaches_the_program_inside_the_root(cx: &mut TestAppContext) {
    init(cx);
    let (client, _rt) = offline_client();
    let io = Rc::new(RecordingIo::default());
    let (tx, rx) = mpsc::unbounded();
    let io2 = io.clone();
    let pane = Rc::new(RefCell::new(None));
    let pane2 = pane.clone();
    let (_root, vcx) = cx.add_window_view(|window, cx| {
        let p = cx.new(|cx| TerminalPane::detached(client, "local".into(), PaneId(3), window, cx));
        let t = p.read(cx).terminal().clone();
        t.update(cx, |t, cx| t.attach(io2, rx, cx));
        *pane2.borrow_mut() = Some(p.clone());
        gpui_component::Root::new(p, window, cx)
    });
    let pane = pane.borrow().clone().unwrap();
    let terminal = vcx.update(|window, cx| {
        window.activate_window();
        let t = pane.read(cx).terminal().read(cx).focus_handle(cx);
        window.focus(&t, cx);
        t
    });
    tx.unbounded_send(screen_record(b"$ ")).unwrap();
    vcx.run_until_parked();
    vcx.simulate_keystrokes("g i t space c h tab shift-tab");
    assert_eq!(io.sent_text(), "git ch\t\x1b[Z");
    assert!(vcx.update(|window, _| terminal.is_focused(window)));
}

#[gpui::test]
fn cmd_click_opens_a_link_while_the_program_reports_the_mouse(cx: &mut TestAppContext) {
    let mut h = open_pane(cx);
    // Claude Code's fullscreen mode: button tracking, SGR encoding.
    h.show(b"\x1b[?1002h\x1b[?1006hsee https://example.com/x now");
    let at = h.cell(0., 8.);
    let pane = h.pane.clone();
    let hovered = |h: &mut Harness<'_>| {
        h.vcx
            .update(|_, cx| pane.read(cx).terminal().read(cx).hover_link.is_some())
    };
    let opened = |h: &Harness<'_>| {
        h.events
            .borrow()
            .iter()
            .filter(|e| matches!(e, TerminalEvent::OpenUrl(_)))
            .count()
    };
    // What the program received since \`from\`.
    let sent_since = |h: &Harness<'_>, from: usize| h.io.sent_text()[from..].to_owned();
    // A plain hover and click go to the program.
    h.click(at, Modifiers::none());
    assert!(!hovered(&mut h));
    assert_eq!(opened(&h), 0);
    assert_eq!(h.io.sent_text(), "\x1b[<0;9;1M\x1b[<0;9;1m");
    // With ⌘ held the link shows and a click opens it; the program gets
    // nothing.
    let cmd = Modifiers::command();
    h.vcx.simulate_mouse_move(at, None, cmd);
    h.vcx.run_until_parked();
    assert!(hovered(&mut h));
    let n = h.io.sent_text().len();
    h.click(at, cmd);
    assert_eq!(opened(&h), 1);
    assert_eq!(sent_since(&h, n), "");
    // A double click opens it once.
    h.vcx.simulate_event(gpui::MouseDownEvent {
        button: MouseButton::Left,
        position: at,
        modifiers: cmd,
        click_count: 2,
        first_mouse: false,
    });
    h.vcx.simulate_mouse_up(at, MouseButton::Left, cmd);
    h.vcx.run_until_parked();
    assert_eq!(opened(&h), 1);
    assert_eq!(sent_since(&h, n), "");
    // A press released outside the pane leaves nothing behind: the next
    // plain click reaches the program whole.
    h.vcx.simulate_mouse_down(at, MouseButton::Left, cmd);
    let outside = h.cell(0., 1.);
    h.vcx.simulate_mouse_move(outside, None, Modifiers::none());
    h.click(at, Modifiers::none());
    assert_eq!(opened(&h), 1);
    assert_eq!(sent_since(&h, n), "\x1b[<0;9;1M\x1b[<0;9;1m");
    // Off the link, ⌘-click goes to the program.
    let n = h.io.sent_text().len();
    let off = h.cell(0., 1.);
    h.click(off, cmd);
    assert_eq!(opened(&h), 1);
    assert_eq!(sent_since(&h, n), "\x1b[<0;2;1M\x1b[<0;2;1m");
    // A path seen for the first time: the click waits for the host's answer.
    h.io.files.borrow_mut().insert(
        "src/app.rs".into(),
        HostFile {
            path: "/w/src/app.rs".into(),
            size: 2048,
        },
    );
    h.show(b"\r\nerror at src/app.rs:12");
    let n = h.io.sent_text().len();
    let path = h.cell(1., 12.);
    h.click(path, cmd);
    assert!(h.vcx.update(|_, cx| pane.read(cx).file_menu_open()));
    assert_eq!(sent_since(&h, n), "");
}

#[gpui::test]
fn typing_reports_input_at_most_every_30_seconds(cx: &mut TestAppContext) {
    let mut h = open_pane(cx);
    h.show(b"$ ");
    h.vcx.simulate_keystrokes("a b c");
    assert_eq!(h.io.sent_text(), "abc");
    let inputs = h
        .events
        .borrow()
        .iter()
        .filter(|e| **e == TerminalEvent::Input)
        .count();
    assert_eq!(inputs, 1, "throttled: the sidebar's stamp needs one");
}
