//! Caret, selection and the editing commands of one document.
use crate::{
    platform,
    viewer::{Find, Goal},
};
use std::{
    io,
    ops::Range,
    path::PathBuf,
    sync::{Arc, atomic::AtomicBool},
    time::Instant,
};
use stratapad_core::{Buffer, Change, Edit, Eol, Viewport, columns};

/// The clipboard gets its own copy of the text, so keep it bounded.
const COPY_LIMIT: u64 = 64 << 20;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Go {
    Left,
    Right,
    WordLeft,
    WordRight,
    Rows(i64),
    Home,
    End,
    Top,
    Bottom,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Command {
    Insert(String),
    /// Clipboard commands carry the window that owns the clipboard.
    Copy(isize),
    Cut(isize),
    Paste(isize),
    Erase {
        forward: bool,
        word: bool,
    },
    Undo,
    Redo,
    SelectAll,
    Go {
        to: Go,
        select: bool,
    },
    Point {
        line: u64,
        column: usize,
        select: bool,
    },
    Word {
        line: u64,
        column: usize,
    },
    Allow(bool),
    Save(Save),
    StopSaving,
    /// Replace the file with a former version of it.
    Restore(PathBuf),
    /// Set or remove a bookmark. Without a line it is the caret's, or that of
    /// the first row on screen.
    Mark(Option<u64>, Rows),
    NextMark {
        forward: bool,
        rows: Rows,
    },
    ClearMarks,
    /// Add bookmarks from the last session.
    Marks(Vec<u64>),
    /// Only bring the caret on screen.
    Reveal,
    /// Select the next match, or the one before.
    FindNext {
        forward: bool,
        rows: Rows,
    },
    /// Replace the selected match and go to the next one.
    ReplaceNext(Swap, Rows),
    ReplaceAll(Swap),
    /// Go to a row in the list of matches, which was this version.
    GoMatch(usize, u64),
    /// Go to a match that the search in a folder found.
    Show(Goal),
    /// Stop searching, replacing or exporting.
    StopSearch,
    /// Write the lines with a match to a file. If there is one already, it has
    /// to be from before the reader was `asked` to replace it.
    Export {
        path: PathBuf,
        asked: Instant,
        /// The files in the tabs. Another path can lead to one of them.
        open: Vec<PathBuf>,
    },
}

/// The new text for matches, and what the reader looked for when asking.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Swap {
    pub find: Option<Arc<Find>>,
    pub text: String,
}

/// The first line on screen and the number of rows, if the lines have numbers.
pub type Rows = Option<(u64, usize)>;

/// Where and how to save. Without a path the file is saved in its place.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Save {
    pub path: Option<PathBuf>,
    pub utf8: bool,
    /// Replace the file even if another program changed it.
    pub overwrite: bool,
}

impl Command {
    /// Whether the command changes the text.
    pub fn edits(&self) -> bool {
        matches!(
            self,
            Self::Insert(_)
                | Self::Cut(_)
                | Self::Paste(_)
                | Self::Erase { .. }
                | Self::Undo
                | Self::Redo
                | Self::ReplaceNext(..)
                | Self::ReplaceAll(_)
        )
    }
    /// Whether the caret has to be on screen afterwards.
    pub fn reveals(&self) -> bool {
        let moves = matches!(self, Self::Go { .. } | Self::Point { .. });
        let edits = self.edits() && !matches!(self, Self::ReplaceAll(_));
        edits || moves || matches!(self, Self::NextMark { .. } | Self::Reveal | Self::Show(_))
    }
}

/// What is drawn around the text of one row, in cells from its left edge.
#[derive(Clone, Default, PartialEq, Debug)]
pub struct Look {
    pub changed: bool,
    pub marked: bool,
    pub select: Option<(usize, usize)>,
    /// The matches of the search.
    pub found: Vec<(usize, usize)>,
    pub caret: Option<usize>,
    pub underline: Option<(usize, usize)>,
}

#[derive(Default)]
pub struct Caret {
    anchor: u64,
    head: u64,
    /// A search put it there, so it can be in a character.
    found: bool,
    /// The column that vertical moves try to keep.
    goal: Option<usize>,
    /// Line and column of both ends of the selection and of the caret.
    from: (u64, usize),
    to: (u64, usize),
    pub at: (u64, usize),
    /// What the last command changed.
    pub change: Option<Change>,
}

impl Caret {
    pub fn range(&self) -> Range<u64> {
        self.anchor.min(self.head)..self.anchor.max(self.head)
    }

    fn jump(&mut self, head: u64, select: bool) {
        self.head = head;
        if !select {
            self.anchor = head;
        }
        (self.goal, self.found) = (None, false);
    }

