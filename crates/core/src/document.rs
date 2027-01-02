use chardetng::{EncodingDetector, Iso2022JpDetection, Utf8Detection};
use encoding_rs::{Encoding, UTF_8};
use std::{
    fs::File,
    io::{self, Read, Seek, SeekFrom},
    path::Path,
    sync::{
        Arc, Mutex, MutexGuard, OnceLock, TryLockError,
        atomic::{AtomicBool, AtomicUsize, Ordering},
        mpsc::{Receiver, SyncSender, sync_channel},
    },
    thread,
};

mod buffer;
mod page;
mod save;
mod text;
pub use buffer::{Buffer, Change, Edit, Excerpt, Row, endings};
pub use page::{Page, Viewport, spans};
pub use save::{Expected, Format, SaveError, Saved, Snapshot, Stamp, write_file};
pub use text::{Chunk, Replacement, Spot};

const SAMPLE: usize = 64 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Drive {
    Fixed,
    Remote,
    Other,
    Unknown,
}

pub struct FileSource {
    #[cfg(test)]
    reads: std::sync::atomic::AtomicUsize,
    pub drive: Drive,
    pub first_eol: Option<Eol>,
    file: Mutex<File>,
    // Second handle, so visible rows never queue behind an index read.
    spare: Mutex<File>,
    modified: Option<std::time::SystemTime>,
    // The lock of an edited file, see `hold`.
    held: OnceLock<File>,
    /// A line and its position that are known without an index.
    near: OnceLock<(u64, u64)>,
    pub preview: String,
    encoding: &'static Encoding,
    bom: usize,
    explicit: bool,
    bytes: u64,
    // Growth alone does not outdate a read, see `allow_growth`.
    growing: AtomicBool,
    binary: AtomicBool,
    indexing: AtomicBool,
    log: bool,
    long: bool,
    protected: bool,
    /// A new document. There is no file that could change.
    blank: bool,
}

/// Each multibyte UTF-8 character has exactly one byte in this range.
fn multibyte(valid: &[u8]) -> usize {
    valid.iter().filter(|&&b| b >= 0xc0).count()
}

/// `seen` counts valid multibyte characters already read before `bytes`.
fn detect(bytes: &[u8], eof: bool, seen: usize) -> &'static Encoding {
    let (mut good, mut bad) = (seen, 0);
    let mut rest = bytes;
    while let Err(err) = std::str::from_utf8(rest) {
        good += multibyte(&rest[..err.valid_up_to()]);
        let Some(len) = err.error_len() else {
            // A writer can stop inside its last character.
            bad += usize::from(eof && good == 0);
            rest = &[];
            break;
        };
        bad += 1;
        rest = &rest[err.valid_up_to() + len..];
    }
    good += multibyte(rest);
    // Text in a legacy encoding rarely forms valid UTF-8 sequences, so a few
    // damaged bytes must not change how the rest of the file is read.
    if bad == 0 || good > 4 * bad {
        return UTF_8;
    }
    let mut detector = EncodingDetector::new(Iso2022JpDetection::Deny);
    detector.feed(bytes, eof);
    detector.guess(Some(b"tw"), Utf8Detection::Deny)
}

/// What all bytes up to a place say about the encoding. The start of the file
/// alone can be plain ASCII.
struct Evidence {
    encoding: &'static Encoding,
    open: bool,
    seen: usize,
}

impl Evidence {
    fn new(source: &FileSource) -> Self {
        Self {
            encoding: source.encoding,
            open: !source.explicit && source.bom == 0,
            seen: 0,
        }
    }

    /// Look at the next block. Return how much of it is done.
    fn look(
        &mut self,
        source: &FileSource,
        at: u64,
        data: &[u8],
        cancel: &AtomicBool,
    ) -> io::Result<usize> {
        if !self.open || self.encoding != UTF_8 {
            return Ok(data.len());
        }
        let valid = Encoding::utf8_valid_up_to(data);
        // Enough evidence to outweigh any single damaged sample.
        if self.seen <= 4 * SAMPLE {
            self.seen += multibyte(&data[..valid]);
        }
        if valid < data.len() {
            // Reread up to three trailing bytes with the next block.
            let pos = at + valid as u64;
            let more = at + (data.len() as u64) < source.bytes;
            if data.len() - valid < 4 && more {
                return Ok(valid);
            }
            let mut sample = vec![0; (source.bytes - pos).min(SAMPLE as u64) as usize];
            source.read_block(pos, &mut sample, cancel)?;
            let eof = pos + sample.len() as u64 == source.bytes;
            self.encoding = detect(&sample, eof, self.seen);
            // Damage earlier in this block must not hide a character that
            // continues in the next one.
            if self.encoding == UTF_8 && more {
                return Ok(page::complete(UTF_8, data));
            }
        }
        Ok(data.len())
    }
}

#[derive(Debug, PartialEq, Eq, Copy, Clone)]
pub enum Eol {
    Cr,
    Lf,
    CrLf,
}

const STEP: u64 = 1000;
const BLOCK: usize = 1024 * 1024;

pub struct LineIndex {
    source: Arc<FileSource>,
    checkpoints: Vec<u64>,
    // Additional (line, offset) pairs only for byte-heavy spans.
    gaps: Vec<(u64, u64)>,
    pub encoding: &'static Encoding,
    pub long_line: bool,
    spans: Vec<page::Span>,
    window: page::Window,
    // One conservative bound per checkpoint. Saturation still exceeds the cache limit.
    row_bounds: Vec<u16>,
    lines: u64,
    pub eol: Option<Eol>,
}

// Admission has no waiting queue. Keep the reservation until both the job
// and its worker have gone away, even when the reader is stuck in the OS.
static INDEX_JOBS: AtomicUsize = AtomicUsize::new(0);
const MAX_JOBS: usize = 8;
struct Reservation(Arc<FileSource>);

impl Reservation {
    fn acquire(source: &Arc<FileSource>) -> io::Result<Arc<Self>> {
        let busy = || {
            io::Error::new(
                io::ErrorKind::WouldBlock,
                "index busy; retry after completion",
            )
        };
        if source.indexing.swap(true, Ordering::AcqRel) {
            return Err(busy());
        }
        if INDEX_JOBS
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |n| {
                (n < MAX_JOBS).then_some(n + 1)
            })
            .is_err()
        {
            source.indexing.store(false, Ordering::Release);
            return Err(busy());
        }
        Ok(Arc::new(Self(source.clone())))
    }
}
impl Drop for Reservation {
    fn drop(&mut self) {
        INDEX_JOBS.fetch_sub(1, Ordering::Relaxed);
        self.0.indexing.store(false, Ordering::Release);
    }
}

/// Progress is best effort. A busy reader cannot stall indexing.
pub struct IndexJob {
    slot: Arc<Reservation>,
    cancel: Arc<AtomicBool>,
    worker: Option<thread::JoinHandle<io::Result<LineIndex>>>,
    pub progress: Receiver<u64>,
}

fn cancelled() -> io::Error {
    io::Error::new(io::ErrorKind::Interrupted, "index cancelled or superseded")
}

impl IndexJob {
    pub fn cancel(&self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
    pub fn is_finished(&self) -> bool {
        self.worker
            .as_ref()
            .is_none_or(thread::JoinHandle::is_finished)
    }
    /// Each open has its own identity, including reopens of the same path.
    pub fn finish(mut self, current: &Arc<FileSource>) -> io::Result<LineIndex> {
        if !Arc::ptr_eq(&self.slot.0, current) {
            self.cancel();
        }
        let result = self.worker.take().unwrap().join();
        if self.cancel.load(Ordering::Relaxed) {
            return Err(cancelled());
        }
        let result = result.map_err(|_| io::Error::other("index worker failed"))?;
        if let Err(error) = &result
            && error.get_ref().is_some_and(|e| e.is::<BinaryContent>())
        {
            current.check()?;
            current.binary.store(true, Ordering::Release);
        } else if result.is_ok() {
            current.check()?;
        }
        result
    }
}

impl Drop for IndexJob {
    fn drop(&mut self) {
        self.cancel();
        // Dropping the handle detaches the worker. It releases its slot on exit.
    }
}
impl LineIndex {
    pub fn lines(&self) -> u64 {
        self.lines
    }

    /// One-based logical line to absolute byte position, excluding the BOM.
    pub fn offset(&self, line: u64) -> io::Result<u64> {
        self.locate(line, &AtomicBool::new(false))
    }
    fn locate(&self, line: u64, cancel: &AtomicBool) -> io::Result<u64> {
        if line == 0 || line > self.lines {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "line outside document",
            ));
        }
        let (start, remaining) = self.anchor(line);
        self.source.advance(start, remaining, cancel, None)
    }

    fn anchor(&self, line: u64) -> (u64, u64) {
        let mut start = self.checkpoints[((line - 1) / STEP) as usize];
        let mut remaining = (line - 1) % STEP;
        if let Some(&(number, pos)) =
            self.gaps[..self.gaps.partition_point(|&(n, _)| n <= line)].last()
            && pos > start
        {
            start = pos;
            remaining = line - number;
        }
        (start, remaining)
    }
}

