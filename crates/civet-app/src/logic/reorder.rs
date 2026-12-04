//! Drag-to-reorder for the sidebar's hosts and projects (lib/reorder.ts):
//! the list arithmetic. The drag itself is GPUI's `on_drag` / `on_drop` in
//! the sidebar view.

/// `ids` with `id` moved to insertion index `to` (an index into `ids`,
/// before removal). Unchanged when `id` isn't in the list.
pub fn move_to<T: Clone + PartialEq>(ids: &[T], id: &T, to: usize) -> Vec<T> {
    let Some(from) = ids.iter().position(|x| x == id) else {
        return ids.to_vec();
    };
    let mut next: Vec<T> = ids.iter().filter(|x| *x != id).cloned().collect();
    let at = if to > from { to - 1 } else { to };
    next.insert(at.min(next.len()), id.clone());
    next
}

/// Where the drop line of item `i` goes while `dragging` is held over
/// insertion index `to` (lib/reorder.ts `indicator`): above it, below it
/// (last item only) or nowhere (also when dropping would not move it).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DropLine {
    Top,
    Bottom,
}

pub fn drop_line<T: PartialEq>(ids: &[T], dragging: &T, to: usize, i: usize) -> Option<DropLine> {
    let from = ids.iter().position(|x| x == dragging)?;
    if to == from || to == from + 1 {
        return None;
    }
    if to == i {
        Some(DropLine::Top)
    } else if to == ids.len() && i + 1 == ids.len() {
        Some(DropLine::Bottom)
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn insertion_index_before_removal() {
        let ids = ["a", "b", "c"];
        assert_eq!(move_to(&ids, &"a", 3), ["b", "c", "a"]);
        assert_eq!(move_to(&ids, &"c", 0), ["c", "a", "b"]);
        assert_eq!(move_to(&ids, &"a", 2), ["b", "a", "c"]);
        assert_eq!(move_to(&ids, &"b", 1), ["a", "b", "c"]);
    }

    #[test]
    fn unknown_ids_and_out_of_range_indexes() {
        let ids = ["a", "b"];
        assert_eq!(move_to(&ids, &"z", 0), ["a", "b"]);
        assert_eq!(move_to(&ids, &"a", 9), ["b", "a"]);
    }

    #[test]
    fn drop_lines() {
        let ids = ["a", "b", "c"];
        // Right where it is: no line.
        assert_eq!(drop_line(&ids, &"a", 0, 0), None);
        assert_eq!(drop_line(&ids, &"a", 1, 1), None);
        assert_eq!(drop_line(&ids, &"a", 2, 2), Some(DropLine::Top));
        assert_eq!(drop_line(&ids, &"a", 3, 2), Some(DropLine::Bottom));
        assert_eq!(drop_line(&ids, &"a", 3, 1), None);
    }
}
