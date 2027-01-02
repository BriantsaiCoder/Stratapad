//! An editable view of an indexed file. A piece names a range of the unchanged
//! file or of the text typed since, so an edit never copies the document.
use super::{page::Page, text::Replacement, *};
use marks::Move;
use std::{collections::BTreeSet, ops::Range};
use unicode_segmentation::UnicodeSegmentation;

pub(super) mod marks;

/// Horizontal step between known positions of a row longer than `SAMPLE`.
const CELL: u64 = 16 * 1024;
/// Longest piece of typed text, because an edit scans the pieces it touches.
pub(super) const TYPED: usize = 1 << 20;
const CR: u16 = 13;
const LF: u16 = 10;

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(super) struct Piece {
    /// Typed text in UTF-8. Otherwise bytes of the file in its own encoding.
    pub(super) added: bool,
    pub(super) start: u64,
    pub(super) len: u64,
    /// Line endings of the file before `start`. Unused for typed text.
    pub(super) before: u64,
    /// Line endings inside, as if nothing followed. A CR at the end is one.
    pub(super) breaks: u64,
    /// The first code unit is LF, or the last one is CR. Both together with a
    /// neighbour make a single ending.
    pub(super) lf: bool,
    pub(super) cr: bool,
}

/// One replacement in the piece list, or one that was taken back. It holds the
/// exact pieces of the other side, and how many of the present ones they replace.
struct Step {
    at: usize,
    other: Vec<Piece>,
    here: usize,
    before: Range<u64>,
    after: u64,
    moves: Vec<Move>,
}

/// Where an undo or a redo changed the text, and how long the new text is.
#[derive(Clone, Debug, PartialEq)]
pub struct Change {
    pub old: Range<u64>,
    pub added: u64,
}

/// Consecutive edits of one kind form one undo step.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Edit {
    Type,
    Erase,
    Other,
}

/// A row without its line ending, and where the next one starts.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Row {
    pub start: u64,
    pub end: u64,
    pub next: u64,
}

/// Known columns of a row that is too long to measure for every page.
struct Long {
    start: u64,
    cells: Vec<(usize, u64)>,
}

#[derive(Clone, Copy)]
enum Goal {
    Column(usize),
    Offset(u64),
}

/// The last block of the file that one operation read.
#[derive(Default)]
struct Block {
    at: u64,
    data: Vec<u8>,
}

/// Decoded text and the position of its characters. Characters between two
/// entries take as many bytes in the document as in the text.
#[derive(Default)]
pub(super) struct Slice {
    pub text: String,
    map: Vec<(usize, u64)>,
    pub end: u64,
}

impl Slice {
    /// The same text, with its positions.
    pub fn part(&self, range: Range<usize>) -> Self {
        let text = &self.text[range.clone()];
        let map = text.char_indices();
        Self {
            map: map
                .map(|(i, _)| (i, self.offset(range.start + i)))
                .collect(),
            text: text.into(),
            end: self.offset(range.end),
        }
    }

    pub fn offset(&self, at: usize) -> u64 {
        if at == self.text.len() {
            return self.end;
        }
        let (text, offset) = self.map[self.map.partition_point(|m| m.0 <= at) - 1];
        offset + (at - text) as u64
    }

    /// The place in the text of a character that starts in it.
    pub fn find(&self, at: u64) -> usize {
        if at == self.end {
            return self.text.len();
        }
        let (text, offset) = self.map[self.map.partition_point(|m| m.1 <= at) - 1];
        text + (at - offset) as usize
    }

    /// Drop the text before `at`.
    pub fn cut(&mut self, at: usize) {
        if at == self.text.len() {
            self.text.clear();
            self.map.clear();
            return;
        }
        let start = self.offset(at);
        self.map
            .drain(..self.map.partition_point(|m| m.0 <= at) - 1);
        self.map[0] = (at, start);
        self.map.iter_mut().for_each(|m| m.0 -= at);
        self.text.drain(..at);
    }
}

/// A part of a row, as text.
pub struct Excerpt {
    pub(super) slice: Slice,
    pub(super) column: usize,
    /// Whether the line goes on before and behind the text.
    pub cut: (bool, bool),
}

impl Excerpt {
    pub fn text(&self) -> &str {
        &self.slice.text
    }
    /// The position in the document.
    pub fn offset(&self, at: usize) -> u64 {
        self.slice.offset(at)
    }
    /// The place in the text of a position in the document.
    pub fn find(&self, at: u64) -> usize {
        let text = self.text();
        let mut starts = text.char_indices().map(|c| c.0);
        starts.find(|&i| self.offset(i) >= at).unwrap_or(text.len())
    }
    /// The text as a page shows it, up to this many columns.
    pub fn shown(&self, width: usize) -> String {
        let mut page = Page {
            rows: vec![String::new()],
            ..Page::default()
        };
        let view = Viewport {
            top: 1,
            left: 0,
            rows: 1,
            width,
        };
        page.append(self.text(), &mut 0, view);
        page.rows.remove(0)
    }
    /// The columns that parts of the text take. The parts are in order.
    pub fn columns(&self, parts: &[Range<usize>]) -> Vec<(usize, usize)> {
        page::spans(self.text(), self.column, parts)
    }
}

pub struct Buffer {
    pub index: LineIndex,
    added: Arc<String>,
    pieces: Arc<Vec<Piece>>,
    /// The length and the line endings up to the end of each piece.
    ends: Vec<(u64, u64)>,
    undo: Vec<Step>,
    redo: Vec<Step>,
    /// The kind of the last step while the next edit may still join it.
    open: Option<Edit>,
    /// Undo depth on disk. None once no undo or redo can lead there.
    saved: Option<usize>,
    /// The same for the last snapshot.
    taken: Option<usize>,
    pub format: Format,
    /// The pieces on disk, and their positions in the order of their sources.
    disk: Arc<Vec<Piece>>,
    places: Vec<usize>,
    longs: Vec<Long>,
    /// The lines with a bookmark.
    pub marks: BTreeSet<u64>,
}

fn invalid(what: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, what)
}

/// Positions after each line ending. A CR at the very end counts as one.
pub fn endings(text: &[u8]) -> impl Iterator<Item = usize> {
    memchr::memchr2_iter(b'\r', b'\n', text)
        .filter(|&i| text[i] == b'\n' || text.get(i + 1) != Some(&b'\n'))
        .map(|i| i + 1)
}

