//! The text of a snapshot in UTF-8, for a search through all of it.
use super::{
    buffer::{Excerpt, Piece, Slice, TYPED, decode, endings, marks::Move},
    save::put,
    *,
};
use std::{
    io::Write,
    ops::{ControlFlow, Range},
    path::Path,
    sync::atomic::AtomicU64,
    thread::Scope,
};

/// How much of a long line is looked at twice, where it had to be cut.
const OVERLAP: usize = SAMPLE;
/// A line up to this long can be read in one, in UTF-8 and in other encodings.
/// Those need several times as much memory.
const LONG: [usize; 2] = [16 * BLOCK, 2 * BLOCK];
/// Text before the cut that goes along, because it can decide about a word.
const LEAD: usize = 16;
const CR: u8 = b'\r';
const LF: u8 = b'\n';

/// Part of the document. It ends after a line ending or with the document,
/// unless a line is too long.
pub struct Chunk<'a> {
    /// Damaged bytes stay as they are if the document is in UTF-8.
    pub text: &'a [u8],
    /// Look for what starts in here. The rest only helps to decide.
    pub range: Range<usize>,
    /// The range starts inside a line.
    pub inside: bool,
    /// The line of its last part goes on after the text.
    pub cut: bool,
    base: u64,
    map: Option<&'a Slice>,
}

impl Chunk<'_> {
    /// Position in the document.
    pub fn offset(&self, at: usize) -> u64 {
        self.map
            .map_or(self.base + at as u64, |slice| slice.offset(at))
    }

    /// The place in the text of a character that starts in it.
    pub fn find(&self, at: u64) -> usize {
        self.map
            .map_or((at - self.base) as usize, |slice| slice.find(at))
    }

    /// Whether the text was in another encoding, so that damaged bytes became
    /// signs.
    pub fn decoded(&self) -> bool {
        self.map.is_some()
    }

    /// Whether the line that holds `at` can come in several parts when all of
    /// the text is read. `Snapshot::read_at` was called with the same places.
    pub fn long(&self, (line, at): (u64, u64)) -> bool {
        let at = self.find(at);
        let rest = self.text.get(at..).unwrap_or_default();
        let end = memchr::memchr2(CR, LF, rest).map_or(self.text.len(), |end| at + end);
        if self.decoded() {
            end >= LONG[1]
        } else {
            self.offset(end) - line >= LONG[0] as u64
        }
    }

    /// The text of a line from about `before` bytes before a place to about
    /// `after` bytes behind it. The line starts at `head`.
    pub fn excerpt(&self, head: u64, at: u64, before: u64, after: usize) -> Excerpt {
        let inside = |i: usize| self.text.get(i).is_some_and(|b| b & 0xc0 == 0x80);
        let mut here = self.find(at).min(self.text.len());
        if self.decoded() && here < self.text.len() {
            here = boundary(self.text, here);
        }
        let first = at.saturating_sub(before).max(head);
        let mut from = here;
        while from > 0 && self.offset(from - 1) >= first {
            from -= 1;
        }
        // Damaged text can hold any number of such bytes.
        from += (from..here.min(from + 3))
            .take_while(|&i| inside(i))
            .count();
        let line = &self.text[here..];
        let end = memchr::memchr2(CR, LF, line).map_or(self.text.len(), |end| here + end);
        let to = end.min(here + after);
        let to = to + (to..end.min(to + 3)).take_while(|&i| inside(i)).count();
        let mut slice = Slice::default();
        if let Some(all) = self.map {
            slice = all.part(from..to);
        } else {
            decode(UTF_8, &self.text[from..to], self.offset(from), &mut slice);
            slice.end = self.offset(to);
        }
        let more = to < end || end == self.text.len() && self.cut;
        Excerpt {
            slice,
            column: 0,
            cut: (self.offset(from) > head, more),
        }
    }

    /// Whether a place in the text is inside something that has to stay whole.
    pub fn splits(&self, at: usize) -> bool {
        let Some(slice) = self.map else {
            return splits(self.text, at);
        };
        // Big5 has single codes for these letters with one of the two marks.
        !slice.text.is_char_boundary(at)
            || slice.text[at..].starts_with(['\u{304}', '\u{30c}'])
                && slice.text[..at].ends_with(['\u{ca}', '\u{ea}'])
                && slice.offset(at) == slice.offset(at - 2) + 1
    }
}

