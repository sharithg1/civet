//! `#[gpui::test]`s of the terminal view through the real keymap, input
//! handler and hit testing: with a recording pane I/O, and against an
//! in-process daemon (`civetd::daemon`) through civet-client.

use std::path::PathBuf;
use std::rc::Rc;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use civet_client::connect::{dial, session_config};
use civet_client::error::CmdError;
use civet_client::events::{HostTarget, ProgressStep, TransportChoice};
use civet_client::hosts::{Connector, Established, ManagerConfig, Progress};
use civet_client::records::{RecordHeader, RecordKind, encode};
use civet_proto::{BootstrapInfo, ClientId, SpawnPaneRequest, TermSize};
use civet_transport::StreamDialer;
use futures::channel::mpsc;
use futures::future::BoxFuture;
use gpui::{
    ClipboardItem, Entity, Focusable as _, Modifiers, MouseButton, TestAppContext,
    VisualTestContext, point, px,
};

use crate::client::Client;
use crate::terminal::TerminalView;
use crate::terminal::view::RecordingIo;

pub(crate) fn init(cx: &mut TestAppContext) {
    cx.update(|cx| {
        gpui_component::init(cx);
        crate::theme::init(cx);
        crate::keymap::init(cx);
        // Git through a fake that answers nothing (`unsupported`), never the
        // real client: the sidebar's lifecycle watches would otherwise call
        // the client on its tokio threads, which the test scheduler rejects
        // as non-determinism. Tests that need git install their own fake
        // (`models::changes::tests::setup`) or the client (live tests).
        let git: Rc<dyn crate::models::changes::GitApi> =
            Rc::new(crate::models::changes::tests::FakeGit::default());
        crate::models::changes::install_git_models(git, cx);
    });
}

/// A focused terminal in a window, attached to a recording I/O; send
/// channel messages on the returned sender.
fn open_terminal(
    cx: &mut TestAppContext,
) -> (
    Entity<TerminalView>,
    Rc<RecordingIo>,
    mpsc::UnboundedSender<Vec<u8>>,
    &mut VisualTestContext,
) {
    init(cx);
    let io = Rc::new(RecordingIo::default());
    let (tx, rx) = mpsc::unbounded();
    let io2 = io.clone();
    let (view, vcx) = cx.add_window_view(|_, cx| {
        let mut t = TerminalView::new(TermSize::new(40, 10), cx);
        t.attach(io2, rx, cx);
        t
    });
    vcx.update(|window, cx| {
        let focus = view.read(cx).focus_handle(cx);
        window.focus(&focus, cx);
    });
    (view, io, tx, vcx)
}

fn screen(payload: &[u8]) -> Vec<u8> {
    let mut h = RecordHeader::new(RecordKind::Screen);
    (h.cols, h.rows, h.state) = (40, 10, 2);
    encode(&h, payload)
}

#[gpui::test]
fn keys_and_text_reach_the_pane(cx: &mut TestAppContext) {
    let (_view, io, _tx, vcx) = open_terminal(cx);
    vcx.simulate_keystrokes("ctrl-c enter up shift-enter alt-left");
    vcx.simulate_input("hé");
    let sent = io.sent.borrow().clone();
    assert_eq!(
        sent,
        vec![
            b"\x03".to_vec(),
            b"\r".to_vec(),
            b"\x1b[A".to_vec(),
            b"\x1b\r".to_vec(),
            b"\x1bb".to_vec(),
            b"h".to_vec(),
            "é".as_bytes().to_vec(),
        ]
    );
}

#[gpui::test]
fn records_paint_and_paste_is_bracketed(cx: &mut TestAppContext) {
    let (view, io, tx, vcx) = open_terminal(cx);
    tx.unbounded_send(screen(b"hello world\x1b[?2004h"))
        .unwrap();
    vcx.run_until_parked();
    vcx.update(|_, cx| {
        let t = view.read(cx);
        assert_eq!(t.screen.snapshot().row_text(0), "hello world");
        assert!(t.screen.modes().bracketed_paste);
    });
    vcx.write_to_clipboard(ClipboardItem::new_string("a\nb".into()));
    vcx.simulate_keystrokes("cmd-v");
    assert_eq!(io.sent.borrow().last().unwrap(), b"\x1b[200~a\rb\x1b[201~");
}