/// How much text two lists of pieces share from one end on.
fn shared<'a>(
    a: impl IntoIterator<Item = &'a Piece>,
    b: impl IntoIterator<Item = &'a Piece>,
    back: bool,
) -> u64 {
    let (mut a, mut b) = (a.into_iter().copied(), b.into_iter().copied());
    let (mut p, mut q, mut size) = (a.next(), b.next(), 0);
    let edge = |p: &Piece| (p.added, if back { p.start + p.len } else { p.start });
    while let (Some(one), Some(other)) = (&mut p, &mut q)
        && edge(one) == edge(other)
    {
        let len = one.len.min(other.len);
        size += len;
        for piece in [&mut *one, &mut *other] {
            piece.len -= len;
            piece.start += if back { 0 } else { len };
        }
        if one.len == 0 {
            p = a.next();
        }
        if q.is_some_and(|q| q.len == 0) {
            q = b.next();
        }
    }
    size
}

fn places(pieces: &[Piece]) -> Vec<usize> {
    let mut places: Vec<_> = (0..pieces.len()).collect();
    places.sort_unstable_by_key(|&i| (pieces[i].added, pieces[i].start));
    places
}

impl LineIndex {
    /// Count the line endings up to `at`, and tell whether `at` splits a CRLF.
    fn rank(&self, at: u64) -> io::Result<(u64, bool)> {
        let i = self.checkpoints.partition_point(|&p| p <= at) - 1;
        let mut from = (i as u64 * STEP, self.checkpoints[i]);
        let gap = self.gaps.partition_point(|g| g.1 <= at);
        if let Some(&(line, pos)) = self.gaps[..gap].last() {
            from = from.max((line - 1, pos));
        }
        if let Some((line, end, next)) = self.long(at) {
            if at <= end {
                return Ok((line - 1, false));
            }
            from = from.max(if at >= next {
                (line, next)
            } else {
                (line - 1, end)
            });
        }
        let (mut count, start) = from;
        let mut cut = false;
        if start < at {
            let last = |pos, data: &[u8]| Ok(data.len().min((at - pos) as usize));
            self.source.scan(
                start,
                SAMPLE,
                &AtomicBool::new(false),
                None,
                last,
                |end, eol| {
                    count += 1;
                    cut = eol == Eol::Cr && end == at;
                    true
                },
            )?;
        }
        let size = self.source.unit();
        if cut && at + size <= self.source.bytes {
            let mut unit = [0; 2];
            let unit = &mut unit[..size as usize];
            self.source.read_at(at, unit)?;
            cut = self.source.code(unit) == LF;
            count -= u64::from(cut);
        } else {
            cut = false;
        }
        Ok((count, cut))
    }
}

impl FileSource {
    pub(super) fn unit(&self) -> u64 {
        if self.wide() { 2 } else { 1 }
    }
    /// The unit that ends `len` bytes after the start of another one. The file
    /// may be cut inside its last unit, which is no character then.
    fn unit_before(&self, len: u64) -> u64 {
        match len % self.unit() {
            0 => self.unit(),
            cut => cut,
        }
    }
    pub(super) fn code(&self, unit: &[u8]) -> u16 {
        match *unit {
            [a, b, ..] if self.encoding == encoding_rs::UTF_16LE => u16::from_le_bytes([a, b]),
            [a, b, ..] if self.wide() => u16::from_be_bytes([a, b]),
            _ if self.wide() => 0,
            _ => unit[0].into(),
        }
    }
}

impl Buffer {
    pub fn new(index: LineIndex) -> io::Result<Self> {
        let start = index.source.bom as u64;
        let mut buffer = Self {
            added: Arc::default(),
            pieces: Arc::default(),
            ends: Vec::new(),
            undo: Vec::new(),
            redo: Vec::new(),
            open: None,
            saved: Some(0),
            taken: None,
            format: Format {
                encoding: index.encoding,
                bom: start > 0,
            },
            disk: Arc::default(),
            places: Vec::new(),
            longs: Vec::new(),
            marks: BTreeSet::new(),
            index,
        };
        if buffer.index.source.bytes > start {
            let whole = buffer.original(start, buffer.index.source.bytes)?;
            buffer.pieces = Arc::new(vec![whole]);
            buffer.count(0);
        }
        buffer.disk = buffer.pieces.clone();
        buffer.places = places(&buffer.disk);
        Ok(buffer)
    }

    pub fn lines(&self) -> u64 {
        self.ends.last().map_or(0, |end| end.1) + 1
    }
    /// Length in bytes. Typed text counts in UTF-8 until it is saved.
    pub fn len(&self) -> u64 {
        self.ends.last().map_or(0, |end| end.0)
    }
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
    pub fn dirty(&self) -> bool {
        self.saved != Some(self.undo.len())
    }
    pub fn can_redo(&self) -> bool {
        !self.redo.is_empty()
    }
    /// The first edit locks the source file against other programs.
    pub fn locks(&self) -> bool {
        self.index.source.held.get().is_some()
    }
    pub fn source(&self) -> &Arc<FileSource> {
        &self.index.source
    }
    /// The next edit starts a new undo step.
    pub fn seal(&mut self) {
        self.open = None;
    }

    /// Freeze the document for a save. Report it with `saved` once it is done.
    pub fn snapshot(&mut self) -> Snapshot {
        self.seal();
        self.taken = Some(self.undo.len());
        self.now()
    }

    /// The document as it is, to look at it while editing goes on.
    pub fn now(&self) -> Snapshot {
        Snapshot {
            source: self.index.source.clone(),
            base: self.index.encoding,
            added: self.added.clone(),
            pieces: self.pieces.clone(),
            format: self.format,
            counted: true,
        }
    }

    /// The snapshot is on disk now.
    pub fn saved(&mut self, snapshot: &Snapshot) {
        self.saved = self.taken.take();
        self.disk = snapshot.pieces.clone();
        self.places = places(&self.disk);
    }

    /// The file is shown as it was opened.
    fn untouched(&self) -> bool {
        match self.pieces[..] {
            [] => self.index.source.bytes == self.index.source.bom as u64,
            [p] => !p.added && p.len + self.index.source.bom as u64 == self.index.source.bytes,
            _ => false,
        }
    }

    /// Describe the file bytes from `start` to `end`.
    fn original(&self, start: u64, end: u64) -> io::Result<Piece> {
        let source = &self.index.source;
        let unit = source.unit().min(end - start) as usize;
        let mut edge = [0; 2];
        source.read_at(start, &mut edge[..unit])?;
        let lf = source.code(&edge[..unit]) == LF;
        let unit = source.unit_before(end - start);
        let edge = &mut edge[..unit as usize];
        source.read_at(end - unit, edge)?;
        let cr = source.code(edge) == CR;
        let (before, _) = self.index.rank(start)?;
        let (after, cut) = self.index.rank(end)?;
        Ok(Piece {
            added: false,
            start,
            len: end - start,
            before,
            breaks: after - before + u64::from(cut),
            lf,
            cr,
        })
    }