    fn replace(&mut self, buffer: &mut Buffer, text: &str, kind: Edit) -> io::Result<()> {
        let range = self.range();
        let end = range.start + text.len() as u64;
        self.edit(buffer, range, text, kind, self.anchor..self.head)?;
        self.jump(end, false);
        Ok(())
    }

    fn edit(
        &mut self,
        buffer: &mut Buffer,
        old: Range<u64>,
        text: &str,
        kind: Edit,
        caret: Range<u64>,
    ) -> io::Result<()> {
        buffer.edit(old.clone(), text, kind, caret)?;
        let added = text.len() as u64;
        self.change = (!old.is_empty() || added > 0).then_some(Change { old, added });
        Ok(())
    }

    /// Typed and pasted line endings follow the document.
    fn endings(&self, buffer: &Buffer, text: &str) -> io::Result<String> {
        if !text.contains(['\r', '\n']) {
            return Ok(text.to_owned());
        }
        let beside = buffer.beside(&self.range())?;
        Ok(with_endings(text, buffer.index.eol, beside))
    }

    /// Put the caret at a line and column again, as close as the text allows.
    pub fn place(&mut self, buffer: &mut Buffer, (line, column): (u64, usize)) -> io::Result<()> {
        let at = buffer.at(line.clamp(1, buffer.lines()), column)?;
        self.jump(at, false);
        self.settle(buffer)
    }

    /// The selection from its fixed end to the caret.
    pub fn ends(&self) -> Range<u64> {
        self.anchor..self.head
    }

    /// A match can start or end in a character, also when the search is over. The
    /// page shows all of that as selected, so an edit by hand and a copy take all of it.
    /// What was just typed can be in one, too, and the next letter comes after it.
    pub fn whole(&self, buffer: &mut Buffer) -> io::Result<Range<u64>> {
        let range = self.range();
        if range.is_empty() && !self.found {
            return Ok(range);
        }
        let start = buffer.edge(range.start, false)?;
        let end = if range.is_empty() {
            start
        } else {
            buffer.edge(range.end, true)?
        };
        Ok(start..end)
    }

    pub fn take_whole(&mut self, buffer: &mut Buffer) -> io::Result<()> {
        let whole = self.whole(buffer)?;
        if whole != self.range() {
            self.select(buffer, whole)?;
        }
        Ok(())
    }

    pub fn select(&mut self, buffer: &mut Buffer, range: Range<u64>) -> io::Result<()> {
        self.jump(range.start, false);
        self.jump(range.end, true);
        self.found = true;
        buffer.seal();
        self.settle(buffer)
    }

    /// Find the lines and columns once the commands are done.
    pub fn settle(&mut self, buffer: &mut Buffer) -> io::Result<()> {
        let Range { start, end } = self.range();
        self.from = buffer.place(start)?;
        self.to = if start == end {
            self.from
        } else {
            buffer.place_end(end)?
        };
        self.at = if self.head == start {
            self.from
        } else {
            self.to
        };
        Ok(())
    }

