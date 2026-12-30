//! What Stratapad remembers for the current user: preferences, open files and
//! former versions of saved files.
mod history;
pub use history::{History, Kept, Rules, Version};

use serde::{Deserialize, Serialize, de::DeserializeOwned};
use std::{
    fs, io,
    io::{
        ErrorKind::{InvalidData, NotADirectory, NotFound},
        Read, Write,
    },
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};
pub use stratapad_core::fold;

/// More than this is no list of open files any more.
const LIMIT: u64 = 8 << 20;
pub const RECENT: usize = 20;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    /// Open the files of the last time again.
    pub restore: bool,
    /// Keep the former version of a file that is saved.
    pub history: bool,
    /// Files, folders and name patterns without former versions.
    pub exclude: Vec<String>,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            restore: true,
            history: true,
            exclude: Vec::new(),
        }
    }
}

impl Settings {
    /// Keep nothing that either of two windows keeps out.
    pub fn stricter(mut self, other: Settings) -> Self {
        self.history &= other.history;
        let new = |rule: &String| !self.exclude.contains(rule);
        let more: Vec<_> = other.exclude.into_iter().filter(new).collect();
        self.exclude.extend(more);
        self
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Entry {
    pub path: PathBuf,
    /// The encoding that the reader chose.
    pub encoding: Option<String>,
    /// The first line on screen, or 0 at the end of the file.
    pub top: u64,
    pub left: usize,
    /// Line and column.
    pub caret: (u64, usize),
    pub marks: Vec<u64>,
    pub near: Option<Near>,
}

/// Where a line near the first one on screen starts, so that the page can be
/// shown before the lines are counted. It only holds for the same file.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Near {
    pub line: u64,
    pub at: u64,
    pub bytes: u64,
    pub modified: Option<SystemTime>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Session {
    pub tabs: Vec<Entry>,
    pub active: usize,
    /// The files that were opened last, the newest one first.
    pub recent: Vec<PathBuf>,
}

impl Session {
    pub fn opened(recent: &mut Vec<PathBuf>, path: &Path) {
        recent.retain(|p| fold(p) != fold(path));
        recent.insert(0, path.into());
        recent.truncate(RECENT);
    }
}

/// The folders of the current user. Nothing is written anywhere else.
#[derive(Clone, Debug)]
pub struct Store {
    pub config: PathBuf,
    pub data: PathBuf,
}

impl Store {
    pub fn user() -> Option<Self> {
        let dirs = directories::ProjectDirs::from("", "", "Stratapad")?;
        Some(Self {
            config: dirs.config_dir().into(),
            data: dirs.data_local_dir().into(),
        })
    }

    /// Return the defaults and why, if the file cannot be used. No versions are
    /// kept then, because the reader may have turned them off or excluded files.
    /// This lasts until settings are saved again.
    pub fn settings(&self) -> (Settings, Option<io::Error>) {
        let error = match self.saved_settings() {
            Ok(settings) => return (settings.unwrap_or_default(), None),
            Err(e) => e,
        };
        let settings = Settings {
            history: false,
            ..Settings::default()
        };
        (settings, Some(error))
    }

    /// Return an empty session and why, if the file cannot be used. It may only
    /// be replaced after `InvalidData`, because then a copy of it was kept. Call
    /// this only while holding the lock.
    pub fn session(&self) -> (Session, Option<io::Error>) {
        let path = self.data.join("session.json");
        match load(&path) {
            Ok(session) => (session.unwrap_or_default(), None),
            Err(e) => (Session::default(), Some(set_aside(&path, e))),
        }
    }

    /// What somebody chose, or nothing if there is no file.
    pub fn saved_settings(&self) -> io::Result<Option<Settings>> {
        load(&self.config.join("settings.json"))
    }

    pub fn save_settings(&self, settings: &Settings) -> io::Result<()> {
        save(&self.config.join("settings.json"), settings)
    }

    /// Change what is saved now, which another window may have written. If that
    /// is damaged or gone, `before` has to do. A damaged file is kept as a copy.
    /// What cannot be read is not replaced, because it may be fine next time.
    pub fn change_settings(
        &self,
        before: Settings,
        change: impl FnOnce(&mut Settings),
    ) -> io::Result<()> {
        fs::create_dir_all(&self.config)?;
        let mut options = fs::OpenOptions::new();
        let options = options.create(true).truncate(false).write(true);
        let lock = options.open(self.config.join("settings.lock"))?;
        lock.lock()?;
        let path = self.config.join("settings.json");
        let saved = load(&path).or_else(|e| match set_aside(&path, e) {
            e if e.kind() == InvalidData => Ok(None),
            e => Err(e),
        })?;
        let mut settings = saved.unwrap_or(before);
        change(&mut settings);
        self.save_settings(&settings)
    }

    /// Whether there are settings that cannot be used.
    pub fn settings_stuck(&self) -> bool {
        self.saved_settings().is_err()
    }

    pub fn save_session(&self, session: &Session) -> io::Result<()> {
        // JSON has no way to write a name that is not Unicode.
        let mut session = session.clone();
        // Nor is there one for a time before 1970.
        let writable = |near: &Near| near.modified.is_none_or(|time| time >= UNIX_EPOCH);
        for tab in &mut session.tabs {
            tab.near = tab.near.take().filter(writable);
        }
        let active = session.active;
        let before = session.tabs.iter().take(active);
        session.active -= before.filter(|t| t.path.to_str().is_none()).count();
        session.tabs.retain(|t| t.path.to_str().is_some());
        session.recent.retain(|p| p.to_str().is_some());
        save(&self.data.join("session.json"), &session)
    }

    pub fn history(&self) -> History {
        History::new(self.data.join("history"))
    }

    /// Only the first window of a user restores and keeps the open files. The
    /// lock lasts as long as the returned file.
    pub fn lock(&self) -> io::Result<Option<fs::File>> {
        fs::create_dir_all(&self.data)?;
        let mut options = fs::OpenOptions::new();
        let options = options.create(true).truncate(false).write(true);
        let file = options.open(self.data.join("session.lock"))?;
        match file.try_lock() {
            Ok(()) => Ok(Some(file)),
            Err(fs::TryLockError::WouldBlock) => Ok(None),
            Err(fs::TryLockError::Error(e)) => Err(e),
        }
    }
}

/// Return nothing if there is no file, and `InvalidData` if it is damaged.
fn load<T: DeserializeOwned>(path: &Path) -> io::Result<Option<T>> {
    let mut data = Vec::new();
    match fs::File::open(path) {
        Ok(file) => file.take(LIMIT).read_to_end(&mut data)?,
        // A file in place of the folder holds nothing either.
        Err(e) if matches!(e.kind(), NotFound | NotADirectory) => return Ok(None),
        Err(e) => return Err(e),
    };
    let value = serde_json::from_slice(&data);
    value.map(Some).map_err(|e| io::Error::new(InvalidData, e))
}

/// Copy a damaged file, because the next save replaces it. It stays in place
/// until then, so that nobody takes it for one that never was. Return why it
/// may not be replaced, or else the error that told of the damage.
fn set_aside(path: &Path, error: io::Error) -> io::Error {
    if error.kind() != InvalidData {
        return error;
    }
    match fs::copy(path, path.with_extension("bad")) {
        Ok(_) => error,
        Err(e) => io::Error::other(format!("cannot copy {}: {e}", path.display())),
    }
}

fn save(path: &Path, value: &impl Serialize) -> io::Result<()> {
    let dir = path.parent().unwrap_or(Path::new(""));
    fs::create_dir_all(dir)?;
    let mut file = tempfile::NamedTempFile::new_in(dir)?;
    file.write_all(&serde_json::to_vec_pretty(value)?)?;
    file.as_file().sync_all()?;
    file.persist(path).map_err(|e| e.error)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn store() -> (tempfile::TempDir, Store) {
        let dir = tempfile::tempdir().unwrap();
        let store = Store {
            config: dir.path().join("config"),
            data: dir.path().join("data"),
        };
        (dir, store)
    }

    #[test]
    fn what_was_open_comes_back() {
        let (_dir, store) = store();
        assert_eq!(store.session().0, Session::default());
        assert_eq!(store.settings().0, Settings::default());
        let session = Session {
            tabs: vec![Entry {
                path: "資料/a.log".into(),
                encoding: Some("Big5".into()),
                top: 12,
                left: 3,
                caret: (14, 2),
                marks: vec![2, 9],
                near: Some(Near {
                    line: 1,
                    at: 3,
                    bytes: 99,
                    modified: Some(SystemTime::now()),
                }),
            }],
            active: 0,
            recent: vec!["資料/a.log".into()],
        };
        store.save_session(&session).unwrap();
        assert_eq!(store.session().0, session);
        let settings = Settings {
            restore: false,
            history: false,
            exclude: vec!["*.tmp".into()],
        };
        store.save_settings(&settings).unwrap();
        assert_eq!(store.settings().0, settings);
        // A later version may add or drop fields.
        let path = store.config.join("settings.json");
        fs::write(&path, r#"{"restore": false, "later": 1}"#).unwrap();
        let (settings, error) = store.settings();
        assert!(!settings.restore && settings.history && error.is_none());
    }

    #[test]
    fn a_file_from_before_1970_does_not_stop_the_session() {
        let (_dir, store) = store();
        let old = UNIX_EPOCH - std::time::Duration::from_secs(1);
        let tab = |modified| Entry {
            path: "a.log".into(),
            near: Some(Near {
                line: 1,
                at: 3,
                bytes: 99,
                modified: Some(modified),
            }),
            ..Entry::default()
        };
        let session = Session {
            tabs: vec![tab(old), tab(SystemTime::now())],
            ..Session::default()
        };
        store.save_session(&session).unwrap();
        let tabs = store.session().0.tabs;
        assert!(tabs[0].near.is_none() && tabs[1] == session.tabs[1]);
    }

    #[test]
    fn a_damaged_file_is_set_aside() {
        let (_dir, store) = store();
        fs::create_dir_all(&store.data).unwrap();
        let path = store.data.join("session.json");
        fs::write(&path, "{\"tabs\": [").unwrap();
        let (session, error) = store.session();
        assert!(session.tabs.is_empty() && error.is_some());
        assert!(path.with_extension("bad").exists());
    }

    #[test]
    fn unreadable_settings_keep_no_versions_until_new_ones_are_saved() {
        let (_dir, store) = store();
        fs::create_dir_all(&store.config).unwrap();
        fs::write(store.config.join("settings.json"), "{\"history\": fal").unwrap();
        // The next start does not know the reader's choice either.
        for _ in 0..2 {
            let (settings, error) = store.settings();
            assert!(!settings.history && error.is_some());
        }
        store.save_settings(&Settings::default()).unwrap();
        let (settings, error) = store.settings();
        assert!(settings.history && error.is_none());
    }

    #[test]
    fn damaged_settings_stay_until_a_change_replaces_them() {
        let (_dir, store) = store();
        let path = store.config.join("settings.json");
        fs::create_dir_all(&store.config).unwrap();
        fs::write(&path, "{\"history\": fal").unwrap();
        // Another window could be writing new ones right now, so looking at
        // them moves nothing.
        assert!(store.settings().1.is_some());
        assert_eq!(fs::read_to_string(&path).unwrap(), "{\"history\": fal");
        let change = |now: &mut Settings| now.restore = false;
        store.change_settings(Settings::default(), change).unwrap();
        let kept = fs::read_to_string(path.with_extension("bad")).unwrap();
        assert_eq!(kept, "{\"history\": fal");
        let (settings, error) = store.settings();
        assert!(error.is_none() && !settings.restore);
    }

    #[test]
    fn a_change_after_the_file_is_gone_keeps_what_was_known() {
        let (_dir, store) = store();
        let before = Settings {
            history: false,
            exclude: vec!["*.sql".into()],
            ..Settings::default()
        };
        store.save_settings(&before).unwrap();
        assert_eq!(store.saved_settings().unwrap(), Some(before.clone()));
        fs::remove_dir_all(&store.config).unwrap();
        assert_eq!(store.saved_settings().unwrap(), None);
        let change = |now: &mut Settings| now.restore = false;
        store.change_settings(before, change).unwrap();
        let (settings, error) = store.settings();
        assert!(error.is_none() && !settings.restore && !settings.history);
        assert_eq!(settings.exclude, ["*.sql"]);
    }

    #[test]
    fn settings_that_cannot_be_set_aside_are_not_replaced() {
        let (_dir, store) = store();
        let path = store.config.join("settings.json");
        // Nothing can take the name of a folder with something in it.
        fs::create_dir_all(path.with_extension("bad").join("in the way")).unwrap();
        fs::write(&path, "{\"exclude\": [\"*.one\"").unwrap();
        let change = |now: &mut Settings| now.history = true;
        assert!(store.change_settings(Settings::default(), change).is_err());
        let kept = fs::read_to_string(&path).unwrap();
        assert_eq!(kept, "{\"exclude\": [\"*.one\"");
    }

    #[test]
    fn a_folder_that_cannot_be_written_is_reported() {
        let (_dir, store) = store();
        fs::write(&store.data, "a file in the way").unwrap();
        assert!(store.save_session(&Session::default()).is_err());
        assert!(store.lock().is_err());
        assert!(store.session().0.tabs.is_empty());
    }

    #[test]
    fn only_one_window_keeps_the_session() {
        let (_dir, store) = store();
        let first = store.lock().unwrap();
        assert!(first.is_some());
        assert!(store.lock().unwrap().is_none());
        drop(first);
        assert!(store.lock().unwrap().is_some());
    }

    #[test]
    fn recent_files_are_unique_and_few() {
        let mut recent = Vec::new();
        for n in (0..30).chain([25]) {
            Session::opened(&mut recent, Path::new(&format!("{n}")));
        }
        assert_eq!(recent.len(), RECENT);
        assert_eq!(recent[..3], ["25", "29", "28"].map(PathBuf::from));
    }
}