    fn typed(&self, start: u64, end: u64) -> Piece {
        let text = &self.added.as_bytes()[start as usize..end as usize];
        Piece {
            added: true,
            start,
            len: end - start,
            before: 0,
            breaks: endings(text).count() as u64,
            lf: text.first() == Some(&b'\n'),
            cr: text.last() == Some(&b'\r'),
        }
    }

    fn part(&self, piece: Piece, from: u64, to: u64) -> io::Result<Piece> {
        let (start, end) = (piece.start + from, piece.start + to);
        if piece.added {
            Ok(self.typed(start, end))
        } else {
            self.original(start, end)
        }
    }

    /// The piece that holds the byte at `at`, and where the piece starts.
    fn find(&self, at: u64) -> (usize, u64) {
        let i = self.ends.partition_point(|end| end.0 <= at);
        (i, self.base(i).0)
    }

    /// The length and the line endings before a piece.
    fn base(&self, i: usize) -> (u64, u64) {
        i.checked_sub(1).map_or((0, 0), |i| self.ends[i])
    }

    /// Whether the piece starts with the second half of a line ending.
    fn joined(&self, i: usize) -> bool {
        i > 0 && self.pieces[i - 1].cr && self.pieces[i].lf
    }

    /// Replace `range` with `text`. `caret` is the selection to restore on undo.
    pub fn edit(
        &mut self,
        range: Range<u64>,
        text: &str,
        kind: Edit,
        caret: Range<u64>,
    ) -> io::Result<()> {
        if range.start > range.end || range.end > self.len() {
            return Err(invalid("edit outside document"));
        }
        if range.is_empty() && text.is_empty() {
            return Ok(());
        }
        self.index.source.hold()?;
        let moves = !range.is_empty() || text.contains(['\r', '\n']);
        let spot = if moves {
            let line = self.line(range.start)?;
            Some((line, self.offset(line)? < range.start, self.lines()))
        } else {
            None
        };
        let joins = self.joins(&range, text, kind);
        let (mut i, base) = self.find(range.start);
        let (mut j, last) = self.find(range.end);
        let (head, tail) = (range.start - base, range.end - last);
        let mut new = Vec::new();
        if head > 0 {
            new.push(self.part(self.pieces[i], 0, head)?);
        }
        let rest = if tail > 0 {
            let piece = self.pieces[j];
            j += 1;
            Some(self.part(piece, tail, piece.len)?)
        } else {
            None
        };
        if !text.is_empty() {
            let mut start = self.added.len();
            Arc::make_mut(&mut self.added).push_str(text);
            // Typing on extends the last piece instead of adding one.
            let before = i.checked_sub(1).filter(|_| head == 0);
            if let Some(p) = before.map(|i| self.pieces[i])
                && p.added
                && p.start + p.len == start as u64
                && p.len as usize + text.len() <= TYPED
            {
                start = p.start as usize;
                i -= 1;
            }
            while start < self.added.len() {
                let end = self.added.floor_char_boundary(start + TYPED);
                new.push(self.typed(start as u64, end as u64));
                start = end;
            }
        }
        new.extend(rest);
        let mut step = Step {
            at: i,
            other: Vec::new(),
            here: new.len(),
            before: caret,
            after: range.start + text.len() as u64,
            moves: Vec::new(),
        };
        self.shift(&range, text.len() as u64);
        step.other = Arc::make_mut(&mut self.pieces).splice(i..j, new).collect();
        self.count(i);
        if let Some((line, head, lines)) = spot {
            let added = endings(text.as_bytes()).count() as u64;
            let removed = (lines + added).saturating_sub(self.lines());
            if removed + added > 0 {
                let mut lines = Move {
                    line,
                    head,
                    removed,
                    added,
                    before: Vec::new(),
                    after: Vec::new(),
                };
                lines.run(&mut self.marks);
                step.moves.push(lines);
            }
        }
        self.forget_redo();
        self.open = Some(kind);
        match self.undo.last_mut().filter(|_| joins) {
            Some(last) => last.merge(step),
            None => self.undo.push(step),
        }
        Ok(())
    }

    /// Whether an edit continues the last undo step.
    fn joins(&self, range: &Range<u64>, text: &str, kind: Edit) -> bool {
        let Some(last) = self.undo.last().filter(|_| self.open == Some(kind)) else {
            return false;
        };
        match kind {
            // A new word starts a new step.
            Edit::Type => {
                let space = self.added.ends_with(char::is_whitespace);
                range.is_empty()
                    && range.start == last.after
                    && !(space && text.starts_with(|c: char| !c.is_whitespace()))
            }
            Edit::Erase => text.is_empty() && [range.start, range.end].contains(&last.after),
            Edit::Other => false,
        }
    }

    /// A new step takes the place of those that were undone.
    fn forget_redo(&mut self) {
        self.redo.clear();
        for depth in [&mut self.saved, &mut self.taken] {
            *depth = depth.filter(|&depth| depth <= self.undo.len());
        }
    }

    /// Replace many ranges in one step. The text must be the one that the
    /// replacement was made for. Return the position that a line and a column
    /// have in the new text.
    pub fn replace(
        &mut self,
        new: Replacement,
        caret: Range<u64>,
        (line, column): (u64, usize),
    ) -> io::Result<u64> {
        if !Arc::ptr_eq(&new.from, &self.pieces) {
            return Err(invalid("the document has changed"));
        }
        self.index.source.hold()?;
        Arc::make_mut(&mut self.added).push_str(&new.text);
        let mut step = Step {
            at: 0,
            here: self.pieces.len(),
            other: new.pieces,
            before: caret,
            after: 0,
            moves: new.moves,
        };
        drop(new.from);
        self.swap(&mut step);
        step.moves
            .iter_mut()
            .for_each(|lines| lines.run(&mut self.marks));
        let after = self.at(line.min(self.lines()), column);
        if after.is_err() {
            // Either everything happened or nothing did.
            self.swap(&mut step);
            for lines in step.moves.iter().rev() {
                lines.back(&mut self.marks);
            }
        }
        step.after = after?;
        self.forget_redo();
        let after = step.after;
        self.undo.push(step);
        Ok(after)
    }

    /// Return the selection from before the step, and what changed.
    pub fn undo(&mut self) -> Option<(Range<u64>, Change)> {
        let mut step = self.undo.pop()?;
        let change = self.swap(&mut step);
        for lines in step.moves.iter().rev() {
            lines.back(&mut self.marks);
        }
        let caret = step.before.clone();
        self.redo.push(step);
        Some((caret, change))
    }

