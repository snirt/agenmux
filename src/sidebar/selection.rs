//! Cursor and multi-selection over a filtered pane inventory. A record may
//! appear in more than one session. Marks apply to the record everywhere;
//! the cursor and the start of a range remember the particular occurrence.
use super::{PaneList, VisiblePane};
use crate::scan::PaneMeta;
use std::collections::HashSet;
use std::time::{Duration, Instant};

// A loaded server can take several scans to list a newly created pane.
const PENDING_SELECT_PATIENCE: Duration = Duration::from_secs(10);

#[derive(Default)]
pub(super) struct Selection {
    index: usize,
    location: Option<Location>,
    last_active: String,
    pending: Option<(String, Instant)>,
    marked: HashSet<String>,
    anchor: Option<Location>,
}

// Headers use their first pane for jumps, but keep their own identity when
// that pane closes or the order changes.
struct Location {
    pane: String,
    row: Occurrence,
}

enum Occurrence {
    Agent,
    Session(String),
    Window { session: String, window: String },
    Pane { session: String, window: String },
}

impl PaneList {
    pub(super) fn pane_id(&self, row: VisiblePane) -> &str {
        match row {
            VisiblePane::Agent(i) => &self.rows[i].pane,
            VisiblePane::Inventory(i) | VisiblePane::Session(i) | VisiblePane::Window(i) => {
                &self.panes[i].pane
            }
        }
    }

    pub(super) fn record_id(&self, row: VisiblePane) -> &str {
        match row {
            VisiblePane::Session(i) => &self.panes[i].session_id,
            VisiblePane::Window(i) => &self.panes[i].window_id,
            _ => self.pane_id(row),
        }
    }

    fn location(&self, row: VisiblePane) -> Location {
        Location {
            pane: self.pane_id(row).to_owned(),
            row: match row {
                VisiblePane::Agent(_) => Occurrence::Agent,
                VisiblePane::Session(i) => Occurrence::Session(self.panes[i].session_id.clone()),
                VisiblePane::Window(i) => Occurrence::Window {
                    session: self.panes[i].session_id.clone(),
                    window: self.panes[i].window_id.clone(),
                },
                VisiblePane::Inventory(i) => Occurrence::Pane {
                    session: self.panes[i].session_id.clone(),
                    window: self.panes[i].window_id.clone(),
                },
            },
        }
    }

    fn pane_row(&self, id: &str) -> Option<usize> {
        self.visible
            .iter()
            .position(|&row| row.is_pane() && self.pane_id(row) == id)
    }

    fn active_row(&self) -> Option<usize> {
        let in_session = |&row: &VisiblePane| match row {
            VisiblePane::Inventory(i) => {
                let pane = &self.panes[i];
                pane.session_id == self.active_session && pane.pane == self.active
            }
            _ => false,
        };
        self.visible
            .iter()
            .position(in_session)
            .or_else(|| self.pane_row(&self.active))
    }
}

impl Location {
    fn exact(&self, list: &PaneList) -> Option<usize> {
        list.visible.iter().position(|&row| match (&self.row, row) {
            (Occurrence::Agent, VisiblePane::Agent(_)) => list.pane_id(row) == self.pane,
            (Occurrence::Session(session), VisiblePane::Session(i)) => {
                list.panes[i].session_id == *session
            }
            (Occurrence::Window { session, window }, VisiblePane::Window(i))
            | (Occurrence::Pane { session, window }, VisiblePane::Inventory(i)) => {
                let pane = &list.panes[i];
                pane.session_id == *session
                    && pane.window_id == *window
                    && (!row.is_pane() || pane.pane == self.pane)
            }
            _ => false,
        })
    }

    fn ancestor(&self, list: &PaneList) -> Option<usize> {
        let (session, window) = match &self.row {
            Occurrence::Pane { session, window } | Occurrence::Window { session, window } => {
                (session, window)
            }
            _ => return None,
        };
        // A closed pane falls back to its ordinal. Only a hidden pane can
        // hand the selection to its enclosing window or session.
        if !list.panes.iter().any(|p| p.pane == self.pane) {
            return None;
        }
        let mut parent = None;
        for (i, row) in list.visible.iter().enumerate() {
            match *row {
                VisiblePane::Window(p)
                    if list.panes[p].session_id == *session
                        && list.panes[p].window_id == *window =>
                {
                    return Some(i)
                }
                VisiblePane::Session(p) if list.panes[p].session_id == *session => parent = Some(i),
                _ => {}
            }
        }
        parent
    }

