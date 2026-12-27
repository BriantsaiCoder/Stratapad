use super::*;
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
    widths: Vec<usize>,
}

const MARGIN: u64 = 24;

/// Owned by one index, never shared between file or encoding generations.
#[derive(Default)]
pub(super) struct Window {
    pub(super) rows: std::collections::BTreeMap<u64, (String, usize)>,
    previous: Option<Viewport>,
    ahead: Option<Viewport>,
}

impl LineIndex {
    /// Cache clipped rows only. A page's horizontal extent depends on its visible rows.
    pub fn visible(&mut self, view: Viewport, cancel: &AtomicBool) -> io::Result<Page> {
        if cancel.load(Ordering::Relaxed) {
            return Err(cancelled());
        }
        self.window.ahead = None;
        if self.long_line
            || !(1..=64).contains(&view.rows)
            || view.width > 2048
            || view.top == 0
            || view.top > self.lines
            || self.source.drive != Drive::Fixed
        {
            self.window = Window::default();
            return self.source.page(Some(self), view, cancel);
        }
        let start = view.top;
        let end = (start + view.rows as u64).min(self.lines + 1);
        let last = self.window.previous.replace(view).filter(|old| {
            old.left == view.left
                && old.width == view.width
                && old.rows == view.rows
                && old.top.abs_diff(start) < view.rows as u64
        });
        let min = start.saturating_sub(MARGIN).max(1);
        let max = (end + MARGIN).min(self.lines + 1);
        self.window
            .rows
            .retain(|&n, _| last.is_some() && (min..max).contains(&n));
        let missing = || (start..end).filter(|n| !self.window.rows.contains_key(n));
        if let (Some(first), Some(final_row)) = (missing().next(), missing().next_back()) {
            let stop = final_row + 1;
            let needed = Viewport {
                top: first,
                rows: (stop - first) as usize,
                ..view
            };
            if !self.fill(needed, cancel)? {
                self.window = Window::default();
                return self.source.page(Some(self), view, cancel);
            }
        } else {
            self.source.check()?;
        }
        if let Some(old) = last
            && let Some((&low, _)) = self.window.rows.first_key_value()
            && let Some((&high, _)) = self.window.rows.last_key_value()
        {
            let (a, b) = if old.top < start {
                (high + 1, max)
            } else if old.top > start {
                (min, low)
            } else {
                (0, 0)
            };
            if b > a && (b - a >= MARGIN - 6 || b == start || a == end) {
                self.window.ahead = Some(Viewport {
                    top: a,
                    rows: (b - a) as usize,
                    ..view
                });
            }
        }
        let mut page = Page::default();
        for (row, width) in self.window.rows.range(start..end).map(|(_, r)| r) {
            page.rows.push(row.clone());
            page.columns = page.columns.max(*width);
        }
        Ok(page)
    }

    fn fill(&mut self, view: Viewport, cancel: &AtomicBool) -> io::Result<bool> {
        let page = self.source.page(Some(self), view, cancel)?;
        if cancel.load(Ordering::Relaxed) {
            return Err(cancelled());
        }
        if page.rows.len() != view.rows || page.rows.iter().any(|row| row.capacity() > 8192) {
            return Ok(false);
        }
        for (n, row) in (view.top..).zip(page.rows.into_iter().zip(page.widths)) {
            self.window.rows.insert(n, row);
        }
        Ok(true)
    }