/// Whether a position is inside a character, or inside damaged bytes that are
/// shown as one sign.
fn splits(text: &[u8], at: usize) -> bool {
    let goes_on = |i: usize| text.get(i).is_some_and(|b| b & 0xc0 == 0x80);
    let first = |&i: &usize| !goes_on(i);
    goes_on(at)
        && (at.saturating_sub(3)..at)
            .rev()
            .find(first)
            .is_some_and(|i| {
                let mut parts = text[i..text.len().min(i + 4)].utf8_chunks();
                let part = parts.next().expect("text after the start");
                let size = part.valid().chars().next().map(char::len_utf8);
                i + size.unwrap_or(part.invalid().len()) > at
            })
}

/// A smaller file is read before a thread for that could help.
const LARGE: u64 = 2 * BLOCK as u64;

/// Reads the next block while somebody looks at the last one.
struct Ahead {
    /// A block is on its way. There is never more than one.
    asked: bool,
    /// Where it starts, and memory for it.
    ask: SyncSender<(u64, Vec<u8>)>,
    got: Receiver<io::Result<Vec<u8>>>,
    spare: Vec<u8>,
}

impl Ahead {
    /// The thread ends along with this.
    fn new<'s>(scope: &'s Scope<'s, '_>, source: &'s FileSource, cancel: &'s AtomicBool) -> Self {
        let (ask, asked) = sync_channel::<(u64, Vec<u8>)>(1);
        let (give, got) = sync_channel(1);
        scope.spawn(move || {
            for (at, mut data) in asked {
                data.resize((source.bytes - at).min(BLOCK as u64) as usize, 0);
                let read = source.read_block(at, &mut data, cancel).map(|()| data);
                if give.send(read).is_err() {
                    break;
                }
            }
        });
        Self {
            asked: false,
            ask,
            got,
            spare: Vec::new(),
        }
    }

    /// The block that was asked for. Whoever needs one that could not be read
    /// tries again, and learns why.
    fn take(&mut self) -> Option<Vec<u8>> {
        if !std::mem::take(&mut self.asked) {
            return None;
        }
        self.got.recv().ok()?.ok()
    }

    fn ask(&mut self, at: u64) {
        let block = (at, std::mem::take(&mut self.spare));
        self.asked = self.ask.send(block).is_ok();
    }
}

/// Reads neighbouring parts of the file together.
#[derive(Default)]
pub(super) struct Window {
    at: u64,
    data: Vec<u8>,
    ahead: Option<Ahead>,
}

impl Window {
    /// At most a block of the file from `at` on, and at most `most` bytes.
    pub(super) fn read(
        &mut self,
        source: &FileSource,
        at: u64,
        most: u64,
        cancel: &AtomicBool,
    ) -> io::Result<&[u8]> {
        self.load(source, at, most.min(8), cancel)?;
        let data = &self.data[(at - self.at) as usize..];
        Ok(&data[..data.len().min(most.min(BLOCK as u64) as usize)])
    }

    /// All of `size` bytes, which are at most a block.
    pub(super) fn exact(
        &mut self,
        source: &FileSource,
        at: u64,
        size: usize,
        cancel: &AtomicBool,
    ) -> io::Result<&[u8]> {
        self.load(source, at, size as u64, cancel)?;
        Ok(&self.data[(at - self.at) as usize..][..size])
    }

    /// Have at least `need` bytes from `at` on.
    fn load(
        &mut self,
        source: &FileSource,
        at: u64,
        need: u64,
        cancel: &AtomicBool,
    ) -> io::Result<()> {
        if at < self.at || at + need > self.at + self.data.len() as u64 {
            if !self.go_on(at, need) {
                let size = (source.bytes - at).min(BLOCK as u64) as usize;
                self.data.resize(size, 0);
                // It holds nothing if this fails.
                self.at = u64::MAX;
                source.read_block(at, &mut self.data, cancel)?;
                self.at = at;
            }
            let end = self.at + self.data.len() as u64;
            if let Some(ahead) = self.ahead.as_mut().filter(|_| end < source.bytes) {
                ahead.ask(end);
            }
        }
        Ok(())
    }

    /// Take over the block that was read ahead, if that is enough.
    fn go_on(&mut self, at: u64, need: u64) -> bool {
        let Some(ahead) = &mut self.ahead else {
            return false;
        };
        let Some(mut next) = ahead.take() else {
            return false;
        };
        // That is where the next block starts.
        let end = self.at + self.data.len() as u64;
        let fits = (self.at..=end).contains(&at) && at + need <= end + next.len() as u64;
        if fits {
            // A character can begin in one block and end in the next.
            self.data.drain(..(at - self.at) as usize);
            if self.data.is_empty() {
                std::mem::swap(&mut self.data, &mut next);
            } else {
                self.data.extend_from_slice(&next);
            }
            self.at = at;
        }
        ahead.spare = next;
        fits
    }
}

