//! Offscreen screenshots of the content views (Markdown preview, a code
//! file, a diff) with the mock backend's fixtures, for comparing with the
//! Tauri app's shots (docs/ui-review). The windows are never shown and the
//! app never activates; frames are drawn with `kit::dev::save_frame`.
//!
//! ```sh
//! CIVET_DEV_BACKGROUND=1 CIVET_STATE_DIR=$(mktemp -d) \
//!   cargo run -p civet-app --features screenshot --example content_shots -- <out dir>
//! ```

use std::path::PathBuf;
use std::time::Duration;

use civet_app::assets::Assets;
use civet_app::logic::highlight::language_for_path;
use civet_app::views::diff_view::DiffView;
use civet_app::views::highlighted_text::HighlightedText;
use civet_app::views::markdown_view::MarkdownView;
use gpui::{
    ActivationPolicy, AnyView, App, AppContext as _, Bounds, WindowBounds, WindowOptions, px, size,
};
use gpui_component::Root;

const README: &str = "# Civet

Terminals and agents on remote hosts, from your Mac. See [the interfaces](docs/INTERFACES.md#crates) and [Usage](#usage).

![Civet logo](docs/logo.png)

## Usage

- Add a project, then open a worktree
- Run `civet handoff` from a pane
  - nested item with **bold** and ~~strike~~

- [x] Markdown preview
- [ ] Editing

> Agents run on the host; the app only draws them.

| Crate | Role |
| --- | --- |
| civetd | daemon |
| civet-proto | wire protocol |

```sh
cargo build --release
```

More at https://github.com.
";

const CONTROL_RS: &str = r#"//! Control RPC.

use serde::{Deserialize, Serialize};

/// A request from the app to civetd.
#[derive(Debug, Serialize, Deserialize)]
pub enum Request {
    Ping { nonce: u64 },
    Open { path: String, cols: u16 },
}

impl Request {
    pub fn name(&self) -> &'static str {
        match self {
            Request::Ping { .. } => "ping",
            Request::Open { .. } => "open",
        }
    }
}
"#;

const CARGO_TOML: &str = "[workspace]\nmembers = [\"crates/*\"]\nresolver = \"3\"\n";

fn session_diff() -> String {
    let path = "crates/civet-transport/src/session.rs";
    let n = 9;
    let mut lines = vec![
        format!("diff --git a/{path} b/{path}"),
        "index 3a4b5c6..7d8e9f0 100644".into(),
        format!("--- a/{path}"),
        format!("+++ b/{path}"),
        format!("@@ -40,7 +40,{} @@ impl Session {{", 5 + n),
        "     pub async fn resume(&mut self) -> Result<(), Error> {".into(),
        "-        let token = self.token.clone();".into(),
        "-        self.reconnect(token).await".into(),
        "+        let token = self.token.clone().ok_or(Error::NoToken)?;".into(),
        "+        self.reconnect(token).await?;".into(),
    ];
    for i in 2..n {
        lines.push(format!("+    self.replay({i}).await?;"));
    }
    lines.extend([
        "+        Ok(())".to_string(),
        "     }".into(),
        " ".into(),
        "     fn on_path_change(&mut self) {".into(),
        String::new(),
    ]);
    lines.join("\n")
}

fn open(
    name: &'static str,
    (w, h): (f32, f32),
    build: impl FnOnce(&mut gpui::Window, &mut App) -> AnyView + 'static,
    out: PathBuf,
    cx: &mut App,
) {
    let options = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(Bounds::centered(
            None,
            size(px(w), px(h)),
            cx,
        ))),
        focus: false,
        show: false,
        ..Default::default()
    };
    let handle = cx
        .open_window(options, |window, cx| {
            let view = build(window, cx);
            cx.new(|cx| Root::new(view, window, cx))
        })
        .expect("open window");
    cx.spawn(async move |cx| {
        cx.background_executor()
            .timer(Duration::from_millis(1500))
            .await;
        let path = out.join(name);
        let result = cx.update_window(handle.into(), |_, window, cx| {
            kit::dev::save_frame(window, cx, &path)
        });
        match result {
            Ok(Ok(())) => eprintln!("wrote {}", path.display()),
            Ok(Err(err)) => eprintln!("{name}: {err:#}"),
            Err(err) => eprintln!("{name}: window gone: {err:#}"),
        }
    })
    .detach();
}

fn main() {
    let out = PathBuf::from(std::env::args().nth(1).unwrap_or_else(|| ".".into()));
    gpui_platform::application()
        .with_assets(Assets::default())
        .run(move |cx: &mut App| {
            cx.set_activation_policy(ActivationPolicy::Accessory);
            gpui_component::init(cx);
            kit::assets::load_fonts(cx).ok();
            civet_app::theme::init(cx);
            open(
                "20-markdown-preview.png",
                (900., 820.),
                |_, cx| {
                    cx.new(|cx| MarkdownView::new("README.md", README, cx))
                        .into()
                },
                out.clone(),
                cx,
            );
            open(
                "22-code-file.png",
                (900., 400.),
                |_, cx| {
                    cx.new(|cx| {
                        HighlightedText::new(CARGO_TOML, language_for_path("Cargo.toml"), cx)
                            .with_line_numbers(true)
                    })
                    .into()
                },
                out.clone(),
                cx,
            );
            open(
                "x-code-rust.png",
                (900., 520.),
                |_, cx| {
                    cx.new(|cx| {
                        HighlightedText::new(CONTROL_RS, language_for_path("control.rs"), cx)
                            .with_line_numbers(true)
                    })
                    .into()
                },
                out.clone(),
                cx,
            );
            open(
                "27-diff.png",
                (900., 520.),
                |_, cx| {
                    cx.new(|cx| {
                        DiffView::from_text(
                            "crates/civet-transport/src/session.rs",
                            &session_diff(),
                            cx,
                        )
                        .on_reload(|_, _| {})
                        .on_copy_path(|_, _| {})
                    })
                    .into()
                },
                out.clone(),
                cx,
            );
            cx.spawn(async move |cx| {
                cx.background_executor()
                    .timer(Duration::from_millis(2500))
                    .await;
                cx.update(|cx| cx.quit());
            })
            .detach();
        });
}
