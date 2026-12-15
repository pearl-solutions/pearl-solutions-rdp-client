//! One pane of the file explorer: its entries, their order and the
//! selection. Pure state, shared by the local and the remote pane.

use std::cmp::Ordering;
use std::collections::BTreeSet;

use application::LocalEntry;
use gpui::Modifiers;
use protocol_api::files::RemoteEntry;

/// Which pane.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Side {
    /// This computer (left).
    Local,
    /// The server (right).
    Remote,
}

impl Side {
    /// Prefix of the element ids of the pane.
    pub(crate) fn key(self) -> &'static str {
        match self {
            Side::Local => "local",
            Side::Remote => "remote",
        }
    }
}

/// Column the entries are sorted by (folders always come first).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SortKey {
    Name,
    Size,
    Modified,
}

/// An entry of a pane.
#[derive(Clone, PartialEq, Eq)]
pub(crate) struct Entry {
    pub(crate) name: String,
    pub(crate) is_dir: bool,
    pub(crate) is_symlink: bool,
    pub(crate) size: u64,
    /// Unix seconds, when known.
    pub(crate) modified: Option<i64>,
}

impl From<&LocalEntry> for Entry {
    fn from(e: &LocalEntry) -> Self {
        Self {
            name: e.name.clone(),
            is_dir: e.is_dir,
            is_symlink: e.is_symlink,
            size: e.size,
            modified: e.modified,
        }
    }
}

impl From<&RemoteEntry> for Entry {
    fn from(e: &RemoteEntry) -> Self {
        Self {
            name: e.name.clone(),
            is_dir: e.is_dir,
            is_symlink: e.is_symlink,
            size: e.size,
            modified: e.modified,
        }
    }
}

/// Entries in display order, and the selected names.
pub(crate) struct Pane {
    entries: Vec<Entry>,
    selected: BTreeSet<String>,
    /// Where a Shift-click range starts.
    anchor: Option<String>,
    sort: SortKey,
    descending: bool,
}

impl Default for Pane {
    fn default() -> Self {
        Self {
            entries: Vec::new(),
            selected: BTreeSet::new(),
            anchor: None,
            sort: SortKey::Name,
            descending: false,
        }
    }
}

impl Pane {
    /// Entries in display order.
    pub(crate) fn entries(&self) -> &[Entry] {
        &self.entries
    }

    /// Replaces the entries. The selection keeps the names still listed
    /// when the folder is the same, and is cleared otherwise.
    pub(crate) fn set_entries(&mut self, entries: Vec<Entry>, same_folder: bool) {
        self.entries = entries;
        if same_folder {
            let entries = &self.entries;
            self.selected
                .retain(|name| entries.iter().any(|e| &e.name == name));
        } else {
            self.selected.clear();
            self.anchor = None;
        }
        self.apply_sort();
    }

    /// Current order: column and whether it is descending.
    pub(crate) fn sort(&self) -> (SortKey, bool) {
        (self.sort, self.descending)
    }

    /// Sorts by `key`; sorting again by the same column reverses it.
    pub(crate) fn sort_by(&mut self, key: SortKey) {
        if self.sort == key {
            self.descending = !self.descending;
        } else {
            self.sort = key;
            self.descending = false;
        }
        self.apply_sort();
    }

    fn apply_sort(&mut self) {
        let (key, descending) = (self.sort, self.descending);
        self.entries.sort_by(|a, b| {
            b.is_dir.cmp(&a.is_dir).then_with(|| {
                let order = match key {
                    SortKey::Name => Ordering::Equal,
                    SortKey::Size => a.size.cmp(&b.size),
                    SortKey::Modified => a.modified.cmp(&b.modified),
                }
                .then_with(|| compare_names(&a.name, &b.name));
                if descending { order.reverse() } else { order }
            })
        });
    }

    /// A click on the entry at `index`: alone it selects only that entry,
    /// with Cmd (macOS) or Ctrl it toggles it, with Shift it selects the
    /// range from the last entry clicked.
    pub(crate) fn click(&mut self, index: usize, modifiers: Modifiers) {
        let Some(name) = self.entries.get(index).map(|e| e.name.clone()) else {
            return;
        };
        if modifiers.shift {
            let found = self
                .anchor
                .as_ref()
                .and_then(|a| self.entries.iter().position(|e| &e.name == a));
            let anchor = found.unwrap_or(index);
            if !modifiers.secondary() {
                self.selected.clear();
            }
            let range = anchor.min(index)..=anchor.max(index);
            self.selected
                .extend(self.entries[range].iter().map(|e| e.name.clone()));
            // No anchor, or it is no longer listed: the range starts here.
            if found.is_none() {
                self.anchor = Some(name);
            }
        } else if modifiers.secondary() {
            if !self.selected.remove(&name) {
                self.selected.insert(name.clone());
            }
            self.anchor = Some(name);
        } else {
            self.selected.clear();
            self.selected.insert(name.clone());
            self.anchor = Some(name);
        }
    }