    pub fn redo(&mut self) -> Option<(u64, Change)> {
        let mut step = self.redo.pop()?;
        let change = self.swap(&mut step);
        for lines in &step.moves {
            lines.again(&mut self.marks);
        }
        let caret = step.after;
        self.undo.push(step);
        Some((caret, change))
    }

    /// Add bookmarks on lines as they were before the first edit. Return where
    /// they are in the text that was saved last, and in that of a running save.
    pub fn late_marks(&mut self, mut marks: BTreeSet<u64>) -> [BTreeSet<u64>; 2] {
        let depths = [self.saved, self.taken, Some(self.undo.len())];
        let mut found = [(); 3].map(|()| marks.clone());
        // Undo and redo have to know them, too.
        let steps = self.undo.iter_mut().chain(self.redo.iter_mut().rev());
        for (step, depth) in steps.zip(1..) {
            for lines in &mut step.moves {
                lines.join(&mut marks);
            }
            for (found, _) in found.iter_mut().zip(depths).filter(|f| f.1 == Some(depth)) {
                found.clone_from(&marks);
            }
        }
        let [saved, taken, now] = found;
        self.marks.extend(now.range(..=self.lines()));
        [saved, taken]
    }

    /// Remove every bookmark, also those that an undo would bring back.
    pub fn clear_marks(&mut self) {
        self.marks.clear();
        let steps = self.undo.iter_mut().chain(&mut self.redo);
        for lines in steps.flat_map(|step| &mut step.moves) {
            lines.before.clear();
            lines.after.clear();
        }
    }

    /// Exchange the pieces of a step with the present ones.
    fn swap(&mut self, step: &mut Step) -> Change {
        let range = step.at..step.at + step.here;
        let start = self.base(range.start).0;
        let mut old = start..self.base(range.end).0;
        step.here = step.other.len();
        let pieces = Arc::make_mut(&mut self.pieces);
        step.other = pieces.splice(range, step.other.drain(..)).collect();
        self.longs.clear();
        self.count(step.at);
        self.seal();
        let mut added = self.base(step.at + step.here).0 - start;
        // Pieces that were only cut hold text that stays.
        let (was, is) = (&step.other, &self.pieces[step.at..step.at + step.here]);
        let head = shared(was, is, false);
        let most = added.min(old.end - old.start) - head;
        let tail = shared(was.iter().rev(), is.iter().rev(), true).min(most);
        old = old.start + head..old.end - tail;
        added -= head + tail;
        Change { old, added }
    }

    /// Count again from a piece on.
    fn count(&mut self, from: usize) {
        self.ends.truncate(from);
        self.ends.reserve(self.pieces.len() - from);
        for i in from..self.pieces.len() {
            let ((len, breaks), p) = (self.base(i), self.pieces[i]);
            let own = p.breaks - u64::from(self.joined(i));
            self.ends.push((len + p.len, breaks + own));
        }
    }

    /// Keep what is known about long rows that an edit leaves alone.
    fn shift(&mut self, range: &Range<u64>, added: u64) {
        self.longs.retain_mut(|long| {
            if long.start > range.end {
                let moved = |at: &mut u64| *at = *at - (range.end - range.start) + added;
                moved(&mut long.start);
                long.cells.iter_mut().for_each(|c| moved(&mut c.1));
            } else if long.start < range.start {
                // The character before the edit can join what follows it now.
                long.cells.retain(|c| c.1 < range.start);
            } else {
                return false;
            }
            true
        });
    }

    /// Where a line starts: its piece, the position inside, the endings of the
    /// piece up to there and the position in the document.
    fn locate(&self, line: u64) -> io::Result<(usize, u64, u64, u64)> {
        if line == 0 || line > self.lines() {
            return Err(invalid("line outside document"));
        }
        let want = line - 1;
        if want == 0 {
            return Ok((0, 0, 0, 0));
        }
        let first = self.ends.partition_point(|end| end.1 < want);
        for (i, p) in self.pieces.iter().enumerate().skip(first) {
            let (base, count) = self.base(i);
            let joined = self.joined(i);
            let mut found = None;
            if joined && count == want {
                found = Some((self.unit(p.added), 1));
            } else {
                let nth = want - count + u64::from(joined);
                let inner = self.ending(p, nth)?;
                let more = self.pieces.get(i + 1).is_some_and(|next| next.lf);
                if inner < p.len || !(p.cr && more) {
                    found = Some((inner, nth));
                }
            }
            if let Some((inner, nth)) = found {
                return Ok(if inner == p.len {
                    (i + 1, 0, 0, base + p.len)
                } else {
                    (i, inner, nth, base + inner)
                });
            }
        }
        Err(io::Error::other("line count does not match the pieces"))
    }

    /// A line at most a few pages before `line`, and its position in the file
    /// once this text is saved. This reads nothing, so it may not know.
    pub fn landmark(&self, line: u64) -> Option<(u64, u64)> {
        let (index, format) = (&self.index, &self.format);
        let bom = index.source.bom as u64;
        if format.encoding != index.encoding || format.bom != (bom > 0) {
            return None;
        }
        let want = line.checked_sub(1)?;
        let i = self.ends.partition_point(|end| end.1 < want);
        let p = self.pieces.get(i)?;
        // Typed text will take another number of bytes there.
        let counted = format.encoding == UTF_8 || !self.pieces[..i].iter().any(|p| p.added);
        // The index knows no line of typed text.
        if p.added || !counted {
            return None;
        }
        let (base, count) = self.base(i);
        let nth = want - count + u64::from(self.joined(i));
        let (start, rest) = index.anchor(p.before + nth + 1);
        // Other text can come before the piece on its first line.
        let whole = start > p.start || start == p.start && base == 0;
        let inside = whole && start < p.start + p.len;
        (inside && rest <= want).then(|| (line - rest, bom + base + start - p.start))
    }

    /// Position inside a piece after its `nth` line ending.
    fn ending(&self, piece: &Piece, nth: u64) -> io::Result<u64> {
        if piece.added {
            let end = endings(self.text_of(piece).as_bytes()).nth(nth as usize - 1);
            return end.map_or_else(|| Err(invalid("line outside piece")), |n| Ok(n as u64));
        }
        let end = self.index.offset(piece.before + nth + 1)?;
        Ok(end.min(piece.start + piece.len) - piece.start)
    }

    fn text_of(&self, piece: &Piece) -> &str {
        &self.added[piece.start as usize..(piece.start + piece.len) as usize]
    }

    fn unit(&self, added: bool) -> u64 {
        if added { 1 } else { self.index.source.unit() }
    }

    pub fn offset(&self, line: u64) -> io::Result<u64> {
        Ok(self.locate(line)?.3)
    }

