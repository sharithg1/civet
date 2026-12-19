//! `#[gpui::test]`s of the content views: they lay out, highlight off the
//! main thread, route links, and only lay out what is on screen.

use std::cell::RefCell;
use std::rc::Rc;

use civet_proto::GitDiffInfo;
use gpui::{Entity, Render, TestAppContext, VisualTestContext, px, size};

use super::diff_view::{DiffContent, DiffHeader, DiffView};
use super::highlighted_text::HighlightedText;
use super::markdown_view::{LinkAction, MarkdownView};

fn init(cx: &mut TestAppContext) {
    cx.update(|cx| {
        gpui_component::init(cx);
        crate::theme::init(cx);
    });
}

/// `build`'s view in a 900×600 window, drawn once.
fn open<V: Render>(
    cx: &mut TestAppContext,
    build: impl FnOnce(&mut gpui::Context<V>) -> V,
) -> (Entity<V>, &mut VisualTestContext) {
    init(cx);
    let (view, vcx) = cx.add_window_view(|_, cx| build(cx));
    vcx.simulate_resize(size(px(900.), px(600.)));
    draw(vcx);
    (view, vcx)
}

/// Lets background work land, then draws a frame.
fn draw(vcx: &mut VisualTestContext) {
    vcx.run_until_parked();
    vcx.update(|window, cx| {
        window.refresh();
        window.draw(cx).clear(cx);
    });
    vcx.run_until_parked();
}

#[gpui::test]
fn code_lays_out_and_highlights(cx: &mut TestAppContext) {
    let text = "fn main() {\n    println!(\"hi\");\n}\n";
    let (view, vcx) = open(cx, |cx| {
        HighlightedText::new(text, Some("rust"), cx).with_line_numbers(true)
    });
    draw(vcx);
    vcx.read(|cx| {
        let v = view.read(cx);
        assert_eq!(v.line_count(), 3);
        assert!(v.is_highlighted());
    });
    // A language without a grammar stays plain, and that's settled at once.
    let (plain, vcx) = open(cx, |cx| HighlightedText::new("x = 1", Some("haskell"), cx));
    vcx.read(|cx| assert!(!plain.read(cx).is_highlighted()));
}

fn long_diff(lines: usize) -> String {
    let mut s = format!(
        "diff --git a/src/a.rs b/src/a.rs\n--- a/src/a.rs\n+++ b/src/a.rs\n@@ -1,0 +1,{lines} @@\n"
    );
    for i in 0..lines {
        s.push_str(&format!("+    let x{i} = {i};\n"));
    }
    s
}

#[gpui::test]
fn a_long_diff_lays_out_only_what_shows(cx: &mut TestAppContext) {
    let (view, vcx) = open(cx, |cx| {
        DiffView::from_text("src/a.rs", &long_diff(5000), cx)
    });
    let list = vcx.read(|cx| {
        let v = view.read(cx);
        assert_eq!(v.row_count(), 5001);
        assert_eq!(v.message(), None);
        // ~105 k characters: over MAX_HIGHLIGHT_CHARS, so it stays plain.
        assert!(!v.is_highlighted());
        v.list_state().clone()
    });
    assert!(list.bounds_for_item(0).is_some());
    assert!(
        list.bounds_for_item(100).is_none(),
        "far rows aren't laid out"
    );
    assert!(list.bounds_for_item(5000).is_none());
    // Scrolling to the end lays the last row out instead.
    list.scroll_to(gpui::ListOffset {
        item_ix: 4990,
        offset_in_item: px(0.),
    });
    draw(vcx);
    draw(vcx);
    assert!(
        list.bounds_for_item(5000).is_some(),
        "scrolled to {:?}",
        list.logical_scroll_top()
    );
    assert!(list.bounds_for_item(0).is_none());
    assert!(list.logical_scroll_top().item_ix > 4900);
}

#[gpui::test]
fn diff_messages(cx: &mut TestAppContext) {
    let (view, vcx) = open(cx, |cx| {
        DiffView::new(
            DiffHeader::new("logo.png", "Modified"),
            DiffContent::Loading,
            cx,
        )
    });
    let info = |binary, too_large, diff: &str| GitDiffInfo {
        path: "logo.png".into(),
        binary,
        too_large,
        additions: Some(3),
        deletions: Some(1),
        diff: diff.into(),
    };
    let cases = [
        (DiffContent::Loading, "Loading…"),
        (DiffContent::NotConnected, "Not connected."),
        (DiffContent::Error("boom".into()), "boom"),
        (
            DiffContent::Diff(info(true, false, "")),
            "Binary file; there is no text diff to show.",
        ),
        (
            DiffContent::Diff(info(false, true, "")),
            "This diff is too large to show (+3 \u{2212}1 lines).",
        ),
        (DiffContent::Diff(info(false, false, "")), "No changes."),
        (
            DiffContent::Diff(info(
                false,
                false,
                "diff --git a/x b/x\nold mode 100644\nnew mode 100755\n",
            )),
            "old mode 100644 \u{b7} new mode 100755",
        ),
    ];
    for (content, message) in cases {
        view.update_in(vcx, |v, _, cx| v.set_content(content, cx));
        draw(vcx);
        vcx.read(|cx| {
            let (text, _) = view.read(cx).message().expect("a message");
            assert_eq!(text.as_ref(), message);
        });
    }
}

const README: &str = "# Civet\n\nSee [the interfaces](docs/INTERFACES.md#crates), [Usage](#usage), \
[web](https://example.com) and [bad](javascript:alert(1)).\n\n![logo](docs/logo.png)\n\n";