    /// Called by the file worker only after queuing the requested frame.
    pub fn prefetch(&mut self, cancel: &AtomicBool) -> bool {
        let Some(view) = self.window.ahead.take() else {
            return false;
        };
        // Report attempted work even if cancelled. Missing rows are retried on demand.
        let _ = self.fill(view, cancel);
        true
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
            let mut size = len;
            let mut text = enc.decode_without_bom_handling(&buf[..size]);
            if at + len as u64 != self.end {
                // Avoid cutting a multibyte character at a checkpoint.
                for trim in 1..=4 {
                    if !text.1 {
                        break;
                    }
                    let candidate = enc.decode_without_bom_handling(&buf[..len - trim]);
                    if !candidate.1 {
                        size = len - trim;
                        text = candidate;
                    }
                }
                // Keep a complete grapheme for the next chunk, including any
                // combining marks or joiners that haven't been read yet.
                if !text.1
                    && (enc == UTF_8 || file.wide())
                    && let Some((split, last)) = text.0.grapheme_indices(true).next_back()
                    && split > 0
                {
                    size -= if file.wide() {
                        last.encode_utf16().count() * 2
                    } else {
                        last.len()
                    };
                    text.0 = enc.decode_without_bom_handling(&buf[..size]).0;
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

fn cell_width(g: &str, col: usize) -> usize {
    if g == "\t" {
        4 - col % 4
    } else if g.chars().next().is_some_and(char::is_control) {
        1
    } else {
        g.width()
    }
}

impl Page {
    fn append(&mut self, text: &str, col: &mut usize, view: Viewport) {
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
                let control = g.chars().next().is_some_and(char::is_control);
                let width = cell_width(g, *col);
                let end = *col + width;
                if end > view.left && *col < right {
                    if tab || *col < view.left || end > right {
                        row.extend(std::iter::repeat_n(
                            ' ',
                            end.min(right) - (*col).max(view.left),
                        ));
                    } else if control {
                        let code = g.chars().next().unwrap() as u32;
                        row.push(match code {
                            0..=31 => char::from_u32(0x2400 + code).unwrap(),
                            127 => '␡',
                            _ => '�',
                        });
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
    /// Find the last screen without building an index for each append.
    pub fn tail(&self, view: Viewport, cancel: &AtomicBool) -> io::Result<Page> {
        if !(1..=512).contains(&view.rows) || view.width > 2048 {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        let unit = if self.wide() { 2 } else { 1 };
        let start = self.bom as u64;
        let mut end = self.bytes - (self.bytes - start) % unit;
        let mut buf = vec![0; SAMPLE];
        let mut starts = Vec::with_capacity(view.rows);
        let mut lf = false;
        while end > start && starts.len() < view.rows {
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
                    if starts.len() == view.rows {
                        break;
                    }
                }
                lf = ch == 10;
            }
        }
        if starts.len() < view.rows {
            starts.push(start);
        }
        let first = *starts.last().unwrap();
        if self.bytes - first < SAMPLE as u64 {
            return self.read_page(first, None, view, cancel);
        }
        // Long rows may exceed the unindexed preview. Skip to each known start.
        let mut page = Page::default();
        for at in starts.into_iter().rev() {
            let line = self.read_page(at, None, Viewport { rows: 1, ..view }, cancel)?;
            page.columns = page.columns.max(line.columns);
            page.rows.extend(line.rows);
        }
        Ok(page)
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
        let at = match index {
            Some(i) => i.locate(view.top, cancel)?,
            None => self.advance(self.bom as u64, view.top - 1, cancel)?,
        };
        self.read_page(at, index, view, cancel)
    }

    fn read_page(
        &self,
        mut at: u64,
        index: Option<&LineIndex>,
        view: Viewport,
        cancel: &AtomicBool,
    ) -> io::Result<Page> {
        let mut page = Page::default();
        let encoding = index.map_or(self.encoding, |i| i.encoding);
        let mut buf = vec![0; (self.bytes - at).min((SAMPLE + 4) as u64) as usize];
        let mut text = String::new();
        let mut base = at;
        let mut filled = 0;
        let unit = if self.wide() { 2 } else { 1 };
        for row in 0..view.rows {
            let number = view.top + row as u64;
            let span = index.and_then(|i| {
                i.spans
                    .binary_search_by_key(&number, |s| s.line)
                    .ok()
                    .map(|n| &i.spans[n])
            });
            let mut col = 0;
            page.rows.push(String::new());
            page.widths.push(0);
            if let Some(s) = span {
                page.widths[row] = s.cells.last().unwrap().0;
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
                page.append(&text, &mut col, view);
                page.widths[row] = col;
                text.clear();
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
                // Limit unindexed preview reads on a single enormous line.
                if col >= view.left.saturating_add(view.width) && index.is_none() && !self.binary()
                {
                    return Ok(page);
                }
            }
        }
        Ok(page)
    }
}
