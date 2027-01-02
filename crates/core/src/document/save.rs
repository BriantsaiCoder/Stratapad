//! Write an edited document next to its file and swap both at the end.
use super::{
    buffer::{Piece, endings, read},
    text::Window,
    *,
};
use crate::file_source::{draft, examine, replace, settle, touched};
use std::{
    fs,
    io::{Seek, Write},
    path::PathBuf,
    sync::atomic::AtomicU64,
    time::{Instant, SystemTime},
};

/// How the document is written. Unchanged parts keep their bytes as long as
/// the encoding stays the one they were read with.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Format {
    pub encoding: &'static Encoding,
    pub bom: bool,
}

impl Format {
    pub fn to_utf8(self) -> Self {
        Self {
            encoding: UTF_8,
            ..self
        }
    }
}

/// What a file looked like, to notice that another program changed it.
#[derive(Clone, Debug, PartialEq)]
pub struct Stamp {
    pub bytes: u64,
    pub modified: Option<SystemTime>,
    /// Tells files of the same size and time apart, where the disk can.
    pub id: Option<(u64, u64)>,
}

impl Stamp {
    pub fn of(path: &Path) -> io::Result<Self> {
        let (meta, id) = examine(path)?;
        Ok(Self {
            bytes: meta.len(),
            modified: meta.modified().ok(),
            id,
        })
    }

    /// Describe the file, unless it changed or came to this name since then. A
    /// link counts, too. It is an error if the disk cannot tell. One that keeps
    /// time in coarse steps, such as FAT, can miss a change within the last step.
    pub fn unless_new(path: &Path, since: Instant) -> io::Result<Option<Self>> {
        let stamp = Self::of(path)?;
        let new = |path: &Path| {
            let time = touched(path)?;
            // Another computer can have the disk, and only its clock counts there.
            let folder = path.parent().unwrap_or(Path::new(""));
            let now = touched(tempfile::NamedTempFile::new_in(folder)?.path())?;
            io::Result::Ok(
                now.checked_sub(since.elapsed())
                    .is_none_or(|asked| time >= asked),
            )
        };
        // A link can lead to another disk.
        let link = path.symlink_metadata()?.is_symlink();
        let new = new(path)? || link && new(&fs::canonicalize(path)?)?;
        Ok((!new).then_some(stamp))
    }
}

/// What a save may find under its name. Anything else stops it.
#[derive(Clone, Debug, PartialEq)]
pub enum Expected {
    /// The version that was read or saved last.
    Same(Stamp),
    /// This version, and nobody touched the file since then. This tells of a
    /// change that keeps the size and the time of the last write, too.
    Untouched(Stamp, Instant),
    /// No file.
    Free,
    /// Any file or none, because the caller agreed to replace it.
    Any,
}

/// A save that succeeded.
#[derive(Debug)]
pub struct Saved {
    pub stamp: Stamp,
    /// The former version, if it could not be removed or is not the expected one.
    pub left: Option<PathBuf>,
    /// Another program wrote `left` just before it was replaced.
    pub foreign: bool,
}