/// Collects the text, piece after piece.
struct Feed<'a> {
    snapshot: &'a Snapshot,
    window: Window,
    piece: usize,
    inner: u64,
    /// Position in the document of the next byte.
    at: u64,
    raw: Vec<u8>,
    slice: Slice,
}

impl Feed<'_> {
    fn text(&self) -> &[u8] {
        if self.snapshot.base == UTF_8 {
            &self.raw
        } else {
            self.slice.text.as_bytes()
        }
    }

    /// Add the next bytes. Return false at the end of the document.
    fn more(&mut self, cancel: &AtomicBool) -> io::Result<bool> {
        let Some(p) = self.snapshot.pieces.get(self.piece) else {
            return Ok(false);
        };
        let left = p.len - self.inner;
        let from = p.start + self.inner;
        let data = if p.added {
            if cancel.load(Ordering::Relaxed) {
                return Err(cancelled());
            }
            let size = left.min(BLOCK as u64);
            &self.snapshot.added.as_bytes()[from as usize..(from + size) as usize]
        } else {
            self.window
                .read(&self.snapshot.source, from, left, cancel)?
        };
        let mut size = data.len();
        if self.snapshot.base == UTF_8 {
            self.raw.extend_from_slice(data);
        } else {
            let encoding = if p.added { UTF_8 } else { self.snapshot.base };
            if (size as u64) < left {
                size = page::complete(encoding, data).max(1);
            }
            decode(encoding, &data[..size], self.at, &mut self.slice);
        }
        self.at += size as u64;
        self.inner += size as u64;
        if self.inner == p.len {
            (self.piece, self.inner) = (self.piece + 1, 0);
        }
        self.slice.end = self.at;
        Ok(true)
    }
}

/// Where the last line ending of the text is over. A CR at the very end does
/// not count, because an LF can follow.
fn last_ending(text: &[u8]) -> Option<usize> {
    let (&last, rest) = text.split_last()?;
    if last == LF {
        return Some(text.len());
    }
    memchr::memrchr2(CR, LF, rest).map(|i| i + 1)
}

/// The start of the character that `at` belongs to.
fn boundary(text: &[u8], at: usize) -> usize {
    let inside = |&i: &usize| text[i] & 0xc0 == 0x80;
    at - (at.saturating_sub(3)..=at)
        .rev()
        .take_while(inside)
        .count()
        .min(3)
        .min(at)
}

impl Snapshot {
    /// Go through the text. The caller returns up to where it is done, because
    /// something that starts in the range can reach further. `whole` is for one
    /// who does not know how far, so a line is only cut if it is very long.
    pub fn read(
        &self,
        cancel: &AtomicBool,
        whole: bool,
        each: impl FnMut(&Chunk) -> ControlFlow<(), usize>,
    ) -> io::Result<()> {
        if self.source.bytes < LARGE {
            return self.read_from(0, Window::default(), cancel, whole, each);
        }
        std::thread::scope(|scope| {
            let window = Window {
                ahead: Some(Ahead::new(scope, &self.source, cancel)),
                ..Window::default()
            };
            self.read_from(0, window, cancel, whole, each)
        })
    }

    /// The same for what starts at `at` or behind it. `line` is the start of
    /// that line. Some text before comes along.
    pub fn read_at(
        &self,
        (line, at): (u64, u64),
        cancel: &AtomicBool,
        whole: bool,
        each: impl FnMut(&Chunk) -> ControlFlow<(), usize>,
    ) -> io::Result<()> {
        let start = if self.base == UTF_8 {
            at.saturating_sub(LEAD as u64)
        } else {
            // Not every encoding tells where a character starts.
            line
        };
        self.read_from(start, Window::default(), cancel, whole, each)
    }

