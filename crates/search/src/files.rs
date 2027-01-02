//! Search in the files of a folder.
use super::*;
use ignore::{
    DirEntry, WalkBuilder, WalkState,
    overrides::{Override, OverrideBuilder},
};
use std::{
    borrow::Cow,
    path::{Path, PathBuf},
    sync::{Arc, atomic::AtomicUsize},
    time::SystemTime,
};
use stratapad_core::{Encoding, FileSource, endings};

mod rules;
use rules::Rules;

/// Which files to look into.
pub struct Scope {
    pub folder: PathBuf,
    pub names: Names,
    /// Also those in the folders below.
    pub deep: bool,
    /// Leave out what Git is told to ignore.
    pub tracked: bool,
    /// Leave out files with more bytes.
    pub most: Option<u64>,
}

/// How the system puts letters and their marks together (NFC), or `None` if it
/// cannot. A name can have them apart and still read the same.
pub type Compose = fn(&str) -> Option<String>;

/// The names that somebody asked for, or any if there are none.
pub struct Names(Override, Compose);

impl Names {
    /// Patterns like `*.cs;*.log`. One that starts with `!` leaves files out, and
    /// one with a slash is about the path below the folder. The error holds the
    /// one that is wrong.
    pub fn new(folder: &Path, text: &str, compose: Compose) -> Result<Self, String> {
        let mut all = OverrideBuilder::new(folder);
        all.case_insensitive(true).map_err(|e| e.to_string())?;
        // A comma can also be within braces.
        let mut depth = 0_usize;
        let parts = text.split(|c| {
            match c {
                '{' => depth += 1,
                '}' => depth = depth.saturating_sub(1),
                _ => {}
            }
            c == ';' || c == ',' && depth == 0
        });
        for part in parts {
            let mut glob = part.trim().replace('\\', "/");
            if let Some(rest) = glob.strip_prefix("./") {
                glob = rest.into();
            }
            if glob.ends_with('/') && !glob.starts_with('!') {
                glob.push_str("**");
            }
            if glob.starts_with('#') {
                glob.insert(0, '\\');
            }
            let glob = composed(&glob, compose);
            all.add(&glob).map_err(|_| part.trim().to_owned())?;
        }
        let all = all.build().map_err(|_| text.to_owned())?;
        Ok(Self(all, compose))
    }

    fn leaves_out(&self, entry: &DirEntry) -> bool {
        let folder = entry.file_type().is_some_and(|kind| kind.is_dir());
        let path = entry.path();
        let below = path.strip_prefix(self.0.path()).unwrap_or(path);
        let found = match below.to_str() {
            Some(name) => self.0.matched(composed(name, self.1).as_ref(), folder),
            None => self.0.matched(below, folder),
        };
        found.is_ignore()
    }
}

fn composed(text: &str, compose: Compose) -> Cow<'_, str> {
    let whole = (!text.is_ascii()).then(|| compose(text)).flatten();
    whole.map_or(text.into(), Cow::Owned)
}

/// The line of each row of matches, and where it starts.
type Lines = Vec<(u64, u64)>;

/// How far the search is.
#[derive(Default)]
pub struct Tally {
    /// Files whose text was looked at.
    pub files: AtomicU64,
    /// Files that are no text.
    pub binary: AtomicU64,
    /// Files with more bytes than wanted.
    pub large: AtomicU64,
    /// Matches in all files. Of these, `KEPT` are kept.
    pub matches: AtomicU64,
    /// Some files have a line that is too long for the pattern, see `Matches`.
    pub rough: AtomicBool,
    kept: AtomicUsize,
}

/// A file with matches. It is not read again until they are shown.
pub struct InFile {
    pub path: PathBuf,
    /// What tells later whether the file is still the same.
    pub bytes: u64,
    pub modified: Option<SystemTime>,
    pub encoding: &'static Encoding,
    /// The bytes of its mark, which come before the first position.
    pub bom: usize,
    pub matches: Matches,
    pub lines: Lines,
}

/// A file or folder that could not be read.
#[derive(Debug)]
pub struct Failure {
    pub path: PathBuf,
    pub error: io::Error,
}

pub enum Found {
    File(InFile),
    Failed(Failure),
}

impl Failure {
    fn new(error: ignore::Error, folder: &Path) -> Self {
        fn place(e: &ignore::Error) -> Option<&Path> {
            match e {
                ignore::Error::WithPath { path, .. } => Some(path),
                ignore::Error::WithDepth { err, .. }
                | ignore::Error::WithLineNumber { err, .. } => place(err),
                ignore::Error::Partial(all) => all.iter().find_map(place),
                _ => None,
            }
        }
        let path = place(&error).unwrap_or(folder).to_owned();
        let text = error.to_string();
        let error = error.into_io_error();
        Self {
            path,
            error: error.unwrap_or_else(|| io::Error::other(text)),
        }
    }
}

