//! Where the matches of a search are. Their text is read when it is shown.
use crate::{Hit, KEPT};
use std::ops::Range;

/// Matches this far behind the first one of a row get a row of their own, so
/// that every row can show what it stands for.
const REACH: u64 = 256;

#[derive(Default)]
pub struct Matches {
    starts: Vec<u64>,
    lens: Vec<u32>,
    /// The first match of each row in the list.
    rows: Vec<u32>,
    total: u64,
    last: Option<Hit>,
    pub(crate) rough: bool,
}

impl Matches {
    /// Add the next match. `joined` tells that it is on the line of the last one.
    pub(crate) fn push(&mut self, start: u64, len: u32, joined: bool) {
        let nth = self.total;
        self.total += 1;
        self.last = Some(Hit {
            nth: Some(nth),
            start,
            len,
        });
        if self.starts.len() == KEPT {
            return;
        }
        let first = self.rows.last().map(|&i| self.starts[i as usize]);
        if !joined || first.is_none_or(|first| start - first > REACH) {
            self.rows.push(self.starts.len() as u32);
        }
        self.starts.push(start);
        self.lens.push(len);
    }

    /// All matches, including those that are not kept.
    pub fn total(&self) -> u64 {
        self.total
    }
    pub fn complete(&self) -> bool {
        self.total == self.starts.len() as u64
    }
    /// A line was too long for a pattern that can match any length, so some
    /// matches may be missing or cut there.
    pub fn rough(&self) -> bool {
        self.rough
    }
    pub fn rows(&self) -> usize {
        self.rows.len()
    }
    /// The first match of every row.
    pub fn firsts(&self) -> impl Iterator<Item = u64> {
        self.rows.iter().map(|&i| self.starts[i as usize])
    }
    /// The matches of a row.
    pub fn row(&self, row: usize) -> Vec<Range<u64>> {
        let at = |row: usize| {
            self.rows
                .get(row)
                .map_or(self.starts.len(), |&i| i as usize)
        };
        (at(row)..at(row + 1)).map(|i| self.range(i)).collect()
    }
    /// The row that holds a match.
    pub fn row_of(&self, nth: usize) -> usize {
        self.rows.partition_point(|&i| i as usize <= nth) - 1
    }
    fn range(&self, i: usize) -> Range<u64> {
        self.starts[i]..self.starts[i] + u64::from(self.lens[i])
    }
    fn hit(&self, i: usize) -> Option<Hit> {
        Some(Hit {
            nth: Some(i as u64),
            start: *self.starts.get(i)?,
            len: self.lens[i],
        })
    }
    pub fn first(&self) -> Option<Hit> {
        self.hit(0)
    }
    pub fn last(&self) -> Option<Hit> {
        self.last
    }
    /// The first kept match at or after a position.
    pub fn after(&self, at: u64) -> Option<Hit> {
        self.hit(self.starts.partition_point(|&start| start < at))
    }
    /// The last kept match before a position. Only right if a kept one follows,
    /// or if all are kept.
    pub fn before(&self, at: u64) -> Option<Hit> {
        self.hit(
            self.starts
                .partition_point(|&start| start < at)
                .checked_sub(1)?,
        )
    }
    /// The number of a match, if it is one.
    pub fn nth(&self, at: &Range<u64>) -> Option<u64> {
        let hit = self.after(at.start)?;
        hit.nth
            .filter(|_| hit.start == at.start && u64::from(hit.len) == at.end - at.start)
    }

    /// Follow an edit until the next search. What it touches is gone.
    pub fn shift(&mut self, old: &Range<u64>, added: u64) {
        let from = self.starts.partition_point(|&start| start < old.start);
        // One that starts before the edit can reach into it.
        let reach = |i: &usize| self.range(*i).end > old.start;
        let from = from - usize::from(from.checked_sub(1).as_ref().is_some_and(reach));
        let touched = |start: u64| start < old.end || start == old.start;
        let to = from + self.starts[from..].partition_point(|&start| touched(start));
        self.starts.drain(from..to);
        self.lens.drain(from..to);
        for start in &mut self.starts[from..] {
            *start = *start - (old.end - old.start) + added;
        }
        let gone = (to - from) as u32;
        self.total -= u64::from(gone);
        if gone > 0 {
            let (from, to) = (from as u32, to as u32);
            for row in &mut self.rows {
                *row = if *row >= to {
                    *row - gone
                } else {
                    (*row).min(from)
                };
            }
            self.rows.dedup();
            if self.rows.last() == Some(&(self.starts.len() as u32)) {
                self.rows.pop();
            }
        }
        // Those that are not kept are not known, so the last one is a guess.
        self.last = match self.last {
            Some(last) if self.total > self.starts.len() as u64 && last.start >= old.end => {
                Some(Hit {
                    nth: Some(self.total - 1),
                    start: last.start - (old.end - old.start) + added,
                    ..last
                })
            }
            Some(last)
                if self.total > self.starts.len() as u64
                    && last.start + u64::from(last.len) <= old.start =>
            {
                Some(last)
            }
            _ => self.starts.len().checked_sub(1).and_then(|i| self.hit(i)),
        };
    }
}