    /// The line that holds the byte at `at`.
    pub fn line(&self, at: u64) -> io::Result<u64> {
        let (i, base) = self.find(at);
        let line = 1 + self.base(i).1;
        let Some(p) = self.pieces.get(i) else {
            return Ok(line);
        };
        let inner = at - base;
        let own = if inner == 0 {
            0
        } else if p.added {
            let ends = endings(self.text_of(p).as_bytes());
            ends.take_while(|&end| end as u64 <= inner).count() as u64
        } else {
            self.index.rank(p.start + inner)?.0 - p.before
        };
        Ok(line + own - u64::from(self.joined(i)))
    }

    /// Bytes from `at` to the end of its piece or of a block, and whether they
    /// were typed. Empty only at the end of the document.
    fn raw<'a>(
        &'a self,
        block: &'a mut Block,
        at: u64,
        cancel: &AtomicBool,
    ) -> io::Result<(&'a [u8], bool)> {
        let (i, base) = self.find(at);
        let Some(p) = self.pieces.get(i) else {
            return Ok((&[], true));
        };
        if p.added {
            return Ok((&self.text_of(p).as_bytes()[(at - base) as usize..], true));
        }
        let from = p.start + at - base;
        let left = p.start + p.len - from;
        let have = block.at + block.data.len() as u64;
        if from < block.at || from + left.min(1024) > have {
            let source = &self.index.source;
            let size = (source.bytes - from).min(SAMPLE as u64);
            block.data.resize(size as usize, 0);
            block.at = u64::MAX;
            source.read_block(from, &mut block.data, cancel)?;
            block.at = from;
        }
        let data = &block.data[(from - block.at) as usize..];
        Ok((&data[..data.len().min(left as usize)], false))
    }

    /// The code unit at `at`, or 0 at the end.
    fn code(&self, block: &mut Block, at: u64) -> io::Result<u16> {
        let (data, added) = self.raw(block, at, &AtomicBool::new(false))?;
        Ok(match data {
            [] => 0,
            [first, ..] if added => (*first).into(),
            data => self.index.source.code(data),
        })
    }

    /// The code unit before `at` and where it starts.
    fn code_before(&self, at: u64) -> io::Result<(u16, u64)> {
        let Some(last) = at.checked_sub(1) else {
            return Ok((0, 0));
        };
        let (i, base) = self.find(last);
        let start = at
            - match self.pieces[i].added {
                true => 1,
                false => self.index.source.unit_before(at - base),
            };
        // A block that starts here would not hold what follows a caller's one.
        Ok((self.code(&mut Block::default(), start)?, start))
    }

    /// Whether a lone CR ends right before the range and an LF starts right
    /// after it. New text must not complete either to a CRLF.
    pub fn beside(&self, range: &Range<u64>) -> io::Result<(bool, bool)> {
        let after = self.code(&mut Block::default(), range.end)?;
        Ok((self.code_before(range.start)?.0 == CR, after == LF))
    }

    /// Where the row ends whose next one starts at `next`.
    fn before_ending(&self, next: u64) -> io::Result<u64> {
        match self.code_before(next)? {
            (LF, at) => match self.code_before(at)? {
                (CR, start) => Ok(start),
                _ => Ok(at),
            },
            (CR, at) => Ok(at),
            _ => Ok(next),
        }
    }

    fn row_at(
        &self,
        block: &mut Block,
        start: u64,
        line: u64,
        cancel: &AtomicBool,
    ) -> io::Result<Row> {
        let mut at = start;
        while at - start < SAMPLE as u64 {
            let (data, added) = self.raw(block, at, cancel)?;
            if data.is_empty() {
                let (end, next) = (at, at);
                return Ok(Row { start, end, next });
            }
            let step = self.unit(added);
            let found = if step == 1 {
                memchr::memchr2(b'\r', b'\n', data)
            } else {
                let source = &self.index.source;
                let mut units = data.as_chunks::<2>().0.iter();
                units
                    .position(|u| matches!(source.code(u), CR | LF))
                    .map(|n| 2 * n)
            };
            let Some(i) = found else {
                at += data.len() as u64;
                continue;
            };
            let end = at + i as u64;
            let mut next = end + step;
            if self.code(block, end)? == CR && self.code(block, next)? == LF {
                let (i, _) = self.find(next);
                next += self.unit(self.pieces[i].added);
            }
            return Ok(Row { start, end, next });
        }
        // Too long to look for its end here, but the line positions know it.
        if line == self.lines() {
            let (end, next) = (self.len(), self.len());
            return Ok(Row { start, end, next });
        }
        let next = self.offset(line + 1)?;
        let end = self.before_ending(next)?;
        Ok(Row { start, end, next })
    }

    pub fn row(&self, line: u64) -> io::Result<Row> {
        let start = self.offset(line)?;
        self.row_at(&mut Block::default(), start, line, &AtomicBool::new(false))
    }

    /// Decode from a character boundary up to `to` or about `limit` bytes.
    fn slice(
        &self,
        block: &mut Block,
        from: u64,
        to: u64,
        limit: u64,
        cancel: &AtomicBool,
    ) -> io::Result<Slice> {
        let mut out = Slice::default();
        let mut at = from;
        while at < to && at - from < limit {
            let (data, added) = self.raw(block, at, cancel)?;
            let encoding = if added { UTF_8 } else { self.index.encoding };
            let most = (to - at).min(limit - (at - from));
            let size = data.len().min(most as usize);
            let (i, base) = self.find(at);
            let whole = at + size as u64 == to.min(base + self.pieces[i].len);
            // Finish a character that the limit or the block would cut.
            let size = match page::complete(encoding, &data[..size]) {
                _ if whole => size,
                0 => {
                    let first = &data[..data.len().min(4)];
                    match page::complete(encoding, first) {
                        0 => first.len(),
                        n => n,
                    }
                }
                n => n,
            };
            decode(encoding, &data[..size], at, &mut out);
            at += size as u64;
        }
        out.end = at;
        Ok(out)
    }

    /// Text of a range that the caller has bounded.
    pub fn text(&self, range: Range<u64>, cancel: &AtomicBool) -> io::Result<String> {
        let limit = range.end - range.start;
        let mut block = Block::default();
        let slice = self.slice(&mut block, range.start, range.end, limit, cancel)?;
        Ok(slice.text)
    }

    /// The last known position of a long row at or before the goal, and the
    /// following ones. Measures as far as the goal and remembers it.
    fn reach(
        &mut self,
        block: &mut Block,
        row: Row,
        goal: Goal,
        cancel: &AtomicBool,
    ) -> io::Result<(usize, usize)> {
        let k = match self.longs.iter().position(|l| l.start == row.start) {
            Some(k) => k,
            None => {
                let cells = self.seed(row);
                let start = row.start;
                self.longs.push(Long { start, cells });
                self.longs.len() - 1
            }
        };
        let past = |cell: &(usize, u64)| match goal {
            Goal::Column(column) => cell.0 > column,
            Goal::Offset(at) => cell.1 > at,
        };
        loop {
            let &(mut column, at) = self.longs[k].cells.last().expect("start of the row");
            if past(&(column, at)) || at >= row.end {
                break;
            }
            let slice = self.slice(block, at, row.end, CELL, cancel)?;
            let split = slice.split(row.end);
            measure(&slice.text[..split], &mut column);
            self.longs[k].cells.push((column, slice.offset(split)));
        }
        let cells = &self.longs[k].cells;
        Ok((k, cells.partition_point(|c| !past(c)).max(1) - 1))
    }

    /// Positions the index already knows for the unchanged start of a row.
    fn seed(&self, row: Row) -> Vec<(usize, u64)> {
        let mut cells = vec![(0, row.start)];
        let (i, base) = self.find(row.start);
        if let Some(p) = self.pieces.get(i).filter(|p| !p.added) {
            let from = p.start + row.start - base;
            let known = self.index.cells(from);
            let inside = known.iter().skip(1).take_while(|c| c.1 < p.start + p.len);
            cells.extend(inside.map(|&(column, at)| (column, base + at - p.start)));
        }
        cells
    }

    /// The text around the goal and its first column. It reaches at least one
    /// caret position further on each side unless the row ends there.
    fn near(&mut self, row: Row, goal: Goal) -> io::Result<(Slice, usize)> {
        let cancel = AtomicBool::new(false);
        let mut block = Block::default();
        let (mut column, mut from, mut to) = (0, row.start, row.end);
        if row.end - row.start >= SAMPLE as u64 {
            let (k, i) = self.reach(&mut block, row, goal, &cancel)?;
            let cells = &self.longs[k].cells;
            (column, from) = cells[i.saturating_sub(1)];
            to = cells.get(i + 1).map_or(row.end, |c| c.1);
        }
        let slice = self.slice(&mut block, from, to, u64::MAX, &cancel)?;
        Ok((slice, column))
    }

    /// The rows on screen as they are in the document.
    pub fn excerpts(&mut self, view: Viewport, cancel: &AtomicBool) -> io::Result<Vec<Excerpt>> {
        let mut block = Block::default();
        let mut start = self.offset(view.top)?;
        let last = (view.top + view.rows as u64 - 1).min(self.lines());
        let mut excerpts = Vec::with_capacity(view.rows);
        for line in view.top..=last {
            let row = self.row_at(&mut block, start, line, cancel)?;
            let columns = view.left..view.left + view.width;
            excerpts.push(self.excerpt(&mut block, row, columns, cancel)?);
            start = row.next;
        }
        Ok(excerpts)
    }

    /// The row, or the part of a long one that holds some columns.
    fn excerpt(
        &mut self,
        block: &mut Block,
        row: Row,
        columns: Range<usize>,
        cancel: &AtomicBool,
    ) -> io::Result<Excerpt> {
        let (mut column, mut from, mut to) = (0, row.start, row.end);
        if row.end - row.start >= SAMPLE as u64 {
            let (k, last) = self.reach(block, row, Goal::Column(columns.end), cancel)?;
            let (_, first) = self.reach(block, row, Goal::Column(columns.start), cancel)?;
            let cells = &self.longs[k].cells;
            (column, from) = cells[first.saturating_sub(1)];
            to = cells.get(last + 1).map_or(row.end, |c| c.1);
        }
        // Characters without a width can fill any number of bytes.
        let slice = self.slice(block, from, to, 4 * SAMPLE as u64, cancel)?;
        let cut = (from > row.start, slice.end < row.end);
        Ok(Excerpt { slice, column, cut })
    }

    /// The text of a row from about `before` bytes before a position, which is
    /// the start of a character, to about `after` bytes behind it.
    pub fn around(&self, row: Row, at: u64, before: u64, after: u64) -> io::Result<Excerpt> {
        let mut from = row.start;
        if at - row.start > before {
            from = at - before;
            let (i, base) = self.find(from);
            let added = self.pieces.get(i).is_some_and(|p| p.added);
            let wide = !added && self.index.source.wide();
            if !added && !wide && self.index.encoding != UTF_8 {
                // Such a file does not tell where a character starts.
                from = at;
            }
            if wide {
                from += (from - base) % 2;
            }
            // Text that was typed ends with a character, so this stays in the piece.
            for _ in 0..4 {
                let code = self.code(&mut Block::default(), from)?;
                let inside = match wide {
                    true => (0xdc00..0xe000).contains(&code),
                    false => code & 0xc0 == 0x80,
                };
                if from >= at || !inside {
                    break;
                }
                from += self.unit(!wide);
            }
        }
        let limit = at - from + after;
        let cancel = AtomicBool::new(false);
        let slice = self.slice(&mut Block::default(), from, row.end, limit, &cancel)?;
        let cut = (from > row.start, slice.end < row.end);
        Ok(Excerpt {
            slice,
            column: 0,
            cut,
        })
    }

    /// Caret positions with their columns around the goal.
    fn stops(&mut self, row: Row, goal: Goal) -> io::Result<Vec<(u64, usize)>> {
        let (slice, mut column) = self.near(row, goal)?;
        let mut stops = Vec::with_capacity(slice.text.len() + 1);
        for (i, g) in slice.text.grapheme_indices(true) {
            stops.push((slice.offset(i), column));
            column += page::cell_width(g, column);
        }
        stops.push((slice.end, column));
        Ok(stops)
    }

    /// The start of the next word, or of the one before `at`.
    pub fn word(&mut self, at: u64, forward: bool) -> io::Result<u64> {
        let (_, row) = self.row_of(at)?;
        if forward && at >= row.end || !forward && at <= row.start {
            return self.step(at, forward);
        }
        let (slice, _) = self.near(row, Goal::Offset(at))?;
        let starts = slice.text.split_word_bound_indices();
        let mut starts = starts
            .filter(|(_, word)| !word.trim().is_empty())
            .map(|(i, _)| slice.offset(i));
        Ok(if forward {
            starts.find(|&start| start > at).unwrap_or(slice.end)
        } else {
            let last = starts.take_while(|&start| start < at).last();
            last.unwrap_or(slice.offset(0))
        })
    }

    /// The word, the gap between words or the sign at a position.
    pub fn word_around(&mut self, at: u64) -> io::Result<Range<u64>> {
        let (_, row) = self.row_of(at)?;
        let (slice, _) = self.near(row, Goal::Offset(at))?;
        let words = slice.text.split_word_bound_indices();
        let mut words = words.map(|(i, word)| slice.offset(i)..slice.offset(i + word.len()));
        Ok(words
            .find(|word| at < word.end || word.end == row.end)
            .unwrap_or(at..at))
    }

    fn row_of(&self, at: u64) -> io::Result<(u64, Row)> {
        let line = self.line(at)?;
        Ok((line, self.row(line)?))
    }

    /// Line and column of a position.
    pub fn place(&mut self, at: u64) -> io::Result<(u64, usize)> {
        let (line, [(_, column), _]) = self.sides(at)?;
        Ok((line, column))
    }

    /// The same for the end of a range. A part of a character shows as all of
    /// it.
    pub fn place_end(&mut self, at: u64) -> io::Result<(u64, usize)> {
        let (line, [_, (_, column)]) = self.sides(at)?;
        Ok((line, column))
    }

    /// The caret position at a place, or beside it if that is in a character. A
    /// match can start or end there.
    pub fn edge(&mut self, at: u64, forward: bool) -> io::Result<u64> {
        let (_, [before, behind]) = self.sides(at)?;
        Ok(if forward { behind.0 } else { before.0 })
    }

    /// The line of a position, and the offsets and columns on both sides of the
    /// character that it is in. They are the same between two characters.
    fn sides(&mut self, at: u64) -> io::Result<(u64, [(u64, usize); 2])> {
        let (line, row) = self.row_of(at)?;
        let at = at.min(row.end);
        let stops = self.stops(row, Goal::Offset(at))?;
        let i = stops.partition_point(|s| s.0 <= at).max(1) - 1;
        let inside = stops[i].0 < at && i + 1 < stops.len();
        Ok((line, [stops[i], stops[i + usize::from(inside)]]))
    }

    /// The caret position closest to a column.
    pub fn at(&mut self, line: u64, column: usize) -> io::Result<u64> {
        let row = self.row(line)?;
        let stops = self.stops(row, Goal::Column(column))?;
        let i = stops.partition_point(|s| s.1 <= column).max(1) - 1;
        let next = stops.get(i + 1);
        let near = next.filter(|next| next.1 - column <= column - stops[i].1);
        Ok(near.unwrap_or(&stops[i]).0)
    }

    /// The next caret position. A line ending is one step.
    pub fn step(&mut self, at: u64, forward: bool) -> io::Result<u64> {
        let (_, row) = self.row_of(at)?;
        if forward && at >= row.end {
            return Ok(row.next);
        }
        if !forward && at <= row.start {
            return self.before_ending(row.start);
        }
        let stops = self.stops(row, Goal::Offset(at))?;
        let i = stops.partition_point(|s| s.0 < at + u64::from(forward));
        let i = if forward { i } else { i.saturating_sub(1) };
        Ok(stops.get(i).map_or(row.end, |s| s.0))
    }

    /// Read the rows on screen. Unchanged parts use the file's own path.
    pub fn visible(&mut self, view: Viewport, cancel: &AtomicBool) -> io::Result<Page> {
        if self.untouched() && !self.dirty() {
            return self.index.visible(view, cancel);
        }
        if !(1..=512).contains(&view.rows) || view.width > 2048 {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        if let Some(top) = self.unchanged(view)? {
            return self.index.visible(Viewport { top, ..view }, cancel);
        }
        self.index.idle();
        let mut page = Page {
            encoding: Some(self.index.encoding),
            ..Page::default()
        };
        let mut block = Block::default();
        let mut start = self.offset(view.top)?;
        for line in view.top..(view.top + view.rows as u64).min(self.lines() + 1) {
            let row = self.row_at(&mut block, start, line, cancel)?;
            page.rows.push(String::new());
            page.changed.push(!self.on_disk(row)?);
            self.draw(&mut block, row, view, &mut page, cancel)?;
            start = row.next;
        }
        Ok(page)
    }

    pub fn prefetch(&mut self, cancel: &AtomicBool) -> Option<&'static str> {
        self.index.prefetch(cancel)
    }

    /// The file line at the top if every visible row is an unchanged file row.
    fn unchanged(&self, view: Viewport) -> io::Result<Option<u64>> {
        let (i, inner, nth, _) = self.locate(view.top)?;
        let Some(p) = self.pieces.get(i).filter(|p| !p.added) else {
            return Ok(None);
        };
        let from = p.start + inner;
        let Some((k, at)) = self.saved_at(false, from) else {
            return Ok(None);
        };
        let saved = self.disk[k];
        if saved.start + saved.len < p.start + p.len {
            return Ok(None);
        }
        // Rows up to the end are the same only if the file on disk ends there too.
        let whole = p.start + p.len == self.index.source.bytes
            && i + 1 == self.pieces.len()
            && k + 1 == self.disk.len();
        if p.breaks - nth <= view.rows as u64 && !whole {
            return Ok(None);
        }
        // On disk the first row can start before this piece.
        if at == 0 && k > 0 && !self.on_disk(self.row(view.top)?)? {
            return Ok(None);
        }
        let line = p.before + nth + 1;
        // Only an ending inside the piece proves that a file row starts here.
        let aligned = inner > 0 || self.index.offset(line)? == from;
        Ok(aligned.then_some(line))
    }

    fn draw(
        &mut self,
        block: &mut Block,
        row: Row,
        view: Viewport,
        page: &mut Page,
        cancel: &AtomicBool,
    ) -> io::Result<()> {
        let (mut column, mut at) = (0, row.start);
        if row.end - row.start >= SAMPLE as u64 {
            let (k, i) = self.reach(block, row, Goal::Column(view.left), cancel)?;
            (column, at) = self.longs[k].cells[i];
        }
        while at < row.end && column < view.left.saturating_add(view.width) {
            let slice = self.slice(block, at, row.end, SAMPLE as u64, cancel)?;
            let split = slice.split(row.end);
            page.append(&slice.text[..split], &mut column, view);
            at = slice.offset(split);
        }
        // Assume one byte per column where nobody has looked yet.
        page.columns = page.columns.max(column + (row.end - at) as usize);
        Ok(())
    }

    /// The piece on disk that holds a source position, and where inside.
    fn saved_at(&self, added: bool, at: u64) -> Option<(usize, u64)> {
        let key = |&k: &usize| (self.disk[k].added, self.disk[k].start) <= (added, at);
        let k = self.places[self.places.partition_point(key).checked_sub(1)?];
        let p = self.disk[k];
        (p.added == added && at < p.start + p.len).then(|| (k, at - p.start))
    }

    /// Whether the file on disk has the same row, made of the same bytes.
    fn on_disk(&self, row: Row) -> io::Result<bool> {
        let (mut i, base) = self.find(row.start);
        let mut inner = row.start - base;
        let end = |p: &Piece| (p.added, p.start + p.len);
        if row.start == row.next {
            // An empty last row follows the same line ending as before.
            return Ok(self.pieces.last().map(end) == self.disk.last().map(end));
        }
        let first = self.pieces[i];
        let Some((mut k, mut at)) = self.saved_at(first.added, first.start + inner) else {
            return Ok(false);
        };
        // The row must start there as well. Inside a piece it is the same row.
        if inner == 0 || at == 0 {
            let lf = if inner == 0 {
                first.lf
            } else {
                self.disk[k].lf
            };
            let start = match (at, k) {
                (0, 0) => true,
                (0, k) => self.ends_row(self.disk[k - 1], self.disk[k - 1].len, lf)?,
                (at, k) => self.ends_row(self.disk[k], at, lf)?,
            };
            if !start {
                return Ok(false);
            }
        }
        let mut left = row.next - row.start;
        while left > 0 {
            let Some((p, saved)) = self.pieces.get(i).zip(self.disk.get(k)) else {
                return Ok(false);
            };
            if (p.added, p.start + inner) != (saved.added, saved.start + at) {
                return Ok(false);
            }
            let same = left.min(p.len - inner).min(saved.len - at);
            left -= same;
            inner += same;
            at += same;
            if inner == p.len {
                (i, inner) = (i + 1, 0);
            }
            if at == saved.len {
                (k, at) = (k + 1, 0);
            }
        }
        if row.end == row.next {
            // Without a line ending the file has to end there too.
            return Ok(k == self.disk.len());
        }
        // A CR that became a whole line ending, or was one, changed the row.
        let lone = self.code_before(row.next)?.0 == CR;
        let Some(next) = self.disk.get(k).filter(|_| lone) else {
            return Ok(true);
        };
        Ok(!self.part(*next, at, next.len)?.lf)
    }

    /// Whether the bytes of a piece before `at` end with a line ending.
    fn ends_row(&self, piece: Piece, at: u64, lf: bool) -> io::Result<bool> {
        let start = piece.start + at;
        if piece.added {
            let last = self.added.as_bytes()[start as usize - 1];
            return Ok(last == b'\n' || last == b'\r' && !lf);
        }
        let mut last = [0; 2];
        let source = &self.index.source;
        let unit = source.unit_before(at);
        let last = &mut last[..unit as usize];
        source.read_at(start - unit, last)?;
        let last = source.code(last);
        Ok(last == LF || last == CR && !lf)
    }
}

