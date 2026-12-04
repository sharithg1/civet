//! layout/pane-tree.ts: the split tree of the panes in a tab. Immutable in
//! the TS; here the functions take a tree and return a new one (cheap:
//! trees have a handful of leaves), so the store keeps the TS's semantics
//! (`remove_leaf` of a missing pane returns an equal tree).

use civet_proto::PaneId;

/// Side by side (`Row`, a vertical divider) or stacked (`Column`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SplitDirection {
    Row,
    Column,
}

/// A leaf (one pane) or a split of two subtrees.
#[derive(Debug, Clone, PartialEq)]
pub enum PaneNode {
    Leaf(PaneId),
    Split {
        dir: SplitDirection,
        /// The share of `a`, [`MIN_RATIO`]..=[`MAX_RATIO`].
        ratio: f32,
        a: Box<PaneNode>,
        b: Box<PaneNode>,
    },
}

pub const MIN_RATIO: f32 = 0.1;
pub const MAX_RATIO: f32 = 0.9;

/// Which child of a split (`'a' | 'b'`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Side {
    A,
    B,
}

/// The path from the root to a split node.
pub type NodePath = Vec<Side>;

pub fn leaf(pane: PaneId) -> PaneNode {
    PaneNode::Leaf(pane)
}

impl PaneNode {
    /// Every pane, in reading order.
    pub fn leaves(&self) -> Vec<PaneId> {
        let mut out = Vec::new();
        self.collect(&mut out);
        out
    }

    fn collect(&self, out: &mut Vec<PaneId>) {
        match self {
            PaneNode::Leaf(p) => out.push(*p),
            PaneNode::Split { a, b, .. } => {
                a.collect(out);
                b.collect(out);
            }
        }
    }

    pub fn contains(&self, pane: PaneId) -> bool {
        match self {
            PaneNode::Leaf(p) => *p == pane,
            PaneNode::Split { a, b, .. } => a.contains(pane) || b.contains(pane),
        }
    }
}

/// Replaces the `target` leaf with a split of `[target, new_pane]` (the new
/// pane right of / below it).
pub fn split_leaf(
    node: &PaneNode,
    target: PaneId,
    new_pane: PaneId,
    dir: SplitDirection,
) -> PaneNode {
    match node {
        PaneNode::Leaf(p) if *p == target => PaneNode::Split {
            dir,
            ratio: 0.5,
            a: Box::new(node.clone()),
            b: Box::new(leaf(new_pane)),
        },
        PaneNode::Leaf(_) => node.clone(),
        PaneNode::Split {
            dir: d,
            ratio,
            a,
            b,
        } => PaneNode::Split {
            dir: *d,
            ratio: *ratio,
            a: Box::new(split_leaf(a, target, new_pane, dir)),
            b: Box::new(split_leaf(b, target, new_pane, dir)),
        },
    }
}

/// Removes a leaf; its sibling takes the parent's place. None when the tree
/// is now empty.
pub fn remove_leaf(node: &PaneNode, pane: PaneId) -> Option<PaneNode> {
    match node {
        PaneNode::Leaf(p) => (*p != pane).then(|| node.clone()),
        PaneNode::Split { dir, ratio, a, b } => {
            match (remove_leaf(a, pane), remove_leaf(b, pane)) {
                (None, b) => b,
                (a, None) => a,
                (Some(a), Some(b)) => Some(PaneNode::Split {
                    dir: *dir,
                    ratio: *ratio,
                    a: Box::new(a),
                    b: Box::new(b),
                }),
            }
        }
    }
}

/// Sets the ratio of the split at `path` (clamped).
pub fn set_ratio(node: &PaneNode, path: &[Side], ratio: f32) -> PaneNode {
    match node {
        PaneNode::Leaf(_) => node.clone(),
        PaneNode::Split {
            dir,
            ratio: r,
            a,
            b,
        } => match path.split_first() {
            None => PaneNode::Split {
                dir: *dir,
                ratio: if ratio.is_finite() {
                    ratio.clamp(MIN_RATIO, MAX_RATIO)
                } else {
                    *r
                },
                a: a.clone(),
                b: b.clone(),
            },
            Some((Side::A, rest)) => PaneNode::Split {
                dir: *dir,
                ratio: *r,
                a: Box::new(set_ratio(a, rest, ratio)),
                b: b.clone(),
            },
            Some((Side::B, rest)) => PaneNode::Split {
                dir: *dir,
                ratio: *r,
                a: a.clone(),
                b: Box::new(set_ratio(b, rest, ratio)),
            },
        },
    }
}

/// The neighbouring leaf in reading order (for focus moves after a close).
pub fn sibling_leaf(node: &PaneNode, pane: PaneId) -> Option<PaneId> {
    let all = node.leaves();
    let i = all.iter().position(|p| *p == pane)?;
    all.get(i + 1)
        .or_else(|| i.checked_sub(1).and_then(|j| all.get(j)))
        .copied()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(n: u64) -> PaneId {
        PaneId(n)
    }

    #[test]
    fn splits_lists_and_removes_leaves() {
        let mut t = leaf(p(1));
        t = split_leaf(&t, p(1), p(2), SplitDirection::Row);
        t = split_leaf(&t, p(2), p(3), SplitDirection::Column);
        assert_eq!(t.leaves(), vec![p(1), p(2), p(3)]);
        assert_eq!(sibling_leaf(&t, p(2)), Some(p(3)));
        let r = remove_leaf(&t, p(2)).unwrap();
        assert_eq!(r.leaves(), vec![p(1), p(3)]);
        assert!(matches!(
            r,
            PaneNode::Split {
                dir: SplitDirection::Row,
                ..
            }
        ));
        assert_eq!(remove_leaf(&leaf(p(1)), p(1)), None);
        assert_eq!(remove_leaf(&t, p(99)), Some(t.clone()));
    }

    #[test]
    fn clamps_split_ratios_along_a_path() {
        let t = split_leaf(
            &split_leaf(&leaf(p(1)), p(1), p(2), SplitDirection::Row),
            p(2),
            p(3),
            SplitDirection::Column,
        );
        let u = set_ratio(&t, &[Side::B], 0.99);
        let PaneNode::Split { b, .. } = &u else {
            panic!()
        };
        assert!(matches!(**b, PaneNode::Split { ratio, .. } if ratio == 0.9));
        let v = set_ratio(&t, &[], 0.01);
        assert!(matches!(v, PaneNode::Split { ratio, .. } if ratio == 0.1));
    }
}