    /// Run one command. Return why it did nothing, if the reader should know.
    pub fn run(
        &mut self,
        buffer: &mut Buffer,
        command: Command,
    ) -> io::Result<Option<&'static str>> {
        match command {
            Command::Insert(text) => {
                let text = self.endings(buffer, &text)?;
                self.replace(buffer, &text, Edit::Type)?;
            }
            Command::Copy(window) => return self.copy(buffer, window),
            Command::Cut(window) => {
                if let Some(note) = self.copy(buffer, window)? {
                    return Ok(Some(note));
                }
                self.replace(buffer, "", Edit::Other)?;
            }
            Command::Paste(window) => match platform::paste(window) {
                Ok(Some(text)) => {
                    let text = self.endings(buffer, &text)?;
                    self.replace(buffer, &text, Edit::Other)?;
                }
                Ok(None) => return Ok(Some("剪貼簿沒有文字內容。")),
                Err(_) => return Ok(Some("無法讀取剪貼簿。請稍後再試一次。")),
            },
            Command::Erase { forward, word } => {
                if self.anchor != self.head {
                    self.replace(buffer, "", Edit::Other)?;
                    return Ok(None);
                }
                let other = if word {
                    buffer.word(self.head, forward)?
                } else {
                    buffer.step(self.head, forward)?
                };
                let range = other.min(self.head)..other.max(self.head);
                let start = range.start;
                self.edit(buffer, range, "", Edit::Erase, self.head..self.head)?;
                self.jump(start, false);
            }
            Command::Undo => {
                let Some((before, change)) = buffer.undo() else {
                    return Ok(None);
                };
                self.change = Some(change);
                self.jump(before.start, false);
                self.jump(before.end, true);
            }
            Command::Redo => {
                if let Some((after, change)) = buffer.redo() {
                    self.change = Some(change);
                    self.jump(after, false);
                }
            }
            Command::SelectAll => {
                self.jump(0, false);
                self.jump(buffer.len(), true);
                buffer.seal();
            }
            Command::Go { to, select } => self.go(buffer, to, select)?,
            Command::Point {
                line,
                column,
                select,
            } => {
                let at = buffer.at(line.clamp(1, buffer.lines()), column)?;
                self.jump(at, select);
                buffer.seal();
            }
            Command::Word { line, column } => {
                let at = buffer.at(line.clamp(1, buffer.lines()), column)?;
                let word = buffer.word_around(at)?;
                self.jump(word.start, false);
                self.jump(word.end, true);
                buffer.seal();
            }
            // The document takes care of the others.
            _ => {}
        }
        Ok(None)
    }

    /// The selection stays as it is, or a match would not be known any more.
    fn copy(&self, buffer: &mut Buffer, window: isize) -> io::Result<Option<&'static str>> {
        let range = self.whole(buffer)?;
        if range.is_empty() {
            return Ok(None);
        }
        if range.end - range.start > COPY_LIMIT {
            return Ok(Some(
                "選取範圍超過 64 MiB，無法放進剪貼簿。請縮小選取範圍。",
            ));
        }
        let text = buffer.text(range, &AtomicBool::new(false))?;
        Ok(platform::copy(window, &text)
            .err()
            .map(|_| "無法寫入剪貼簿。文字沒有變更，請稍後再試一次。"))
    }

    fn go(&mut self, buffer: &mut Buffer, to: Go, select: bool) -> io::Result<()> {
        buffer.seal();
        let range = self.range();
        let collapse = !select && !range.is_empty();
        let at = match to {
            Go::Left if collapse => buffer.edge(range.start, false)?,
            Go::Right if collapse => buffer.edge(range.end, true)?,
            Go::Left | Go::Right => buffer.step(self.head, to == Go::Right)?,
            Go::WordLeft | Go::WordRight => buffer.word(self.head, to == Go::WordRight)?,
            Go::Home => buffer.row(buffer.line(self.head)?)?.start,
            Go::End => buffer.row(buffer.line(self.head)?)?.end,
            Go::Top => 0,
            Go::Bottom => buffer.len(),
            Go::Rows(n) => {
                let (line, column) = buffer.place(self.head)?;
                let goal = self.goal.unwrap_or(column);
                let next = line.saturating_add_signed(n).clamp(1, buffer.lines());
                let at = if next != line {
                    buffer.at(next, goal)?
                } else if n < 0 {
                    0
                } else {
                    buffer.len()
                };
                self.jump(at, select);
                self.goal = Some(goal);
                return Ok(());
            }
        };
        self.jump(at, select);
        Ok(())
    }

    /// Move a page as little as possible to show the caret. After a long jump
    /// put the caret in the middle. `whole` also shows where the selection
    /// starts, if it is on one line.
    pub fn reveal(&self, view: &mut Viewport, whole: bool) {
        let (line, column) = self.at;
        let rows = view.rows as u64;
        let last = view.top + rows - 1;
        if line + rows < view.top || line > last + rows {
            view.top = line.saturating_sub(rows / 2).max(1);
        } else if line < view.top {
            view.top = line;
        } else if line > last {
            view.top = line - rows + 1;
        }
        if column < view.left {
            view.left = column.saturating_sub(4);
        } else if column > view.left + view.width {
            view.left = column - view.width;
        }
        if whole && self.from.0 == line && self.from.1 < view.left {
            view.left = self.from.1.saturating_sub(4);
        }
    }

    pub fn look(&self, line: u64, text: &str, view: Viewport, caret: bool) -> Look {
        let mut look = Look::default();
        let shown = |column: usize| column.saturating_sub(view.left).min(view.width);
        if self.from != self.to && (self.from.0..=self.to.0).contains(&line) {
            let start = if line == self.from.0 {
                shown(self.from.1)
            } else {
                0
            };
            let end = if line == self.to.0 {
                shown(self.to.1)
            } else if text.is_empty() && view.left > 0 {
                0
            } else {
                // The line ending counts as one cell.
                (columns(text) + 1).min(view.width)
            };
            look.select = (start < end).then_some((start, end));
        }
        let (at, column) = self.at;
        let inside = (view.left..=view.left + view.width).contains(&column);
        look.caret = (caret && at == line && inside).then(|| column - view.left);
        look
    }

    /// Describe the selection for the status bar.
    pub fn selected(&self) -> Option<String> {
        match self.to.0 - self.from.0 {
            0 if self.from == self.to => None,
            0 => Some(format!("已選 {} 欄", self.to.1 - self.from.1)),
            n => Some(format!("已選 {} 行", n + 1)),
        }
    }
}

