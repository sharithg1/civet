//! Trackpad scrolling locked to one axis per gesture, as code editors do:
//! a swipe that starts mostly vertical scrolls only vertically (and the same
//! sideways) until it turns hard, instead of drifting across both axes.
//!
//! GPUI has this built in for `div` scroll containers
//! (`restrict_scroll_to_axis`), but gpui-component's code editor and GPUI's
//! `list` take the raw wheel deltas. [`AxisLock::wrap`] puts a filter in front
//! of a subtree instead: in the capture phase, before anything inside sees
//! the event, it runs the delta through GPUI's [`OngoingScroll`] (the same
//! filter `restrict_scroll_to_axis` uses). An event that needs trimming is
//! stopped and sent again, trimmed, right after this dispatch.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use gpui::{
    Hitbox, HitboxBehavior, InputEvent as _, IntoElement, OngoingScroll, ParentElement as _,
    ScrollDelta, ScrollEvent, Styled as _, Window, canvas, div,
};

/// The per-view state: the current gesture's axis, and whether a trimmed
/// event is being sent again (so the filter lets it through).
#[derive(Clone, Debug, Default)]
pub struct AxisLock {
    gesture: Rc<RefCell<OngoingScroll>>,
    replaying: Rc<Cell<bool>>,
}

impl AxisLock {
    /// `child` (in a full-size flex column) with its trackpad scrolling
    /// locked to one axis per gesture.
    pub fn wrap(&self, child: impl IntoElement) -> impl IntoElement {
        let lock = self.clone();
        div()
            .relative()
            .size_full()
            .flex()
            .flex_col()
            // Painted first, so its capture listener runs before any in
            // `child`; its hitbox doesn't block, and anything drawn over the
            // view that does (a popover) keeps the wheel from it.
            .child(
                canvas(
                    |bounds, window, _| window.insert_hitbox(bounds, HitboxBehavior::Normal),
                    move |_, hitbox, window, _| lock.listen(hitbox, window),
                )
                .absolute()
                .size_full(),
            )
            .child(child)
    }

    fn listen(&self, hitbox: Hitbox, window: &mut Window) {
        let lock = self.clone();
        window.on_mouse_event(move |event: &ScrollEvent, phase, window, cx| {
            if !phase.capture() || lock.replaying.get() || !hitbox.should_handle_scroll(window) {
                return;
            }
            // Line deltas come from a mouse wheel: one axis at a time already.
            let ScrollDelta::Pixels(raw) = event.delta else {
                return;
            };
            let mut delta = raw;
            lock.gesture
                .borrow_mut()
                .filter(&mut delta, event.touch_phase);
            if delta == raw {
                return;
            }
            cx.stop_propagation();
            let mut trimmed = event.clone();
            trimmed.delta = ScrollDelta::Pixels(delta);
            let replaying = lock.replaying.clone();
            window.defer(cx, move |window, cx| {
                replaying.set(true);
                window.dispatch_event(trimmed.to_platform_input(), cx);
                replaying.set(false);
            });
        });
    }
}
