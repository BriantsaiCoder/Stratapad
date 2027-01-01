use super::*;
use std::ops::Range;
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

#[derive(Clone, Copy)]
pub struct Viewport {
    pub top: u64,
    pub left: usize,
    pub rows: usize,
    pub width: usize,
}

#[derive(Default)]
pub struct Page {
    pub rows: Vec<String>,
    pub columns: usize,
    /// Reading stopped at a huge row. The file continues below the last row.
    pub cut: bool,
    /// How the rows were decoded, when no index has settled it.
    pub encoding: Option<&'static Encoding>,
    /// Rows that differ from the file on disk. Empty if none does.
    pub changed: Vec<bool>,
}

/// What the caller already knows about the rows it wants.
struct Scope<'a> {
    index: Option<&'a LineIndex>,
    // Read past huge rows, up to this last line. None stops at the first one.
    fill: Option<u64>,
    look: Look,
}

/// How to decode the rows of one screen that no index has settled yet.
#[derive(Clone, Copy)]
struct Look {
    encoding: &'static Encoding,
    // Rows from here on may need another encoding than the first ones.
    next: u64,
    // Valid multibyte characters read so far. They outweigh a damaged sample.
    seen: usize,
}

impl Look {
    fn settled(encoding: &'static Encoding) -> Self {
        Self {
            encoding,
            next: u64::MAX,
            seen: 0,
        }
    }
}

const MARGIN: u64 = 24;

#[derive(Default)]
pub(super) struct Window {
    pub(super) rows: std::collections::BTreeMap<u64, Cached>,
    previous: Option<Viewport>,
    ahead: Vec<(u64, String)>,
    block: Vec<u8>,
}

pub(super) struct Cached {
    original: String,
    clipped: String,
    columns: usize,
}

impl Cached {
    fn new(original: String, view: Viewport) -> Self {
        let mut page = Page {
            rows: vec![String::new()],
            ..Page::default()
        };
        page.append(&original, &mut 0, view);
        Self {
            original,
            clipped: page.rows.pop().unwrap_or_default(),
            columns: page.columns,
        }
    }
}

impl LineIndex {
    // Preflight before any disk read. Include delimiters in the upper bound.
    pub(super) fn fits_block(&self, view: Viewport) -> bool {
        let (_, skip) = self.anchor(view.top);
        let first = (view.top - 1) / STEP;
        let last = (self.lines.min(view.top + view.rows as u64 - 1) - 1) / STEP;
        let bound = self.row_bounds[first as usize..=last as usize]
            .iter()
            .copied()
            .max()
            .unwrap_or(u16::MAX);
        bound <= 2048 && (skip + view.rows as u64) * u64::from(bound) <= SAMPLE as u64
    }

    /// Read one bounded block from a known line boundary. Reuse decoded rows
    /// only after comparing the exact current bytes, even when metadata matches.
    pub fn visible(&mut self, view: Viewport, cancel: &AtomicBool) -> io::Result<Page> {
        if cancel.load(Ordering::Relaxed) {
            return Err(cancelled());
        }
        self.window.ahead.clear();
        if self.encoding == UTF_8
            && !self.source.wide()
            && self.source.drive == Drive::Fixed
            && (1..=64).contains(&view.rows)
            && view.width <= 2048
            && (1..=self.lines).contains(&view.top)
            && self.fits_block(view)
        {
            let (at, skip) = self.anchor(view.top);
            let len = (self.source.bytes - at).min(SAMPLE as u64) as usize;
            self.window.block.resize(len, 0);
            self.source.read_block(at, &mut self.window.block, cancel)?;
            let eof = at + len as u64 == self.source.bytes;
            let first = view.top - skip;
            if let Some(page) = self.window.clip(view, first, eof) {
                if cancel.load(Ordering::Relaxed) {
                    return Err(cancelled());
                }
                return Ok(page);
            }
            // Keep the validated bytes for this request only, including when the
            // regular scanner must handle bare CR or decoding replacements.
            let block = std::mem::take(&mut self.window).block;
            let start = self.source.advance(at, skip, cancel, Some(&block))?;
            let prefix = block.get((start - at) as usize..).unwrap_or_default();
            return self
                .source
                .read_page(start, &self.scope(), view, cancel, prefix);
        }
        self.window = Window::default();
        self.source.page(Some(self), view, cancel)
    }