/// Next to a lone CR or LF a line ending is written in full, or both would
/// count as one.
fn with_endings(text: &str, eol: Option<Eol>, (cr, lf): (bool, bool)) -> String {
    let text = text.replace("\r\n", "\n").replace('\r', "\n");
    let mut text = match eol {
        Some(Eol::Lf) => text,
        Some(Eol::CrLf) => text.replace('\n', "\r\n"),
        Some(Eol::Cr) => text.replace('\n', "\r"),
        None => text.replace('\n', platform::newline()),
    };
    if cr && text.starts_with('\n') {
        text.insert(0, '\r');
    }
    if lf && text.ends_with('\r') {
        text.push('\n');
    }
    text
}

/// Text that an input method has not committed yet, shown at the caret. The
/// row moves left if the text would leave the page.
pub fn compose(
    text: &str,
    look: &Look,
    preedit: &str,
    cursor: usize,
    width: usize,
) -> (String, Look) {
    let caret = look.caret.unwrap_or(0);
    let mut at = 0;
    for run in stratapad_core::cells(text) {
        if run.0 >= caret {
            break;
        }
        at = run.1.end;
    }
    let (mut left, right) = text.split_at(at);
    let room = width.saturating_sub(columns(preedit));
    let over = columns(left).saturating_sub(room);
    if over > 0 {
        let cut = stratapad_core::cells(left).find(|c| c.0 >= over);
        left = &left[cut.map_or(left.len(), |c| c.1.start)..];
    }
    let start = columns(left);
    let head = preedit.floor_char_boundary(cursor);
    let look = Look {
        changed: look.changed,
        marked: look.marked,
        select: None,
        found: Vec::new(),
        caret: Some(start + columns(&preedit[..head])),
        underline: Some((start, start + columns(preedit))),
    };
    (format!("{left}{preedit}{right}"), look)
}

#[cfg(test)]
mod tests {
    use super::*;
    use stratapad_core::FileSource;

    fn with(text: &str, check: impl FnOnce(&mut Buffer, &mut Caret)) {
        use std::sync::atomic::{AtomicU32, Ordering};
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let name = format!(
            "stratapad-editor-{}-{}.txt",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        );
        let path = std::env::temp_dir().join(name);
        std::fs::write(&path, text).unwrap();
        let source = FileSource::open(&path).unwrap();
        let index = loop {
            // Other tests may use every index slot.
            if let Ok(job) = source.start_index() {
                break job.finish(&source).unwrap();
            }
            std::thread::yield_now();
        };
        let mut buffer = Buffer::new(index).unwrap();
        let mut caret = Caret::default();
        caret.place(&mut buffer, (1, 0)).unwrap();
        check(&mut buffer, &mut caret);
        drop(buffer);
        std::fs::remove_file(path).unwrap();
    }

    fn all(buffer: &Buffer) -> String {
        buffer
            .text(0..buffer.len(), &AtomicBool::new(false))
            .unwrap()
    }

    fn go(to: Go, select: bool) -> Command {
        Command::Go { to, select }
    }

    #[test]
    fn typing_replaces_the_selection_and_undo_restores_it() {
        with("one\r\ntwo\r\nend", |buffer, caret| {
            let mut run = |command| {
                assert_eq!(caret.run(buffer, command).unwrap(), None);
                caret.settle(buffer).unwrap();
                (all(buffer), caret.range())
            };
            run(go(Go::Rows(1), false));
            assert_eq!(run(go(Go::End, true)).1, 5..8);
            run(Command::Insert("中".into()));
            // A typed line ending follows the document.
            let typed = run(Command::Insert("\n".into()));
            assert_eq!(typed, ("one\r\n中\r\n\r\nend".into(), 10..10));
            // Typing without a pause in between is one step.
            assert_eq!(run(Command::Undo), ("one\r\ntwo\r\nend".into(), 5..8));
            assert_eq!(run(Command::Redo).0, "one\r\n中\r\n\r\nend");
            let erase = |forward| Command::Erase {
                forward,
                word: false,
            };
            run(go(Go::Home, false));
            assert_eq!(run(erase(false)).0, "one\r\n中\r\nend");
            assert_eq!(run(erase(false)).0, "one\r\n\r\nend");
            assert_eq!(run(erase(true)).0, "one\r\nend");
            run(Command::SelectAll);
            assert_eq!(run(erase(true)), (String::new(), 0..0));
        });
    }