impl Step {
    /// Take over a later step, as if both had been one replacement.
    fn merge(&mut self, next: Step) {
        // Neighbours that only the later step replaced were there before too.
        if next.at < self.at {
            let extra = self.at - next.at;
            self.other.splice(..0, next.other[..extra].iter().copied());
            self.here += extra;
            self.at = next.at;
        }
        let from = next.at - self.at;
        let end = from + next.other.len();
        if end > self.here {
            self.other.extend(&next.other[self.here - from..]);
            self.here = end;
        }
        self.here = self.here - next.other.len() + next.here;
        self.after = next.after;
        self.moves.extend(next.moves);
    }
}

impl Slice {
    /// Hold back the last grapheme unless the row ends here, because the
    /// following bytes can continue it.
    fn split(&self, end: u64) -> usize {
        if self.end == end {
            return self.text.len();
        }
        match self.text.grapheme_indices(true).next_back() {
            Some((i, _)) if i > 0 => i,
            _ => self.text.len(),
        }
    }
}

fn measure(text: &str, column: &mut usize) {
    if text.is_ascii() && !text.contains('\t') {
        *column += text.len();
    } else {
        for g in text.graphemes(true) {
            *column += page::cell_width(g, *column);
        }
    }
}

/// The text that an edited document shows for `data`.
pub(super) fn read(encoding: &'static Encoding, data: &[u8]) -> Slice {
    let mut out = Slice::default();
    decode(encoding, data, 0, &mut out);
    out.end = data.len() as u64;
    out
}