/// What a file takes of the room for matches. It gives that back unless it gets
/// into the list.
struct Room<'a> {
    all: &'a AtomicUsize,
    taken: usize,
    full: bool,
}

impl<'a> Room<'a> {
    fn new(all: &'a AtomicUsize) -> Self {
        Self {
            all,
            taken: 0,
            full: false,
        }
    }

    /// Return whether there is room for one more. Once there is none, the rest
    /// of the file only counts.
    fn take(&mut self) -> bool {
        let more = |n| (n < KEPT).then_some(n + 1);
        let order = Ordering::Relaxed;
        self.full = self.full || self.all.try_update(order, order, more).is_err();
        self.taken += usize::from(!self.full);
        !self.full
    }
}

impl Drop for Room<'_> {
    fn drop(&mut self) {
        self.all.fetch_sub(self.taken, Ordering::Relaxed);
    }
}

/// What came out of reading a file.
enum Read {
    Text(Matches, Lines),
    Binary,
    /// The text is in another encoding than the start of the file says.
    Other(&'static Encoding),
}

impl Query {
    /// Search the files of a folder on several threads. `each` gets a file as
    /// soon as it is done. Something that cannot be read stops nothing else.
    pub fn files(
        &self,
        scope: &Scope,
        cancel: &AtomicBool,
        tally: &Tally,
        each: impl Fn(Found) + Sync,
    ) -> io::Result<()> {
        let folder = scope.folder.as_path();
        if !folder.metadata()?.is_dir() {
            return Err(io::ErrorKind::NotADirectory.into());
        }
        // A walk does not follow links, not even the first one.
        let real = folder.is_symlink().then(|| folder.canonicalize());
        let real = real.transpose()?;
        let folder = real.as_deref().unwrap_or(folder);
        // The reader knows the folder by the name that leads to it.
        let named = |path: PathBuf| match path.strip_prefix(folder) {
            Ok(below) if real.is_some() => scope.folder.join(below),
            _ => path,
        };
        let each = |mut found| {
            let path = match &mut found {
                Found::File(file) => &mut file.path,
                Found::Failed(failure) => &mut failure.path,
            };
            *path = named(std::mem::take(path));
            each(found);
        };
        let rules = scope
            .tracked
            .then(|| Rules::above(folder, |failure| each(Found::Failed(failure))));
        // Leave one for the window.
        let cores = std::thread::available_parallelism().map_or(1, usize::from);
        let mut walk = WalkBuilder::new(folder);
        walk.threads(cores.saturating_sub(1).clamp(1, 8))
            .max_depth((!scope.deep).then_some(1))
            .standard_filters(false);
        walk.build_parallel().run(|| {
            Box::new(|entry| {
                if cancel.load(Ordering::Relaxed) {
                    return WalkState::Quit;
                }
                let entry = match entry {
                    Ok(entry) => entry,
                    Err(e) => {
                        each(Found::Failed(Failure::new(e, folder)));
                        return WalkState::Continue;
                    }
                };
                let (path, kind) = (entry.path(), entry.file_type());
                let below = kind.is_some_and(|kind| kind.is_dir());
                let ignored = || {
                    rules
                        .as_ref()
                        .is_some_and(|all| all.leave_out(path, below, cancel))
                };
                if entry.depth() > 0
                    && (entry.file_name() == ".git" || scope.names.leaves_out(&entry) || ignored())
                {
                    return WalkState::Skip;
                }
                let searched = below && (scope.deep || entry.depth() == 0);
                if let Some(rules) = rules.as_ref().filter(|_| searched) {
                    rules.enter(path, |failure| each(Found::Failed(failure)));
                }
                if !kind.is_some_and(|kind| kind.is_file()) {
                    return WalkState::Continue;
                }
                match self.in_file(&entry, scope.most, cancel, tally) {
                    Ok(Some(found)) => each(Found::File(found)),
                    Ok(None) => {}
                    Err(_) if cancel.load(Ordering::Relaxed) => return WalkState::Quit,
                    Err(error) => each(Found::Failed(Failure {
                        path: entry.into_path(),
                        error,
                    })),
                }
                WalkState::Continue
            })
        });
        Ok(())
    }

    /// The matches of a file that is not the same any more, or None if it is no
    /// text now. They come with its encoding.
    pub fn again(
        &self,
        source: &Arc<FileSource>,
        cancel: &AtomicBool,
    ) -> io::Result<Option<(Matches, &'static Encoding)>> {
        if source.binary() {
            return Ok(None);
        }
        let found = self.lines(source, cancel, &AtomicUsize::new(0))?;
        Ok(found.map(|(matches, _, encoding)| (matches, encoding)))
    }