    fn scope(&self) -> Scope<'_> {
        Scope {
            index: Some(self),
            fill: None,
            look: Look::settled(self.encoding),
        }
    }

    /// Forget rows read ahead, because the next page does not come from here.
    pub(super) fn idle(&mut self) {
        self.window.ahead.clear();
    }

    /// The row longer than `SAMPLE` around a position: its line, end and next.
    pub(super) fn long(&self, at: u64) -> Option<(u64, u64, u64)> {
        let i = self.spans.partition_point(|s| s.cells[0].1 <= at);
        let span = &self.spans[i.checked_sub(1)?];
        Some((span.line, span.end, span.next))
    }

    /// Known columns of the long row that starts at `at`.
    pub(super) fn cells(&self, at: u64) -> &[(usize, u64)] {
        let found = self.spans.binary_search_by_key(&at, |s| s.cells[0].1);
        found.map_or(&[], |i| &self.spans[i].cells)
    }

    /// The file worker already has these bytes. Never issue speculative disk I/O.
    pub fn prefetch(&mut self, cancel: &AtomicBool) -> Option<&'static str> {
        let win = &mut self.window;
        let view = win.previous?;
        if win.ahead.is_empty() {
            return None;
        }
        for (n, raw) in win.ahead.drain(..) {
            if cancel.load(Ordering::Relaxed) {
                return Some("cancelled");
            }
            win.rows.insert(n, Cached::new(raw, view));
        }
        Some("ready")
    }
}

impl Window {
    fn clip(&mut self, view: Viewport, first: u64, eof: bool) -> Option<Page> {
        let start = view.top;
        let end = start + view.rows as u64;
        let low = start.saturating_sub(MARGIN).max(first);
        let high = end + MARGIN;
        let old = self.previous.replace(view).filter(|v| {
            v.width == view.width
                && v.left == view.left
                && v.rows == view.rows
                && v.top.abs_diff(start) < view.rows as u64
        });
        self.rows
            .retain(|&n, _| old.is_some() && (low..high).contains(&n));
        let mut page = Page::default();
        let rows = &self.block;
        // Bare CR needs the general scanner. A partial final line is never cached.
        if memchr::memchr_iter(b'\r', rows)
            .any(|p| (eof || p + 1 < rows.len()) && rows.get(p + 1) != Some(&b'\n'))
        {
            return None;
        }
        let mut from = 0;
        let mut ends = memchr::memchr_iter(b'\n', rows);
        if low > first {
            from = ends.nth((low - first - 1) as usize)? + 1;
        }
        for n in low..high {
            let to = match ends.next() {
                Some(i) => i,
                None if eof && from <= rows.len() => rows.len(),
                None if n >= end || (eof && !page.rows.is_empty()) => break,
                None => return None,
            };
            let bytes = &rows[from..to];
            from = to + 1;
            let bytes = bytes.strip_suffix(b"\r").unwrap_or(bytes);
            let visible = (start..end).contains(&n);
            let ahead = old.is_some_and(|v| {
                if start > v.top {
                    n >= end
                } else {
                    start < v.top && n < start
                }
            });
            if !visible && !ahead {
                continue;
            }
            if bytes.len() > 2048 {
                if visible {
                    return None;
                }
                continue;
            }
            let cached = self.rows.get(&n).filter(|r| r.original.as_bytes() == bytes);
            if visible {
                let current = match cached {
                    Some(row) => row,
                    None => {
                        self.rows.insert(
                            n,
                            Cached::new(std::str::from_utf8(bytes).ok()?.to_owned(), view),
                        );
                        self.rows.get(&n)?
                    }
                };
                page.rows.push(current.clipped.clone());
                page.columns = page.columns.max(current.columns);
            } else if cached.is_none()
                && let Ok(s) = std::str::from_utf8(bytes)
            {
                self.ahead.push((n, s.to_owned()));
            }
        }
        Some(page)
    }
}

// Only rows at least SAMPLE bytes long need a horizontal index.
pub(super) struct Span {
    line: u64,
    end: u64,
    next: u64,
    // (column, absolute file position), including the end sentinel.
    cells: Vec<(usize, u64)>,
}

impl Span {
    pub(super) fn new(line: u64, start: u64, end: u64, next: u64) -> Self {
        Self {
            line,
            end,
            next,
            cells: vec![(0, start)],
        }
    }