    #[test]
    fn vertical_moves_keep_the_column_across_short_rows() {
        with("中文字中文字\n\nabcdef中文", |buffer, caret| {
            let mut at = |command| {
                caret.run(buffer, command).unwrap();
                caret.settle(buffer).unwrap();
                caret.at
            };
            let point = Command::Point {
                line: 1,
                column: 8,
                select: false,
            };
            assert_eq!(at(point), (1, 8));
            assert_eq!(at(go(Go::Rows(1), false)), (2, 0));
            assert_eq!(at(go(Go::Rows(1), false)), (3, 8));
            // There is no further row, so the caret takes the end.
            assert_eq!(at(go(Go::Rows(1), false)), (3, 10));
            assert_eq!(at(go(Go::Rows(-9), false)), (1, 8));
            assert_eq!(at(go(Go::Left, false)), (1, 6));
            assert_eq!(at(go(Go::Rows(2), false)), (3, 6));
            // Leaving a selection goes to its side.
            at(go(Go::WordRight, true));
            assert_eq!(at(go(Go::Left, false)), (3, 6));
        });
    }

    #[test]
    fn looks_show_the_selection_line_endings_and_the_caret() {
        with("abcdef\n\nxyz", |buffer, caret| {
            for (line, column, select) in [(1, 4, false), (3, 2, true)] {
                let point = Command::Point {
                    line,
                    column,
                    select,
                };
                caret.run(buffer, point).unwrap();
            }
            caret.settle(buffer).unwrap();
            assert_eq!(caret.selected().unwrap(), "已選 3 行");
            let view = |left| Viewport {
                top: 1,
                left,
                rows: 3,
                width: 10,
            };
            let look = |line, text, left| caret.look(line, text, view(left), true);
            assert_eq!(look(1, "abcdef", 0).select, Some((4, 7)));
            assert_eq!(look(2, "", 0).select, Some((0, 1)));
            let last = look(3, "xyz", 0);
            assert_eq!((last.select, last.caret), (Some((0, 2)), Some(2)));
            assert_eq!(look(1, "ef", 4).select, Some((0, 3)));
            assert_eq!(look(3, "", 4), Look::default());
            assert_eq!(caret.look(3, "xyz", view(0), false).caret, None);
        });
    }

    #[test]
    fn the_page_follows_the_caret_as_little_as_possible() {
        let mut caret = Caret::default();
        let mut show = |at, top, left| {
            caret.at = at;
            let mut view = Viewport {
                top,
                left,
                rows: 10,
                width: 20,
            };
            caret.reveal(&mut view, false);
            (view.top, view.left)
        };
        assert_eq!(show((5, 0), 1, 0), (1, 0));
        assert_eq!(show((11, 20), 1, 0), (2, 0));
        assert_eq!(show((4, 21), 5, 0), (4, 1));
        assert_eq!(show((5, 30), 5, 40), (5, 26));
        assert_eq!(show((500, 0), 1, 0), (495, 0));
        assert_eq!(show((2, 0), 500, 0), (1, 0));
    }

    #[test]
    fn preedit_is_shown_at_the_caret_and_stays_on_the_page() {
        let look = Look {
            caret: Some(3),
            changed: true,
            ..Look::default()
        };
        let (text, shown) = compose("a中文b", &look, "ㄓㄨ", 3, 40);
        assert_eq!(text, "a中ㄓㄨ文b");
        let changed = shown.changed && shown.select.is_none();
        assert!(changed);
        assert_eq!((shown.caret, shown.underline), (Some(5), Some((3, 7))));
        let look = Look {
            caret: Some(10),
            ..Look::default()
        };
        let (text, shown) = compose("0123456789", &look, "中文", 6, 10);
        assert_eq!(text, "456789中文");
        assert_eq!((shown.caret, shown.underline), (Some(10), Some((6, 10))));
    }

    #[test]
    fn pasted_endings_follow_the_document() {
        let text = "a\r\nb\rc\n";
        let alone = (false, false);
        assert_eq!(with_endings(text, Some(Eol::Lf), alone), "a\nb\nc\n");
        assert_eq!(
            with_endings(text, Some(Eol::CrLf), alone),
            "a\r\nb\r\nc\r\n"
        );
        assert_eq!(with_endings("中", Some(Eol::Cr), (true, true)), "中");
        assert_eq!(with_endings("\n", Some(Eol::Lf), (true, true)), "\r\n");
        assert_eq!(with_endings("\n", Some(Eol::Cr), (true, true)), "\r\n");
    }
}
