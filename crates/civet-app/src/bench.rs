//! Phase 0 renderer benchmark (feature `screenshot`, `CIVET_DEV_BENCH=out.md`):
//! the payloads of the xterm.js baseline (docs/GPUI-PORT.md, "Measurements")
//! applied to a [`TerminalView`] as channel records, each followed by a
//! forced draw of the window, timing the parse (records → civet-term
//! mirror) and the frame (layout + prepaint + paint on the CPU; GPU work and
//! the wait for the display's next refresh are not included). Writes a
//! markdown table and quits. Runs hidden like every dev run.

use std::fmt::Write as _;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use civet_client::records::{RecordHeader, RecordKind, encode};
use gpui::{AnyWindowHandle, App, AppContext as _, AsyncApp, Entity};

use crate::terminal::TerminalView;

const COLS: u16 = 160;
const ROWS: u16 = 44;

fn record(state: u64, payload: &[u8]) -> Vec<u8> {
    let mut h = RecordHeader::new(RecordKind::Screen);
    (h.cols, h.rows, h.state) = (COLS, ROWS, state);
    encode(&h, payload)
}

/// P2: a full screen of coloured words (`variant` shifts every colour).
fn full_screen(variant: usize) -> Vec<u8> {
    let mut s = String::from("\x1b[H");
    for r in 0..usize::from(ROWS) {
        let words: Vec<String> = (0..16)
            .map(|w| format!("\x1b[3{}mword{:05}", (r + w + variant) % 8, r * 16 + w))
            .collect();
        s.push_str(&words.join(" "));
        s.push_str("\x1b[0m");
        if r + 1 < usize::from(ROWS) {
            s.push_str("\r\n");
        }
    }
    s.into_bytes()
}

#[derive(Default)]
struct Series(Vec<f64>);

impl Series {
    fn push(&mut self, d: Duration) {
        self.0.push(d.as_secs_f64() * 1000.);
    }
    fn row(&self, name: &str) -> String {
        let mut s = self.0.clone();
        s.sort_by(f64::total_cmp);
        if s.is_empty() {
            return format!("| {name} | – | – | – | 0 |\n");
        }
        let at = |q: f64| s[((s.len() - 1) as f64 * q).round() as usize];
        format!(
            "| {name} | {:.3} | {:.3} | {:.3} | {} |\n",
            at(0.5),
            at(0.95),
            s[s.len() - 1],
            s.len()
        )
    }
}

/// Apply `msg`, then draw a frame; returns (parse, frame).
fn step(
    view: &Entity<TerminalView>,
    window: AnyWindowHandle,
    msg: &[u8],
    cx: &mut AsyncApp,
) -> (Duration, Duration) {
    let t0 = Instant::now();
    cx.update(|cx: &mut App| {
        view.update(cx, |v, cx| v.on_message(msg, t0, cx));
    });
    let t1 = Instant::now();
    let _ = cx.update_window(window, |_, window, cx| {
        window.draw(cx).clear(cx);
    });
    (t1 - t0, t1.elapsed())
}

/// Runs the benchmark on `view` in `window`, writes `out`, quits.
pub fn run(view: Entity<TerminalView>, window: AnyWindowHandle, out: PathBuf, cx: &mut App) {
    cx.spawn(async move |cx| {
        cx.background_executor()
            .timer(Duration::from_millis(500))
            .await;
        let mut state = 1u64;
        let mut next = || {
            state += 1;
            state
        };
        cx.update(|cx| view.read(cx).stats.reset());
        // Warm up: size, fonts, glyph atlas.
        for v in 0..3 {
            step(&view, window, &record(next(), &full_screen(v)), cx);
        }
        step(&view, window, &record(next(), b"\x1b[2J\x1b[H$ "), cx);

        let (mut p1_parse, mut p1_frame, mut p1_total) =
            (Series::default(), Series::default(), Series::default());
        for i in 0..200 {
            let payload: &[u8] = if i % 2 == 0 { b"a" } else { b"\x08 \x08" };
            let t = Instant::now();
            let (p, f) = step(&view, window, &record(next(), payload), cx);
            p1_total.push(t.elapsed());
            p1_parse.push(p);
            p1_frame.push(f);
        }

        let (mut p2_parse, mut p2_frame, mut p2_total) =
            (Series::default(), Series::default(), Series::default());
        for i in 0..30 {
            let t = Instant::now();
            let (p, f) = step(&view, window, &record(next(), &full_screen(i % 2)), cx);
            p2_total.push(t.elapsed());
            p2_parse.push(p);
            p2_frame.push(f);
        }

        // P3: 10 000 lines in 64 KiB chunks, a frame after each chunk.
        let mut flood = Vec::new();
        for i in 0..10_000 {
            let _ = write!(
                &mut StringSink(&mut flood),
                "line {i} lorem ipsum dolor sit amet consectetur adipiscing elit\r\n"
            );
        }
        let t = Instant::now();
        let (mut p3_parse, mut p3_frame) = (Duration::ZERO, Duration::ZERO);
        for chunk in flood.chunks(64 * 1024) {
            let (p, f) = step(&view, window, &record(next(), chunk), cx);
            p3_parse += p;
            p3_frame += f;
        }
        let p3 = t.elapsed();

        let prepaints = cx.update(|cx| view.read(cx).stats.summary()[0]);
        let mut md = String::new();
        let _ = writeln!(
            md,
            "Terminal element prepaints during the run: {} (p50 {} µs, p95 {} µs); \
             expected one per step ({} steps).\n",
            prepaints.3,
            prepaints.0,
            prepaints.1,
            3 + 1 + 200 + 30 + flood.chunks(64 * 1024).count()
        );
        md.push_str("| Series (ms) | p50 | p95 | max | n |\n|---|---|---|---|---|\n");
        md.push_str(&p1_parse.row("P1 keystroke echo: parse"));
        md.push_str(&p1_frame.row("P1 keystroke echo: frame"));
        md.push_str(&p1_total.row("P1 keystroke echo: parse + frame"));
        md.push_str(&p2_parse.row("P2 full-screen repaint: parse"));
        md.push_str(&p2_frame.row("P2 full-screen repaint: frame"));
        md.push_str(&p2_total.row("P2 full-screen repaint: parse + frame"));
        let _ = writeln!(
            md,
            "\nP3 scroll flood (10 000 lines, 64 KiB chunks, a frame per chunk): \
             {:.1} ms total ({:.1} ms parse, {:.1} ms frames), {:.0} lines/s",
            p3.as_secs_f64() * 1000.,
            p3_parse.as_secs_f64() * 1000.,
            p3_frame.as_secs_f64() * 1000.,
            10_000. / p3.as_secs_f64()
        );
        if let Err(e) = std::fs::write(&out, &md) {
            tracing::error!(error = %e, "bench results not written");
        }
        tracing::info!("bench results:\n{md}");
        cx.update(|cx| cx.quit());
    })
    .detach();
}

/// `fmt::Write` into a byte buffer.
struct StringSink<'a>(&'a mut Vec<u8>);

impl std::fmt::Write for StringSink<'_> {
    fn write_str(&mut self, s: &str) -> std::fmt::Result {
        self.0.extend_from_slice(s.as_bytes());
        Ok(())
    }
}