    pub(super) fn measure(
        &mut self,
        file: &FileSource,
        enc: &'static Encoding,
        cancel: &AtomicBool,
    ) -> io::Result<()> {
        let mut at = self.cells[0].1;
        let mut column = 0;
        let mut buf = [0; 16 * 1024];
        while at < self.end {
            let len = buf.len().min((self.end - at) as usize);
            file.read_block(at, &mut buf[..len], cancel)?;
            let more = at + len as u64 != self.end;
            // Avoid cutting a multibyte character at a checkpoint.
            let mut size = if more {
                complete(enc, &buf[..len])
            } else {
                len
            };
            let mut text = enc.decode_without_bom_handling(&buf[..size]);
            // Keep a complete grapheme for the next chunk, including any
            // combining marks or joiners that haven't been read yet.
            if more
                && let Some((split, last)) = text.0.grapheme_indices(true).next_back()
                && split > 0
            {
                // No encoding takes more than twice the bytes of UTF-8.
                let back = 256.max(2 * last.len() + 4);
                let from = complete(enc, &buf[..size.saturating_sub(back)]);
                let tail = super::buffer::read(enc, &buf[from..size]);
                if let Some(at) = tail.text.len().checked_sub(last.len()) {
                    size = from + tail.offset(at) as usize;
                    text.0.to_mut().truncate(split);
                }
            }
            if text.0.is_ascii() && !text.0.contains('\t') {
                column += text.0.len();
            } else {
                for g in text.0.graphemes(true) {
                    column += cell_width(g, column);
                }
            }
            at += size as u64;
            self.cells.push((column, at));
        }
        Ok(())
    }
}

/// Length of `data` without a character that is cut off at its end. The data
/// starts with a whole character.
pub(super) fn complete(enc: &'static Encoding, data: &[u8]) -> usize {
    let len = data.len();
    let tail = len.saturating_sub(3);
    if enc == encoding_rs::UTF_16LE || enc == encoding_rs::UTF_16BE {
        let units = len / 2 * 2;
        let high = usize::from(enc == encoding_rs::UTF_16LE);
        let open = units > 0 && matches!(data[units - 2 + high], 0xd8..=0xdb);
        return units - 2 * usize::from(open);
    }
    if enc == UTF_8 {
        let first = (tail..len).rev().find(|&i| data[i] & 0xc0 != 0x80);
        let open = |i: &usize| {
            let read = std::str::from_utf8(&data[*i..]);
            read.is_err_and(|e| e.error_len().is_none())
        };
        return first.filter(open).unwrap_or(len);
    }
    // Other encodings need all bytes to know where a character starts. None
    // takes more than four, so an unfinished one is no longer than the tail.
    let mut decoder = enc.new_decoder_without_bom_handling();
    let mut text = String::new();
    let mut read = |data: &[u8]| {
        text.clear();
        text.reserve(decoder.max_utf8_buffer_length(data.len()).unwrap());
        let _ = decoder.decode_to_string(data, &mut text, false);
        // This knows a position only between two characters.
        decoder.latin1_byte_compatible_up_to(&[]).is_some()
    };
    let mut whole = tail;
    read(&data[..tail]);
    for i in tail..len {
        if read(&data[i..=i]) {
            whole = i + 1;
        }
    }
    whole
}

/// The sign to show for a character that is invisible or breaks the row.
fn sign(g: &str) -> Option<char> {
    match g.chars().next()? {
        c @ '\0'..='\x1f' => char::from_u32(0x2400 + c as u32),
        '\x7f' => Some('␡'),
        '\u{2028}' | '\u{2029}' => Some('␤'),
        c => c.is_control().then_some('�'),
    }
}

pub(super) fn cell_width(g: &str, col: usize) -> usize {
    if g == "\t" {
        4 - col % 4
    } else if sign(g).is_some() {
        1
    } else {
        g.width()
    }
}

/// The columns that parts of a text take, which starts at the given one. The
/// parts are in order, so that this reads the text only once.
pub fn spans(text: &str, mut column: usize, parts: &[Range<usize>]) -> Vec<(usize, usize)> {
    let mut at = 0;
    // The last character that a part ended in. The next can start there, too.
    let mut last = (0..0, 0);
    // The start of the character that holds the position, or its end.
    let mut reach = |to: usize, whole: bool| {
        if !whole && last.0.contains(&to) {
            return last.1;
        }
        for (i, g) in text[at..].grapheme_indices(true) {
            let next = at + i + g.len();
            if at + i >= to || !whole && next > to {
                at += i;
                return column;
            }
            last = (at + i..next, column);
            column += cell_width(g, column);
        }
        at = text.len();
        column
    };
    let part = |part: &Range<usize>| (reach(part.start, false), reach(part.end, true));
    parts.iter().map(part).collect()
}