    /// Go to places that are in order, each given along with the start of its
    /// line. Those that are close to each other come with the same text. A
    /// place behind the end of the document is left out.
    pub fn visit(
        &self,
        places: &[(u64, u64)],
        cancel: &AtomicBool,
        mut each: impl FnMut(&Chunk, usize),
    ) -> io::Result<()> {
        let mut next = 0;
        while let Some(&(line, at)) = places.get(next) {
            let first = next;
            // What is shown before the place has to be there, too.
            let from = at.saturating_sub(SAMPLE as u64).max(line);
            self.read_at((line, from), cancel, false, |chunk| {
                let end = chunk.range.end;
                let last = end > chunk.text.len();
                let until = chunk.offset(end.min(chunk.text.len()));
                let there = |at: u64| at < until || last && at == until;
                while places.get(next).is_some_and(|place| there(place.1)) {
                    each(chunk, next);
                    next += 1;
                }
                if next > first {
                    ControlFlow::Break(())
                } else {
                    ControlFlow::Continue(end)
                }
            })?;
            next = next.max(first + 1);
        }
        Ok(())
    }

    /// The same from the start of a line on, or from any byte of UTF-8.
    fn read_from(
        &self,
        start: u64,
        window: Window,
        cancel: &AtomicBool,
        whole: bool,
        mut each: impl FnMut(&Chunk) -> ControlFlow<(), usize>,
    ) -> io::Result<()> {
        let (mut piece, mut inner) = (0, start);
        while let Some(p) = self.pieces.get(piece).filter(|p| p.len <= inner) {
            (piece, inner) = (piece + 1, inner - p.len);
        }
        let mut feed = Feed {
            snapshot: self,
            window,
            piece,
            inner,
            at: start,
            raw: Vec::new(),
            slice: Slice::default(),
        };
        feed.slice.end = start;
        let raw = self.base == UTF_8;
        let most = if whole {
            LONG[usize::from(!raw)]
        } else {
            BLOCK
        };
        // Up to where the caller is done, and whether that is inside a line.
        let (mut from, mut inside) = (0, false);
        loop {
            let (mut over, mut size) = (false, BLOCK);
            let ending = loop {
                while !over && feed.text().len() < from + size {
                    over = !feed.more(cancel)?;
                }
                let ending = feed.text().get(from..).and_then(last_ending);
                if over || ending.is_some() || size >= most {
                    break ending.map(|end| from + end);
                }
                size += BLOCK;
            };
            let text = feed.text();
            let (end, until, cut) = match ending {
                // What starts at the end of the document counts, too.
                _ if over => (text.len(), text.len() + 1, false),
                Some(end) => (end, end, false),
                None => (text.len(), boundary(text, text.len() - OVERLAP), true),
            };
            let chunk = Chunk {
                text: &text[..end],
                range: from..until,
                inside,
                cut,
                base: if raw { feed.at - text.len() as u64 } else { 0 },
                map: (!raw).then_some(&feed.slice),
            };
            let ControlFlow::Continue(done) = each(&chunk) else {
                return Ok(());
            };
            if cancel.load(Ordering::Relaxed) {
                // The caller may have left something out.
                return Err(cancelled());
            }
            if over {
                return Ok(());
            }
            let done = done.max(until);
            // What is before a line can tell what its first bytes are.
            let drop = boundary(text, done.min(text.len() - 1).saturating_sub(LEAD));
            if raw {
                feed.raw.drain(..drop);
            } else {
                feed.slice.cut(drop);
            }
            (from, inside) = (done - drop, cut);
        }
    }

    pub fn is_empty(&self) -> bool {
        self.pieces.is_empty()
    }