/// Append the characters of `data` and note where each one starts.
pub(super) fn decode(encoding: &'static Encoding, data: &[u8], base: u64, out: &mut Slice) {
    let mark = |out: &mut Slice, at: usize| out.map.push((out.text.len(), base + at as u64));
    if encoding == UTF_8 {
        let mut at = 0;
        for chunk in data.utf8_chunks() {
            mark(out, at);
            out.text.push_str(chunk.valid());
            at += chunk.valid().len();
            if !chunk.invalid().is_empty() {
                mark(out, at);
                out.text.push('\u{fffd}');
                at += chunk.invalid().len();
            }
        }
        return;
    }
    if encoding == encoding_rs::UTF_16LE || encoding == encoding_rs::UTF_16BE {
        let (pairs, rest) = data.as_chunks::<2>();
        let little = encoding == encoding_rs::UTF_16LE;
        let unit = |p: &[u8; 2]| {
            if little {
                u16::from_le_bytes(*p)
            } else {
                u16::from_be_bytes(*p)
            }
        };
        let mut at = 0;
        for c in char::decode_utf16(pairs.iter().map(unit)) {
            mark(out, at);
            let c = c.unwrap_or('\u{fffd}');
            // A replaced surrogate takes one unit, as the replacement does.
            at += 2 * c.len_utf16();
            out.text.push(c);
        }
        if !rest.is_empty() {
            mark(out, at);
            out.text.push('\u{fffd}');
        }
        return;
    }
    // The decoder tells no positions, so feed it one byte at a time.
    let mut decoder = encoding.new_decoder_without_bom_handling();
    let (mut at, mut text) = (0, String::with_capacity(32));
    while at < data.len() {
        let plain = data[at..].iter().take_while(|b| b.is_ascii()).count();
        if plain > 0 {
            mark(out, at);
            out.text
                .extend(data[at..at + plain].iter().map(|&b| char::from(b)));
            at += plain;
            continue;
        }
        let start = at;
        text.clear();
        while text.is_empty() && at < data.len() {
            at += 1;
            let _ = decoder.decode_to_string(&data[at - 1..at], &mut text, false);
        }
        if text.is_empty() {
            let _ = decoder.decode_to_string(&[], &mut text, true);
        }
        // Damage gives back the bytes that can stand for themselves. Read them
        // again: all but the first one, or in this encoding only the last one.
        if text.len() > 3 && text.starts_with('\u{fffd}') {
            text.truncate(3);
            at = if encoding == encoding_rs::EUC_JP {
                at - 1
            } else {
                start + 1
            };
        }
        // One character of the file can be two of the text.
        for (i, c) in text.chars().enumerate() {
            mark(out, start + i);
            out.text.push(c);
        }
    }
}

#[cfg(test)]
mod tests;
