//! The sidebar's working set: which section a host's project sits in
//! (Pinned, Recent, Other projects), what its row shows at the end, and the
//! saved per-worktree "last interaction" stamps behind it.
//!
//! - **Pinned**: pinned by hand (and not hidden).
//! - **Recent** (the working set): activity in the last
//!   [`RECENT_WINDOW_MS`] (an interaction, a session started, an agent's
//!   status changing), an agent working right now, or the selection.
//! - **Other projects** (the library): everything else, hidden projects
//!   included. Its projects start collapsed.
//!
//! Pinned projects never age out. Sections never sort by activity: each
//! keeps the user's drag order, and a project only moves between sections
//! (pin / unpin, hide, entering or leaving the window).

use std::collections::BTreeMap;

/// How long after its last interaction a project stays in Recent (48 h).
pub const RECENT_WINDOW_MS: u64 = 48 * 60 * 60 * 1000;

/// A worktree's stamp is rewritten at most this often (typing stamps it).
pub const STAMP_EVERY_MS: u64 = 60 * 1000;

/// Stamps older than this are dropped when another is written.
pub const STAMP_KEEP_MS: u64 = 30 * 24 * 60 * 60 * 1000;

/// A project's place in its host's sidebar section.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Section {
    Pinned,
    Recent,
    Other,
}

/// A project's aggregate activity over its worktrees.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Activity {
    /// The newest interaction (ms): a saved stamp, or a session started.
    pub last: Option<u64>,
    /// Sessions working (reported running, not exited) in its worktrees
    /// now: agents, spawned or started in a shell.
    pub working: usize,
    /// It holds the selected worktree.
    pub selected: bool,
}

impl Activity {
    /// Folds in one worktree's last interaction.
    pub fn touch(&mut self, at: Option<u64>) {
        self.last = self.last.max(at);
    }

    /// Worked on within the window, now, or selected.
    pub fn is_recent(&self, now: u64) -> bool {
        self.working > 0
            || self.selected
            || self
                .last
                .is_some_and(|t| now.saturating_sub(t) < RECENT_WINDOW_MS)
    }
}

/// The section of a project. Hidden wins over pinned: hiding unpins.
pub fn section_of(pinned: bool, hidden: bool, activity: &Activity, now: u64) -> Section {
    if hidden {
        Section::Other
    } else if pinned {
        Section::Pinned
    } else if activity.is_recent(now) {
        Section::Recent
    } else {
        Section::Other
    }
}

/// Whether a project shows collapsed: as the user last set it, else
/// collapsed in Other projects (the library) and open elsewhere.
pub fn is_collapsed(collapsed: bool, expanded: bool, section: Section) -> bool {
    if collapsed {
        true
    } else if expanded {
        false
    } else {
        section == Section::Other
    }
}

/// A host's projects split by section, each in sidebar order.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Sections {
    pub pinned: Vec<String>,
    pub recent: Vec<String>,
    pub other: Vec<String>,
}

impl Sections {
    /// Splits `ids` (in sidebar order), keeping that order in each section.
    pub fn split(ids: &[String], mut section: impl FnMut(&str) -> Section) -> Self {
        let mut s = Self::default();
        for id in ids {
            match section(id) {
                Section::Pinned => s.pinned.push(id.clone()),
                Section::Recent => s.recent.push(id.clone()),
                Section::Other => s.other.push(id.clone()),
            }
        }
        s
    }

    pub fn get(&self, section: Section) -> &[String] {
        match section {
            Section::Pinned => &self.pinned,
            Section::Recent => &self.recent,
            Section::Other => &self.other,
        }
    }

    pub fn section_of(&self, id: &str) -> Option<Section> {
        [Section::Pinned, Section::Recent, Section::Other]
            .into_iter()
            .find(|s| self.get(*s).iter().any(|x| x == id))
    }

    /// The projects in walk order: pinned, recent, then other projects
    /// when `with_other` (its group is open).
    pub fn walk(&self, with_other: bool) -> impl Iterator<Item = &String> {
        self.pinned
            .iter()
            .chain(&self.recent)
            .chain(self.other.iter().filter(move |_| with_other))
    }
}

/// The host's whole order after one section was reordered to `section`:
/// the section's projects take back the slots they held, in their new
/// order; every other project keeps its slot.
pub fn merge_section_order(all: &[String], section: &[String]) -> Vec<String> {
    let mut next = section.iter();
    all.iter()
        .map(|id| {
            if section.contains(id) {
                next.next().unwrap_or(id).clone()
            } else {
                id.clone()
            }
        })
        .collect()
}

/// What a project row shows at its end.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Trailing {
    /// A spinner, with the count when more than one agent works.
    Working(usize),
    /// The last interaction's age ("2m", "5h", "1d").
    Ago(u64),
    /// A pinned project with nothing recent to show.
    Pinned,
    /// Hidden from Pinned / Recent.
    Hidden,
    None,
}

pub fn trailing(pinned: bool, hidden: bool, activity: &Activity, now: u64) -> Trailing {
    if activity.working > 0 {
        return Trailing::Working(activity.working);
    }
    if hidden {
        return Trailing::Hidden;
    }
    match activity.last {
        Some(t) if activity.is_recent(now) => Trailing::Ago(t),
        _ if pinned => Trailing::Pinned,
        _ => Trailing::None,
    }
}