    /// Prepare to replace many ranges at once. They are in order, do not
    /// overlap and touch no line ending. `text` holds what comes instead, all
    /// in one, without line endings. Only the text of a `Buffer` knows its
    /// lines, so there is an error for any other.
    pub fn replace(
        &self,
        spots: &[Spot],
        text: String,
        cancel: &AtomicBool,
        progress: &AtomicU64,
    ) -> io::Result<Replacement> {
        if !self.counted {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        let mut plan = Plan {
            snapshot: self,
            window: Window::default(),
            piece: 0,
            base: 0,
            inner: 0,
            before: 0,
            pieces: Vec::with_capacity(self.pieces.len() + 2 * spots.len()),
            lines: 0,
            moves: Vec::new(),
        };
        let (mut at, added, size) = (0, self.added.len(), self.bytes());
        for spot in spots {
            plan.go(spot.start, true, cancel)?;
            plan.go(spot.start + u64::from(spot.len), false, cancel)?;
            let end = at + spot.text as usize;
            if !text.is_char_boundary(end) {
                return Err(io::ErrorKind::InvalidInput.into());
            }
            while at < end {
                let to = text.floor_char_boundary((at + TYPED).min(end));
                plan.push(Piece {
                    added: true,
                    start: (added + at) as u64,
                    len: (to - at) as u64,
                    ..Piece::default()
                });
                at = to;
            }
            // The first half was to find them.
            progress.store((size + spot.start) / 2, Ordering::Relaxed);
        }
        plan.go(size, true, cancel)?;
        let (pieces, moves) = (plan.pieces, plan.moves);
        Ok(Replacement {
            from: self.pieces.clone(),
            pieces,
            text,
            moves,
        })
    }

    /// Write the lines that hold the given positions, each with its number.
    pub fn lines(
        &self,
        spots: impl IntoIterator<Item = u64>,
        cancel: &AtomicBool,
        mut each: impl FnMut(u64, &[u8]) -> io::Result<()>,
    ) -> io::Result<()> {
        let mut spots = spots.into_iter().peekable();
        let (mut line, mut failed) = (1, Ok(()));
        // Where that line starts.
        let mut head = 0;
        // The line that a chunk had to cut, once it is wanted.
        let mut open = false;
        self.read(cancel, false, |chunk| {
            let end = chunk.range.end.min(chunk.text.len());
            let text = &chunk.text[chunk.range.start..end];
            let before = chunk.offset(chunk.range.start);
            let mut start = 0;
            let mut put = |start: usize, end: usize, ended: bool| {
                let to = chunk.offset(chunk.range.start + end);
                let last = !ended && chunk.range.end > chunk.text.len();
                let mut wanted = open;
                while spots.next_if(|&at| at < to || last).is_some() {
                    wanted = true;
                }
                if wanted {
                    let mut body = &text[start..end];
                    if ended {
                        body = body.strip_suffix(b"\n").unwrap_or(body);
                        body = body.strip_suffix(b"\r").unwrap_or(body);
                    }
                    if !open && head < before {
                        self.part(head..before, line, cancel, &mut each)?;
                        open = true;
                    }
                    each(if open { 0 } else { line }, body)?;
                }
                open = wanted && !ended && !last;
                if ended {
                    (line, head) = (line + 1, to);
                }
                io::Result::Ok(())
            };
            for end in endings(text) {
                failed = put(start, end, true);
                if failed.is_err() {
                    return ControlFlow::Break(());
                }
                start = end;
            }
            failed = put(start, text.len(), false);
            if failed.is_err() || spots.peek().is_none() && !open {
                return ControlFlow::Break(());
            }
            ControlFlow::Continue(chunk.range.end)
        })?;
        failed
    }

    /// The start of a line that was not wanted until its later part came.
    fn part(
        &self,
        range: Range<u64>,
        line: u64,
        cancel: &AtomicBool,
        each: &mut impl FnMut(u64, &[u8]) -> io::Result<()>,
    ) -> io::Result<()> {
        let (mut line, mut failed) = (line, Ok(()));
        self.read_from(range.start, Window::default(), cancel, false, |chunk| {
            let mut end = chunk.range.end.min(chunk.text.len());
            let last = chunk.offset(end) >= range.end;
            if last {
                end = chunk.find(range.end);
            }
            failed = each(line, &chunk.text[chunk.range.start..end]);
            line = 0;
            if last || failed.is_err() {
                return ControlFlow::Break(());
            }
            ControlFlow::Continue(end)
        })?;
        failed
    }
}

impl Snapshot {
    /// Write the lines that hold the given positions to a file, each behind its
    /// number. Return how many there are. The rest is as with `save`.
    pub fn export(
        &self,
        path: &Path,
        expected: &Expected,
        ending: &str,
        spots: impl IntoIterator<Item = u64>,
        cancel: &AtomicBool,
    ) -> Result<(u64, Saved), SaveError> {
        let mut count = 0;
        let saved = put(path, expected, cancel, 0, |out| {
            self.lines(spots, cancel, |line, text| {
                if line > 0 {
                    if count > 0 {
                        out.write_all(ending.as_bytes())?;
                    }
                    count += 1;
                    write!(out, "{line}\t")?;
                }
                // Damaged bytes become signs, as on the page.
                out.write_all(String::from_utf8_lossy(text).as_bytes())
            })?;
            if count > 0 {
                out.write_all(ending.as_bytes())?;
            }
            Ok(())
        })?;
        Ok((count, saved))
    }
}

/// A range to replace, and the length of the new text.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Spot {
    pub start: u64,
    pub len: u32,
    pub text: u32,
}

