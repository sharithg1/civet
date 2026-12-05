//! SplitLayout.tsx: a tab's pane split tree. Each split is a flex row or
//! column sized by its ratio, with a 6 px divider between (a 1 px line,
//! 2 px and blue on hover / while dragged; Orca's `.pane-divider`).
//! Dragging sets the ratio from the pointer's place in the split's bounds.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

use gpui::prelude::*;
use gpui::{
    AnyElement, App, Bounds, Entity, MouseButton, Pixels, Point, SharedString, canvas, div, px,
};

use crate::logic::pane_tree::{NodePath, PaneNode, Side, SplitDirection};
use crate::terminal::TerminalPane;
use crate::theme::ActivePalette as _;

/// The divider's hit area (`DIVIDER_HIT_PX`).
pub const DIVIDER_HIT_PX: f32 = 6.;

/// A divider being dragged.
#[derive(Debug, Clone, PartialEq)]
pub struct DividerDrag {
    pub path: NodePath,
    /// Side by side (a vertical line).
    pub vertical: bool,
    /// The split's bounds at the press.
    pub bounds: Bounds<Pixels>,
}

impl DividerDrag {
    /// The ratio for a pointer at `pos` (clamped by the tree).
    pub fn ratio_at(&self, pos: Point<Pixels>) -> f32 {
        let b = self.bounds;
        let r = if self.vertical {
            (pos.x - b.origin.x) / b.size.width
        } else {
            (pos.y - b.origin.y) / b.size.height
        };
        if r.is_finite() { r } else { 0.5 }
    }
}

/// Split bounds by path, measured each frame (for starting a drag).
pub type SplitBounds = Rc<RefCell<HashMap<NodePath, Bounds<Pixels>>>>;

/// Pressing a divider.
pub type OnDividerDown = Rc<dyn Fn(DividerDrag, &mut gpui::Window, &mut App)>;
/// Pressing inside a pane.
pub type OnPaneDown = Rc<dyn Fn(civet_proto::PaneId, &mut gpui::Window, &mut App)>;

/// What a split layout needs from its owner.
pub struct SplitCtx<'a> {
    pub panes: &'a HashMap<civet_proto::PaneId, Entity<TerminalPane>>,
    pub bounds: SplitBounds,
    pub dragging: Option<&'a NodePath>,
    /// Pressing a divider.
    pub on_divider_down: OnDividerDown,
    /// Pressing inside a pane (focuses it).
    pub on_pane_down: OnPaneDown,
    pub tab_id: u64,
}

impl std::fmt::Debug for SplitCtx<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SplitCtx")
            .field("panes", &self.panes.len())
            .field("tab_id", &self.tab_id)
            .finish_non_exhaustive()
    }
}

/// The element for `node` at `path`.
pub fn split_layout(node: &PaneNode, path: NodePath, cx: &SplitCtx<'_>, app: &App) -> AnyElement {
    match node {
        PaneNode::Leaf(pane) => {
            let pane = *pane;
            let down = cx.on_pane_down.clone();
            let mut el = div()
                .id(SharedString::from(format!("pane-{}-{}", cx.tab_id, pane.0)))
                .size_full()
                .min_w_0()
                .min_h_0()
                .on_mouse_down(MouseButton::Left, move |_, window, app| {
                    down(pane, window, app)
                });
            if let Some(view) = cx.panes.get(&pane) {
                el = el.child(view.clone());
            }
            el.into_any_element()
        }
        PaneNode::Split { dir, ratio, a, b } => {
            let vertical = *dir == SplitDirection::Row;
            let p = app.palette();
            let dragging = cx.dragging == Some(&path);
            let (line, strong) = (p.split_divider, p.split_divider_strong);
            let mut path_a = path.clone();
            path_a.push(Side::A);
            let mut path_b = path.clone();
            path_b.push(Side::B);
            let bounds = cx.bounds.clone();
            let measure_path = path.clone();
            let down = cx.on_divider_down.clone();
            let down_path = path.clone();
            let down_bounds = cx.bounds.clone();
            let thin = div().absolute().rounded(px(1.));
            let thin = if vertical {
                thin.top_0().bottom_0().left(px(2.5)).w(px(1.))
            } else {
                thin.left_0().right_0().top(px(2.5)).h(px(1.))
            };
            let group = SharedString::from(format!("divider-{}-{:?}", cx.tab_id, path));
            let divider = div()
                .id(group.clone())
                .group(group.clone())
                .relative()
                .flex_none()
                .when(vertical, |d| {
                    d.w(px(DIVIDER_HIT_PX)).h_full().cursor_col_resize()
                })
                .when(!vertical, |d| {
                    d.h(px(DIVIDER_HIT_PX)).w_full().cursor_row_resize()
                })
                .on_mouse_down(MouseButton::Left, move |_, window, app| {
                    app.stop_propagation();
                    window.prevent_default();
                    let Some(b) = down_bounds.borrow().get(&down_path).copied() else {
                        return;
                    };
                    down(
                        DividerDrag {
                            path: down_path.clone(),
                            vertical,
                            bounds: b,
                        },
                        window,
                        app,
                    );
                })
                .child(if dragging {
                    let t = thin.bg(strong);
                    if vertical {
                        t.left(px(2.)).w(px(2.))
                    } else {
                        t.top(px(2.)).h(px(2.))
                    }
                } else {
                    let g = group.clone();
                    thin.bg(line).group_hover(g, move |s| {
                        let s = s.bg(strong);
                        if vertical {
                            s.left(px(2.)).w(px(2.))
                        } else {
                            s.top(px(2.)).h(px(2.))
                        }
                    })
                });
            let flex_child = |el: AnyElement, grow: f32| {
                div()
                    .min_w_0()
                    .min_h_0()
                    .flex_grow(grow)
                    .flex_basis(px(0.))
                    .flex_shrink(1.)
                    .flex()
                    .child(el)
            };
            div()
                .relative()
                .size_full()
                .min_w_0()
                .min_h_0()
                .flex()
                .when(vertical, |d| d.flex_row())
                .when(!vertical, |d| d.flex_col())
                .child(
                    canvas(
                        move |b, _, _| {
                            bounds.borrow_mut().insert(measure_path.clone(), b);
                        },
                        |_, _, _, _| {},
                    )
                    .absolute()
                    .size_full(),
                )
                .child(flex_child(split_layout(a, path_a, cx, app), *ratio))
                .child(divider)
                .child(flex_child(split_layout(b, path_b, cx, app), 1. - *ratio))
                .into_any_element()
        }
    }
}