    fn anchor_row(&self, list: &PaneList) -> Option<usize> {
        self.exact(list).or_else(|| match &self.row {
            Occurrence::Agent | Occurrence::Pane { .. } => list.pane_row(&self.pane),
            Occurrence::Window { window, .. } => list.visible.iter().position(
                |&row| matches!(row, VisiblePane::Window(i) if list.panes[i].window_id == *window),
            ),
            Occurrence::Session(_) => None,
        })
    }
}

impl Selection {
    /// Click maps and navigation commands number the first row 1.
    pub(super) fn select(&mut self, list: &PaneList, ordinal: usize) {
        self.index = ordinal
            .saturating_sub(1)
            .min(list.visible.len().saturating_sub(1));
        self.location = self.selected(list).map(|row| list.location(row));
    }

    pub(super) fn move_by(&mut self, list: &PaneList, delta: i64) {
        self.select(list, (self.index + 1).saturating_add_signed(delta as isize));
    }

    pub(super) fn selected(&self, list: &PaneList) -> Option<VisiblePane> {
        list.visible.get(self.index).copied()
    }

    /// Unfocused sidebars show the active pane without losing the user's
    /// place in the sidebar.
    pub(super) fn cursor_row(&self, list: &PaneList) -> Option<usize> {
        if list.plugin_selected {
            self.selected(list).map(|_| self.index)
        } else {
            list.active_row()
        }
    }

