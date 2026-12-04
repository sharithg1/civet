//! Renders the terminal pane's review screenshots offscreen (feature
//! `screenshot`): one hidden window per shot, never shown or focused, each
//! holding `TerminalPane`s fed with the Tauri mock backend's output through a
//! `RecordingIo`, drawn with `kit::dev::save_frame`. Names match the Tauri
//! references in docs/ui-review/tauri/screenshots; only the pane area (the
//! part this agent owns) is drawn, not the app chrome around it.
//!
//! ```sh
//! CIVET_DEV_BACKGROUND=1 CIVET_STATE_DIR=<scratch> \
//!   cargo run -p civet-app --features screenshot --example terminal_shots -- <out dir>
//! ```

#[cfg(not(feature = "screenshot"))]
fn main() {
    eprintln!("terminal_shots needs --features screenshot");
}

#[cfg(feature = "screenshot")]
fn main() {
    shots::run();
}

#[cfg(feature = "screenshot")]
mod shots {
    use std::path::PathBuf;
    use std::rc::Rc;
    use std::sync::Arc;
    use std::time::Duration;

    use civet_app::client::{self, Client};
    use civet_app::terminal::TerminalPane;
    use civet_app::terminal::io::{PaneIo, RecordingIo};
    use civet_app::terminal::search::FindAction;
    use civet_app::theme::ActivePalette as _;
    use civet_client::events::ScrollbackPageView;
    use civet_client::records::{RecordHeader, RecordKind, encode, flags};
    use civet_proto::{AgentStatus, PaneId, PaneInfo, ScrollbackQuery, TermSize};
    use futures::channel::mpsc;
    use gpui::prelude::*;
    use gpui::{
        ActivationPolicy, AnyWindowHandle, App, AsyncApp, Bounds, Entity, Window, WindowBounds,
        WindowOptions, div, point, px, size,
    };
    use gpui_component::Root;

    /// The pane area of the 1400×900 Tauri references.
    const AREA: (f32, f32) = (781., 829.);
    /// The live pane's history starts here; older lines come from paging.
    const LOCAL_FROM: u64 = 2900;
    const LOCAL_TO: u64 = 3000;

    #[derive(Clone, Copy)]
    enum Tail {
        Shell,
        Claude,
        Codex,
    }

    struct Shot {
        name: &'static str,
        panes: usize,
        tail: Tail,
        find: Option<&'static str>,
        history: bool,
    }

    const SHOTS: &[Shot] = &[
        Shot {
            name: "10-agent-tab",
            panes: 1,
            tail: Tail::Claude,
            find: None,
            history: false,
        },
        Shot {
            name: "12-terminal-tab",
            panes: 1,
            tail: Tail::Shell,
            find: None,
            history: false,
        },
        Shot {
            name: "13-terminal-find",
            panes: 1,
            tail: Tail::Shell,
            find: Some("older"),
            history: false,
        },
        Shot {
            name: "14-split-panes",
            panes: 2,
            tail: Tail::Shell,
            find: None,
            history: false,
        },
        Shot {
            name: "15-codex-tab",
            panes: 1,
            tail: Tail::Codex,
            find: None,
            history: false,
        },
        Shot {
            name: "16-terminal-history",
            panes: 1,
            tail: Tail::Claude,
            find: None,
            history: true,
        },
        Shot {
            name: "36-terminal-only-worktree",
            panes: 1,
            tail: Tail::Shell,
            find: None,
            history: false,
        },
    ];

    fn old_line(i: u64) -> String {
        format!("\x1b[2m{i:>4}\x1b[0m older output from before you attached (line {i})")
    }

    const PROMPT: &str =
        "\x1b[32mdev@devbox\x1b[0m:\x1b[34m~/src/civet-worktrees/quic-resume\x1b[0m$ ";

    fn tail(t: Tail) -> String {
        match t {
            Tail::Shell => format!(
                "\x1b[1mCivet mock shell\x1b[0m \u{2014} type \x1b[33mhelp\x1b[0m for commands.\r\n{PROMPT}"
            ),
            Tail::Claude | Tail::Codex => {
                let head = match t {
                    Tail::Codex => "\x1b[36m\u{25c6} codex (mock agent)\x1b[0m",
                    _ => "\x1b[35m* claude (mock agent)\x1b[0m",
                };
                let steps = [
                    "editing resume token handling",
                    "checking reconnect timings",
                    "reading crates/civet-transport/src/session.rs",
                    "running cargo test -p civet-transport",
                    "running cargo test -p civet-transport",
                    "reading crates/civet-transport/src/session.rs",
                ];
                let mut s = format!(
                    "{head}\r\n  Working on: Implement QUIC resume\r\n  This is the Civet mock backend; the agent \"finishes\" in ~12 s.\r\n\r\n{PROMPT}  \x1b[2m\u{2026} writing property tests\x1b[0m\r\n"
                );
                for step in steps {
                    s.push_str(&format!("  \x1b[2m\u{2026} {step}\x1b[0m\r\n"));
                }
                s.push_str(&format!(
                    "\r\n\x1b[32m\u{2713} Done.\x1b[0m All tasks complete.\r\n{PROMPT}"
                ));
                s
            }
        }
    }