fn long_readme() -> String {
    let mut s = README.to_string();
    for i in 0..200 {
        s.push_str(&format!("Paragraph {i} of filler text.\n\n"));
    }
    s.push_str("## Usage\n\nThe end.\n");
    s
}

#[gpui::test]
fn markdown_routes_links_and_scrolls_to_anchors(cx: &mut TestAppContext) {
    type Opened = Vec<(String, Option<String>)>;
    let opened: Rc<RefCell<Opened>> = Rc::default();
    let webbed: Rc<RefCell<Vec<String>>> = Rc::default();
    let unresolved: Rc<RefCell<Vec<String>>> = Rc::default();
    let (o, w, u) = (opened.clone(), webbed.clone(), unresolved.clone());
    let text = long_readme();
    let (view, vcx) = open(cx, move |cx| {
        MarkdownView::new("README.md", &text, cx)
            .on_open_file(move |path, anchor, _, _| {
                o.borrow_mut()
                    .push((path.to_string(), anchor.map(str::to_string)));
            })
            .on_open_web(move |url, _, _| w.borrow_mut().push(url.to_string()))
            .on_unresolved(move |href, _, _| u.borrow_mut().push(href.to_string()))
    });
    vcx.read(|cx| {
        let anchors: Vec<&str> = view.read(cx).anchors().collect();
        assert_eq!(anchors, ["civet", "usage"]);
    });

    view.update_in(vcx, |v, window, cx| {
        v.follow("docs/INTERFACES.md#crates", window, cx);
        v.follow("https://example.com", window, cx);
        v.follow("javascript:alert(1)", window, cx);
    });
    assert_eq!(
        *opened.borrow(),
        [("docs/INTERFACES.md".to_string(), Some("crates".to_string()))]
    );
    assert_eq!(*webbed.borrow(), ["https://example.com"]);
    assert_eq!(*unresolved.borrow(), ["javascript:alert(1)"]);

    // `#usage` scrolls the heading (at the end) into view.
    let list = vcx.read(|cx| view.read(cx).text_state().read(cx).list_state().clone());
    assert_eq!(list.logical_scroll_top().item_ix, 0);
    view.update_in(vcx, |v, window, cx| v.follow("#usage", window, cx));
    vcx.read(|cx| {
        assert_eq!(
            view.read(cx).last_link(),
            Some(&LinkAction::Anchor("usage".into()))
        );
    });
    for _ in 0..3 {
        draw(vcx);
    }
    assert!(
        list.logical_scroll_top().item_ix > 150,
        "scrolled to {:?}",
        list.logical_scroll_top()
    );
    view.update_in(vcx, |v, _, cx| assert!(!v.scroll_to_anchor("nope", cx)));
}

#[gpui::test]
fn a_short_diff_is_highlighted(cx: &mut TestAppContext) {
    let (view, vcx) = open(cx, |cx| DiffView::from_text("src/a.rs", &long_diff(20), cx));
    vcx.read(|cx| {
        let v = view.read(cx);
        assert_eq!(v.row_count(), 21);
        assert!(v.is_highlighted(), "tokens land off the main thread");
        assert!(v.list_state().bounds_for_item(20).is_some());
    });
}

fn wide_diff(lines: usize) -> String {
    let mut s = format!(
        "diff --git a/src/a.rs b/src/a.rs\n--- a/src/a.rs\n+++ b/src/a.rs\n@@ -1,0 +1,{lines} @@\n"
    );
    for i in 0..lines {
        s.push_str(&format!("+    let x{i} = \"{}\";\n", "a".repeat(400)));
    }
    s
}

/// One trackpad gesture over `at`: a touch, `moves` drags of `delta`, a lift.
fn swipe(
    vcx: &mut VisualTestContext,
    at: gpui::Point<gpui::Pixels>,
    delta: (f32, f32),
    moves: usize,
) {
    use gpui::{Modifiers, ScrollDelta, ScrollEvent, TouchPhase, point};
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
fn a_swipe_scrolls_a_wide_diff_along_one_axis(cx: &mut TestAppContext) {
    let (view, vcx) = open(cx, |cx| {
        DiffView::from_text("src/a.rs", &wide_diff(300), cx)
    });
    let list = vcx.read(|cx| view.read(cx).list_state().clone());
    let at = gpui::point(px(450.), px(300.));
    // Where the rows are: the top row, and how far it's scrolled sideways.
    let place = |vcx: &mut VisualTestContext| {
        draw(vcx);
        let top = list.logical_scroll_top();
        let x = list.bounds_for_item(top.item_ix).expect("drawn").origin.x;
        (top.item_ix, top.offset_in_item, x)
    };
    let (_, _, left) = place(vcx);

    // Straight down: the rows don't slide sideways.
    swipe(vcx, at, (0., -30.), 10);
    let down = place(vcx);
    assert!(down.0 > 5, "scrolled down: {down:?}");
    assert_eq!(down.2, left, "no sideways scroll");

    // Mostly down, drifting sideways: only down.
    swipe(vcx, at, (-4., -30.), 10);
    let further = place(vcx);
    assert!(further.0 > down.0, "scrolled down: {further:?}");
    assert_eq!(further.2, left, "no sideways drift");

    // Mostly sideways, drifting down: only sideways.
    swipe(vcx, at, (-30., -4.), 10);
    let side = place(vcx);
    assert!(side.2 < left - px(100.), "scrolled sideways: {side:?}");
    assert_eq!(
        (side.0, side.1),
        (further.0, further.1),
        "no vertical drift"
    );
}
