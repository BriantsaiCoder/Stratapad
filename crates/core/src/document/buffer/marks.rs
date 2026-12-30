//! Bookmarks stay with their line while lines come and go before it.
use std::collections::BTreeSet;

/// What one edit did to the lines, and to the marks on the lines it touched.
/// Undo needs both, because a removed line takes its mark along.
pub(in crate::document) struct Move {
    /// The line of the edit, and whether text before the edit stays on it.
    pub line: u64,
    pub head: bool,
    pub removed: u64,
    pub added: u64,
    /// The marks on the touched lines before and after the edit.
    pub before: Vec<u64>,
    pub after: Vec<u64>,
}

impl Move {
    pub fn run(&mut self, marks: &mut BTreeSet<u64>) {
        self.before = self.take(marks, self.removed, self.added);
        let place = |&line: &u64| self.place(line);
        self.after = self.before.iter().filter_map(place).collect();
        self.after.dedup();
        marks.extend(&self.after);
    }

    /// Take in marks that were there before the edit, but are known only now.
    pub fn join(&mut self, marks: &mut BTreeSet<u64>) {
        let found = self.take(marks, self.removed, self.added);
        let placed: Vec<_> = found.iter().filter_map(|&line| self.place(line)).collect();
        marks.extend(&placed);
        for (known, more) in [(&mut self.before, found), (&mut self.after, placed)] {
            known.extend(more);
            known.sort_unstable();
            known.dedup();
        }
    }

    pub fn again(&self, marks: &mut BTreeSet<u64>) {
        let found = self.take(marks, self.removed, self.added);
        if found == self.before {
            marks.extend(&self.after);
        } else {
            marks.extend(found.iter().filter_map(|&line| self.place(line)));
        }
    }

    pub fn back(&self, marks: &mut BTreeSet<u64>) {
        let found = self.take(marks, self.added, self.removed);
        if found == self.after {
            marks.extend(&self.before);
        } else {
            // The reader changed them since. Treat it as an edit of its own.
            let (removed, added) = (self.added, self.removed);
            let back = Self {
                removed,
                added,
                before: Vec::new(),
                after: Vec::new(),
                ..*self
            };
            marks.extend(found.iter().filter_map(|&line| back.place(line)));
        }
    }

    /// Take the marks off the touched lines and move the later ones.
    fn take(&self, marks: &mut BTreeSet<u64>, removed: u64, added: u64) -> Vec<u64> {
        let mut touched = marks.split_off(&self.line);
        let later = touched.split_off(&(self.line + removed + 1));
        marks.extend(later.into_iter().map(|line| line - removed + added));
        touched.into_iter().collect()
    }

    fn place(&self, line: u64) -> Option<u64> {
        if line == self.line && (self.head || self.removed > 0) {
            // Whole lines are gone, or others have come in their place.
            (self.head || self.added > 0).then_some(line)
        } else {
            // What followed the edit on its last line keeps that line.
            (line == self.line + self.removed).then_some(self.line + self.added)
        }
    }
}