impl FileSource {
    fn advance(
        &self,
        start: u64,
        mut remaining: u64,
        cancel: &AtomicBool,
        initial: Option<&[u8]>,
    ) -> io::Result<u64> {
        if remaining == 0 {
            self.check()?;
            return Ok(start);
        }
        let mut found = None;
        self.scan(
            start,
            SAMPLE,
            cancel,
            initial,
            |_, data| Ok(data.len()),
            |pos, _| {
                remaining -= 1;
                if remaining == 0 {
                    found = Some(pos);
                }
                remaining != 0
            },
        )?;
        self.check()?;
        found.ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "line outside document"))
    }
}

#[derive(Debug, thiserror::Error)]
#[error("binary content; text indexing disabled")]
struct BinaryContent;
fn binary_error() -> io::Error {
    io::Error::new(io::ErrorKind::Unsupported, BinaryContent)
}

#[derive(Debug, thiserror::Error)]
#[error("read at byte {start} ({bytes} bytes): {source}")]
struct ReadError {
    start: u64,
    bytes: usize,
    source: io::Error,
}

// read_exact retries Interrupted internally without observing cancellation.
fn read_cancel(mut reader: impl Read, mut buf: &mut [u8], cancel: &AtomicBool) -> io::Result<()> {
    while !buf.is_empty() {
        if cancel.load(Ordering::Relaxed) {
            return Err(cancelled());
        }
        match reader.read(buf) {
            Ok(0) => return Err(io::ErrorKind::UnexpectedEof.into()),
            Ok(_) if cancel.load(Ordering::Relaxed) => return Err(cancelled()),
            Ok(n) => buf = &mut buf[n..],
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

impl FileSource {
    pub fn bytes(&self) -> u64 {
        self.bytes
    }
    pub fn bom(&self) -> usize {
        self.bom
    }
    /// When the file was written last, as far as the disk knows.
    pub fn modified(&self) -> Option<std::time::SystemTime> {
        self.modified
    }
    pub fn encoding(&self) -> &'static Encoding {
        self.encoding
    }
    fn wide(&self) -> bool {
        self.encoding == encoding_rs::UTF_16LE || self.encoding == encoding_rs::UTF_16BE
    }
    /// One index job and one viewport reader can each hold a handle.
    fn reader(&self) -> io::Result<MutexGuard<'_, File>> {
        match self.file.try_lock() {
            Ok(file) => Ok(file),
            Err(TryLockError::WouldBlock) => self
                .spare
                .lock()
                .map_err(|_| io::Error::other("reader unavailable")),
            Err(TryLockError::Poisoned(_)) => Err(io::Error::other("reader unavailable")),
        }
    }
    fn check(&self) -> io::Result<()> {
        self.validate(&*self.reader()?)
    }
    fn validate(&self, file: &File) -> io::Result<()> {
        if self.blank {
            return Ok(());
        }
        let meta = file.metadata()?;
        let grown = self.growing.load(Ordering::Relaxed) && meta.len() >= self.bytes;
        // The lock denies writing, but other programs can still set the time.
        let locked = crate::file_source::DENIES_WRITING && self.held.get().is_some();
        let same = locked || meta.modified().ok() == self.modified;
        if !grown && !(meta.len() == self.bytes && same) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "file changed; reopen it",
            ));
        }
        Ok(())
    }
    /// Accept bytes appended after opening. They leave this snapshot valid.
    pub fn allow_growth(&self, allow: bool) {
        self.growing.store(allow, Ordering::Relaxed);
    }
    pub fn read_at(&self, start: u64, data: &mut [u8]) -> io::Result<()> {
        self.read_block(start, data, &AtomicBool::new(false))
    }
    fn read_block(&self, start: u64, data: &mut [u8], cancel: &AtomicBool) -> io::Result<()> {
        if data.len() > BLOCK || start > self.bytes || data.len() as u64 > self.bytes - start {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "range outside document or block limit",
            ));
        }
        if cancel.load(Ordering::Relaxed) {
            return Err(cancelled());
        }
        let mut file = self.reader()?;
        if cancel.load(Ordering::Relaxed) {
            return Err(cancelled());
        }
        self.validate(&file)?;
        if cancel.load(Ordering::Relaxed) {
            return Err(cancelled());
        }
        #[cfg(test)]
        self.reads.fetch_add(1, Ordering::Relaxed);
        file.seek(SeekFrom::Start(start))
            .and_then(|_| read_cancel(&mut *file, data, cancel))
            .map_err(|source| {
                io::Error::new(
                    source.kind(),
                    ReadError {
                        start,
                        bytes: data.len(),
                        source,
                    },
                )
            })?;
        if cancel.load(Ordering::Relaxed) {
            return Err(cancelled());
        }
        self.validate(&file)
    }
    pub fn start_index(self: &Arc<Self>) -> io::Result<IndexJob> {
        // A known binary is unsupported even when all slots are busy.
        // Recheck under the reservation in case another job just confirmed it.
        if self.binary() {
            return Err(binary_error());
        }
        let slot = Reservation::acquire(self)?;
        if self.binary() {
            return Err(binary_error());
        }
        let (tx, progress) = sync_channel(1);
        let cancel = Arc::new(AtomicBool::new(false));
        let flag = cancel.clone();
        let worker_slot = slot.clone();
        let worker = thread::Builder::new().spawn(move || worker_slot.0.index(&flag, &tx))?;
        Ok(IndexJob {
            slot,
            cancel,
            worker: Some(worker),
            progress,
        })
    }
    fn index(
        self: &Arc<Self>,
        cancel: &AtomicBool,
        progress: &SyncSender<u64>,
    ) -> io::Result<LineIndex> {
        let start = self.bom as u64;
        let mut checkpoints = vec![start];
        let mut gaps = Vec::new();
        let mut anchor = start;
        let mut lines = 1u64;
        let mut counts = [0u64; 3];
        let mut evidence = Evidence::new(self);
        let mut last = start;
        let mut spans = Vec::new();
        let mut max_row_bytes = 0;
        let mut row_bounds = Vec::new();
        let unit = if self.wide() { 2 } else { 1 };
        self.scan(
            start,
            BLOCK,
            cancel,
            None,
            |at, data| {
                if cancel.load(Ordering::Relaxed) {
                    return Err(cancelled());
                }
                let _ = progress.try_send(at);
                let nul = if self.wide() {
                    data.as_chunks::<2>().0.contains(&[0; 2])
                } else {
                    memchr::memchr(0, data).is_some()
                };
                if nul {
                    return Err(binary_error());
                }
                evidence.look(self, at, data, cancel)
            },
            |offset, eol| {
                let ending = if eol == Eol::CrLf { 2 * unit } else { unit };
                max_row_bytes = max_row_bytes.max(offset - last);
                if offset - last - ending >= SAMPLE as u64 {
                    spans.push(page::Span::new(lines, last, offset - ending, offset));
                }
                last = offset;
                counts[eol as usize] += 1;
                if lines.is_multiple_of(STEP) {
                    row_bounds.push(u16::try_from(max_row_bytes).unwrap_or(u16::MAX));
                    max_row_bytes = 0;
                    checkpoints.push(offset);
                    anchor = offset;
                } else if offset - anchor >= BLOCK as u64 {
                    gaps.push((lines + 1, offset));
                    anchor = offset;
                }
                lines += 1;
                true
            },
        )?;
        // finish validates the active snapshot once, before publication.
        let encoding = evidence.encoding;
        let eol = [Eol::Cr, Eol::Lf, Eol::CrLf]
            .into_iter()
            .filter(|kind| counts[*kind as usize] > 0)
            .max_by_key(|kind| counts[*kind as usize]);
        if self.bytes - last >= SAMPLE as u64 {
            spans.push(page::Span::new(lines, last, self.bytes, self.bytes));
        }
        for span in &mut spans {
            span.measure(self, encoding, cancel)?;
        }
        row_bounds.push(u16::try_from(max_row_bytes.max(self.bytes - last)).unwrap_or(u16::MAX));
        Ok(LineIndex {
            source: self.clone(),
            checkpoints,
            gaps,
            encoding,
            long_line: !spans.is_empty(),
            spans,
            window: page::Window::default(),
            row_bounds,
            lines,
            eol,
        })
    }

    /// Count lines without keeping positions, for files that have no text index.
    pub fn count_lines(&self, cancel: &AtomicBool) -> io::Result<u64> {
        let mut lines = 1;
        self.scan(
            self.bom as u64,
            BLOCK,
            cancel,
            None,
            |_, data| Ok(data.len()),
            |_, _| {
                lines += 1;
                true
            },
        )?;
        self.check()?;
        Ok(lines)
    }

    /// The encoding that the index finds out from all of the file.
    pub fn settled(&self, cancel: &AtomicBool) -> io::Result<&'static Encoding> {
        let mut evidence = Evidence::new(self);
        let (mut at, mut buf) = (self.bom as u64, Vec::new());
        while evidence.open && evidence.encoding == UTF_8 && at < self.bytes {
            buf.resize((self.bytes - at).min(BLOCK as u64) as usize, 0);
            self.read_block(at, &mut buf, cancel)?;
            at += evidence.look(self, at, &buf, cancel)? as u64;
        }
        Ok(evidence.encoding)
    }

    // A pending CR is paired only with an immediately adjacent LF, even
    // across block boundaries. UTF-16 always starts on a code unit boundary.
    fn scan(
        &self,
        mut start: u64,
        limit: usize,
        cancel: &AtomicBool,
        mut initial: Option<&[u8]>,
        mut block: impl FnMut(u64, &[u8]) -> io::Result<usize>,
        mut emit: impl FnMut(u64, Eol) -> bool,
    ) -> io::Result<()> {
        let wide = self.wide();
        let step = if wide { 2 } else { 1 };
        let mut pending = None;
        let mut buf = vec![0; (self.bytes - start).min(limit as u64) as usize];
        while start < self.bytes {
            let n = (self.bytes - start).min(buf.len() as u64) as usize;
            let data = if let Some(first) = initial.take() {
                debug_assert_eq!(first.len(), n);
                first
            } else {
                self.read_block(start, &mut buf[..n], cancel)?;
                &buf[..n]
            };
            let n = block(start, data)?;
            if n == 0 {
                break;
            }
            let data = &data[..n];
            let mut hit = |at: u64, cr: bool| {
                if let Some(prev) = pending.take() {
                    if !cr && prev == at {
                        return emit(at + step, Eol::CrLf);
                    }
                    if !emit(prev, Eol::Cr) {
                        return false;
                    }
                }
                if cr {
                    pending = Some(at + step);
                    true
                } else {
                    emit(at + step, Eol::Lf)
                }
            };
            if wide {
                for (i, pair) in data.as_chunks::<2>().0.iter().enumerate() {
                    let unit = if self.encoding == encoding_rs::UTF_16LE {
                        u16::from_le_bytes(*pair)
                    } else {
                        u16::from_be_bytes(*pair)
                    };
                    if matches!(unit, 10 | 13) && !hit(start + i as u64 * 2, unit == 13) {
                        return Ok(());
                    }
                }
            } else {
                for i in memchr::memchr2_iter(b'\r', b'\n', data) {
                    if !hit(start + i as u64, data[i] == b'\r') {
                        return Ok(());
                    }
                }
            }
            start += n as u64;
            if let Some(at) = pending
                && at < start
            {
                pending = None;
                if !emit(at, Eol::Cr) {
                    return Ok(());
                }
            }
        }
        if let Some(at) = pending {
            emit(at, Eol::Cr);
        }
        Ok(())
    }
    /// Keep other programs from writing into this file from now on.
    fn hold(&self) -> io::Result<()> {
        if self.held.get().is_none() {
            let held = if self.blank {
                self.reader()?.try_clone()?
            } else {
                crate::file_source::hold(&*self.reader()?)?
            };
            // An edit needs the file to stay as it is, a page does not.
            let grows = self.growing.swap(false, Ordering::Relaxed);
            let same = self.check();
            self.allow_growth(grows && same.is_err());
            same?;
            let _ = self.held.set(held);
        }
        Ok(())
    }
    pub fn is_large(&self) -> bool {
        self.bytes >= 100 * 1024 * 1024
    }
    /// Editing needs an explicit choice first, because the file is so large.
    pub fn guarded(&self) -> bool {
        self.bytes > 200 * 1024 * 1024
    }
    /// The file system marks the file as read-only.
    pub fn protected(&self) -> bool {
        self.protected
    }
    pub fn is_log(&self) -> bool {
        self.log
    }
    pub fn binary(&self) -> bool {
        self.binary.load(Ordering::Acquire)
    }
    pub fn long_line(&self) -> bool {
        self.long
    }
    pub fn open(path: &Path) -> io::Result<Arc<Self>> {
        Self::open_with(path, None)
    }
    /// An empty document that has no file yet.
    pub fn blank() -> io::Result<Arc<Self>> {
        let nothing = Path::new(crate::file_source::NOTHING);
        Ok(Arc::new(Self {
            #[cfg(test)]
            reads: std::sync::atomic::AtomicUsize::new(0),
            drive: Drive::Fixed,
            first_eol: None,
            file: Mutex::new(File::open(nothing)?),
            spare: Mutex::new(File::open(nothing)?),
            modified: None,
            held: OnceLock::new(),
            near: OnceLock::new(),
            preview: String::new(),
            encoding: UTF_8,
            bom: 0,
            explicit: true,
            bytes: 0,
            growing: AtomicBool::new(false),
            binary: AtomicBool::new(false),
            indexing: AtomicBool::new(false),
            log: false,
            long: false,
            protected: false,
            blank: true,
        }))
    }

    /// Whether a line starts at this place of the file.
    pub fn starts_line(&self, at: u64) -> io::Result<bool> {
        let (first, unit) = (self.bom as u64, if self.wide() { 2 } else { 1 });
        if at <= first || at > self.bytes || !(at - first).is_multiple_of(unit as u64) {
            return Ok(at == first);
        }
        let sign = |at: u64| {
            let mut data = [0; 2];
            self.read_at(at, &mut data[..unit])?;
            io::Result::Ok(if self.encoding == encoding_rs::UTF_16BE {
                u16::from_be_bytes(data)
            } else {
                u16::from_le_bytes(data)
            })
        };
        let (cr, lf) = (u16::from(b'\r'), u16::from(b'\n'));
        let before = sign(at - unit as u64)?;
        // A pair is not over between its signs.
        let pair = |at| io::Result::Ok(at + unit as u64 <= self.bytes && sign(at)? == lf);
        Ok(before == lf || before == cr && !pair(at)?)
    }

    /// Find pages after `line` without reading everything before it. Someone who
    /// had an index of the same file says that the line starts at `at`.
    pub fn starts_near(&self, line: u64, at: u64) {
        let unit = if self.wide() { 2 } else { 1 };
        let from = at.checked_sub(self.bom as u64);
        if line > 0 && at <= self.bytes && from.is_some_and(|from| from % unit == 0) {
            let _ = self.near.set((line, at));
        }
    }

    /// A BOM is authoritative. Refuse conflicting choices rather than hiding bytes.
    pub fn open_as(path: &Path, label: &str) -> io::Result<Arc<Self>> {
        let encoding = Encoding::for_label_no_replacement(label.as_bytes())
            .filter(|e| *e != encoding_rs::ISO_2022_JP)
            .ok_or(io::ErrorKind::InvalidInput)?;
        Self::open_with(path, Some(encoding))
    }

    fn open_with(path: &Path, selected: Option<&'static Encoding>) -> io::Result<Arc<Self>> {
        if !path.metadata()?.is_file() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "expected a regular file",
            ));
        }
        let mut file = File::open(path)?;
        // Every read validates its own handle against this metadata.
        let spare = File::open(path)?;
        let metadata = file.metadata()?;
        if !metadata.is_file() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "expected a regular file",
            ));
        }
        let mut bytes = vec![0; metadata.len().min(SAMPLE as u64) as usize];
        file.read_exact(&mut bytes).map_err(|source| {
            io::Error::new(
                source.kind(),
                ReadError {
                    start: 0,
                    bytes: bytes.len(),
                    source,
                },
            )
        })?;
        let eof = metadata.len() == bytes.len() as u64;
        let (encoding, bom) = Encoding::for_bom(&bytes)
            .unwrap_or_else(|| (selected.unwrap_or_else(|| detect(&bytes, eof, 0)), 0));
        if selected.is_some_and(|e| e != encoding) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "encoding conflicts with BOM",
            ));
        }
        let mut decoder = encoding.new_decoder_without_bom_handling();
        let mut preview =
            String::with_capacity(decoder.max_utf8_buffer_length(bytes.len()).unwrap());
        let (status, _, _) = decoder.decode_to_string(&bytes[bom..], &mut preview, eof);
        debug_assert_eq!(status, encoding_rs::CoderResult::InputEmpty);
        let binary = preview.contains('\0');
        let log = path
            .extension()
            .is_some_and(|s| s.eq_ignore_ascii_case("log"))
            || matches!(
                path.file_name().and_then(|s| s.to_str()),
                Some("syslog" | "messages")
            )
            || preview
                .lines() // Removes LF and CRLF, leaving standalone CRs.
                .flat_map(|line| line.split('\r'))
                .take(8)
                .filter(|s| {
                    s.split_ascii_whitespace()
                        .any(|w| matches!(w, "INFO" | "WARN" | "ERROR" | "DEBUG"))
                })
                .count()
                >= 2;
        let long = bytes.len() - bom == SAMPLE && !preview.contains(['\n', '\r']);
        if binary {
            preview = preview.replace('\0', "␀");
        }
        let doc = Arc::new(Self {
            #[cfg(test)]
            reads: std::sync::atomic::AtomicUsize::new(0),
            drive: crate::file_source::drive_hint(path),
            first_eol: preview
                .find(['\r', '\n'])
                .and_then(|at| match &preview.as_bytes()[at..] {
                    [b'\r', b'\n', ..] => Some(Eol::CrLf),
                    [b'\r'] if !eof => None,
                    [b'\r', ..] => Some(Eol::Cr),
                    _ => Some(Eol::Lf),
                }),
            file: Mutex::new(file),
            spare: Mutex::new(spare),
            modified: metadata.modified().ok(),
            held: OnceLock::new(),
            near: OnceLock::new(),
            preview,
            encoding,
            bom,
            explicit: selected.is_some(),
            bytes: metadata.len(),
            growing: AtomicBool::new(true),
            binary: AtomicBool::new(binary),
            indexing: AtomicBool::new(false),
            log,
            long,
            protected: metadata.permissions().readonly(),
            blank: false,
        });
        // A log may grow while it opens. Its first bytes stay valid.
        doc.check()?;
        doc.allow_growth(false);
        Ok(doc)
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::{
        fs,
        io::Write,
        sync::atomic::{AtomicUsize, Ordering},
    };

    pub(super) fn sample<T>(data: &[u8], check: impl FnOnce(&Path) -> T) -> T {
        // Keep process-wide admission tests independent of the test runner's
        // thread count. Individual cases still run real concurrent jobs.
        static CASE: Mutex<()> = Mutex::new(());
        let _case = CASE.lock().unwrap_or_else(|e| e.into_inner());
        with_file(data, "LOG", check)
    }
    fn with_file<T>(data: &[u8], ext: &str, check: impl FnOnce(&Path) -> T) -> T {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let path = std::env::temp_dir().join(format!(
            "stratapad-{}-{}-{}.{ext}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos(),
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::File::create_new(&path)
            .unwrap()
            .write_all(data)
            .unwrap();
        let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| check(&path)));
        fs::remove_file(path).unwrap();
        outcome.unwrap_or_else(|error| std::panic::resume_unwind(error))
    }

    #[test]
    fn a_line_starts_only_behind_a_whole_line_ending() {
        // The sign after the last ending has the bytes of two of them.
        let text = "a\r\n\nb\rc\u{a0a}\u{a00}d";
        let wide = |bytes: fn(u16) -> [u8; 2]| {
            let units = std::iter::once(0xfeff).chain(text.encode_utf16());
            units.flat_map(bytes).collect::<Vec<_>>()
        };
        let files = [
            (text.as_bytes().to_vec(), 0, 1, vec![0, 3, 4, 6]),
            (wide(u16::to_le_bytes), 2, 2, vec![0, 3, 4, 6]),
            (wide(u16::to_be_bytes), 2, 2, vec![0, 3, 4, 6]),
        ];
        for (bytes, first, unit, expected) in files {
            sample(&bytes, |path| {
                let src = FileSource::open(path).unwrap();
                let starts = |at: &u64| src.starts_line(*at).unwrap();
                let lines: Vec<_> = (0..=bytes.len() as u64 + 2).filter(starts).collect();
                let expected = expected.iter().map(|at| first + at * unit);
                assert_eq!(lines, expected.collect::<Vec<_>>());
            });
        }
        sample(b"a\r", |path| {
            let src = FileSource::open(path).unwrap();
            assert!(src.starts_line(2).unwrap() && !src.starts_line(3).unwrap());
        });
    }

    #[test]
    fn cancelled_read_ahead_never_populates_another_snapshot() {
        let flag = AtomicBool::new(false);
        let view = Viewport {
            top: 1,
            left: 0,
            rows: 12,
            width: 20,
        };
        for marker in ["alpha", "bravo"] {
            sample(format!("{marker}\n").repeat(100).as_bytes(), |path| {
                let mut src = FileSource::open(path).unwrap();
                Arc::get_mut(&mut src).unwrap().drive = Drive::Fixed;
                let mut index = src.start_index().unwrap().finish(&src).unwrap();
                assert!(index.window.rows.is_empty());
                let first = index.visible(view, &flag).unwrap();
                assert_eq!(first.rows, vec![marker; view.rows]);
                index.visible(Viewport { top: 4, ..view }, &flag).unwrap();
                flag.store(true, Ordering::Relaxed);
                assert_eq!(index.prefetch(&flag), Some("cancelled"));
                assert!(!index.window.rows.contains_key(&16));
                flag.store(false, Ordering::Relaxed);
                let next = index.visible(Viewport { top: 7, ..view }, &flag).unwrap();
                assert_eq!(next.rows, first.rows);
                index.visible(Viewport { rows: 65, ..view }, &flag).unwrap();
                assert!(index.window.rows.is_empty());
            });
        }
    }

    #[test]
    fn window_matches_direct_pages_across_direction_and_geometry_changes() {
        let data = (1..=1200)
            .map(|n| format!("{n}\t中e\u{301}{}\r\n", "*".repeat(n % 53)))
            .collect::<String>();
        let wide = std::iter::once(0xfeff)
            .chain(data.encode_utf16())
            .flat_map(u16::to_le_bytes)
            .collect::<Vec<_>>();
        for bytes in [data.as_bytes(), wide.as_slice()] {
            sample(bytes, |path| {
                let mut src = FileSource::open(path).unwrap();
                Arc::get_mut(&mut src).unwrap().drive = Drive::Fixed;
                let mut index = src.start_index().unwrap().finish(&src).unwrap();
                let flag = AtomicBool::new(false);
                for (top, left, width, rows) in [
                    (1, 0, 32, 20),
                    (4, 0, 32, 20),
                    (7, 0, 32, 20),
                    (5, 0, 32, 20),
                    (900, 0, 32, 20),
                    (897, 0, 32, 20),
                    (1000, 0, 32, 20),
                    (997, 0, 32, 20),
                    (984, 0, 32, 20),
                    (981, 3, 24, 20),
                    (987, 3, 24, 18),
                    (1198, 0, 24, 18),
                    (1201, 0, 24, 18),
                ] {
                    let view = Viewport {
                        top,
                        left,
                        width,
                        rows,
                    };
                    let expected = src.page(Some(&index), view, &flag).unwrap();
                    let result = index.visible(view, &flag).unwrap();
                    assert_eq!(result.rows, expected.rows);
                    assert_eq!(result.columns, expected.columns);
                    let attempted = index.prefetch(&flag);
                    if !src.wide() && (top == 4 || top == 897) {
                        assert_eq!(attempted, Some("ready"));
                        assert!(
                            index
                                .window
                                .rows
                                .contains_key(&if top == 4 { 47 } else { 873 })
                        );
                    }
                    assert!(index.window.rows.len() <= rows + 48);
                }
                let view = Viewport {
                    top: 1201,
                    left: 0,
                    width: 24,
                    rows: 18,
                };
                flag.store(true, Ordering::Relaxed);
                assert_eq!(
                    index.visible(view, &flag).err().unwrap().kind(),
                    io::ErrorKind::Interrupted
                );
                flag.store(false, Ordering::Relaxed);
                fs::OpenOptions::new()
                    .append(true)
                    .open(path)
                    .unwrap()
                    .write_all(b"x")
                    .unwrap();
                assert!(index.visible(view, &flag).is_err());
            });
        }
    }

    #[test]
    fn cancelled_cache_hit_cannot_return_a_page_after_waiting_for_the_file() {
        sample(b"first\nsecond\n", |path| {
            let mut src = FileSource::open(path).unwrap();
            Arc::get_mut(&mut src).unwrap().drive = Drive::Fixed;
            let mut index = src.start_index().unwrap().finish(&src).unwrap();
            let view = Viewport {
                top: 1,
                left: 0,
                width: 10,
                rows: 2,
            };
            let flag = AtomicBool::new(false);
            index.visible(view, &flag).unwrap();
            assert!(!index.window.rows.is_empty());
            let lock = (src.file.lock().unwrap(), src.spare.lock().unwrap());
            let (started, wait) = sync_channel(0);
            std::thread::scope(|scope| {
                let reader = scope.spawn(|| {
                    started.send(()).unwrap();
                    index.visible(view, &flag).err().map(|e| e.kind())
                });
                wait.recv().unwrap();
                flag.store(true, Ordering::Relaxed);
                drop(lock);
                assert_eq!(reader.join().unwrap(), Some(io::ErrorKind::Interrupted));
            });
        });
    }

    #[test]
    fn rejected_window_keeps_graphemes_after_same_size_rewrite() {
        let original = format!("{}\n", "a".repeat(79)).repeat(3000);
        for (skip, cluster, width) in [(0, "e\u{0301}", 1), (240, "👩‍💻", 2)] {
            sample(original.as_bytes(), |p| {
                let mut src = FileSource::open(p).unwrap();
                Arc::get_mut(&mut src).unwrap().drive = Drive::Fixed;
                let mut index = src.start_index().unwrap().finish(&src).unwrap();
                // Put the first scalar just before the old prefix-dependent split.
                let left = 2 * SAMPLE - 4 - skip - cluster.chars().next().unwrap().len_utf8();
                let mut writer = fs::OpenOptions::new().write(true).open(p).unwrap();
                writer.write_all(&original.as_bytes()[..skip]).unwrap();
                writer.write_all(&vec![b'a'; left]).unwrap();
                writeln!(writer, "{cluster}").unwrap();
                writer.set_modified(src.modified.unwrap()).unwrap();
                drop(writer);
                let flag = AtomicBool::new(false);
                let view = Viewport {
                    top: 1 + (skip / 80) as u64,
                    rows: 1,
                    left,
                    width,
                };
                assert!(index.fits_block(view));
                let direct = src.page(Some(&index), view, &flag).unwrap();
                let cached = index.visible(view, &flag).unwrap();
                assert_eq!(direct.rows, [cluster]);
                assert_eq!(cached.columns, direct.columns);
                assert_eq!(cached.rows, direct.rows);
            });
        }
    }

    #[test]
    fn rejected_window_reuses_the_initial_read() {
        for (at, byte) in [(30 * 80 - 1, b'\r'), (4 * 80, 0xff)] {
            let mut data = format!("{}\n", "a".repeat(79)).repeat(3000).into_bytes();
            data[at] = byte;
            data.extend_from_slice(format!("{}\n", "b".repeat(2048)).as_bytes());
            sample(&data, |p| {
                let mut src = FileSource::open_as(p, "utf-8").unwrap();
                Arc::get_mut(&mut src).unwrap().drive = Drive::Fixed;
                let mut index = src.start_index().unwrap().finish(&src).unwrap();
                let flag = AtomicBool::new(false);
                for top in [4, 1] {
                    let view = Viewport {
                        top,
                        rows: 20,
                        width: 32,
                        left: 0,
                    };
                    assert!(index.fits_block(view));
                    let expected = src.page(Some(&index), view, &flag).unwrap();
                    src.reads.store(0, Ordering::Relaxed);
                    let actual = index.visible(view, &flag).unwrap();
                    assert_eq!(actual.rows, expected.rows);
                    assert_eq!(actual.columns, expected.columns);
                    assert_eq!(
                        src.reads.load(Ordering::Relaxed),
                        1,
                        "row {top}, byte {byte}"
                    );
                    assert_eq!(index.prefetch(&flag), None);
                }
            });
        }
    }

    #[test]
    fn distant_wide_row_does_not_disable_short_windows() {
        let mut data = format!("{}\n", "a".repeat(79)).repeat(3000);
        data.push_str(&format!("{}\n", "b".repeat(2048)));
        sample(data.as_bytes(), |p| {
            let mut src = FileSource::open(p).unwrap();
            Arc::get_mut(&mut src).unwrap().drive = Drive::Fixed;
            let mut index = src.start_index().unwrap().finish(&src).unwrap();
            let flag = AtomicBool::new(false);
            let view = Viewport {
                top: 4,
                rows: 20,
                width: 32,
                left: 0,
            };
            assert!(index.fits_block(view));
            assert!(!index.fits_block(Viewport { top: 2998, ..view }));
            index.visible(Viewport { top: 1, ..view }, &flag).unwrap();
            let page = index.visible(view, &flag).unwrap();
            assert_eq!(page.rows, src.page(Some(&index), view, &flag).unwrap().rows);
            assert_eq!(index.prefetch(&flag), Some("ready"));
            assert!(index.window.rows.contains_key(&24));
        });
    }

    #[test]
    fn known_oversize_windows_skip_the_cache_read() {
        for (size, top) in [(120, 550), (2049, 1)] {
            let data = format!("{}\n", "x".repeat(size - 1)).repeat(600);
            sample(data.as_bytes(), |path| {
                let mut src = FileSource::open(path).unwrap();
                Arc::get_mut(&mut src).unwrap().drive = Drive::Fixed;
                let mut index = src.start_index().unwrap().finish(&src).unwrap();
                let flag = AtomicBool::new(false);
                let view = Viewport {
                    top,
                    left: 0,
                    width: 30,
                    rows: 12,
                };
                assert!(!index.fits_block(view));
                assert_eq!(
                    index.visible(view, &flag).unwrap().rows,
                    src.page(Some(&index), view, &flag).unwrap().rows
                );
            });
        }
    }

    #[test]
    fn visible_uses_the_same_byte_heavy_anchor_after_same_size_changes() {
        let mut bytes = format!("{}\n", "x".repeat(2047)).repeat(512);
        bytes.push_str("old\n");
        sample(bytes.as_bytes(), |p| {
            let mut src = FileSource::open(p).unwrap();
            Arc::get_mut(&mut src).unwrap().drive = Drive::Fixed;
            let mut index = src.start_index().unwrap().finish(&src).unwrap();
            assert_eq!(index.gaps, [(513, 1 << 20)]);
            assert_eq!(index.anchor(513), (1 << 20, 0));
            let mut writer = fs::OpenOptions::new().write(true).open(p).unwrap();
            writer.write_all("a\n".repeat(512).as_bytes()).unwrap();
            writer.write_all(b"new\n").unwrap();
            writer.set_modified(src.modified.unwrap()).unwrap();
            drop(writer);
            let flag = AtomicBool::new(false);
            let view = Viewport {
                top: 513,
                left: 0,
                width: 10,
                rows: 1,
            };
            let direct = src.page(Some(&index), view, &flag).unwrap();
            assert_eq!(index.visible(view, &flag).unwrap().rows, direct.rows);
        });
    }

    #[test]
    fn window_checks_bytes_encoding_and_wide_clipping() {
        let flag = AtomicBool::new(false);
        let view = Viewport {
            top: 1,
            left: 0,
            width: 10,
            rows: 2,
        };
        sample(b"abc\ndef\n", |path| {
            let mut src = FileSource::open(path).unwrap();
            Arc::get_mut(&mut src).unwrap().drive = Drive::Fixed;
            let mut index = src.start_index().unwrap().finish(&src).unwrap();
            assert_eq!(index.visible(view, &flag).unwrap().rows, ["abc", "def"]);
            let mut writer = fs::OpenOptions::new().write(true).open(path).unwrap();
            writer.write_all(b"xyz\ntuv\n").unwrap();
            writer.set_modified(src.modified.unwrap()).unwrap();
            drop(writer);
            assert_eq!(index.visible(view, &flag).unwrap().rows, ["xyz", "tuv"]);
            index.encoding = encoding_rs::BIG5;
            index.visible(view, &flag).unwrap();
            assert!(index.window.rows.is_empty());
        });
        for cluster in ["e\u{301}", "👩‍💻"] {
            let text = format!(
                "{}\n{}{cluster}{}\n",
                "x".repeat(10766),
                "中".repeat(22000),
                "z".repeat(6000)
            );
            let bytes = std::iter::once(0xfeff)
                .chain(text.encode_utf16())
                .flat_map(u16::to_le_bytes)
                .collect::<Vec<_>>();
            sample(&bytes, |path| {
                let mut src = FileSource::open(path).unwrap();
                Arc::get_mut(&mut src).unwrap().drive = Drive::Fixed;
                let mut index = src.start_index().unwrap().finish(&src).unwrap();
                let view = Viewport {
                    top: 1,
                    left: 43999,
                    width: 2,
                    rows: 2,
                };
                index.visible(Viewport { top: 2, ..view }, &flag).unwrap();
                let expected = src.page(Some(&index), view, &flag).unwrap();
                let actual = index.visible(view, &flag).unwrap();
                assert_eq!(actual.rows, expected.rows);
                assert_eq!(actual.columns, expected.columns);
                assert!(index.window.rows.is_empty());
            });
        }
    }

    #[test]
    fn preview_respects_bom_and_incomplete_characters() {
        for data in [
            b"\xef\xbb\xbf\xe4\xb8\xad".as_slice(),
            b"\xff\xfe\x2d\x4e",
            b"\xfe\xff\x4e\x2d",
        ] {
            sample(data, |p| {
                assert_eq!(FileSource::open(p).unwrap().preview, "中")
            });
        }
        let mut text = "a".repeat(65535);
        text.push('中');
        sample(text.as_bytes(), |p| {
            assert_eq!(FileSource::open(p).unwrap().preview.len(), 65535)
        });
    }

    #[test]
    fn a_busy_log_opens_at_any_moment() {
        sample(b"one\n", |path| {
            let stop = AtomicBool::new(false);
            std::thread::scope(|s| {
                s.spawn(|| {
                    let mut log = fs::OpenOptions::new().append(true).open(path).unwrap();
                    while !stop.load(Ordering::Relaxed) {
                        log.write_all(b"more\n").unwrap();
                    }
                });
                let failed = (0..1000)
                    .filter(|_| FileSource::open(path).is_err())
                    .count();
                stop.store(true, Ordering::Relaxed);
                assert_eq!(failed, 0);
            });
            let doc = FileSource::open(path).unwrap();
            fs::write(path, b"one\ntwo").unwrap();
            assert!(doc.check().is_err(), "later changes are still refused");
        });
    }

    #[test]
    fn a_screen_longer_than_one_sample_still_finds_big5() {
        let line = "中文測試資料".repeat(20);
        let mut data = "plain\n".repeat(20_000).into_bytes();
        data.extend(vec![b'A'; 100_000]);
        for _ in 0..2 {
            data.push(b'\n');
            data.extend_from_slice(&encoding_rs::BIG5.encode(&line).0);
        }
        sample(&data, |path| {
            let doc = FileSource::open(path).unwrap();
            assert_eq!(doc.encoding(), UTF_8);
            let flag = AtomicBool::new(false);
            let view = Viewport {
                top: 20_001,
                left: 0,
                rows: 3,
                width: 240,
            };
            let tail = doc.tail(None, view, 0, &flag).unwrap().0;
            let full = doc.full_page(view, Some(20_003), &flag).unwrap();
            for page in [tail, full] {
                assert_eq!(page.encoding, Some(encoding_rs::BIG5));
                assert_eq!(page.rows[1..], [line.clone(), line.clone()]);
            }
        });
    }

    #[test]
    fn a_cut_character_late_on_a_long_screen_keeps_utf8() {
        let mut data = "plain\n".repeat(20_000).into_bytes();
        for n in 0..40 {
            let text: &[u8] = match n {
                0..5 => "測試站".as_bytes(),
                35 => &"測".as_bytes()[..2],
                _ => b"",
            };
            data.extend_from_slice(text);
            data.resize(data.len() + 3000, b'a');
            data.push(b'\n');
        }
        data.pop();
        sample(&data, |path| {
            let doc = FileSource::open(path).unwrap();
            let flag = AtomicBool::new(false);
            let view = Viewport {
                top: 20_001,
                left: 0,
                rows: 40,
                width: 40,
            };
            let index = doc.start_index().unwrap().finish(&doc).unwrap();
            let want = doc.page(Some(&index), view, &flag).unwrap();
            assert!(want.rows[0].starts_with("測試站"));
            let tail = doc.tail(None, view, 0, &flag).unwrap().0;
            let full = doc.full_page(view, Some(20_040), &flag).unwrap();
            for page in [tail, full] {
                assert_eq!(page.encoding, Some(UTF_8));
                assert_eq!(page.rows, want.rows);
            }
        });
    }

    #[test]
    fn isolated_damage_keeps_utf8_but_not_over_real_big5() {
        let line = "這是一份測試紀錄\n".as_bytes();
        let mut cut = line.repeat(3);
        cut.truncate(cut.len() - 2);
        let mut late = b"plain ascii\n".repeat(SAMPLE / 8);
        late.extend_from_slice(&line.repeat(3));
        let mut damaged = [line, b"\xff\n", line].concat();
        let short = damaged.clone();
        damaged.splice(0..0, late.iter().copied());
        late.truncate(late.len() - 2);
        for data in [&short, &cut, &late, &damaged] {
            sample(data, |p| {
                let doc = FileSource::open(p).unwrap();
                assert_eq!(doc.encoding(), UTF_8);
                let idx = doc.start_index().unwrap().finish(&doc).unwrap();
                assert_eq!(idx.encoding, UTF_8);
            });
        }
        let (big5, _, _) = encoding_rs::BIG5.encode("這是一份測試紀錄\n");
        let mut data = b"plain ascii\n".repeat(SAMPLE / 8);
        data.extend_from_slice(&big5);
        sample(&data, |p| {
            let doc = FileSource::open(p).unwrap();
            let idx = doc.start_index().unwrap().finish(&doc).unwrap();
            assert_eq!(idx.encoding, encoding_rs::BIG5);
        });
    }

    #[test]
    fn binary_first_page_does_not_read_a_huge_row_to_its_end() {
        let mut data = vec![0; 8 * BLOCK];
        data.extend_from_slice(b"\nend");
        sample(&data, |p| {
            let doc = FileSource::open(p).unwrap();
            doc.reads.store(0, Ordering::Relaxed);
            let view = Viewport {
                top: 1,
                left: 0,
                rows: 20,
                width: 80,
            };
            let page = doc.page(None, view, &AtomicBool::new(false)).unwrap();
            assert_eq!(page.rows, ["␀".repeat(80)]);
            assert!(doc.reads.load(Ordering::Relaxed) <= 2 * BLOCK / SAMPLE);
        });
    }

    #[test]
    fn a_damaged_byte_in_a_long_row_stays_a_single_replacement() {
        for pad in 0..12 {
            let mut data = vec![b'a'; pad];
            data.extend("中文e\u{301}".repeat(12_000).as_bytes());
            // One case ends a measured block with the damaged byte.
            data.insert(pad + 9 * 1819 + 6, 0xff);
            sample(&data, |p| {
                let flag = AtomicBool::new(false);
                let doc = FileSource::open_as(p, "UTF-8").unwrap();
                let idx = doc.start_index().unwrap().finish(&doc).unwrap();
                let mut view = Viewport {
                    top: 1,
                    left: 0,
                    rows: 1,
                    width: 2000,
                };
                let mut broken = 0;
                loop {
                    let page = doc.page(Some(&idx), view, &flag).unwrap();
                    broken += page.rows[0].matches('\u{fffd}').count();
                    view.left += view.width;
                    if view.left >= page.columns {
                        assert_eq!(page.columns, pad + 5 * 12_000 + 1, "{pad}");
                        break;
                    }
                }
                assert_eq!(broken, 1, "{pad}");
            });
        }
    }

    #[test]
    fn an_unindexed_row_keeps_a_joined_emoji_across_chunks() {
        for back in 0..=16 {
            let mut data = vec![b'a'; SAMPLE - back];
            data.extend("👩\u{200d}💻".as_bytes());
            data.resize(3 * SAMPLE, b'b');
            sample(&data, |p| {
                let doc = FileSource::open(p).unwrap();
                let view = Viewport {
                    top: 1,
                    left: SAMPLE - 20,
                    rows: 1,
                    width: 40,
                };
                let page = doc.page(None, view, &AtomicBool::new(false)).unwrap();
                let (left, right) = ("a".repeat(20 - back), "b".repeat(18 + back));
                assert_eq!(page.rows, [format!("{left}👩\u{200d}💻{right}")], "{back}");
            });
        }
    }

    #[test]
    fn a_character_across_blocks_is_not_damage() {
        let mut data = "中文測試資料".as_bytes().to_vec();
        data.push(0xff);
        data.resize(BLOCK - 1, b'a');
        data.extend("中\n".as_bytes());
        data.resize(BLOCK + 2 * SAMPLE, b'b');
        sample(&data, |p| {
            let doc = FileSource::open(p).unwrap();
            let idx = doc.start_index().unwrap().finish(&doc).unwrap();
            assert_eq!(idx.encoding, UTF_8);
        });
    }

    #[test]
    fn characters_that_break_a_row_are_shown_as_signs() {
        sample("a\u{2028}b\u{2029}c\u{85}d\n".as_bytes(), |p| {
            let doc = FileSource::open(p).unwrap();
            let view = Viewport {
                top: 1,
                left: 0,
                rows: 1,
                width: 20,
            };
            let page = doc.page(None, view, &AtomicBool::new(false)).unwrap();
            assert_eq!(page.rows, ["a␤b␤c�d"]);
        });
    }

    #[test]
    fn late_nul_in_utf16_stays_readable_without_an_index() {
        let text = format!("{}a\0b\nend", "x\n".repeat(SAMPLE));
        let mut data = vec![0xff, 0xfe];
        data.extend(text.encode_utf16().flat_map(u16::to_le_bytes));
        sample(&data, |p| {
            let doc = FileSource::open(p).unwrap();
            let flag = AtomicBool::new(false);
            let view = Viewport {
                top: SAMPLE as u64 + 1,
                left: 0,
                rows: 2,
                width: 20,
            };
            assert_eq!(doc.page(None, view, &flag).unwrap().rows, ["a␀b", "end"]);
            assert_eq!(doc.count_lines(&flag).unwrap(), SAMPLE as u64 + 2);
            assert!(doc.start_index().unwrap().finish(&doc).is_err());
            assert!(doc.binary());
        });
    }

    #[test]
    fn explicit_encoding_survives_index_and_validates_bom() {
        sample(&[0xa4, 0xa4, b'\n'], |p| {
            let doc = FileSource::open_as(p, "UTF-8").unwrap();
            assert_eq!(doc.preview, "��\n");
            assert_eq!(
                doc.start_index().unwrap().finish(&doc).unwrap().encoding,
                UTF_8
            );
            assert_eq!(FileSource::open_as(p, "Big5").unwrap().preview, "中\n");
            assert!(FileSource::open_as(p, "bad name").is_err());
        });
        sample(&[0xff, 0xfe, 65, 0, 13, 0, 10, 0], |p| {
            assert!(FileSource::open_as(p, "UTF-8").is_err());
            let doc = FileSource::open_as(p, "UTF-16LE").unwrap();
            assert_eq!(doc.preview, "A\r\n");
            assert_eq!(
                doc.start_index()
                    .unwrap()
                    .finish(&doc)
                    .unwrap()
                    .offset(2)
                    .unwrap(),
                8
            );
        });
    }

    #[test]
    fn viewport_clips_cells_and_crosses_long_rows() {
        let mut bytes = "A中B\te\u{301}👩‍💻\r\n".as_bytes().to_vec();
        bytes.extend(std::iter::repeat_n(b'x', 2 * BLOCK));
        bytes.extend_from_slice(b"\rabc\n");
        sample(&bytes, |path| {
            let doc = FileSource::open(path).unwrap();
            let idx = doc.start_index().unwrap().finish(&doc).unwrap();
            let view = Viewport {
                top: 1,
                left: 2,
                rows: 5,
                width: 9,
            };
            let flag = AtomicBool::new(false);
            let page = doc.page(Some(&idx), view, &flag).unwrap();
            assert_eq!(page.rows, [" B    e\u{301}👩‍💻", "xxxxxxxxx", "c", ""]);
            assert_eq!(page.columns, 2 * BLOCK);
            assert_eq!(
                doc.page(None, Viewport { rows: 1, ..view }, &flag)
                    .unwrap()
                    .rows,
                &page.rows[..1]
            );
            let end = Viewport {
                left: 2 * BLOCK - 2,
                top: 2,
                ..view
            };
            assert_eq!(
                doc.page(Some(&idx), end, &flag).unwrap().rows,
                ["xx", "", ""]
            );
            flag.store(true, Ordering::Relaxed);
            assert!(doc.page(Some(&idx), view, &flag).is_err());
        });
    }

    #[test]
    fn viewport_seeks_wide_long_lines_by_cells_and_not_bytes() {
        let text = format!("{}中\t👩‍💻e\u{301}終", "A".repeat(65535));
        let wide = [0xfeffu16]
            .into_iter()
            .chain(text.encode_utf16())
            .flat_map(u16::to_be_bytes)
            .collect::<Vec<_>>();
        for data in [&wide[..], text.as_bytes()] {
            sample(data, |p| {
                let doc = FileSource::open(p).unwrap();
                let idx = doc.start_index().unwrap().finish(&doc).unwrap();
                let view = Viewport {
                    top: 1,
                    left: 65535,
                    rows: 2,
                    width: 10,
                };
                let flag = AtomicBool::new(false);
                let page = doc.page(Some(&idx), view, &flag).unwrap();
                assert_eq!(page.rows, ["中   👩‍💻e\u{301}終"]);
                assert_eq!(page.columns, 65545);
                assert!(
                    FileSource::open(p)
                        .unwrap()
                        .page(Some(&idx), view, &flag)
                        .is_err()
                );
            });
        }
    }

    #[test]
    fn tail_keeps_trailing_blank_and_handles_split_crlf_and_rotation() {
        let body = format!("before\r\n{}\rfinal\n", "x".repeat(SAMPLE - 7));
        let wide = [0xff, 0xfe]
            .into_iter()
            .chain(body.encode_utf16().flat_map(u16::to_le_bytes))
            .collect::<Vec<_>>();
        for bytes in [body.as_bytes(), &wide] {
            sample(bytes, |path| {
                let view = Viewport {
                    top: 1,
                    left: 0,
                    rows: 3,
                    width: 4,
                };
                let flag = AtomicBool::new(false);
                let doc = FileSource::open(path).unwrap();
                assert_eq!(
                    doc.tail(None, view, 0, &flag).unwrap().0.rows,
                    ["xxxx", "fina", ""]
                );
                assert_eq!(
                    doc.tail(None, Viewport { rows: 2, ..view }, 0, &flag)
                        .unwrap()
                        .0
                        .rows,
                    ["fina", ""]
                );
                for (back, expected) in [(1, 1), (9, 2)] {
                    let (page, back) = doc
                        .tail(None, Viewport { rows: 2, ..view }, back, &flag)
                        .unwrap();
                    let rows = [["xxxx", "fina"], ["befo", "xxxx"]];
                    assert_eq!(
                        (back, page.rows),
                        (expected, rows[back as usize - 1].map(String::from).to_vec())
                    );
                }
                fs::write(path, b"new\nend").unwrap();
                assert!(doc.tail(None, view, 0, &flag).is_err());
                assert_eq!(
                    FileSource::open(path)
                        .unwrap()
                        .tail(None, view, 0, &flag)
                        .unwrap()
                        .0
                        .rows,
                    ["new", "end"]
                );
            });
        }
    }

    #[test]
    fn viewport_handles_unindexed_controls_and_wide_endings() {
        for data in [
            b"a\0b\r\nc\rd\n".as_slice(),
            &[
                255, 254, 97, 0, 0, 0, 98, 0, 13, 0, 10, 0, 99, 0, 13, 0, 100, 0, 10, 0,
            ],
        ] {
            sample(data, |p| {
                let doc = FileSource::open(p).unwrap();
                let view = Viewport {
                    top: 1,
                    left: 0,
                    rows: 20,
                    width: 40,
                };
                assert_eq!(
                    doc.page(None, view, &AtomicBool::new(false)).unwrap().rows,
                    ["a␀b", "c", "d", ""]
                );
            });
        }
    }

    #[test]
    fn traditional_chinese_without_bom() {
        let text = "這是一份繁體中文測試文件，編輯器可以正確閱讀資料。";
        let (bytes, _, errors) = encoding_rs::BIG5.encode(text);
        assert!(!errors);
        sample(&bytes, |p| {
            assert_eq!(FileSource::open(p).unwrap().preview, text)
        });
    }

    #[test]
    fn conservative_modes_use_independent_size_and_content_hints() {
        sample(b"x\0y", |p| {
            let doc = FileSource::open(p).unwrap();
            assert!(doc.binary() && !doc.is_large());
            assert_eq!(doc.preview, "x␀y");
        });
        sample(&[b'a'; 65536], |p| {
            let doc = FileSource::open(p).unwrap();
            assert!(doc.long_line() && doc.is_log());
            assert!(!doc.binary() && !doc.guarded());
        });
        sample(b"", |p| {
            let mut f = fs::File::options().write(true).open(p).unwrap();
            f.write_all(&[b'b'; 65536]).unwrap();
            for mb in [100, 200] {
                for step in [-1i64, 0, 1] {
                    let size = (mb * 1024 * 1024 + step) as u64;
                    f.set_len(size).unwrap();
                    let doc = FileSource::open(p).unwrap();
                    assert_eq!(doc.is_large(), mb == 200 || step >= 0);
                    assert_eq!(doc.guarded(), mb == 200 && step > 0);
                }
            }
        });
    }

    #[test]
    fn jump_matches_reference_across_blocks_and_sparse_checkpoints() {
        for (bom, unit) in [
            (b"".as_slice(), 1),
            (b"\xef\xbb\xbf", 1),
            (b"\xff\xfe", 2),
            (b"\xfe\xff", 2),
        ] {
            let mut data = bom.to_vec();
            let mut offsets = vec![bom.len() as u64];
            for i in 0..2016 {
                let text = if i == 0 {
                    "x".repeat(BLOCK / unit - 1)
                } else {
                    format!("中😊\u{0a41}\u{410d}{i}")
                };
                let eol = match i % 4 {
                    1 => "\r",
                    2 => "\n",
                    _ => "\r\n",
                };
                let row = text + eol;
                if unit == 1 {
                    data.extend_from_slice(row.as_bytes());
                } else {
                    data.extend(row.encode_utf16().flat_map(|u| {
                        if bom[0] == 0xff {
                            u.to_le_bytes()
                        } else {
                            u.to_be_bytes()
                        }
                    }));
                }
                offsets.push(data.len() as u64);
            }
            sample(&data, |p| {
                let doc = FileSource::open(p).unwrap();
                let idx = doc.start_index().unwrap().finish(&doc).unwrap();
                assert_eq!(idx.lines, offsets.len() as u64);
                assert_eq!(idx.eol, Some(Eol::CrLf));
                for n in [1, 2, 3, 4, 999, 1000, 1001, 1002, 1999, 2000, 2001, 2017] {
                    assert_eq!(idx.offset(n).unwrap(), offsets[n as usize - 1]);
                }
                assert!(idx.offset(0).is_err() && idx.offset(2018).is_err());
            });
        }
    }

    #[test]
    fn truncation_invalidates_exact_checkpoints_and_new_scans() {
        sample(&b"abc\r".repeat(1000), |path| {
            let doc = FileSource::open(path).unwrap();
            let idx = doc.start_index().unwrap().finish(&doc).unwrap();
            assert_eq!(idx.offset(1001).unwrap(), 4000);
            fs::File::options()
                .write(true)
                .open(path)
                .unwrap()
                .set_len(2)
                .unwrap();
            assert!(idx.offset(1001).is_err());
            assert!(doc.start_index().unwrap().finish(&doc).is_err());
            assert_eq!(FileSource::open(path).unwrap().preview, "ab");
        });
    }

    #[test]
    fn empty_bom_only_and_unterminated_rows() {
        for (data, offsets) in [
            (b"".as_slice(), vec![0]),
            (b"\xff\xfe", vec![2]),
            (b"\xef\xbb\xbf", vec![3]),
            (b"a\r\nb\rc\nlast", vec![0, 3, 5, 7]),
            (b"\r\r\n\n\r", vec![0, 1, 3, 4, 5]),
        ] {
            sample(data, |p| {
                let doc = FileSource::open(p).unwrap();
                let idx = doc.start_index().unwrap().finish(&doc).unwrap();
                assert_eq!(idx.lines as usize, offsets.len());
                for (i, want) in offsets.iter().enumerate() {
                    assert_eq!(idx.offset(i as u64 + 1).unwrap(), *want);
                }
            });
        }
    }

    #[test]
    fn cancelled_or_superseded_indexes_are_never_published() {
        sample(&vec![b'x'; 2 * BLOCK + 1], |p| {
            let doc = FileSource::open(p).unwrap();
            let job = doc.start_index().unwrap();
            job.cancel();
            assert_eq!(
                job.finish(&doc).err().unwrap().kind(),
                io::ErrorKind::Interrupted
            );
            let other = FileSource::open(p).unwrap();
            assert!(doc.start_index().unwrap().finish(&other).is_err());
            assert_eq!(doc.start_index().unwrap().finish(&doc).unwrap().lines, 1);
        });
    }

    #[test]
    fn background_scan_confirms_late_content_without_moving_preview() {
        let mut data = b"a\n".repeat(SAMPLE);
        data.resize(BLOCK - 1, b'x');
        for text in [
            "中文跨段測試",
            "這是一份繁體中文測試文件，編輯器可以正確閱讀資料。",
        ] {
            let (bytes, want) = if text.starts_with('中') {
                (text.as_bytes().to_vec(), UTF_8)
            } else {
                (
                    encoding_rs::BIG5.encode(text).0.into_owned(),
                    encoding_rs::BIG5,
                )
            };
            let mut file = data.clone();
            file.extend(bytes);
            sample(&file, |p| {
                let doc = FileSource::open(p).unwrap();
                assert_eq!(doc.encoding, UTF_8);
                let job = doc.start_index().unwrap();
                assert!(job.progress.recv().unwrap() <= doc.bytes);
                let idx = job.finish(&doc).unwrap();
                assert!(idx.long_line);
                assert_eq!(idx.encoding, want);
                assert_eq!(doc.settled(&AtomicBool::new(false)).unwrap(), want);
                assert!(doc.preview.starts_with("a\n"));
            });
        }
        data.push(0);
        sample(&data, |p| {
            let doc = FileSource::open(p).unwrap();
            assert!(doc.start_index().unwrap().finish(&doc).is_err());
        });
    }

    #[test]
    fn first_line_ending_is_provisional() {
        sample(b"one\r\ntwo\nthree\n", |p| {
            let doc = FileSource::open(p).unwrap();
            assert_eq!(doc.first_eol, Some(Eol::CrLf));
            assert_eq!(
                doc.start_index().unwrap().finish(&doc).unwrap().eol,
                Some(Eol::Lf)
            );
        });
    }

    #[test]
    fn stale_and_cancelled_errors_do_not_change_the_active_document() {
        let mut data = vec![b'a'; SAMPLE];
        data.push(0);
        sample(&data, |p| {
            let doc = FileSource::open(p).unwrap();
            let other = FileSource::open(p).unwrap();
            let job = doc.start_index().unwrap();
            job.progress.recv().unwrap();
            assert_eq!(
                job.finish(&other).err().unwrap().kind(),
                io::ErrorKind::Interrupted
            );
            assert!(!other.binary() && !doc.binary());
            let job = doc.start_index().unwrap();
            job.progress.recv().unwrap();
            job.cancel();
            assert_eq!(
                job.finish(&doc).err().unwrap().kind(),
                io::ErrorKind::Interrupted
            );
            assert!(!doc.binary());
        });
    }

    #[test]
    fn one_job_per_open_and_release_on_close() {
        sample(&vec![b'x'; BLOCK + 1], |p| {
            for _ in 0..20 {
                let doc = FileSource::open(p).unwrap();
                let weak = Arc::downgrade(&doc);
                let job = doc.start_index().unwrap();
                assert_eq!(
                    doc.start_index().err().unwrap().kind(),
                    io::ErrorKind::WouldBlock
                );
                job.cancel();
                assert!(job.finish(&doc).is_err());
                let idx = doc.start_index().unwrap().finish(&doc).unwrap();
                drop(doc);
                drop(idx);
                assert!(weak.upgrade().is_none());
            }
        });
    }
    #[test]
    fn late_binary_detection_protects_both_byte_and_wide_files() {
        for wide in [true, false] {
            let mut data = if wide { b"\xff\xfe".to_vec() } else { vec![] };
            data.resize(SAMPLE, b'a');
            data.extend([0, 0]);
            sample(&data, |p| {
                let doc = FileSource::open(p).unwrap();
                assert!(!doc.binary());
                assert_eq!(
                    doc.start_index()
                        .unwrap()
                        .finish(&doc)
                        .err()
                        .unwrap()
                        .kind(),
                    io::ErrorKind::Unsupported
                );
                assert!(doc.binary() && doc.start_index().is_err());
            });
        }
    }
    #[test]
    fn long_line_threshold_excludes_the_bom() {
        let mut data = b"\xef\xbb\xbf".to_vec();
        for size in SAMPLE - 3..=SAMPLE + 1 {
            data.resize(3 + size, b'x');
            sample(&data, |p| {
                let doc = FileSource::open(p).unwrap();
                assert!(!doc.long_line());
                assert_eq!(
                    doc.start_index().unwrap().finish(&doc).unwrap().long_line,
                    size >= SAMPLE
                );
            });
        }
    }

    #[test]
    fn a_busy_index_read_does_not_delay_visible_rows() {
        sample(b"visible", |path| {
            let doc = FileSource::open(path).unwrap();
            let index = doc.file.lock().unwrap();
            let (tx, rx) = sync_channel(1);
            let reader = doc.clone();
            let foreground = thread::spawn(move || {
                let mut data = [0; 7];
                let _ = tx.send(reader.read_at(0, &mut data).map(|()| data));
            });
            let read = rx.recv_timeout(std::time::Duration::from_secs(2));
            drop(index);
            foreground.join().unwrap();
            assert_eq!(
                &read.expect("read waited for the index").unwrap(),
                b"visible"
            );
        });
    }

    #[test]
    fn closing_does_not_wait_for_a_blocked_reader() {
        use std::time::Duration;
        sample(b"reading", |path| {
            let doc = FileSource::open(path).unwrap();
            let weak = Arc::downgrade(&doc);
            let lock = (doc.file.lock().unwrap(), doc.spare.lock().unwrap());
            let job = doc.start_index().unwrap();
            let (tx, rx) = sync_channel(1);
            let closer = thread::spawn(move || {
                drop(job);
                let _ = tx.send(());
            });
            let closed = rx.recv_timeout(Duration::from_secs(2));
            drop(lock);
            drop(doc);
            closer.join().unwrap();
            closed.unwrap();
            let deadline = std::time::Instant::now() + Duration::from_secs(3);
            while weak.strong_count() > 0 && std::time::Instant::now() < deadline {
                thread::yield_now();
            }
            assert!(weak.upgrade().is_none());
        });
    }

    #[test]
    fn short_reads_and_interruptions_do_not_retry_after_cancellation() {
        struct Short<'a> {
            cancel: &'a AtomicBool,
            interrupted: bool,
        }
        impl Read for Short<'_> {
            fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
                assert!(
                    !self.cancel.swap(true, Ordering::Relaxed),
                    "unexpected retry"
                );
                if self.interrupted {
                    return Err(io::ErrorKind::Interrupted.into());
                }
                buf[0] = b'x';
                Ok(1)
            }
        }
        for (interrupted, size) in [(true, 2), (false, 2), (false, 1)] {
            let cancel = AtomicBool::new(false);
            let reader = Short {
                cancel: &cancel,
                interrupted,
            };
            assert_eq!(
                read_cancel(reader, &mut [0; 2][..size], &cancel)
                    .unwrap_err()
                    .kind(),
                io::ErrorKind::Interrupted
            );
        }
    }
    #[test]
    fn job_limit_is_shared_and_released() {
        sample(b"x", |p| {
            let docs: Vec<_> = (0..=8).map(|_| FileSource::open(p).unwrap()).collect();
            let mut jobs: Vec<_> = docs[..8].iter().map(|d| d.start_index().unwrap()).collect();
            assert_eq!(
                docs[8].start_index().err().unwrap().kind(),
                io::ErrorKind::WouldBlock
            );
            with_file(b"x\0y", "txt", |path| {
                let binary = FileSource::open(path).unwrap();
                assert_eq!(
                    binary.start_index().err().unwrap().kind(),
                    io::ErrorKind::Unsupported
                );
            });
            jobs.pop().unwrap().finish(&docs[7]).unwrap();
            docs[8].start_index().unwrap().finish(&docs[8]).unwrap();
            for (job, doc) in jobs.into_iter().zip(&docs) {
                job.finish(doc).unwrap();
            }
        });
    }
    #[test]
    fn later_resize_does_not_hide_a_worker_read_error() {
        sample(b"x", |p| {
            let doc = FileSource::open(p).unwrap();
            let mut job = doc.start_index().unwrap();
            job.worker.take().unwrap().join().unwrap().unwrap();
            job.worker = Some(thread::spawn(|| {
                Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "read at byte 0",
                ))
            }));
            fs::File::options()
                .write(true)
                .open(p)
                .unwrap()
                .set_len(0)
                .unwrap();
            let err = job.finish(&doc).err().unwrap();
            assert_eq!(err.kind(), io::ErrorKind::UnexpectedEof);
            assert!(err.to_string().contains("byte 0"));
        });
    }

    #[test]
    fn log_content_counts_the_first_eight_logical_lines() {
        for eol in ["\r", "\n", "\r\n"] {
            for (padding, want) in [(0, true), (6, true), (7, false)] {
                let text = format!(
                    "INFO started{eol}{}WARN retry{eol}",
                    format!("plain{eol}").repeat(padding)
                );
                with_file(text.as_bytes(), "txt", |p| {
                    assert_eq!(
                        FileSource::open(p).unwrap().is_log(),
                        want,
                        "{eol:?} padding={padding}"
                    )
                });
            }
        }
    }
}
