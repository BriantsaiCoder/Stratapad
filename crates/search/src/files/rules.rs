//! What Git is told to ignore.
//!
//! The walk could read that by itself, but it goes wherever a link or a `.git` file
//! in the folder leads, also to another computer, and takes rules of any size.
use super::*;
use ignore::gitignore::{Gitignore, GitignoreBuilder};
use std::{collections::HashMap, fs::File, io::Read, sync::RwLock};

/// The most bytes of rules for one search. They can take a thousand times as much
/// memory while they are made ready.
const MOST: u64 = 512 << 10;

/// The rules that are kept in a folder, the first that matches counts.
struct Level {
    rules: Vec<Gitignore>,
    /// A repository starts here. It knows nothing of the rules above.
    top: bool,
}

pub(super) struct Rules {
    levels: RwLock<HashMap<PathBuf, Level>>,
    /// Those of the user for all repositories.
    global: Gitignore,
    left: AtomicU64,
}

impl Rules {
    /// The rules for a folder from those above it. They only count within a
    /// repository. The ones of the folder itself come with `enter`.
    pub fn above(folder: &Path, failed: impl Fn(Failure)) -> Self {
        let top = folder.ancestors().find(|p| repository(p).is_some());
        let global = top.map(|top| GitignoreBuilder::new(top).build_global().0);
        let rules = Self {
            levels: RwLock::default(),
            global: global.unwrap_or_else(Gitignore::empty),
            left: AtomicU64::new(MOST),
        };
        for path in folder.ancestors().skip(1) {
            if top.is_some_and(|top| path.starts_with(top)) {
                rules.enter(path, &failed);
            }
        }
        rules
    }

    /// Read the rules of a folder before anything in it is looked at.
    pub fn enter(&self, folder: &Path, failed: impl Fn(Failure)) {
        let kind = repository(folder);
        // A file leads to a folder elsewhere, which is not for this search to open.
        let exclude = kind.is_some_and(|kind| kind.is_dir()).then(|| {
            let info = folder.join(".git").join("info");
            let real = info.symlink_metadata().is_ok_and(|info| info.is_dir());
            real.then(|| info.join("exclude"))
        });
        let files = [Some(folder.join(".gitignore")), exclude.flatten()];
        let mut rules = Vec::new();
        for path in files.into_iter().flatten() {
            match self.read(folder, &path) {
                Ok(new) if new.is_empty() => {}
                Ok(new) => rules.push(new),
                Err(error) => failed(Failure { path, error }),
            }
        }
        let top = kind.is_some();
        if top || !rules.is_empty() {
            let mut levels = self.levels.write().unwrap_or_else(|e| e.into_inner());
            levels.insert(folder.into(), Level { rules, top });
        }
    }

    fn read(&self, folder: &Path, path: &Path) -> io::Result<Gitignore> {
        // Git follows no link here either.
        if !path.symlink_metadata().is_ok_and(|file| file.is_file()) {
            return Ok(Gitignore::empty());
        }
        let mut text = Vec::new();
        File::open(path)?.take(MOST + 1).read_to_end(&mut text)?;
        let order = Ordering::Relaxed;
        // Even the smallest file takes some room.
        let size = text.len().max(16) as u64;
        let less = |left: u64| left.checked_sub(size);
        let too_many = |_| io::Error::from(io::ErrorKind::FileTooLarge);
        self.left.try_update(order, order, less).map_err(too_many)?;
        let mut rules = GitignoreBuilder::new(folder);
        let text = String::from_utf8_lossy(&text);
        for line in text.trim_start_matches('\u{feff}').lines() {
            // One that is written wrong hides nothing.
            let _ = rules.add_line(None, line);
        }
        rules
            .build()
            .map_err(|_| io::ErrorKind::FileTooLarge.into())
    }

    pub fn leave_out(&self, path: &Path, folder: bool) -> bool {
        let levels = self.levels.read().unwrap_or_else(|e| e.into_inner());
        for level in path.ancestors().skip(1).filter_map(|p| levels.get(p)) {
            for rules in &level.rules {
                let found = rules.matched(path, folder);
                if !found.is_none() {
                    return found.is_ignore();
                }
            }
            if level.top {
                break;
            }
        }
        self.global.matched(path, folder).is_ignore()
    }
}

/// What marks a folder as a repository, if anything does.
fn repository(folder: &Path) -> Option<std::fs::FileType> {
    let mark = folder.join(".git").symlink_metadata();
    mark.ok().map(|mark| mark.file_type())
}