    fn in_file(
        &self,
        entry: &DirEntry,
        most: Option<u64>,
        cancel: &AtomicBool,
        tally: &Tally,
    ) -> io::Result<Option<InFile>> {
        let one = |count: &AtomicU64| {
            count.fetch_add(1, Ordering::Relaxed);
            Ok(None)
        };
        if let Some(most) = most {
            let size = entry.metadata().map_err(|e| {
                let text = e.to_string();
                e.into_io_error().unwrap_or_else(|| io::Error::other(text))
            })?;
            if size.len() > most {
                return one(&tally.large);
            }
        }
        let source = FileSource::open(entry.path())?;
        // The folder can know an old size of a file that is being written.
        if most.is_some_and(|most| source.bytes() > most) {
            return one(&tally.large);
        }
        if source.binary() {
            return one(&tally.binary);
        }
        // A log can go on while it is read.
        source.allow_growth(true);
        let Some((matches, lines, encoding)) = self.lines(&source, cancel, &tally.kept)? else {
            return one(&tally.binary);
        };
        tally.files.fetch_add(1, Ordering::Relaxed);
        tally.rough.fetch_or(matches.rough(), Ordering::Relaxed);
        if matches.total() == 0 {
            return Ok(None);
        }
        tally.matches.fetch_add(matches.total(), Ordering::Relaxed);
        Ok(Some(InFile {
            path: entry.path().to_owned(),
            bytes: source.bytes(),
            modified: source.modified(),
            encoding,
            bom: source.bom(),
            matches,
            lines,
        }))
    }

    /// The matches of a file along with the lines of their rows and the encoding,
    /// or None if it turns out to be no text. `kept` counts the matches of all
    /// files.
    fn lines(
        &self,
        source: &Arc<FileSource>,
        cancel: &AtomicBool,
        kept: &AtomicUsize,
    ) -> io::Result<Option<(Matches, Lines, &'static Encoding)>> {
        let mut encoding = source.encoding();
        loop {
            let mut room = Room::new(kept);
            match self.read(source, encoding, cancel, &mut room)? {
                Read::Text(matches, lines) => {
                    room.taken = 0;
                    return Ok(Some((matches, lines, encoding)));
                }
                Read::Binary => return Ok(None),
                Read::Other(now) => encoding = now,
            }
        }
    }

    fn read(
        &self,
        source: &Arc<FileSource>,
        encoding: &'static Encoding,
        cancel: &AtomicBool,
        room: &mut Room,
    ) -> io::Result<Read> {
        let (mut matches, mut lines) = (Matches::default(), Vec::new());
        // The present line, where it starts, and the one of the last match.
        let (mut line, mut head, mut last) = (1, 0, 0);
        let mut walk = self.walk(cancel);
        let (mut binary, mut settled) = (false, None);
        Snapshot::of_as(source, encoding).read(cancel, self.open, |chunk| {
            let end = chunk.range.end.min(chunk.text.len());
            let part = &chunk.text[chunk.range.start..end];
            if memchr::memchr(0, part).is_some() {
                binary = true;
                return ControlFlow::Break(());
            }
            // The first damage can also be text in another encoding.
            if settled.is_none() && !chunk.decoded() && std::str::from_utf8(part).is_err() {
                let now = source.settled(cancel);
                let same = now.as_ref().is_ok_and(|now| *now == encoding);
                settled = Some(now);
                if !same {
                    return ControlFlow::Break(());
                }
            }
            let mut at = chunk.range.start;
            let mut go = |to: usize| {
                let mut ending = None;
                for end in endings(&chunk.text[at..to]) {
                    line += 1;
                    ending = Some(at + end);
                }
                if let Some(end) = ending {
                    head = chunk.offset(end);
                }
                at = to;
                (line, head)
            };
            let done = walk.scan(chunk, |m| {
                let (start, len) = (chunk.offset(m.start), length(chunk, &m));
                let place = go(m.start);
                if !room.take() {
                    matches.count(start, len);
                } else if matches.push(start, len, last == place.0) {
                    lines.push(place);
                }
                last = place.0;
                true
            });
            // The next part starts behind a match that goes on after this one.
            if chunk.text[end..done.max(end)].contains(&0) {
                binary = true;
                return ControlFlow::Break(());
            }
            matches.rough |= self.open && chunk.cut;
            if chunk.range.end <= chunk.text.len() {
                go(end);
            }
            ControlFlow::Continue(done)
        })?;
        Ok(match settled.transpose()? {
            Some(now) if now != encoding => Read::Other(now),
            _ if binary => Read::Binary,
            _ => Read::Text(matches, lines),
        })
    }
}

#[cfg(test)]
mod tests;