/// Writes `key`'s stamp at `now` unless it was written within
/// [`STAMP_EVERY_MS`]; drops stamps older than [`STAMP_KEEP_MS`]. Whether
/// anything changed.
pub fn stamp(stamps: &mut BTreeMap<String, u64>, key: &str, now: u64) -> bool {
    if stamps
        .get(key)
        .is_some_and(|t| now.saturating_sub(*t) < STAMP_EVERY_MS)
    {
        return false;
    }
    stamps.retain(|_, t| now.saturating_sub(*t) < STAMP_KEEP_MS);
    stamps.insert(key.to_owned(), now);
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    const H: u64 = 60 * 60 * 1000;
    const NOW: u64 = 1_000 * H;

    fn ids(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| (*s).to_owned()).collect()
    }

    #[test]
    fn sections_follow_pins_hides_the_window_and_working_agents() {
        let idle = Activity::default();
        let fresh = Activity {
            last: Some(NOW - 5 * H),
            ..Activity::default()
        };
        let stale = Activity {
            last: Some(NOW - 49 * H),
            ..Activity::default()
        };
        let working = Activity {
            last: Some(NOW - 200 * H),
            working: 2,
            ..Activity::default()
        };
        let selected = Activity {
            last: Some(NOW - 200 * H),
            selected: true,
            ..Activity::default()
        };
        assert_eq!(section_of(false, false, &selected, NOW), Section::Recent);
        assert_eq!(section_of(false, false, &idle, NOW), Section::Other);
        assert_eq!(section_of(false, false, &fresh, NOW), Section::Recent);
        assert_eq!(section_of(false, false, &stale, NOW), Section::Other);
        assert_eq!(section_of(false, false, &working, NOW), Section::Recent);
        assert_eq!(section_of(true, false, &idle, NOW), Section::Pinned);
        assert_eq!(section_of(true, false, &fresh, NOW), Section::Pinned);
        // Hidden wins over everything: still reachable under Other.
        assert_eq!(section_of(true, true, &working, NOW), Section::Other);
        // The window's edge: 48 h ago is out.
        let edge = Activity {
            last: Some(NOW - 48 * H),
            ..Activity::default()
        };
        assert_eq!(section_of(false, false, &edge, NOW), Section::Other);
    }

    #[test]
    fn splitting_keeps_the_order_within_each_section() {
        let all = ids(&["a", "b", "c", "d", "e"]);
        let s = Sections::split(&all, |id| match id {
            "b" | "e" => Section::Pinned,
            "a" | "d" => Section::Recent,
            _ => Section::Other,
        });
        assert_eq!(s.pinned, ids(&["b", "e"]));
        assert_eq!(s.recent, ids(&["a", "d"]));
        assert_eq!(s.other, ids(&["c"]));
        assert_eq!(s.section_of("d"), Some(Section::Recent));
        assert_eq!(s.section_of("x"), None);
        let walk: Vec<_> = s.walk(false).cloned().collect();
        assert_eq!(walk, ids(&["b", "e", "a", "d"]));
        let walk: Vec<_> = s.walk(true).cloned().collect();
        assert_eq!(walk, ids(&["b", "e", "a", "d", "c"]));
    }

    #[test]
    fn reordering_a_section_keeps_the_other_slots() {
        let all = ids(&["a", "b", "c", "d", "e"]);
        // Section {b, d, e} reordered to e, b, d.
        assert_eq!(
            merge_section_order(&all, &ids(&["e", "b", "d"])),
            ids(&["a", "e", "c", "b", "d"])
        );
        assert_eq!(merge_section_order(&all, &[]), all);
    }

    #[test]
    fn the_trailing_slot_prefers_working_then_age_then_the_pin() {
        let fresh = Activity {
            last: Some(NOW - 5 * H),
            ..Activity::default()
        };
        let stale = Activity {
            last: Some(NOW - 72 * H),
            ..Activity::default()
        };
        let one = Activity {
            working: 1,
            ..Activity::default()
        };
        assert_eq!(trailing(false, false, &one, NOW), Trailing::Working(1));
        assert_eq!(trailing(true, true, &one, NOW), Trailing::Working(1));
        assert_eq!(
            trailing(true, false, &fresh, NOW),
            Trailing::Ago(NOW - 5 * H)
        );
        assert_eq!(trailing(true, false, &stale, NOW), Trailing::Pinned);
        assert_eq!(trailing(false, false, &stale, NOW), Trailing::None);
        assert_eq!(trailing(false, true, &fresh, NOW), Trailing::Hidden);
    }

    #[test]
    fn other_projects_start_collapsed_unless_set_by_hand() {
        assert!(is_collapsed(false, false, Section::Other));
        assert!(!is_collapsed(false, false, Section::Recent));
        assert!(!is_collapsed(false, false, Section::Pinned));
        // Set by hand: kept in every section.
        assert!(!is_collapsed(false, true, Section::Other));
        assert!(is_collapsed(true, false, Section::Recent));
    }

    #[test]
    fn stamps_are_throttled_and_old_ones_pruned() {
        let mut m = BTreeMap::new();
        m.insert("old".to_owned(), NOW - 31 * 24 * H);
        assert!(stamp(&mut m, "k", NOW));
        assert_eq!(m.get("k"), Some(&NOW));
        assert!(!m.contains_key("old"), "pruned");
        assert!(!stamp(&mut m, "k", NOW + 30_000), "within a minute");
        assert_eq!(m.get("k"), Some(&NOW));
        assert!(stamp(&mut m, "k", NOW + STAMP_EVERY_MS));
        assert_eq!(m.get("k"), Some(&(NOW + STAMP_EVERY_MS)));
    }
}