    /// A Full record replaying lines LOCAL_FROM..LOCAL_TO, then `t`.
    fn full_record(t: Tail, size: TermSize) -> Vec<u8> {
        let mut vt = String::new();
        for i in LOCAL_FROM..LOCAL_TO {
            vt.push_str(&old_line(i));
            vt.push_str("\r\n");
        }
        vt.push_str(&tail(t));
        let lines = vt.matches("\r\n").count() as u64 + 1;
        let mut h = RecordHeader::new(RecordKind::Screen);
        (h.cols, h.rows, h.state) = (size.cols, size.rows, 2);
        h.flags = flags::FULL;
        h.history_start = LOCAL_FROM;
        h.history_lines = LOCAL_FROM + lines.saturating_sub(u64::from(size.rows));
        encode(&h, vt.as_bytes())
    }

    /// The daemon's scrollback: lines 0.. in the same format.
    fn scrollback(q: &ScrollbackQuery) -> Result<ScrollbackPageView, String> {
        let (start, end) = match *q {
            ScrollbackQuery::Before { end, limit } => {
                let end = end.unwrap_or(LOCAL_FROM);
                (end.saturating_sub(u64::from(limit)), end)
            }
            ScrollbackQuery::Range { start, end } => (start, end),
        };
        let lines: Vec<String> = (start..end).map(old_line).collect();
        Ok(ScrollbackPageView {
            start,
            oldest_available: 0,
            end_available: LOCAL_TO,
            wrapped: vec![false; lines.len()],
            lines,
        })
    }

    /// The panes of a shot side by side (a tab's split).
    struct Stage {
        panes: Vec<Entity<TerminalPane>>,
    }

