//! Search in the files of a folder.
use super::*;
use ignore::{
    DirEntry, WalkBuilder, WalkState,
    overrides::{Override, OverrideBuilder},
};
use std::{
    path::{Path, PathBuf},
    sync::{Arc, atomic::AtomicUsize},
    time::SystemTime,
};
use stratapad_core::{FileSource, endings};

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

/// The names that somebody asked for, or any if there are none.
pub struct Names(Override);

impl Names {
    /// Patterns like `*.cs;*.log`. One that starts with `!` leaves files out, and
    /// one with a slash is about the path below the folder. The error holds the
    /// one that is wrong.
    pub fn new(folder: &Path, text: &str) -> Result<Self, String> {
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
            all.add(&glob).map_err(|_| part.trim().to_owned())?;
        }
        all.build().map(Self).map_err(|_| text.to_owned())
    }

    fn leaves_out(&self, entry: &DirEntry) -> bool {
        let folder = entry.file_type().is_some_and(|kind| kind.is_dir());
        self.0.matched(entry.path(), folder).is_ignore()
    }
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
    pub encoding: &'static str,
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
        let repository = folder.ancestors().find(|p| p.join(".git").exists());
        let inside = repository.is_some();
        // Leave one for the window.
        let cores = std::thread::available_parallelism().map_or(1, usize::from);
        let mut walk = WalkBuilder::new(folder);
        walk.threads(cores.saturating_sub(1).clamp(1, 8))
            .max_depth((!scope.deep).then_some(1))
            .hidden(false)
            .ignore(false)
            .git_ignore(scope.tracked)
            .git_exclude(scope.tracked)
            // Outside of a repository only the files below the folder count.
            .git_global(scope.tracked && inside)
            .parents(scope.tracked && inside)
            .require_git(inside)
            .current_dir(repository.unwrap_or(folder))
            .filter_entry(|entry| entry.depth() == 0 || entry.file_name() != ".git");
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
                if let Some(e) = entry.error().filter(|e| e.io_error().is_some()) {
                    each(Found::Failed(Failure::new(e.clone(), folder)));
                }
                if entry.depth() > 0 && scope.names.leaves_out(&entry) {
                    return WalkState::Skip;
                }
                if !entry.file_type().is_some_and(|kind| kind.is_file()) {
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
    /// text now.
    pub fn again(
        &self,
        source: &Arc<FileSource>,
        cancel: &AtomicBool,
    ) -> io::Result<Option<Matches>> {
        if source.binary() {
            return Ok(None);
        }
        let found = self.lines(source, cancel, &AtomicUsize::new(0))?;
        Ok(found.map(|found| found.0))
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
        if source.binary() {
            return one(&tally.binary);
        }
        // A log can go on while it is read.
        source.allow_growth(true);
        let Some((matches, lines)) = self.lines(&source, cancel, &tally.kept)? else {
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
            encoding: source.encoding().name(),
            bom: source.bom(),
            matches,
            lines,
        }))
    }

    /// The matches of a file along with the lines of their rows, or None if it
    /// turns out to be no text. `kept` counts the matches of all files.
    fn lines(
        &self,
        source: &Arc<FileSource>,
        cancel: &AtomicBool,
        kept: &AtomicUsize,
    ) -> io::Result<Option<(Matches, Lines)>> {
        let (mut matches, mut lines) = (Matches::default(), Vec::new());
        // The present line, where it starts, and the one of the last match.
        let (mut line, mut head, mut last) = (1, 0, 0);
        let (mut text, mut walk) = (true, self.walk(cancel));
        Snapshot::of(source).read(cancel, self.open, |chunk| {
            let end = chunk.range.end.min(chunk.text.len());
            if memchr::memchr(0, &chunk.text[chunk.range.start..end]).is_some() {
                text = false;
                return ControlFlow::Break(());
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
                if kept.fetch_add(1, Ordering::Relaxed) >= KEPT {
                    matches.count(start, len);
                } else if matches.push(start, len, last == place.0) {
                    lines.push(place);
                }
                last = place.0;
                true
            });
            matches.rough |= self.open && chunk.cut;
            if chunk.range.end <= chunk.text.len() {
                go(end);
            }
            ControlFlow::Continue(done)
        })?;
        Ok(text.then_some((matches, lines)))
    }
}

#[cfg(test)]
mod tests;
