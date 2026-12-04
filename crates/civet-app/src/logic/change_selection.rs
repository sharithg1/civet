//! Multi-selection in the Changes list (lib/change-selection.ts): ⌘-click
//! toggles a row, ⇧-click selects the range from the last plainly clicked
//! (or toggled) row. A selection stays within one group (Staged,
//! Changes…): clicking a row of another group starts over there.

/// A group of the Changes list (state/changes.ts `ChangeSide`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ChangeSide {
    Staged,
    Unstaged,
    Untracked,
    Conflicted,
}

/// The selected rows of one group, and the row ranges extend from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChangeSelection {
    pub side: ChangeSide,
    pub paths: Vec<String>,
    pub anchor: String,
}

/// Modifiers of the click: ⌘ (`toggle`) and ⇧ (`range`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SelectMod {
    pub toggle: bool,
    pub range: bool,
}

/// The selection after clicking `path` in group `side`, whose rows are
/// `order` (top to bottom).
pub fn select_change(
    sel: Option<&ChangeSelection>,
    side: ChangeSide,
    order: &[String],
    path: &str,
    modifiers: SelectMod,
) -> Option<ChangeSelection> {
    let same = sel.filter(|s| s.side == side);
    if modifiers.range
        && let Some(s) = same
        && let Some(a) = order.iter().position(|p| *p == s.anchor)
    {
        // A path not in the list ranges to the top (indexOf → -1 in the TS).
        let b = order.iter().position(|p| p == path);
        let (from, to) = match b {
            Some(b) if a < b => (a, b),
            Some(b) => (b, a),
            None => (0, a),
        };
        return Some(ChangeSelection {
            side,
            paths: order[from..=to].to_vec(),
            anchor: s.anchor.clone(),
        });
    }
    if modifiers.toggle
        && let Some(s) = same
    {
        let paths: Vec<String> = if s.paths.iter().any(|p| p == path) {
            s.paths.iter().filter(|p| *p != path).cloned().collect()
        } else {
            order
                .iter()
                .filter(|p| *p == path || s.paths.contains(p))
                .cloned()
                .collect()
        };
        return (!paths.is_empty()).then(|| ChangeSelection {
            side,
            paths,
            anchor: path.to_owned(),
        });
    }
    Some(ChangeSelection {
        side,
        paths: vec![path.to_owned()],
        anchor: path.to_owned(),
    })
}

/// The selected paths of `side` that are still listed.
pub fn selected_paths(
    sel: Option<&ChangeSelection>,
    side: ChangeSide,
    order: &[String],
) -> Vec<String> {
    match sel {
        Some(s) if s.side == side => order
            .iter()
            .filter(|p| s.paths.contains(p))
            .cloned()
            .collect(),
        _ => Vec::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn list(items: &[&str]) -> Vec<String> {
        items.iter().map(|s| (*s).to_owned()).collect()
    }

    const TOGGLE: SelectMod = SelectMod {
        toggle: true,
        range: false,
    };
    const RANGE: SelectMod = SelectMod {
        toggle: false,
        range: true,
    };

    #[test]
    fn selects_one_row_toggles_with_cmd_and_extends_with_shift() {
        let order = list(&["a", "b", "c", "d"]);
        let u = ChangeSide::Unstaged;
        let sel = select_change(None, u, &order, "b", SelectMod::default());
        assert_eq!(
            sel,
            Some(ChangeSelection {
                side: u,
                paths: list(&["b"]),
                anchor: "b".into()
            })
        );
        let sel = select_change(sel.as_ref(), u, &order, "d", TOGGLE);
        assert_eq!(sel.as_ref().unwrap().paths, list(&["b", "d"]));
        let sel = select_change(sel.as_ref(), u, &order, "a", RANGE);
        // The range runs from the anchor (the last toggled row) to the click.
        assert_eq!(sel.as_ref().unwrap().paths, list(&["a", "b", "c", "d"]));
        let sel = select_change(sel.as_ref(), u, &order, "c", TOGGLE);
        assert_eq!(sel.as_ref().unwrap().paths, list(&["a", "b", "d"]));
        let one = select_change(None, u, &order, "c", SelectMod::default());
        assert_eq!(select_change(one.as_ref(), u, &order, "c", TOGGLE), None);
    }

    #[test]
    fn stays_within_one_group_and_drops_rows_that_are_gone() {
        let order = list(&["a", "b", "c", "d"]);
        let staged = list(&["x", "y"]);
        let sel = select_change(
            None,
            ChangeSide::Unstaged,
            &order,
            "a",
            SelectMod::default(),
        );
        let sel = select_change(sel.as_ref(), ChangeSide::Unstaged, &order, "c", RANGE);
        // ⇧-click in another group starts over there.
        let sel = select_change(sel.as_ref(), ChangeSide::Staged, &staged, "y", RANGE);
        assert_eq!(
            sel,
            Some(ChangeSelection {
                side: ChangeSide::Staged,
                paths: list(&["y"]),
                anchor: "y".into()
            })
        );
        let sel = select_change(sel.as_ref(), ChangeSide::Staged, &staged, "x", TOGGLE);
        assert_eq!(
            selected_paths(sel.as_ref(), ChangeSide::Staged, &list(&["y"])),
            list(&["y"])
        );
        assert!(selected_paths(sel.as_ref(), ChangeSide::Unstaged, &order).is_empty());
    }

    #[test]
    fn a_range_whose_anchor_is_gone_starts_over() {
        let order = list(&["a", "b"]);
        let sel = ChangeSelection {
            side: ChangeSide::Unstaged,
            paths: list(&["z"]),
            anchor: "z".into(),
        };
        let next = select_change(Some(&sel), ChangeSide::Unstaged, &order, "b", RANGE);
        assert_eq!(next.unwrap().paths, list(&["b"]));
    }
}