/// Many edits that a buffer can take over at once.
pub struct Replacement {
    pub(super) from: Arc<Vec<Piece>>,
    pub(super) pieces: Vec<Piece>,
    pub(super) text: String,
    pub(super) moves: Vec<Move>,
}

/// Goes through the pieces and keeps or leaves out what it passes.
struct Plan<'a> {
    snapshot: &'a Snapshot,
    window: Window,
    piece: usize,
    /// Where the piece starts in the document, and how much of it is done.
    base: u64,
    inner: u64,
    /// Line endings of the piece in that part.
    before: u64,
    pieces: Vec<Piece>,
    /// Line endings of the new pieces.
    lines: u64,
    moves: Vec<Move>,
}

impl Plan<'_> {
    fn go(&mut self, to: u64, keep: bool, cancel: &AtomicBool) -> io::Result<()> {
        while self.base + self.inner < to {
            let Some(&p) = self.snapshot.pieces.get(self.piece) else {
                return Err(io::ErrorKind::InvalidInput.into());
            };
            let end = p.len.min(to - self.base);
            let part = if (self.inner, end) == (0, p.len) {
                p
            } else {
                self.part(p, end, cancel)?
            };
            if keep {
                self.push(part);
            }
            (self.inner, self.before) = (end, self.before + part.breaks);
            if end == p.len {
                self.base += p.len;
                (self.piece, self.inner, self.before) = (self.piece + 1, 0, 0);
            }
        }
        Ok(())
    }

    /// The piece from the present position to `end`.
    fn part(&mut self, p: Piece, end: u64, cancel: &AtomicBool) -> io::Result<Piece> {
        let mut part = Piece {
            start: p.start + self.inner,
            len: end - self.inner,
            before: if p.added { 0 } else { p.before + self.before },
            breaks: 0,
            lf: p.lf,
            cr: p.cr,
            ..p
        };
        if p.added {
            let range = part.start as usize..(part.start + part.len) as usize;
            let text = &self.snapshot.added.as_bytes()[range];
            part.breaks = endings(text).count() as u64;
            part.lf = text.first() == Some(&LF);
            part.cr = text.last() == Some(&CR);
            return Ok(part);
        }
        let source = &self.snapshot.source;
        if self.inner > 0 {
            let unit = self
                .window
                .read(source, part.start, source.unit().min(part.len), cancel)?;
            part.lf = source.code(unit) == LF.into();
        }
        if end == p.len {
            // The rest of the piece can be long, but its count is known.
            part.breaks = p.breaks - self.before;
            return Ok(part);
        }
        let (mut at, to) = (part.start, part.start + part.len);
        part.cr = false;
        while at < to {
            let data = self.window.read(source, at, to - at, cancel)?;
            at += data.len() as u64;
            let mut count = |code: u16| {
                // Both halves of a CRLF make a single ending.
                part.breaks += u64::from(code == CR.into() || code == LF.into() && !part.cr);
                part.cr = code == CR.into();
            };
            if source.wide() {
                data.chunks(2).for_each(|unit| count(source.code(unit)));
                continue;
            }
            let mut next = 0;
            for i in memchr::memchr2_iter(CR, LF, data) {
                if i > next {
                    count(0);
                }
                count(data[i].into());
                next = i + 1;
            }
            if next < data.len() {
                count(0);
            }
        }
        Ok(part)
    }

    fn push(&mut self, piece: Piece) {
        let joined = piece.lf && self.pieces.last().is_some_and(|last| last.cr);
        if joined && self.moves_apart() {
            // The empty line between a CR and an LF went away.
            let (line, head, removed, added) = (self.lines + 1, false, 1, 0);
            self.moves.push(Move {
                line,
                head,
                removed,
                added,
                before: Vec::new(),
                after: Vec::new(),
            });
        }
        self.lines += piece.breaks - u64::from(joined);
        self.pieces.push(piece);
    }

    /// Whether something is missing between the last piece and this position.
    fn moves_apart(&self) -> bool {
        let last = self.pieces.last().expect("a piece before");
        let old = match self.inner {
            0 => self.piece.checked_sub(1).map(|i| self.snapshot.pieces[i]),
            _ => self.snapshot.pieces.get(self.piece).copied(),
        };
        let at = |p: Piece| match self.inner {
            0 => p.start + p.len,
            inner => p.start + inner,
        };
        !old.is_some_and(|p| p.added == last.added && at(p) == last.start + last.len)
    }
}

#[cfg(test)]
mod tests;