    impl Render for Stage {
        fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            let p = cx.palette();
            let (bg, border) = (p.background, p.border);
            let mut row = div().size_full().flex().bg(bg);
            for (i, pane) in self.panes.iter().enumerate() {
                row = row.child(
                    div()
                        .flex_1()
                        .min_w(px(0.))
                        .h_full()
                        .when(i > 0, |d| d.border_l_1().border_color(border))
                        .child(pane.clone()),
                );
            }
            row
        }
    }

    struct Live {
        pane: Entity<TerminalPane>,
        io: Rc<RecordingIo>,
        tx: mpsc::UnboundedSender<Vec<u8>>,
        /// The size of the last screen sent.
        sent: std::cell::Cell<Option<TermSize>>,
    }

    /// Answer each pane's latest resize (or its fit) with the screen at that
    /// size, as the daemon would.
    fn answer_resizes(lives: &[Live], tail: Tail, cx: &mut AsyncApp) {
        for live in lives {
            let size = live.io.resizes.borrow().last().copied().unwrap_or_else(|| {
                cx.update(|cx| {
                    let g = live.pane.read(cx).terminal().read(cx).geometry();
                    TermSize::new(g.fit_cols, g.fit_rows)
                })
            });
            if live.sent.get() != Some(size) {
                live.sent.set(Some(size));
                let _ = live.tx.unbounded_send(full_record(tail, size));
            }
        }
    }

    fn draw(window: AnyWindowHandle, cx: &mut AsyncApp) {
        let _ = cx.update_window(window, |_, window, cx| {
            window.refresh();
            window.draw(cx).clear(cx);
        });
    }

    async fn settle(window: AnyWindowHandle, cx: &mut AsyncApp, ms: u64) {
        for _ in 0..3 {
            cx.background_executor()
                .timer(Duration::from_millis(ms))
                .await;
            draw(window, cx);
        }
    }

    fn info(id: u64, title: &str) -> PaneInfo {
        PaneInfo {
            id: PaneId(id),
            worktree: None,
            cwd: "/home/dev/src/civet-worktrees/quic-resume".into(),
            command: vec!["bash".into(), "-l".into()],
            title: title.into(),
            size: TermSize::new(80, 24),
            agent: None,
            status: AgentStatus::default(),
            exit_code: None,
            exited: false,
            created_at_ms: 0,
            state: 2,
        }
    }

    fn open(
        client: &Client,
        shot: &Shot,
        cx: &mut App,
    ) -> anyhow::Result<(AnyWindowHandle, Vec<Live>)> {
        let (w, h) = AREA;
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(Bounds {
                origin: point(px(0.), px(0.)),
                size: size(px(w), px(h)),
            })),
            focus: false,
            show: false,
            ..Default::default()
        };
        let mut lives = Vec::new();
        let handle = cx.open_window(options, |window, cx| {
            for n in 0..shot.panes {
                let io = Rc::new(RecordingIo::default());
                *io.scrollback.borrow_mut() = Some(Box::new(scrollback));
                let (tx, rx) = mpsc::unbounded();
                let dyn_io: Rc<dyn PaneIo> = io.clone();
                let client = client.clone();
                let pane = cx.new(|cx| {
                    let mut p = TerminalPane::detached(
                        client,
                        "devbox".into(),
                        PaneId(n as u64 + 1),
                        window,
                        cx,
                    );
                    p.terminal().update(cx, |t, cx| t.attach(dyn_io, rx, cx));
                    p.set_host_connected(true, cx);
                    p.set_focused(n == 0, cx);
                    if shot.panes > 1 {
                        p.set_multi_pane(true, cx);
                        p.set_info(info(n as u64 + 1, "shell"), cx);
                    }
                    p
                });
                lives.push(Live {
                    pane,
                    io,
                    tx,
                    sent: std::cell::Cell::new(None),
                });
            }
            let panes = lives.iter().map(|l| l.pane.clone()).collect();
            let stage = cx.new(|_| Stage { panes });
            cx.new(|cx| Root::new(stage, window, cx))
        })?;
        Ok((handle.into(), lives))
    }

    async fn take(client: Client, shot: &Shot, out: PathBuf, cx: &mut AsyncApp) {
        let opened = cx.update(|cx| open(&client, shot, cx));
        let (window, lives) = match opened {
            Ok(v) => v,
            Err(e) => {
                eprintln!("{}: {e:#}", shot.name);
                return;
            }
        };
        // Fit, then answer each pane's resize with the screen at that size.
        settle(window, cx, 50).await;
        answer_resizes(&lives, shot.tail, cx);
        settle(window, cx, 50).await;
        let first = &lives[0];
        if let Some(query) = shot.find {
            let pane = first.pane.clone();
            let _ = cx.update_window(window, |_, window, cx| {
                pane.update(cx, |p, cx| p.find_shortcut(FindAction::Open, window, cx));
                let bar = pane.read(cx).find_bar().clone();
                bar.update(cx, |f, cx| f.set_query(query, window, cx));
            });
            settle(window, cx, 50).await;
        }
        if shot.history {
            cx.update(|cx| first.pane.update(cx, |p, cx| p.toggle_history(cx)));
            settle(window, cx, 50).await;
            for _ in 0..12 {
                let done = cx.update(|cx| {
                    let t = first.pane.read(cx).terminal().clone();
                    t.update(cx, |t, cx| t.load_older_history(cx));
                    t.read(cx).history_exhausted()
                });
                settle(window, cx, 20).await;
                if done {
                    break;
                }
            }
        }
        // The live pane shrank under the history: the daemon's answer.
        answer_resizes(&lives, shot.tail, cx);
        settle(window, cx, 100).await;
        let path = out.join(format!("{}.png", shot.name));
        // The window stays (hidden) until the run quits: `app::init` quits
        // when the last window closes.
        let r = cx.update_window(window, |_, window, cx| {
            kit::dev::save_frame(window, cx, &path)
        });
        match r {
            Ok(Ok(())) => println!("wrote {}", path.display()),
            Ok(Err(e)) => eprintln!("{}: {e:#}", shot.name),
            Err(e) => eprintln!("{}: window gone: {e:#}", shot.name),
        }
    }

    pub fn run() {
        let out: PathBuf = std::env::args_os()
            .nth(1)
            .map_or_else(|| PathBuf::from("."), PathBuf::from);
        std::fs::create_dir_all(&out).expect("out dir");
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .enable_all()
            .build()
            .expect("tokio runtime");
        let handle = rt.handle().clone();
        gpui_platform::application()
            .with_assets(civet_app::assets::Assets::default())
            .run(move |cx: &mut App| {
                civet_app::app::init(cx);
                cx.set_activation_policy(ActivationPolicy::Accessory);
                let state_dir = client::state_dir();
                let connector = Arc::new(Client::ssh_connector(&state_dir, None));
                let (client, _events) = Client::new(handle.clone(), connector, Default::default());
                cx.spawn(async move |cx| {
                    for shot in SHOTS {
                        take(client.clone(), shot, out.clone(), cx).await;
                    }
                    cx.update(|cx| cx.quit());
                })
                .detach();
            });
        drop(rt);
    }
}