    /// Whether the entry at `index` is selected.
    pub(crate) fn is_selected(&self, index: usize) -> bool {
        self.entries
            .get(index)
            .is_some_and(|e| self.selected.contains(&e.name))
    }

    /// Selected entries, in display order.
    pub(crate) fn selection(&self) -> Vec<&Entry> {
        self.entries
            .iter()
            .filter(|e| self.selected.contains(&e.name))
            .collect()
    }
}

/// Case-insensitive, then exact, so the order is total.
fn compare_names(a: &str, b: &str) -> Ordering {
    a.chars()
        .flat_map(char::to_lowercase)
        .cmp(b.chars().flat_map(char::to_lowercase))
        .then_with(|| a.cmp(b))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(name: &str, is_dir: bool, size: u64, modified: i64) -> Entry {
        Entry {
            name: name.into(),
            is_dir,
            is_symlink: false,
            size,
            modified: Some(modified),
        }
    }

    fn names(pane: &Pane) -> Vec<&str> {
        pane.entries().iter().map(|e| e.name.as_str()).collect()
    }

    fn selected(pane: &Pane) -> Vec<&str> {
        pane.selection().iter().map(|e| e.name.as_str()).collect()
    }

    fn pane() -> Pane {
        let mut pane = Pane::default();
        pane.set_entries(
            vec![
                entry("b.txt", false, 30, 1),
                entry("Docs", true, 0, 5),
                entry("a.txt", false, 10, 3),
                entry("C.txt", false, 20, 2),
            ],
            false,
        );
        pane
    }

    #[test]
    fn folders_come_first_in_every_order() {
        let mut pane = pane();
        assert_eq!(names(&pane), ["Docs", "a.txt", "b.txt", "C.txt"]);
        pane.sort_by(SortKey::Name);
        assert_eq!(names(&pane), ["Docs", "C.txt", "b.txt", "a.txt"]);
        pane.sort_by(SortKey::Size);
        assert_eq!(names(&pane), ["Docs", "a.txt", "C.txt", "b.txt"]);
        pane.sort_by(SortKey::Modified);
        assert_eq!(names(&pane), ["Docs", "b.txt", "C.txt", "a.txt"]);
        pane.sort_by(SortKey::Modified);
        assert_eq!(pane.sort(), (SortKey::Modified, true));
        assert_eq!(names(&pane), ["Docs", "a.txt", "C.txt", "b.txt"]);
    }

    #[test]
    fn clicks_select_toggle_and_extend() {
        let mut pane = pane();
        let plain = Modifiers::default();
        let toggle = Modifiers::secondary_key();
        let range = Modifiers {
            shift: true,
            ..Default::default()
        };
        pane.click(1, plain);
        pane.click(3, toggle);
        assert_eq!(selected(&pane), ["a.txt", "C.txt"]);
        assert!(pane.is_selected(1) && !pane.is_selected(2));
        pane.click(3, toggle);
        assert_eq!(selected(&pane), ["a.txt"]);
        // The range starts at the last entry clicked.
        pane.click(0, plain);
        pane.click(2, range);
        assert_eq!(selected(&pane), ["Docs", "a.txt", "b.txt"]);
        pane.click(9, plain);
        assert_eq!(pane.selection().len(), 3, "a click past the end does nothing");

        // Refreshing the same folder keeps the names still listed.
        let kept = vec![entry("a.txt", false, 10, 3), entry("z", false, 1, 1)];
        pane.set_entries(kept.clone(), true);
        assert_eq!(selected(&pane), ["a.txt"]);
        pane.set_entries(kept, false);
        assert!(pane.selection().is_empty());
    }

    #[test]
    fn a_range_starts_again_when_its_anchor_is_no_longer_listed() {
        let mut pane = pane();
        let range = Modifiers {
            shift: true,
            ..Default::default()
        };
        pane.click(0, Modifiers::default());
        // "Docs" (the anchor) disappears on a refresh of the same folder.
        let mut entries: Vec<Entry> = pane.entries()[1..].to_vec();
        entries.push(entry("d.txt", false, 1, 1));
        pane.set_entries(entries, true);
        assert_eq!(names(&pane), ["a.txt", "b.txt", "C.txt", "d.txt"]);
        pane.click(1, range);
        assert_eq!(selected(&pane), ["b.txt"]);
        // The range now starts at the entry Shift-clicked last.
        pane.click(3, range);
        assert_eq!(selected(&pane), ["b.txt", "C.txt", "d.txt"]);
    }
}