#[gpui::test]
fn drag_selects_and_cmd_c_copies(cx: &mut TestAppContext) {
    let (view, _io, tx, vcx) = open_terminal(cx);
    tx.unbounded_send(screen(b"hello world")).unwrap();
    vcx.run_until_parked();
    let g = vcx.update(|_, cx| view.read(cx).geometry());
    assert!(g.cell.width > px(0.) && g.cell.height > px(0.), "{g:?}");
    let at = |col: f32| {
        point(
            g.origin.x + g.cell.width * (col + 0.5),
            g.origin.y + g.cell.height * 0.5,
        )
    };
    vcx.simulate_mouse_down(at(6.), MouseButton::Left, Modifiers::none());
    vcx.simulate_mouse_move(at(10.), Some(MouseButton::Left), Modifiers::none());
    vcx.simulate_mouse_up(at(10.), MouseButton::Left, Modifiers::none());
    vcx.simulate_keystrokes("cmd-c");
    assert_eq!(
        vcx.read_from_clipboard().and_then(|i| i.text()).as_deref(),
        Some("world")
    );
    // ⌘A selects all (blank rows below are not copied).
    vcx.simulate_keystrokes("cmd-a cmd-c");
    assert_eq!(
        vcx.read_from_clipboard().and_then(|i| i.text()).as_deref(),
        Some("hello world")
    );
}

// ── Against a real daemon ─────────────────────────────────────────────

/// Dials the in-process daemon in `state_dir` (as civet-client's tests).
pub(crate) struct DirConnector {
    pub(crate) state_dir: PathBuf,
    pub(crate) client_id: ClientId,
    pub(crate) used: Mutex<Vec<String>>,
}

impl Connector for DirConnector {
    fn connect<'a>(
        &'a self,
        _target: &'a HostTarget,
        choice: TransportChoice,
        _replace: bool,
        progress: Progress,
    ) -> BoxFuture<'a, Result<Established, CmdError>> {
        Box::pin(async move {
            progress(ProgressStep::Start, None);
            let file = self.state_dir.join("daemon.json");
            let info = loop {
                if let Ok(s) = std::fs::read_to_string(&file)
                    && let Ok(info) = BootstrapInfo::from_json_line(&s)
                {
                    let key = info.session_key.to_hex();
                    let mut used = self.used.lock().unwrap();
                    if !used.contains(&key) {
                        used.push(key);
                        break info;
                    }
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            };
            let cfg = session_config(info.session_key.clone(), self.client_id);
            let sock = self.state_dir.join("civetd.sock");
            let tunnel = Arc::new(StreamDialer {
                factory: move || tokio::net::UnixStream::connect(sock.clone()),
            });
            let addr = std::net::SocketAddr::from(([127, 0, 0, 1], info.udp_port));
            dial(
                cfg,
                choice,
                Some((addr, info.cert_fingerprint)),
                tunnel,
                info.daemon_version.clone(),
                None,
                &progress,
            )
            .await
        })
    }
}

#[gpui::test]
fn a_live_pane_echoes_typing(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    init(cx);
    let dir = tempfile::Builder::new()
        .prefix("cvta")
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
    let (pane, rx) = rt
        .block_on(async move {
            c.hosts
                .connect_host(HostTarget::Local, TransportChoice::Auto)
                .await?;
            let req = SpawnPaneRequest {
                worktree: None,
                cwd: None,
                command: None,
                env: Vec::new(),
                size: TermSize::new(60, 12),
                title: None,
                agent: None,
            };
            let pane = c.hosts.spawn_pane("local", req).await?.id;
            let rx = c.attach("local", pane).await?;
            Ok::<_, CmdError>((pane, rx))
        })
        .unwrap();
    let io = client.pane_io("local", pane);
    let (view, vcx) = cx.add_window_view(|_, cx| {
        let mut t = TerminalView::new(TermSize::new(60, 12), cx);
        t.attach(io, rx, cx);
        t
    });
    vcx.update(|window, cx| {
        let focus = view.read(cx).focus_handle(cx);
        window.focus(&focus, cx);
    });
    vcx.simulate_input("echo gpui-$((40+2))");
    vcx.simulate_keystrokes("enter");
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    loop {
        vcx.run_until_parked();
        let text = vcx.update(|_, cx| view.read(cx).screen.snapshot().screen_text().join("\n"));
        if text.lines().any(|l| l.trim() == "gpui-42") {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "no echo; screen:\n{text}"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
    rt.block_on(async {
        client.hosts.shutdown().await;
        daemon.shutdown("test done").await;
    });
}