impl Page {
    pub(super) fn append(&mut self, text: &str, col: &mut usize, view: Viewport) {
        let row = self.rows.last_mut().unwrap();
        let right = view.left.saturating_add(view.width);
        if text.is_ascii() && !text.as_bytes().iter().any(u8::is_ascii_control) {
            let start = view.left.saturating_sub(*col).min(text.len());
            let end = right.saturating_sub(*col).min(text.len());
            row.push_str(&text[start..end]);
            *col += text.len();
        } else {
            for g in text.graphemes(true) {
                let tab = g == "\t";
                let width = cell_width(g, *col);
                let end = *col + width;
                if end > view.left && *col < right {
                    if tab || *col < view.left || end > right {
                        row.extend(std::iter::repeat_n(
                            ' ',
                            end.min(right) - (*col).max(view.left),
                        ));
                    } else if let Some(sign) = sign(g) {
                        row.push(sign);
                    } else if row.len() < SAMPLE {
                        row.push_str(g);
                    }
                }
                *col = end;
            }
        }
        self.columns = self.columns.max(*col);
    }
}

impl FileSource {
    /// Find the screen that ends `back` lines before the end, without an index.
    /// Return that distance too, because the start of the file can limit it.
    pub fn tail(
        &self,
        index: Option<&LineIndex>,
        view: Viewport,
        back: u64,
        cancel: &AtomicBool,
    ) -> io::Result<(Page, u64)> {
        if !(1..=512).contains(&view.rows) || view.width > 2048 {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        let unit = if self.wide() { 2 } else { 1 };
        let start = self.bom as u64;
        let mut end = self.bytes - (self.bytes - start) % unit;
        let mut buf = vec![0; SAMPLE];
        let need = usize::try_from(back).map_or(usize::MAX, |n| n.saturating_add(view.rows));
        let mut starts = Vec::with_capacity(view.rows);
        let mut lf = false;
        while end > start && starts.len() < need {
            let size = (end - start).min(SAMPLE as u64) as usize;
            end -= size as u64;
            self.read_block(end, &mut buf[..size], cancel)?;
            for pos in (0..size).step_by(unit as usize).rev() {
                let ch = if unit == 1 {
                    buf[pos] as u16
                } else if self.encoding == encoding_rs::UTF_16LE {
                    u16::from_le_bytes([buf[pos], buf[pos + 1]])
                } else {
                    u16::from_be_bytes([buf[pos], buf[pos + 1]])
                };
                if ch == 10 || (ch == 13 && !lf) {
                    starts.push(end + pos as u64 + unit);
                    if starts.len() == need {
                        break;
                    }
                }
                lf = ch == 10;
            }
        }
        if starts.len() < need {
            starts.push(start);
        }
        let back = starts.len().saturating_sub(view.rows) as u64;
        let first = *starts.last().unwrap();
        let mut look = self.look(first);
        if index.is_none() {
            for &at in starts.iter().rev().take(view.rows) {
                self.look_again(at, &mut look, cancel)?;
            }
        }
        let encoding = index.map_or(look.encoding, |i| i.encoding);
        let scope = Scope {
            index: None,
            fill: None,
            look: Look::settled(encoding),
        };
        if self.bytes - first < SAMPLE as u64 {
            return Ok((self.read_page(first, &scope, view, cancel, &[])?, back));
        }
        // Long rows may exceed the unindexed preview. Skip to each known start.
        let mut page = Page {
            encoding: Some(encoding),
            ..Page::default()
        };
        for at in starts.into_iter().rev().take(view.rows) {
            let line = self.read_page(at, &scope, Viewport { rows: 1, ..view }, cancel, &[])?;
            page.columns = page.columns.max(line.columns);
            page.rows.extend(line.rows);
        }
        Ok((page, back))
    }

    /// Read just the visible rows. Use the same path before and after indexing.
    pub fn page(
        &self,
        index: Option<&LineIndex>,
        view: Viewport,
        cancel: &AtomicBool,
    ) -> io::Result<Page> {
        if cancel.load(Ordering::Relaxed) {
            return Err(cancelled());
        }
        if view.top == 0
            || view.rows > 512
            || view.width > 2048
            || index.is_some_and(|i| !std::ptr::eq(self, i.source.as_ref()))
        {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        match index {
            Some(i) => {
                let at = i.locate(view.top, cancel)?;
                self.read_page(at, &i.scope(), view, cancel, &[])
            }
            None => self.unindexed(view, None, cancel),
        }
    }

    /// Fill the page even when it contains huge rows, for files that never get
    /// an index. Pass the number of lines once it is known.
    pub fn full_page(
        &self,
        view: Viewport,
        lines: Option<u64>,
        cancel: &AtomicBool,
    ) -> io::Result<Page> {
        self.unindexed(view, Some(lines.unwrap_or(u64::MAX)), cancel)
    }

    fn unindexed(
        &self,
        view: Viewport,
        fill: Option<u64>,
        cancel: &AtomicBool,
    ) -> io::Result<Page> {
        if view.top == 0 || view.rows > 512 || view.width > 2048 {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        let near = self.near.get().filter(|(line, _)| *line <= view.top);
        let (line, start) = near.copied().unwrap_or((1, self.bom as u64));
        let at = self.advance(start, view.top - line, cancel, None)?;
        let scope = Scope {
            index: None,
            fill,
            look: self.look(at),
        };
        self.read_page(at, &scope, view, cancel, &[])
    }

    fn look(&self, next: u64) -> Look {
        Look {
            encoding: self.encoding,
            next,
            seen: multibyte(self.preview.as_bytes()),
        }
    }

    /// One screen can span more than one sample. Look again at the first row
    /// that starts past the middle of the last one.
    ///
    /// Opening sampled only the start, where a log is often plain ASCII, so look
    /// at the bytes around `at` before trusting that guess there.
    fn look_again(&self, at: u64, look: &mut Look, cancel: &AtomicBool) -> io::Result<()> {
        if at < look.next || look.encoding != UTF_8 {
            return Ok(());
        }
        look.next = at + SAMPLE as u64 / 2;
        // Bytes of a binary file are no evidence for any encoding.
        if self.explicit
            || self.binary()
            || self.bom > 0
            || self.encoding != UTF_8
            || at == self.bom as u64
            || self.bytes <= SAMPLE as u64
        {
            return Ok(());
        }
        let from = at.min(self.bytes - SAMPLE as u64);
        let mut buf = vec![0; SAMPLE];
        self.read_block(from, &mut buf, cancel)?;
        // Looking back from the last lines can start inside a character.
        let skip = if from == at {
            0
        } else {
            memchr::memchr2(b'\r', b'\n', &buf).unwrap_or_else(|| {
                let tail = |b: &&u8| (0x80..0xc0).contains(*b);
                buf.iter().take(3).take_while(tail).count()
            })
        };
        look.encoding = detect(&buf[skip..], false, look.seen);
        look.seen += multibyte(&buf[skip..]);
        Ok(())
    }

    fn read_page(
        &self,
        mut at: u64,
        scope: &Scope,
        view: Viewport,
        cancel: &AtomicBool,
        prefix: &[u8],
    ) -> io::Result<Page> {
        let first = at;
        let Scope {
            index,
            fill,
            mut look,
        } = *scope;
        let mut page = Page {
            encoding: Some(look.encoding),
            ..Page::default()
        };
        let mut buf = vec![0; (self.bytes - at).min((SAMPLE + 4) as u64) as usize];
        let mut text = String::new();
        let mut base = at;
        let mut filled = prefix.len();
        buf[..filled].copy_from_slice(prefix);
        // Only UTF-8 cache misses supply a prefix. Keep the normal decoder's
        // four-byte lookahead and chunk boundaries if the view extends past it.
        if !prefix.is_empty() && filled < buf.len() {
            let safe = &prefix[..filled.saturating_sub(4)];
            let complete = memchr::memchr2_iter(b'\r', b'\n', safe)
                .filter(|&i| safe[i] == b'\r' || i == 0 || safe[i - 1] != b'\r')
                .take(view.rows)
                .count();
            if complete < view.rows {
                self.read_block(at + filled as u64, &mut buf[filled..], cancel)?;
                filled = buf.len();
            }
        }
        let unit = if self.wide() { 2 } else { 1 };
        for row in 0..view.rows {
            let number = view.top + row as u64;
            self.look_again(at, &mut look, cancel)?;
            let encoding = look.encoding;
            page.encoding = Some(encoding);
            let span = index.and_then(|i| {
                i.spans
                    .binary_search_by_key(&number, |s| s.line)
                    .ok()
                    .map(|n| &i.spans[n])
            });
            let mut col = 0;
            page.rows.push(String::new());
            if let Some(s) = span {
                page.columns = page.columns.max(s.cells.last().unwrap().0);
                let first = s.cells.partition_point(|&(c, _)| c <= view.left) - 1;
                col = s.cells[first].0;
                for pair in s.cells[first..].windows(2) {
                    if col >= view.left.saturating_add(view.width) {
                        break;
                    }
                    let mut bytes = vec![0; (pair[1].1 - pair[0].1) as usize]; // One horizontal block.
                    self.read_block(pair[0].1, &mut bytes, cancel)?;
                    page.append(
                        &encoding.decode_without_bom_handling(&bytes).0,
                        &mut col,
                        view,
                    );
                }
                if s.end == s.next {
                    return Ok(page);
                }
                at = s.next;
                continue;
            }
            let mut decoder = encoding.new_decoder_without_bom_handling();
            text.clear();
            loop {
                if cancel.load(Ordering::Relaxed) {
                    return Err(cancelled());
                }
                let offset = (at - base) as usize;
                if offset >= filled || (filled - offset <= 4 && base + (filled as u64) < self.bytes)
                {
                    base = at;
                    filled = (self.bytes - at).min(buf.len() as u64) as usize;
                    self.read_block(at, &mut buf[..filled], cancel)?;
                }
                let data = &buf[(at - base) as usize..filled];
                let eof = at + data.len() as u64 == self.bytes;
                let limit = if eof {
                    data.len()
                } else {
                    data.len().saturating_sub(4)
                };
                let ending = if self.wide() {
                    data[..limit]
                        .as_chunks::<2>()
                        .0
                        .iter()
                        .position(|pair| {
                            if encoding == encoding_rs::UTF_16LE {
                                matches!(pair, [10 | 13, 0])
                            } else {
                                matches!(pair, [0, 10 | 13])
                            }
                        })
                        .map(|n| n * 2)
                } else {
                    memchr::memchr2(b'\r', b'\n', &data[..limit])
                };
                let n = ending.unwrap_or(limit);
                text.reserve(decoder.max_utf8_buffer_length(n).unwrap());
                let (status, _, _) =
                    decoder.decode_to_string(&data[..n], &mut text, ending.is_some() || eof);
                debug_assert_eq!(status, encoding_rs::CoderResult::InputEmpty);
                at += n as u64;
                if ending.is_none() && !eof && text.len() < SAMPLE {
                    continue;
                }
                // The next chunk can continue the last grapheme.
                let split = if ending.is_some() || eof {
                    text.len()
                } else {
                    let last = text.grapheme_indices(true).next_back();
                    last.map_or(0, |(i, _)| i)
                };
                let split = if split == 0 { text.len() } else { split };
                page.append(&text[..split], &mut col, view);
                text.drain(..split);
                if ending.is_some() {
                    let pair = &data[n..data.len().min(n + 2 * unit)];
                    at += if encoding.decode_without_bom_handling(pair).0 == "\r\n" {
                        2 * unit
                    } else {
                        unit
                    } as u64;
                    break;
                }
                if eof {
                    return Ok(page);
                }
                // Limit unindexed reads on an enormous line. Binary files stay
                // unindexed, so look further there for the rows below it.
                if col >= view.left.saturating_add(view.width)
                    && index.is_none()
                    && (!self.binary() || at - first >= BLOCK as u64)
                {
                    if row + 1 == view.rows || fill == Some(number) {
                        return Ok(page);
                    }
                    if fill.is_none() {
                        page.cut = true;
                        return Ok(page);
                    }
                    // ponytail: scans the row again for each page around it.
                    // Remember its end if such files need faster paging.
                    match self.advance(at, 1, cancel, None) {
                        Ok(next) => at = next,
                        Err(e) if e.kind() == io::ErrorKind::InvalidInput => return Ok(page),
                        Err(e) => return Err(e),
                    }
                    break;
                }
            }
        }
        Ok(page)
    }
}