    pub(super) fn cursor_id<'a>(&self, list: &'a PaneList) -> Option<&'a str> {
        Some(list.record_id(list.visible[self.cursor_row(list)?]))
    }

    pub(super) fn target(&self, list: &PaneList) -> Option<(VisiblePane, PaneMeta)> {
        let row = list.visible[self.cursor_row(list)?];
        let pane = match row {
            VisiblePane::Agent(_) => list.panes.iter().find(|p| p.pane == list.pane_id(row))?,
            VisiblePane::Inventory(i) | VisiblePane::Session(i) | VisiblePane::Window(i) => {
                &list.panes[i]
            }
        };
        Some((row, pane.clone()))
    }

    pub(super) fn restore(&mut self, list: &PaneList) {
        let found = self.location.as_ref().and_then(|location| {
            location
                .exact(list)
                .or_else(|| list.pane_row(&location.pane))
                .or_else(|| location.ancestor(list))
        });
        self.select(list, found.unwrap_or(self.index) + 1);
    }

    pub(super) fn follow_active(&mut self, list: &PaneList) -> bool {
        let Some(index) = list.active_row() else {
            return false;
        };
        self.select(list, index + 1);
        true
    }

    pub(super) fn wait_for(&mut self, pane: String, now: Instant) {
        self.pending = Some((pane, now + PENDING_SELECT_PATIENCE));
    }

    /// After restoring the list, follow a focus change, then prefer a pane
    /// we just created. Return whether the viewport should follow the cursor.
    pub(super) fn after_scan(&mut self, list: &PaneList, now: Instant) -> bool {
        let mut moved = false;
        if !list.active.is_empty() && self.last_active != list.active {
            moved = self.follow_active(list);
            self.last_active.clone_from(&list.active);
        }
        if let Some((pane, deadline)) = &self.pending {
            if let Some(index) = list.pane_row(pane) {
                self.select(list, index + 1);
                self.pending = None;
                moved = true;
            } else if now > *deadline {
                self.pending = None;
            }
        }
        moved
    }

    pub(super) fn ranging(&self) -> bool {
        self.anchor.is_some()
    }

    pub(super) fn marked_set<'a>(&'a self, list: &'a PaneList) -> HashSet<&'a str> {
        let mut set: HashSet<_> = self.marked.iter().map(String::as_str).collect();
        let anchor = self.anchor.as_ref().and_then(|a| a.anchor_row(list));
        if let (Some(start), Some(end)) = (anchor, self.cursor_row(list)) {
            let rows = &list.visible[start.min(end)..=start.max(end)];
            set.extend(rows.iter().map(|&row| list.record_id(row)));
        }
        set
    }

    /// Traverse the full inventory once. Hidden marks stay actionable, closed
    /// records drop out and linked records appear only at their first position.
    pub(super) fn marked_ids(&self, list: &PaneList) -> Vec<String> {
        let mut set = self.marked_set(list);
        let mut ids = Vec::with_capacity(set.len());
        for pane in &list.panes {
            if set.is_empty() {
                break;
            }
            for id in [&pane.session_id, &pane.window_id, &pane.pane] {
                if set.remove(id.as_str()) {
                    ids.push(id.clone());
                }
            }
        }
        ids
    }

    pub(super) fn toggle_mark(&mut self, list: &PaneList) {
        if self.ranging() {
            self.end_range(list);
        } else if let Some(id) = self.cursor_id(list) {
            if !self.marked.remove(id) {
                self.marked.insert(id.to_owned());
            }
        }
    }

    pub(super) fn toggle_range(&mut self, list: &PaneList) {
        if self.ranging() {
            self.end_range(list);
        } else {
            self.anchor = self
                .cursor_row(list)
                .map(|i| list.location(list.visible[i]));
        }
    }

    fn end_range(&mut self, list: &PaneList) {
        self.marked = self.marked_ids(list).into_iter().collect();
        self.anchor = None;
    }

    pub(super) fn clear_marks(&mut self, list: &PaneList) -> bool {
        let had = self.ranging() || !self.marked_ids(list).is_empty();
        self.marked.clear();
        self.anchor = None;
        had
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mux::fake::pane;
    use VisiblePane::{Agent, Inventory, Session, Window};

    fn tree() -> PaneList {
        PaneList {
            panes: vec![
                pane("first", "split", "alpha", "shell"),
                pane("first", "split", "beta", "agent"),
                pane("second", "other", "gamma", "shell"),
            ],
            rows: crate::scan::from_tsv("beta\twork\tagent\tidle\t/work\n"),
            visible: vec![
                Session(0),
                Window(0),
                Inventory(0),
                Inventory(1),
                Session(2),
                Inventory(2),
            ],
            plugin_selected: true,
            ..Default::default()
        }
    }

    #[test]
    fn reorder_removal_and_empty_results_keep_a_valid_ordinal() {
        let mut list = tree();
        let mut cursor = Selection::default();
        cursor.select(&list, 4);
        list.panes.swap(0, 1);
        cursor.restore(&list);
        assert_eq!(cursor.selected(&list), Some(Inventory(0)));
        assert_eq!(cursor.cursor_id(&list), Some("beta"));
        list.panes.remove(0);
        list.visible = vec![Session(0), Inventory(0), Session(1), Inventory(1)];
        cursor.restore(&list);
        assert_eq!(cursor.cursor_row(&list), Some(2));
        assert_eq!(cursor.cursor_id(&list), Some("second"));
        list.visible.clear();
        cursor.restore(&list);
        cursor.move_by(&list, 8);
        cursor.toggle_range(&list);
        assert!(!cursor.ranging());
        assert_eq!(cursor.target(&list), None);
        list.visible = vec![Inventory(1)];
        cursor.restore(&list);
        assert_eq!(cursor.cursor_id(&list), Some("gamma"));
    }

    #[test]
    fn linked_window_prefers_the_selected_occurrence_then_the_physical_pane() {
        let mut list = tree();
        list.panes.push(pane("second", "split", "beta", "agent"));
        list.visible.extend([Window(3), Inventory(3)]);
        list.active = "beta".into();
        list.active_session = "second".into();
        let mut cursor = Selection::default();
        assert!(cursor.follow_active(&list));
        assert_eq!(cursor.target(&list).unwrap().1.session_id, "second");
        cursor.toggle_range(&list);
        cursor.move_by(&list, -1);
        assert_eq!(cursor.marked_ids(&list), ["split", "beta"]);
        cursor.toggle_mark(&list);
        cursor.move_by(&list, 1);
        list.visible.remove(2);
        cursor.restore(&list);
        assert_eq!(cursor.selected(&list), Some(Inventory(3)));
        list.panes.pop();
        list.visible.truncate(5);
        cursor.restore(&list);
        assert_eq!(cursor.selected(&list), Some(Inventory(1)));
        assert_eq!(cursor.target(&list).unwrap().1.session_id, "first");
        assert_eq!(cursor.marked_ids(&list), ["split", "beta"]);
    }

    #[test]
    fn a_collapsed_branch_takes_the_cursor_at_its_nearest_header() {
        let mut list = tree();
        let mut cursor = Selection::default();
        cursor.select(&list, 4);
        list.visible.drain(2..4);
        cursor.restore(&list);
        assert_eq!(cursor.cursor_id(&list), Some("split"));
        list.visible.remove(1);
        cursor.restore(&list);
        assert_eq!(cursor.cursor_id(&list), Some("first"));
        list.panes.swap(0, 1);
        cursor.restore(&list);
        assert_eq!(cursor.cursor_id(&list), Some("first"));
        assert_eq!(cursor.target(&list).unwrap().1.pane, "beta");
    }

    #[test]
    fn a_new_pane_can_arrive_late_but_cannot_steal_focus_indefinitely() {
        let now = Instant::now();
        let mut list = tree();
        let mut cursor = Selection::default();
        list.active = "gamma".into();
        cursor.wait_for("new".into(), now);
        assert!(cursor.after_scan(&list, now));
        assert_eq!(cursor.cursor_id(&list), Some("gamma"));
        cursor.select(&list, 3);
        assert!(!cursor.after_scan(&list, now + Duration::from_secs(2)));
        assert_eq!(cursor.cursor_id(&list), Some("alpha"));
        list.active = "beta".into();
        list.panes.push(pane("second", "created", "new", "shell"));
        list.visible.push(Inventory(3));
        assert!(cursor.after_scan(&list, now + Duration::from_secs(4)));
        assert_eq!(cursor.cursor_id(&list), Some("new"));
        list.plugin_selected = false;
        assert_eq!(cursor.cursor_id(&list), Some("beta"));
        list.plugin_selected = true;
        list.visible.pop();
        cursor.select(&list, 4);
        cursor.wait_for("new".into(), now);
        let expired = now + PENDING_SELECT_PATIENCE + Duration::from_millis(1);
        assert!(!cursor.after_scan(&list, expired));
        list.visible.push(Inventory(3));
        assert!(!cursor.after_scan(&list, expired));
        assert_eq!(cursor.cursor_id(&list), Some("beta"));
    }

    #[test]
    fn range_reverses_and_committed_marks_survive_filters_but_not_closure() {
        let mut list = tree();
        let mut cursor = Selection::default();
        cursor.select(&list, 6);
        cursor.toggle_mark(&list);
        cursor.select(&list, 3);
        cursor.toggle_range(&list);
        cursor.move_by(&list, 2);
        assert_eq!(
            cursor.marked_ids(&list),
            ["alpha", "beta", "second", "gamma"]
        );
        cursor.move_by(&list, -3);
        assert_eq!(cursor.marked_ids(&list), ["split", "alpha", "gamma"]);
        cursor.toggle_range(&list);
        list.visible.clear();
        cursor.restore(&list);
        assert_eq!(cursor.marked_ids(&list), ["split", "alpha", "gamma"]);
        list.panes.pop();
        assert_eq!(cursor.marked_ids(&list), ["split", "alpha"]);
        assert!(cursor.clear_marks(&list));
        assert!(!cursor.clear_marks(&list));
    }

    #[test]
    fn marks_and_the_cursor_follow_an_agent_across_views() {
        let mut list = tree();
        let mut cursor = Selection::default();
        cursor.select(&list, 4);
        let all = std::mem::replace(&mut list.visible, vec![Agent(0)]);
        cursor.restore(&list);
        cursor.toggle_mark(&list);
        assert_eq!(cursor.target(&list).unwrap().1.pane, "beta");
        list.visible = all;
        cursor.restore(&list);
        assert_eq!(cursor.cursor_row(&list), Some(3));
        assert_eq!(cursor.marked_ids(&list), ["beta"]);
        cursor.toggle_mark(&list);
        assert!(cursor.marked_ids(&list).is_empty());
    }
}