#[derive(Debug, thiserror::Error)]
pub enum SaveError {
    #[error("line {line}: {character:?} does not exist in {encoding}")]
    Unencodable {
        line: u64,
        character: char,
        encoding: &'static str,
    },
    /// Converting would replace bytes that nobody can read.
    #[error("line {line}: damaged {encoding} text cannot be converted")]
    Damaged { line: u64, encoding: &'static str },
    /// The file would hold another character than the page shows.
    #[error("line {line}: an unfinished character would absorb what follows it")]
    Joined { line: u64 },
    #[error("another program changed the file")]
    Changed,
    /// The name belongs to a link whose file is gone.
    #[error("the link leads to no file")]
    Unlinked,
    /// The file lost its name. Its content is safe under another one.
    #[error("the file is now {}: {source}", kept.display())]
    Moved { kept: PathBuf, source: io::Error },
    #[error(transparent)]
    Io(#[from] io::Error),
}

/// The document at one moment. Editing can go on while it is written.
pub struct Snapshot {
    pub(super) source: Arc<FileSource>,
    pub(super) base: &'static Encoding,
    pub(super) added: Arc<String>,
    pub(super) pieces: Arc<Vec<Piece>>,
    pub(super) format: Format,
    /// The pieces know their lines.
    pub(super) counted: bool,
}

/// Remove the version that a save replaced. Return false and keep it if it is
/// not the `expected` one, because then it is somebody else's only copy.
fn retire(backup: &Path, expected: Option<&Stamp>) -> bool {
    let foreign = expected.is_some_and(|stamp| match Stamp::of(backup) {
        Ok(found) => *stamp != found,
        Err(e) => e.kind() != io::ErrorKind::NotFound,
    });
    if !foreign {
        // The new version is in place, so failing here is no failure.
        let _ = fs::remove_file(backup);
    }
    !foreign
}

/// Let `write` fill a new file that takes the name `path` only when it is
/// complete. What is there now has to be what was expected.
pub fn write_file(
    path: &Path,
    expected: &Expected,
    cancel: &AtomicBool,
    write: impl FnOnce(&mut dyn Write) -> Result<(), SaveError>,
) -> Result<Saved, SaveError> {
    put(path, expected, cancel, 0, |out| write(out))
}

/// Let `write` fill a new file, and give it the name `path`. It has about
/// `room` bytes.
pub(super) fn put(
    path: &Path,
    expected: &Expected,
    cancel: &AtomicBool,
    room: u64,
    write: impl FnOnce(&mut io::BufWriter<&mut fs::File>) -> Result<(), SaveError>,
) -> Result<Saved, SaveError> {
    let known = match expected {
        Expected::Same(stamp) | Expected::Untouched(stamp, _) => Some(stamp),
        Expected::Free | Expected::Any => None,
    };
    // Replace the file that a link names, not the link.
    let path = match path.canonicalize() {
        Ok(path) => path,
        // Where it leads is not what the reader agreed to replace.
        Err(e) if e.kind() == io::ErrorKind::NotFound && path.is_symlink() => {
            return Err(SaveError::Unlinked);
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound && known.is_none() => {
            // Only the full form of a folder may be long on Windows.
            let path = std::path::absolute(path)?;
            match (path.parent().map(Path::canonicalize), path.file_name()) {
                (Some(Ok(parent)), Some(name)) => parent.join(name),
                _ => path,
            }
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Err(SaveError::Changed),
        // Some virtual disks cannot tell the final name of a file.
        Err(_) if path.symlink_metadata().is_ok_and(|m| !m.is_symlink()) => {
            std::path::absolute(path)?
        }
        Err(e) => return Err(e.into()),
    };
    let check = || match (known, Stamp::of(&path)) {
        (Some(stamp), Ok(found)) if *stamp != found => Err(SaveError::Changed),
        (Some(_), Err(e)) if e.kind() == io::ErrorKind::NotFound => Err(SaveError::Changed),
        (Some(_), Err(e)) => Err(e.into()),
        _ => match expected {
            Expected::Untouched(_, since) if Stamp::unless_new(&path, *since)?.is_none() => {
                Err(SaveError::Changed)
            }
            _ => Ok(()),
        },
    };
    check()?;
    let parent = path.parent().unwrap_or(Path::new(""));
    let old = path.try_exists()?.then_some(path.as_path());
    if old.is_some() && *expected == Expected::Free {
        return Err(SaveError::Changed);
    }
    let mut file = draft(parent, old)?;
    // Find out about a full disk before writing.
    file.as_file().set_len(room)?;
    let mut out = io::BufWriter::with_capacity(SAMPLE, file.as_file_mut());
    write(&mut out)?;
    out.flush()?;
    let size = out.stream_position()?;
    drop(out);
    file.as_file().set_len(size)?;
    file.as_file().sync_all()?;
    check()?;
    if cancel.load(Ordering::Relaxed) {
        return Err(cancelled().into());
    }
    // Look at once, so that nobody else's version is taken for this one.
    // The file is saved, even if a lost connection hides it now.
    let id = Stamp::of(file.path())?.id;
    let look = || {
        let own = |found: &Stamp| found.bytes == size && found.id == id;
        let found = Stamp::of(&path).ok().filter(own);
        found.unwrap_or(Stamp {
            bytes: size,
            modified: None,
            id: None,
        })
    };
    let (mut left, mut foreign) = (None, false);
    let stamp;
    if let Some(old) = old {
        settle(file.as_file(), old)?;
        // Keeping it first turns the scratch file into an ordinary one.
        let new = file.into_temp_path().keep().map_err(|e| e.error)?;
        let new = tempfile::TempPath::try_from_path(new)?;
        let mut backup = PathBuf::from(&*new).into_os_string();
        backup.push(".old");
        let backup = PathBuf::from(backup);
        let done = replace(&path, &new, &backup);
        stamp = look();
        if done.is_ok() {
            foreign = !retire(&backup, known);
        }
        left = backup.try_exists().unwrap_or(false).then_some(backup);
        match (done, left.clone()) {
            (Err(source), Some(kept)) => return Err(SaveError::Moved { kept, source }),
            (done, _) => done?,
        }
    } else {
        file.persist_noclobber(&path)
            .map_err(|e| match e.error.kind() {
                // The name was free a moment ago.
                io::ErrorKind::AlreadyExists => SaveError::Changed,
                _ => e.error.into(),
            })?;
        stamp = look();
    }
    Ok(Saved {
        stamp,
        left,
        foreign,
    })
}

impl Snapshot {
    /// The unchanged content of a whole file.
    pub fn of(source: &Arc<FileSource>) -> Self {
        Self::of_as(source, source.encoding)
    }

    /// The same if the start of the file did not tell the encoding, see
    /// `FileSource::settled`.
    pub fn of_as(source: &Arc<FileSource>, encoding: &'static Encoding) -> Self {
        let start = source.bom as u64;
        let whole = Piece {
            start,
            len: source.bytes - start,
            ..Piece::default()
        };
        Self {
            source: source.clone(),
            base: encoding,
            added: Arc::default(),
            pieces: Arc::new((whole.len > 0).then_some(whole).into_iter().collect()),
            format: Format {
                encoding,
                bom: start > 0,
            },
            counted: false,
        }
    }

    pub fn bytes(&self) -> u64 {
        self.pieces.iter().map(|p| p.len).sum()
    }

    /// Write the document somewhere else than into its file.
    pub fn copy(&self, to: &mut impl Write) -> Result<(), SaveError> {
        let mut out = io::BufWriter::with_capacity(SAMPLE, to);
        self.write(&mut out, &AtomicBool::new(false), &AtomicU64::new(0))?;
        Ok(out.flush()?)
    }

    /// On an error the file at `path` still has its former content, except
    /// for `SaveError::Moved`.
    pub fn save(
        &self,
        path: &Path,
        expected: &Expected,
        cancel: &AtomicBool,
        progress: &AtomicU64,
    ) -> Result<Saved, SaveError> {
        put(path, expected, cancel, self.bytes(), |out| {
            self.write(out, cancel, progress)
        })
    }

    /// Write everything.
    fn write(
        &self,
        out: &mut impl Write,
        cancel: &AtomicBool,
        progress: &AtomicU64,
    ) -> Result<(), SaveError> {
        let to = self.format.encoding;
        let mut size = 0;
        let mut put = |data: &[u8]| -> io::Result<()> {
            out.write_all(data)?;
            size += data.len() as u64;
            progress.store(size, Ordering::Relaxed);
            Ok(())
        };
        if self.format.bom {
            put(match to.name() {
                "UTF-16LE" => &[0xff, 0xfe],
                "UTF-16BE" => &[0xfe, 0xff],
                _ => &[0xef, 0xbb, 0xbf],
            })?;
        }
        let mut window = Window::default();
        let mut line = 1;
        let mut cr = false;
        let mut seam: Option<Seam> = None;
        let mut meet = |seam: &mut Option<Seam>, data: &[u8]| -> Result<(), SaveError> {
            if let Some(open) = seam
                && open.follow(to, data)?
            {
                *seam = None;
            }
            put(data)?;
            Ok(())
        };
        for piece in self.pieces.iter() {
            let from = if piece.added { UTF_8 } else { self.base };
            let (mut at, end) = (piece.start, piece.start + piece.len);
            if !piece.added && from == to {
                while at < end {
                    let data = window.read(&self.source, at, end - at, cancel)?;
                    meet(&mut seam, data)?;
                    at += data.len() as u64;
                }
                line += piece.breaks - u64::from(cr && piece.lf);
                cr = piece.cr;
                if let Some(open) = &mut seam {
                    open.part(to);
                } else {
                    let cut = self.cut(piece, &mut window, cancel)?;
                    seam = (!cut.is_empty()).then(|| Seam::new(to, cut, line));
                }
                continue;
            }
            while at < end {
                if cancel.load(Ordering::Relaxed) {
                    return Err(cancelled().into());
                }
                let n = (end - at).min(SAMPLE as u64) as usize;
                let data = if piece.added {
                    &self.added.as_bytes()[at as usize..at as usize + n]
                } else {
                    window.exact(&self.source, at, n, cancel)?
                };
                let data = if at + (n as u64) < end {
                    &data[..page::complete(from, data).max(1)]
                } else {
                    data
                };
                at += data.len() as u64;
                let text = from
                    .decode_without_bom_handling_and_without_replacement(data)
                    .ok_or(SaveError::Damaged {
                        line,
                        encoding: from.name(),
                    })?;
                line -= u64::from(cr && text.starts_with('\n'));
                let data = encode(&text, to).map_err(|(at, character)| SaveError::Unencodable {
                    line: line + endings(&text.as_bytes()[..at]).count() as u64,
                    character,
                    encoding: to.name(),
                })?;
                meet(&mut seam, &data)?;
                line += endings(text.as_bytes()).count() as u64;
                cr = text.ends_with('\r');
            }
        }
        if let Some(mut open) = seam {
            open.end(to)?;
        }
        Ok(())
    }

    /// The bytes of a character that the end of an unchanged piece cuts off.
    fn cut(&self, piece: &Piece, window: &mut Window, cancel: &AtomicBool) -> io::Result<Vec<u8>> {
        let end = piece.start + piece.len;
        let mut at = if [UTF_8, encoding_rs::UTF_16LE, encoding_rs::UTF_16BE].contains(&self.base) {
            // A few whole units hold every unfinished character.
            piece.start + piece.len.saturating_sub(3) / 2 * 2
        } else {
            // Elsewhere only a byte below the digits is always a character of
            // its own, so the one after it starts another.
            let mut to = end;
            loop {
                let n = (to - piece.start).min(SAMPLE as u64) as usize;
                let data = window.exact(&self.source, to - n as u64, n, cancel)?;
                if let Some(i) = data.iter().rposition(|b| *b < b'0') {
                    break to - (n - 1 - i) as u64;
                }
                to -= n as u64;
                if to == piece.start {
                    break to;
                }
            }
        };
        while at < end {
            let n = (end - at).min(SAMPLE as u64) as usize;
            let data = window.exact(&self.source, at, n, cancel)?;
            let whole = page::complete(self.base, data);
            if at + n as u64 == end {
                return Ok(data[whole..].to_vec());
            }
            at += whole.max(1) as u64;
        }
        Ok(Vec::new())
    }
}

/// Compares how the bytes after an unfinished character will be read with how
/// they are shown, until both agree on where a character starts.
struct Seam {
    line: u64,
    /// The unfinished character that each reading ends with.
    open: [Vec<u8>; 2],
    /// What only one of the readings has seen so far.
    text: [String; 2],
}

impl Seam {
    /// `cut` is shown as a character of its own.
    fn new(encoding: &'static Encoding, cut: Vec<u8>, line: u64) -> Self {
        let open = [cut.clone(), cut];
        let text = Default::default();
        let mut seam = Self { line, open, text };
        seam.part(encoding);
        seam
    }

    /// What is shown never continues over the end of a piece.
    fn part(&mut self, encoding: &'static Encoding) {
        let cut = std::mem::take(&mut self.open[1]);
        self.text[1] += &read(encoding, &cut).text;
    }

    /// Whether this data settles the matter. Fails if the readings differ.
    fn follow(&mut self, encoding: &'static Encoding, data: &[u8]) -> Result<bool, SaveError> {
        for byte in data {
            for (open, text) in self.open.iter_mut().zip(&mut self.text) {
                open.push(*byte);
                let whole = page::complete(encoding, open);
                *text += &read(encoding, &open[..whole]).text;
                open.drain(..whole);
            }
            let same = self.text[0].len().min(self.text[1].len());
            let [real, shown] = &mut self.text;
            if real.as_bytes()[..same] != shown.as_bytes()[..same] {
                return Err(self.joined());
            }
            real.drain(..same);
            shown.drain(..same);
            if self.open.iter().all(Vec::is_empty) {
                return self.end(encoding).map(|()| true);
            }
        }
        Ok(false)
    }

    /// Nothing follows.
    fn end(&mut self, encoding: &'static Encoding) -> Result<(), SaveError> {
        self.part(encoding);
        self.text[0] += &read(encoding, &self.open[0]).text;
        if self.text[0] == self.text[1] {
            Ok(())
        } else {
            Err(self.joined())
        }
    }

    fn joined(&self) -> SaveError {
        SaveError::Joined { line: self.line }
    }
}

/// Encode without loss, or tell the first character that would not come back.
fn encode<'a>(
    text: &'a str,
    encoding: &'static Encoding,
) -> Result<std::borrow::Cow<'a, [u8]>, (usize, char)> {
    if encoding == encoding_rs::UTF_16LE {
        return Ok(text.encode_utf16().flat_map(u16::to_le_bytes).collect());
    }
    if encoding == encoding_rs::UTF_16BE {
        return Ok(text.encode_utf16().flat_map(u16::to_be_bytes).collect());
    }
    let (data, _, _) = encoding.encode(text);
    // Some encoders pick a similar character, so compare what a reader gets.
    let (back, _) = encoding.decode_without_bom_handling(&data);
    if back == text {
        return Ok(data);
    }
    let mut back = back.chars();
    let lost = text.char_indices().find(|c| back.next() != Some(c.1));
    Err(lost.unwrap_or((0, '\u{fffd}')))
}

#[cfg(test)]
mod tests {
    use super::{
        Expected::{Any, Free, Same},
        *,
    };
    use crate::document::{Buffer, Edit, tests::sample};
    use proptest::{
        collection::vec,
        prelude::*,
        sample::{Index, select},
    };

    struct Full(usize);
    impl Write for Full {
        fn write(&mut self, data: &[u8]) -> io::Result<usize> {
            self.0 = self
                .0
                .checked_sub(data.len())
                .ok_or(io::ErrorKind::StorageFull)?;
            Ok(data.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    fn open(path: &Path, label: &str) -> (Buffer, Stamp) {
        let source = FileSource::open_as(path, label).unwrap();
        let index = source.start_index().unwrap().finish(&source).unwrap();
        let stamp = Stamp::of(path).unwrap();
        (Buffer::new(index).unwrap(), stamp)
    }

    fn insert(buffer: &mut Buffer, at: u64, text: &str) {
        buffer.edit(at..at, text, Edit::Other, at..at).unwrap();
    }

    fn go() -> (AtomicBool, AtomicU64) {
        Default::default()
    }

    /// The files next to `path` that a save could have left behind.
    fn leftovers(path: &Path) -> usize {
        let names = fs::read_dir(path.parent().unwrap()).unwrap();
        let names = names.map(|e| e.unwrap().file_name().into_string().unwrap());
        names.filter(|n| n.starts_with(".stratapad-save-")).count()
    }

    /// Work in a folder of its own, so leftovers can be counted.
    fn alone(data: &[u8], check: impl FnOnce(&Path)) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("測試.txt");
        fs::write(&path, data).unwrap();
        sample(b"", |_| check(&path));
        assert_eq!(leftovers(&path), 0);
    }

    #[test]
    fn a_new_file_in_a_folder_with_a_long_path_is_saved() {
        alone(b"text", |path| {
            let (mut buffer, _) = open(path, "UTF-8");
            // Windows limits a path without a prefix to 260 characters.
            let dir = path.with_file_name("d".repeat(120)).join("e".repeat(120));
            fs::create_dir_all(&dir).unwrap();
            let (cancel, progress) = go();
            let copy = dir.join("copy.txt");
            let saved = buffer.snapshot().save(&copy, &Free, &cancel, &progress);
            assert!(saved.is_ok(), "{:?}", saved.err());
            assert_eq!(fs::read(&copy).unwrap(), b"text");
            assert_eq!(leftovers(&copy), 0);
        });
    }

    #[test]
    fn a_new_document_is_written_and_saved_under_a_name() {
        alone(b"", |path| {
            let source = FileSource::blank().unwrap();
            let index = source.start_index().unwrap().finish(&source).unwrap();
            let mut buffer = Buffer::new(index).unwrap();
            assert!(!buffer.dirty() && buffer.is_empty() && buffer.lines() == 1);
            insert(&mut buffer, 0, "新\r\n");
            assert!(buffer.dirty() && buffer.lines() == 2);
            let (cancel, progress) = go();
            let new = path.with_file_name("new.txt");
            let saved = buffer.snapshot().save(&new, &Free, &cancel, &progress);
            assert!(saved.is_ok(), "{:?}", saved.err());
            assert_eq!(fs::read(&new).unwrap(), "新\r\n".as_bytes());
        });
    }

    #[test]
    fn a_whole_file_replaces_another_byte_by_byte() {
        for data in [
            b"\xef\xbb\xbfa\r\nb\xff\rc\n".as_slice(),
            b"\xff\xfea\0\x00\xd8b",
            b"\xa4\xa4\r\nb\xffc\xa4",
            b"cut \xe4\xb8",
            b"",
        ] {
            alone(b"newer", |path| {
                let old = path.with_file_name("old");
                fs::write(&old, data).unwrap();
                let whole = Snapshot::of(&FileSource::open(&old).unwrap());
                let same = Same(Stamp::of(path).unwrap());
                let (cancel, progress) = go();
                let saved = whole.save(path, &same, &cancel, &progress);
                assert!(saved.is_ok(), "{:?}", saved.err());
                assert_eq!(fs::read(path).unwrap(), data);
            });
        }
    }

    #[test]
    fn an_old_file_that_just_got_this_name_is_new_here() {
        use std::time::Duration;
        alone(b"agreed", |path| {
            let pause = || std::thread::sleep(Duration::from_millis(50));
            let other = path.with_file_name("other");
            fs::write(&other, b"never seen").unwrap();
            let old = SystemTime::now() - Duration::from_secs(3600);
            let file = File::options().write(true).open(&other).unwrap();
            file.set_modified(old).unwrap();
            drop(file);
            pause();
            let start = Instant::now();
            let known = Stamp::unless_new(path, start).unwrap();
            assert_eq!(known, Some(Stamp::of(path).unwrap()));
            pause();
            fs::rename(&other, path).unwrap();
            pause();
            let written = Stamp::of(path).unwrap().modified.unwrap();
            assert!(written.elapsed().unwrap() > start.elapsed());
            assert_eq!(Stamp::unless_new(path, start).unwrap(), None);
            // The time of the last write says nothing.
            let file = File::options().write(true).open(path).unwrap();
            file.set_modified(SystemTime::now() + Duration::from_secs(3600))
                .unwrap();
            drop(file);
            pause();
            let known = Stamp::unless_new(path, Instant::now()).unwrap();
            assert!(known.is_some());
            assert_eq!(fs::read_dir(path.parent().unwrap()).unwrap().count(), 1);
        });
    }

    #[test]
    fn saving_keeps_every_untouched_byte() {
        // Mixed endings, damaged bytes and a BOM.
        for (label, data, at, want) in [
            (
                "UTF-8",
                b"\xef\xbb\xbfa\r\nb\xff\rc\n\n".as_slice(),
                3,
                b"\xef\xbb\xbfa\r\n\xe4\xb8\xadb\xff\rc\n\n".as_slice(),
            ),
            (
                "UTF-16LE",
                b"\xff\xfea\0\r\0\n\0b\0\x00\xd8",
                6,
                b"\xff\xfea\0\r\0\n\0\x2d\x4eb\0\x00\xd8",
            ),
            (
                "Big5",
                b"\xa4\xa4\r\nb\xffc",
                4,
                b"\xa4\xa4\r\n\xa4\xa4b\xffc",
            ),
        ] {
            alone(data, |path| {
                let (mut buffer, stamp) = open(path, label);
                insert(&mut buffer, at, "中");
                assert!(buffer.dirty());
                let snapshot = buffer.snapshot();
                let (cancel, progress) = go();
                let saved = snapshot.save(path, &Same(stamp.clone()), &cancel, &progress);
                let Saved {
                    stamp,
                    left,
                    foreign,
                } = saved.unwrap();
                assert!(left.is_none() && !foreign);
                assert_eq!(fs::read(path).unwrap(), want, "{label}");
                assert_eq!(progress.into_inner(), want.len() as u64);
                buffer.saved(&snapshot);
                assert!(!buffer.dirty());
                // The former content stays reachable, and can be saved again.
                assert!(buffer.undo().is_some() && buffer.dirty());
                let progress = AtomicU64::new(0);
                let again = buffer.snapshot();
                again
                    .save(path, &Same(stamp.clone()), &cancel, &progress)
                    .unwrap();
                assert_eq!(fs::read(path).unwrap(), data, "{label}");
            });
        }
    }

    #[test]
    fn a_failed_save_keeps_the_file_and_the_edits() {
        alone(b"one\ntwo\n", |path| {
            let (mut buffer, stamp) = open(path, "UTF-8");
            insert(&mut buffer, 4, &"x".repeat(1000));
            let snapshot = buffer.snapshot();
            let (cancel, progress) = go();
            for room in [0, 3, 4, 1003, 1007] {
                let error = snapshot.write(&mut Full(room), &cancel, &progress);
                assert!(
                    matches!(error, Err(SaveError::Io(e)) if e.kind() == io::ErrorKind::StorageFull)
                );
            }
            let stop = AtomicBool::new(true);
            assert!(
                snapshot
                    .save(path, &Same(stamp.clone()), &stop, &progress)
                    .is_err()
            );
            assert_eq!(fs::read(path).unwrap(), b"one\ntwo\n");
            // Another program replaced the file, or took it away.
            let theirs = path.with_file_name("theirs");
            fs::write(&theirs, b"theirs").unwrap();
            fs::rename(theirs, path).unwrap();
            let changed = snapshot.save(path, &Same(stamp.clone()), &cancel, &progress);
            assert!(matches!(changed, Err(SaveError::Changed)));
            assert_eq!(fs::read(path).unwrap(), b"theirs");
            fs::remove_file(path).unwrap();
            let gone = snapshot.save(path, &Same(stamp.clone()), &cancel, &progress);
            assert!(matches!(gone, Err(SaveError::Changed)) && !path.exists());
            assert!(buffer.dirty());
        });
    }

    #[test]
    fn another_file_of_the_same_size_and_time_is_not_replaced() {
        alone(b"mine", |path| {
            let (mut buffer, stamp) = open(path, "UTF-8");
            insert(&mut buffer, 4, "!");
            let (cancel, progress) = go();
            let other = path.with_file_name("other");
            fs::write(&other, b"them").unwrap();
            let time = path.metadata().unwrap().modified().unwrap();
            let file = File::options().write(true).open(&other).unwrap();
            file.set_modified(time).unwrap();
            drop(file);
            fs::rename(other, path).unwrap();
            assert_eq!(path.metadata().unwrap().modified().unwrap(), time);
            let saved = buffer
                .snapshot()
                .save(path, &Same(stamp), &cancel, &progress);
            assert!(matches!(saved, Err(SaveError::Changed)));
            assert_eq!(fs::read(path).unwrap(), b"them");
        });
    }

    /// Nothing can stop a writer between the last look and the swap.
    #[test]
    fn a_version_written_just_before_the_swap_is_kept() {
        alone(b"theirs", |path| {
            let (_, stamp) = open(path, "UTF-8");
            let older = Stamp { bytes: 3, ..stamp };
            assert!(!retire(path, Some(&older)) && path.exists());
            assert!(retire(path, Some(&stamp)) && !path.exists());
            // The platform kept no former version.
            assert!(retire(path, Some(&stamp)));
            fs::write(path, b"agreed to replace").unwrap();
            assert!(retire(path, None) && !path.exists());
        });
    }

    #[test]
    fn a_file_replaced_during_the_save_is_kept() {
        alone(b"one", |path| {
            let (mut buffer, stamp) = open(path, "UTF-8");
            insert(&mut buffer, 3, &"x".repeat(32 << 20));
            let snapshot = buffer.snapshot();
            let (cancel, progress) = go();
            let theirs = path.with_file_name("theirs");
            fs::write(&theirs, b"theirs").unwrap();
            let saved = std::thread::scope(|scope| {
                let save =
                    scope.spawn(|| snapshot.save(path, &Same(stamp.clone()), &cancel, &progress));
                while progress.load(Ordering::Relaxed) == 0 && !save.is_finished() {
                    std::thread::yield_now();
                }
                fs::rename(theirs, path).unwrap();
                save.join().unwrap()
            });
            assert!(progress.load(Ordering::Relaxed) > 0);
            assert!(matches!(saved, Err(SaveError::Changed)));
            assert_eq!(fs::read(path).unwrap(), b"theirs");
        });
    }

    #[test]
    fn a_new_name_taken_during_the_save_is_not_replaced() {
        alone(b"one", |path| {
            let (mut buffer, _) = open(path, "UTF-8");
            insert(&mut buffer, 3, &"x".repeat(32 << 20));
            let snapshot = buffer.snapshot();
            let (cancel, progress) = go();
            let new = path.with_file_name("new");
            let saved = std::thread::scope(|scope| {
                let save = scope.spawn(|| snapshot.save(&new, &Free, &cancel, &progress));
                while progress.load(Ordering::Relaxed) == 0 && !save.is_finished() {
                    std::thread::yield_now();
                }
                fs::write(&new, b"theirs").unwrap();
                save.join().unwrap()
            });
            // Nobody was asked about this file, so trying again must not replace it.
            assert!(matches!(saved, Err(SaveError::Changed)), "{saved:?}");
            assert_eq!(fs::read(&new).unwrap(), b"theirs");
        });
    }

    #[cfg(unix)]
    use std::os::unix::fs::symlink;
    #[cfg(windows)]
    use std::os::windows::fs::symlink_file as symlink;

    #[test]
    #[cfg_attr(windows, ignore = "creating a link needs a special right")]
    fn a_link_that_just_came_to_this_name_is_new_here() {
        use std::time::Duration;
        alone(b"never seen", |path| {
            let link = path.with_file_name("link");
            // A disk may only know the time of the last tick.
            let pause = || std::thread::sleep(Duration::from_millis(50));
            pause();
            let start = Instant::now();
            pause();
            symlink(path, &link).unwrap();
            pause();
            assert!(Stamp::unless_new(path, start).unwrap().is_some());
            assert_eq!(Stamp::unless_new(&link, start).unwrap(), None);
            // One that was there before leads to a file that the reader meant.
            let known = Stamp::unless_new(&link, Instant::now()).unwrap();
            assert!(known.is_some());
        });
    }

    #[test]
    #[cfg_attr(windows, ignore = "creating a link needs a special right")]
    fn a_link_without_its_file_is_not_saved() {
        alone(b"one", |path| {
            let link = path.with_file_name("link");
            symlink(path, &link).unwrap();
            let (mut buffer, stamp) = open(&link, "UTF-8");
            insert(&mut buffer, 0, "new ");
            fs::remove_file(path).unwrap();
            let (cancel, progress) = go();
            let snapshot = buffer.snapshot();
            for expected in [Same(stamp), Free, Any] {
                let saved = snapshot.save(&link, &expected, &cancel, &progress);
                assert!(matches!(saved, Err(SaveError::Unlinked)), "{saved:?}");
            }
            assert!(link.is_symlink() && !path.exists());
        });
    }

    /// The page shows � for a character that is cut in half. What follows it
    /// must not turn into its other half on disk.
    #[test]
    fn a_cut_character_never_swallows_what_follows() {
        let long = [b"A".as_slice(), &b"\xb4\xfa".repeat(BLOCK), b"A\xb4\xfa"].concat();
        let cut = [&long, b"\xb8".as_slice()].concat();
        let n = long.len() as u64;
        for (label, data, range, text, fine) in [
            // Fixed columns cut the second character. Its next byte is a space.
            (
                "Big5",
                b"\xb4\xfa\xb8 \xa4\xa4\n".as_slice(),
                3..4,
                "",
                false,
            ),
            ("Big5", b"\xb4\xfa\xb8 \xa4\xa4\n", 3..3, "A", false),
            ("Big5", b"\xb4\xfa\xb8 \xa4\xa4\n", 3..3, "中", false),
            ("Big5", b"\xb4\xfa\xb8 \xa4\xa4\n", 3..3, "\n", true),
            ("Big5", b"\xb4\xfa\xb8 \xa4\xa4\n", 2..3, "", true),
            ("Big5", b"\xb4\xfa\xb8 \xa4\xa4\n", 4..4, "A", true),
            ("Big5", &long, n..n, "A", true),
            ("Big5", &cut, n + 1..n + 1, "A", false),
            ("GB18030", b"\xd6\xd0 \xd6", 4..4, "ABC", false),
            ("GB18030", b"a\x81", 2..2, "0", false),
            ("Shift_JIS", b"\x93\xfa \x93", 4..4, "ABC", false),
            ("UTF-16LE", b"\xff\xfea\0c", 3..3, "new", false),
            (
                "UTF-16LE",
                b"\xff\xfea\0\x3d\xd8b\0\x69\xdc",
                4..6,
                "",
                false,
            ),
            ("UTF-8", b"\xe4\xb8", 2..2, "ABC", true),
            ("UTF-8", b"\xe4\xb8A\xad", 2..3, "", false),
            // Two damaged characters in a row.
            ("UTF-8", b"\xe4\xf0\x9f\x91A\xa9B", 4..5, "", false),
            (
                "UTF-16LE",
                b"\xff\xfea\0\x3d\xd8\x3d\xd8b\0\x69\xdcc\0",
                6..8,
                "",
                false,
            ),
            // A digit could start a longer character, but nothing follows that does.
            ("GB18030", b"\xd6\xd0\xd6 \xd6\xd0\n", 3..3, "1", true),
            ("GB18030", b"\xd6\xd0\xd6 \xd6\xd0\n", 3..3, "12", true),
        ] {
            alone(data, |path| {
                let (mut buffer, stamp) = open(path, label);
                buffer.edit(range, text, Edit::Other, 0..0).unwrap();
                let (cancel, progress) = go();
                let saved = buffer
                    .snapshot()
                    .save(path, &Same(stamp.clone()), &cancel, &progress);
                if fine {
                    saved.unwrap();
                    let (again, _) = open(path, label);
                    let all = |b: &Buffer| b.text(0..b.len(), &cancel).unwrap();
                    assert!(all(&again) == all(&buffer), "{label} {text}");
                } else {
                    let refused = matches!(saved, Err(SaveError::Joined { line: 1 }));
                    assert!(refused, "{label} {text}: {saved:?}");
                    assert!(fs::read(path).unwrap() == data);
                }
            });
        }
    }

    #[test]
    fn characters_the_encoding_lacks_stop_the_save() {
        for (label, data, character) in [
            ("Big5", "中\r\n中文".to_owned(), '👩'),
            // The encoder would write a backslash without a word.
            ("Shift_JIS", "日本\r\n語".to_owned(), '¥'),
        ] {
            let encoding = Encoding::for_label(label.as_bytes()).unwrap();
            alone(&encoding.encode(&data).0, |path| {
                let (mut buffer, stamp) = open(path, label);
                let end = buffer.len();
                insert(&mut buffer, end, &format!("a\r\nb{character}"));
                let (cancel, progress) = go();
                let error = buffer
                    .snapshot()
                    .save(path, &Same(stamp.clone()), &cancel, &progress);
                let Err(SaveError::Unencodable {
                    line, character: c, ..
                }) = error
                else {
                    panic!("{error:?}");
                };
                assert_eq!((line, c), (3, character), "{label}");
                assert_eq!(fs::read(path).unwrap(), encoding.encode(&data).0);
                buffer.format = Format {
                    encoding: UTF_8,
                    bom: false,
                };
                buffer
                    .snapshot()
                    .save(path, &Same(stamp.clone()), &cancel, &progress)
                    .unwrap();
                let want = format!("{data}a\r\nb{character}");
                assert_eq!(fs::read_to_string(path).unwrap(), want, "{label}");
            });
        }
    }

    #[test]
    fn converting_refuses_damaged_text() {
        alone(b"ok\n\xa4\xa4\xff\n", |path| {
            let (mut buffer, stamp) = open(path, "Big5");
            buffer.format = Format {
                encoding: UTF_8,
                bom: true,
            };
            let (cancel, progress) = go();
            let error = buffer
                .snapshot()
                .save(path, &Same(stamp.clone()), &cancel, &progress);
            assert!(matches!(error, Err(SaveError::Damaged { .. })), "{error:?}");
            assert_eq!(fs::read(path).unwrap(), b"ok\n\xa4\xa4\xff\n");
        });
    }

    #[test]
    fn save_as_creates_a_file_and_leaves_the_first_one() {
        alone(b"one\n", |path| {
            let (mut buffer, _) = open(path, "UTF-8");
            insert(&mut buffer, 0, "new ");
            let other = path.with_file_name("other.txt");
            let (cancel, progress) = go();
            for _ in 0..2 {
                buffer
                    .snapshot()
                    .save(&other, &Any, &cancel, &progress)
                    .unwrap();
                assert_eq!(fs::read(&other).unwrap(), b"new one\n");
            }
            assert_eq!(fs::read(path).unwrap(), b"one\n");
            // Another program may take the name before the save looks at it.
            fs::write(&other, "theirs").unwrap();
            let taken = buffer.snapshot().save(&other, &Free, &cancel, &progress);
            assert!(matches!(taken, Err(SaveError::Changed)), "{taken:?}");
            assert_eq!(fs::read(&other).unwrap(), b"theirs");
        });
    }

    #[cfg(unix)]
    #[test]
    fn a_private_file_stays_private() {
        use std::os::unix::fs::PermissionsExt;
        alone(b"secret", |path| {
            fs::set_permissions(path, fs::Permissions::from_mode(0o600)).unwrap();
            let draft = draft(path.parent().unwrap(), Some(path)).unwrap();
            let mode = |path: &Path| path.metadata().unwrap().permissions().mode() & 0o7777;
            assert_eq!(mode(draft.path()), 0o600);
            // The rights changed while the content was being written.
            fs::set_permissions(path, fs::Permissions::from_mode(0o400)).unwrap();
            settle(draft.as_file(), path).unwrap();
            assert_eq!(mode(draft.path()), 0o400);
            drop(draft);
            fs::set_permissions(path, fs::Permissions::from_mode(0o600)).unwrap();
            let (mut buffer, stamp) = open(path, "UTF-8");
            insert(&mut buffer, 0, "x");
            let (cancel, progress) = go();
            buffer
                .snapshot()
                .save(path, &Same(stamp.clone()), &cancel, &progress)
                .unwrap();
            assert_eq!(mode(path), 0o600);
        });
    }

    #[test]
    fn edits_during_a_save_stay_unsaved() {
        alone(b"one\ntwo\n", |path| {
            let (mut buffer, stamp) = open(path, "UTF-8");
            insert(&mut buffer, 0, "1");
            let snapshot = buffer.snapshot();
            insert(&mut buffer, 0, "2");
            let (cancel, progress) = go();
            snapshot
                .save(path, &Same(stamp.clone()), &cancel, &progress)
                .unwrap();
            assert_eq!(fs::read(path).unwrap(), b"1one\ntwo\n");
            buffer.saved(&snapshot);
            assert!(buffer.dirty());
            buffer.undo();
            assert!(!buffer.dirty());
            // The saved state is out of reach once another edit replaces it.
            let snapshot = buffer.snapshot();
            buffer.undo();
            insert(&mut buffer, 0, "3");
            buffer.saved(&snapshot);
            assert!(buffer.dirty());
            buffer.undo();
            assert!(buffer.dirty());
        });
    }

    proptest! {
        #![proptest_config(ProptestConfig { failure_persistence: None, ..ProptestConfig::with_cases(192) })]

        /// Whatever is damaged: a save either reads as it was shown or refuses,
        /// and it refuses only what would read differently.
        #[test]
        fn a_save_reads_as_it_was_shown(
            label in select(vec!["UTF-8", "UTF-16LE", "UTF-16BE", "Big5", "GB18030", "Shift_JIS", "EUC-JP", "EUC-KR"]),
            data in vec(select(b"A0~ \n\x81\x84\x8f\x91\x9f\xa4\xa9\xb4\xd8\xdc\xe4\xf0\xfa".to_vec()), 0..16),
            edits in vec((any::<Index>(), any::<Index>(), select(vec!["", "A", "1", "12", "~", "\n", "中"])), 1..4),
        ) {
            let encoding = Encoding::for_label(label.as_bytes()).unwrap();
            alone(&data, |path| {
                let (mut buffer, stamp) = open(path, label);
                let (cancel, progress) = go();
                let all = |b: &Buffer| b.text(0..b.len(), &cancel).unwrap();
                for (from, to, text) in edits {
                    let mut ends = vec![0];
                    while let Some(at) = ends.last().copied().filter(|at| *at < buffer.len()) {
                        ends.push(buffer.step(at, true).unwrap());
                    }
                    let (from, to) = (*from.get(&ends), *to.get(&ends));
                    buffer.edit(from.min(to)..from.max(to), text, Edit::Other, 0..0).unwrap();
                }
                let shown = all(&buffer);
                let snapshot = buffer.snapshot();
                let mut plain = Vec::new();
                for piece in snapshot.pieces.iter() {
                    let range = piece.start as usize..(piece.start + piece.len) as usize;
                    if piece.added {
                        plain.extend_from_slice(&encode(&snapshot.added[range], encoding).unwrap());
                    } else {
                        plain.extend_from_slice(&data[range]);
                    }
                }
                let copy = path.with_file_name("plain");
                fs::write(&copy, &plain).unwrap();
                let same = all(&open(&copy, label).0) == shown;
                match snapshot.save(path, &Same(stamp.clone()), &cancel, &progress) {
                    Ok(_) => assert!(same && fs::read(path).unwrap() == plain, "{plain:x?} {shown:?}"),
                    Err(SaveError::Joined { .. }) => assert!(!same, "{plain:x?} {shown:?}"),
                    Err(e) => panic!("{e:?}"),
                }
            });
        }
    }
}
