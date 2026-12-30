//! Former versions of saved files, copied before a save replaces them.
use crate::fold;
use serde::{Deserialize, Serialize};
use std::{
    fs, io,
    io::{Read, Seek, Write},
    path::{Component, Path, PathBuf},
    sync::{Arc, Mutex, PoisonError},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use stratapad_core::{FileSource, SaveError, Snapshot};

const DAYS: u64 = 30;
const VERSIONS: usize = 50;
pub const FILE_LIMIT: u64 = 10 << 20;
const TOTAL: u64 = 1 << 30;
const ORIGIN: &str = "origin.json";
/// How long to rely on where a link led.
const LEADS: Duration = Duration::from_secs(60);
const DRAFT: &str = ".draft-";
/// In milliseconds.
const DAY: u64 = 86_400_000;

/// Names and folders that usually hold secrets.
const SECRET: [&str; 20] = [
    ".env",
    ".env.*",
    "*.env",
    "*.pem",
    "*.key",
    "*.pfx",
    "*.p12",
    "*.kdbx",
    "*.jks",
    "*.ppk",
    "id_rsa*",
    "id_dsa*",
    "id_ecdsa*",
    "id_ed25519*",
    ".npmrc",
    ".netrc",
    "_netrc",
    ".pgpass",
    "*credentials*",
    "secrets.*",
];
const SECRET_FOLDERS: [&str; 4] = [".ssh", ".aws", ".gnupg", ".azure"];

/// How the first line of a private key ends. The longest one is the last.
const KEYS: [&[u8]; 2] = [b"PRIVATE KEY-----", b"PRIVATE KEY BLOCK-----"];

/// One spelling for each place, however the path is written.
fn plain(path: &Path) -> String {
    let mut plain = PathBuf::new();
    for part in path.components() {
        match part {
            Component::CurDir => {}
            Component::ParentDir => {
                plain.pop();
            }
            part => plain.push(part),
        }
    }
    fold(&plain)
}

/// Where the part of a rule before the first `*` really is.
fn resolved(rule: &Path) -> Option<PathBuf> {
    let star = |p: &&Path| !p.to_string_lossy().contains('*');
    let fixed = rule.ancestors().find(star)?;
    let real = fixed.canonicalize().ok()?;
    Some(real.join(rule.strip_prefix(fixed).ok()?))
}

/// Which files never get a former version.
#[derive(Debug, Default)]
pub struct Rules {
    names: Vec<String>,
    places: Vec<PathBuf>,
    /// The places, and where links or mapped drives among them led a moment
    /// ago. Asking a disk that is out of reach can take long.
    patterns: Mutex<Option<(Instant, Arc<Vec<String>>)>>,
}

impl Rules {
    /// Whole paths of files or folders, and names. Both can have a `*`.
    pub fn new(exclude: Vec<String>) -> Self {
        let place = |rule: &String| Path::new(rule).is_absolute();
        let (places, names): (Vec<_>, _) = exclude.into_iter().partition(place);
        Self {
            names: names.iter().map(|name| name.to_lowercase()).collect(),
            places: places.into_iter().map(PathBuf::from).collect(),
            patterns: Mutex::default(),
        }
    }

    pub fn excluded(&self, path: &Path) -> bool {
        let name = |p: &Path| p.file_name().map(|n| n.to_string_lossy().to_lowercase());
        let own = name(path).unwrap_or_default();
        if SECRET.iter().any(|rule| matches(rule, &own)) {
            return true;
        }
        let mut folders = path.ancestors().skip(1).filter_map(name);
        if folders.any(|name| SECRET_FOLDERS.contains(&name.as_str())) {
            return true;
        }
        if self.names.iter().any(|rule| matches(rule, &own)) {
            return true;
        }
        let patterns = self.patterns();
        let path = PathBuf::from(plain(path));
        let mut places = path.ancestors().map(Path::to_string_lossy);
        places.any(|place| patterns.iter().any(|rule| matches(rule, &place)))
    }

    fn patterns(&self) -> Arc<Vec<String>> {
        let known = || self.patterns.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some((since, patterns)) = &*known()
            && since.elapsed() < LEADS
        {
            return patterns.clone();
        }
        // No other save has to wait while this one asks a slow disk.
        let real = self.places.iter().filter_map(|place| resolved(place));
        let all = self.places.iter().cloned().chain(real);
        let all = Arc::new(all.map(|place| plain(&place)).collect());
        *known() = Some((Instant::now(), Arc::clone(&all)));
        all
    }
}

/// Whether `name` fits a pattern in which `*` stands for any text.
fn matches(pattern: &str, name: &str) -> bool {
    let Some((first, rest)) = pattern.split_once('*') else {
        return pattern == name;
    };
    let Some(mut name) = name.strip_prefix(first) else {
        return false;
    };
    let mut parts = rest.split('*').peekable();
    while let Some(part) = parts.next() {
        if parts.peek().is_none() {
            return name.ends_with(part);
        }
        match name.find(part) {
            Some(at) => name = &name[at + part.len()..],
            None => return false,
        }
    }
    true
}

/// What became of a version that should be kept.
#[derive(Clone, Debug, PartialEq)]
pub enum Kept {
    Yes(PathBuf),
    /// A rule or its content keeps the file out of the history.
    Excluded,
    Binary,
    TooLarge,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Version {
    pub file: PathBuf,
    pub bytes: u64,
    /// When the text was written.
    pub written: SystemTime,
    /// When it was replaced, in milliseconds.
    kept: u64,
}

#[derive(Serialize, Deserialize)]
struct Origin {
    path: String,
}

#[derive(Clone, Debug)]
pub struct History {
    root: PathBuf,
}

fn millis(time: SystemTime) -> u64 {
    let since = time.duration_since(UNIX_EPOCH).unwrap_or_default();
    since.as_millis().try_into().unwrap_or(u64::MAX)
}

/// One name for a file, whichever way leads to it. The file can be gone, but not
/// its folder or what a link leads to.
fn real(path: &Path) -> Option<PathBuf> {
    let parent = || Some(path.parent()?.canonicalize().ok()?.join(path.file_name()?));
    let found = path.canonicalize().ok();
    found.or_else(|| (!path.is_symlink()).then(parent)?)
}

fn whole(path: &Path) -> PathBuf {
    let absolute = || std::path::absolute(path).unwrap_or_else(|_| path.into());
    real(path).unwrap_or_else(absolute)
}

impl History {
    pub fn new(root: PathBuf) -> Self {
        Self { root }
    }

    /// The folder for the versions of a file. FNV-1a gives the same name in
    /// every release, and `origin.json` tells two files with one name apart.
    fn folder(&self, path: &Path) -> (PathBuf, String) {
        let path = fold(path);
        let hash = path.bytes().fold(0xcbf2_9ce4_8422_2325_u64, |hash, byte| {
            (hash ^ u64::from(byte)).wrapping_mul(0x100_0000_01b3)
        });
        (self.root.join(format!("{hash:016x}")), path)
    }

    /// Copy the file as it is on disk now. Only with the right encoding does
    /// UTF-16 without a mark not look binary.
    pub fn keep(&self, path: &Path, rules: &Rules, encoding: Option<&str>) -> io::Result<Kept> {
        let whole = whole(path);
        if rules.excluded(path) || rules.excluded(&whole) {
            return Ok(Kept::Excluded);
        }
        let mut file = fs::File::open(&whole)?;
        let meta = file.metadata()?;
        if meta.len() > FILE_LIMIT {
            return Ok(Kept::TooLarge);
        }
        // Look before any of it is written, because nobody may be there to
        // remove a copy that was cut short.
        if secret(&mut file)? {
            return Ok(Kept::Excluded);
        }
        file.rewind()?;
        let mut draft = self.draft(&whole)?;
        // It may be growing.
        io::copy(&mut (&mut file).take(FILE_LIMIT + 1), &mut draft)?;
        if let Ok(modified) = meta.modified() {
            draft.as_file().set_modified(modified)?;
        }
        publish(draft, encoding)
    }

    /// Keep unsaved text as a version of the file at `path`.
    pub fn keep_text(
        &self,
        path: &Path,
        text: &Snapshot,
        rules: &Rules,
        encoding: Option<&str>,
    ) -> Result<Kept, SaveError> {
        let whole = whole(path);
        if rules.excluded(path) || rules.excluded(&whole) {
            return Ok(Kept::Excluded);
        }
        if text.bytes() > FILE_LIMIT {
            return Ok(Kept::TooLarge);
        }
        let mut keys = Keys::default();
        text.copy(&mut keys)?;
        if keys.found {
            return Ok(Kept::Excluded);
        }
        let mut draft = self.draft(&whole)?;
        text.copy(&mut draft)?;
        Ok(publish(draft, encoding)?)
    }

    fn draft(&self, path: &Path) -> io::Result<tempfile::NamedTempFile> {
        let (dir, path) = self.folder(path);
        fs::create_dir_all(&dir)?;
        let origin = dir.join(ORIGIN);
        match fs::File::open(&origin) {
            Ok(file) => {
                let found = serde_json::from_reader(file.take(1 << 20));
                if found.is_ok_and(|found: Origin| found.path != path) {
                    return Err(io::Error::other("two files share one history folder"));
                }
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                let mut file = unfinished(&dir)?;
                file.write_all(&serde_json::to_vec(&Origin { path })?)?;
                file.persist(origin).map_err(|e| e.error)?;
            }
            Err(e) => return Err(e),
        }
        unfinished(&dir)
    }

    /// The versions of a file, the newest one first. While its folder is out of
    /// reach there may be some under another name, which is not the same as none.
    pub fn versions(&self, path: &Path) -> io::Result<Vec<Version>> {
        let found = real(path);
        let known = found.is_some();
        let (dir, _) = self.folder(&found.unwrap_or_else(|| whole(path)));
        let versions = list(&dir)?;
        if versions.is_empty() && !known {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                "the folder of the file cannot be found",
            ));
        }
        Ok(versions)
    }

    /// Apply the limits on age, number and size.
    pub fn tidy(&self, now: SystemTime) -> io::Result<()> {
        self.tidy_to(now, TOTAL)
    }

    fn tidy_to(&self, now: SystemTime, total: u64) -> io::Result<()> {
        let folders = match fs::read_dir(&self.root) {
            Ok(folders) => folders,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
            Err(e) => return Err(e),
        };
        let oldest = millis(
            now.checked_sub(Duration::from_secs(DAYS * 86400))
                .unwrap_or(now),
        );
        let mut result = Ok(());
        let mut remove = |file: &Path| {
            let gone = fs::remove_file(file);
            if let Err(e) = gone
                && e.kind() != io::ErrorKind::NotFound
            {
                result = Err(e);
            }
        };
        let mut kept = Vec::new();
        for dir in folders.flatten().map(|entry| entry.path()) {
            drop_drafts(&dir, now);
            let versions = list(&dir).unwrap_or_default();
            if versions.is_empty() {
                drop_folder(&dir, now);
            }
            for (n, version) in versions.into_iter().enumerate() {
                if n >= VERSIONS || version.kept < oldest {
                    remove(&version.file);
                } else {
                    kept.push(version);
                }
            }
        }
        kept.sort_by_key(|version| std::cmp::Reverse(version.kept));
        let mut size = 0;
        for version in kept {
            size += version.bytes;
            if size > total {
                remove(&version.file);
            }
        }
        result
    }
}

/// A file that is no version yet. Its name tells when it was started, because
/// its date is that of the file it is copied from.
fn unfinished(dir: &Path) -> io::Result<tempfile::NamedTempFile> {
    let prefix = format!("{DRAFT}{}-", millis(SystemTime::now()));
    tempfile::Builder::new().prefix(&prefix).tempfile_in(dir)
}

/// Keep a finished copy, unless its content has to stay out. It counts as a
/// version once it has its final name.
fn publish(mut draft: tempfile::NamedTempFile, encoding: Option<&str>) -> io::Result<Kept> {
    if draft.as_file().metadata()?.len() > FILE_LIMIT {
        return Ok(Kept::TooLarge);
    }
    if secret(&mut fs::File::open(draft.path())?)? {
        return Ok(Kept::Excluded);
    }
    let known = |label| FileSource::open_as(draft.path(), label).is_ok_and(|text| !text.binary());
    if FileSource::open(draft.path())?.binary() && !encoding.is_some_and(known) {
        return Ok(Kept::Binary);
    }
    draft.as_file().sync_all()?;
    // The newest version has the highest number, even if the clock was ahead.
    let dir = draft.path().parent().unwrap_or(Path::new(""));
    let newest = list(dir)?.first().map_or(0, |version| version.kept);
    let mut name = millis(SystemTime::now()).max(newest.saturating_add(1));
    loop {
        let path = draft.path().with_file_name(name.to_string());
        match draft.persist_noclobber(&path) {
            Ok(_) => return Ok(Kept::Yes(path)),
            Err(e) if e.error.kind() == io::ErrorKind::AlreadyExists => draft = e.file,
            Err(e) => return Err(e.error),
        }
        name += 1;
    }
}

/// Looks for a private key in the text that is written to it.
#[derive(Default)]
struct Keys {
    text: Vec<u8>,
    found: bool,
}

impl Write for Keys {
    fn write(&mut self, block: &[u8]) -> io::Result<usize> {
        // Without its zero bytes, UTF-16 reads like ASCII here.
        self.text.extend(block.iter().filter(|byte| **byte != 0));
        let has = |key: &&[u8]| self.text.windows(key.len()).any(|part| part == *key);
        self.found |= KEYS.iter().any(has);
        // The next block can end what this one begins.
        let rest = self.text.len().saturating_sub(KEYS[1].len());
        self.text.drain(..rest);
        Ok(block.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// Whether a private key is anywhere in as much of the file as can be kept.
fn secret(file: &mut fs::File) -> io::Result<bool> {
    let mut keys = Keys::default();
    io::copy(&mut file.take(FILE_LIMIT + 1), &mut keys)?;
    Ok(keys.found)
}

fn list(dir: &Path) -> io::Result<Vec<Version>> {
    let entries = match fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e),
    };
    let version = |entry: fs::DirEntry| {
        let meta = entry.metadata().ok()?;
        Some(Version {
            kept: entry.file_name().to_str()?.parse().ok()?,
            file: entry.path(),
            bytes: meta.len(),
            written: meta.modified().ok()?,
        })
    };
    let mut versions: Vec<_> = entries.flatten().filter_map(version).collect();
    versions.sort_by_key(|version| std::cmp::Reverse(version.kept));
    Ok(versions)
}

/// Remove a folder without any version, unless it is new.
fn drop_folder(dir: &Path, now: SystemTime) {
    let origin = dir.join(ORIGIN);
    let since = fs::metadata(&origin).and_then(|meta| meta.modified());
    let old = |since: SystemTime| millis(now).saturating_sub(millis(since)) > DAY;
    if since.is_ok_and(old) && fs::read_dir(dir).is_ok_and(|all| all.count() == 1) {
        let _ = fs::remove_file(origin);
        let _ = fs::remove_dir(dir);
    }
}

/// Remove what an interrupted copy left behind.
fn drop_drafts(dir: &Path, now: SystemTime) {
    for entry in fs::read_dir(dir).into_iter().flatten().flatten() {
        let name = entry.file_name();
        let name = name.to_string_lossy();
        let started = name.strip_prefix(DRAFT).and_then(|rest| {
            let (started, _) = rest.split_once('-')?;
            started.parse::<u64>().ok()
        });
        if started.is_some_and(|started| millis(now).saturating_sub(started) > DAY) {
            let _ = fs::remove_file(entry.path());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn history() -> (tempfile::TempDir, History, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let history = History::new(dir.path().join("history"));
        let file = dir.path().join("測試.txt");
        (dir, history, file)
    }

    fn keep(history: &History, file: &Path, text: &str) -> PathBuf {
        fs::write(file, text).unwrap();
        match history.keep(file, &Rules::default(), None).unwrap() {
            Kept::Yes(version) => version,
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn versions_are_kept_byte_by_byte_and_listed_newest_first() {
        let (_dir, history, file) = history();
        assert!(history.versions(&file).unwrap().is_empty());
        for text in ["one\r\n", "two", ""] {
            keep(&history, &file, text);
        }
        let read = |v: &Version| fs::read_to_string(&v.file).unwrap();
        let versions = history.versions(&file).unwrap();
        assert_eq!(
            versions.iter().map(read).collect::<Vec<_>>(),
            ["", "two", "one\r\n"]
        );
        // The file can be gone by now.
        fs::remove_file(&file).unwrap();
        assert_eq!(history.versions(&file).unwrap(), versions);
        assert!(history.keep(&file, &Rules::default(), None).is_err());
        let other = file.with_file_name("other.txt");
        assert!(history.versions(&other).unwrap().is_empty());
    }

    #[test]
    fn a_file_whose_folder_is_gone_is_not_said_to_have_no_versions() {
        let (_dir, history, file) = history();
        let folder = file.parent().unwrap().canonicalize().unwrap();
        let lost = folder.join("gone").join("a.txt");
        let error = history.versions(&lost).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::NotFound);
        // A path that needs no resolving still leads to them.
        fs::create_dir(lost.parent().unwrap()).unwrap();
        keep(&history, &lost, "one");
        fs::remove_dir_all(lost.parent().unwrap()).unwrap();
        assert_eq!(history.versions(&lost).unwrap().len(), 1);
    }

    #[test]
    fn secrets_binary_and_large_files_stay_out() {
        let (_dir, history, file) = history();
        let none = Rules::default();
        fs::write(&file, b"a\0b").unwrap();
        assert_eq!(history.keep(&file, &none, None).unwrap(), Kept::Binary);
        let large = fs::File::create(&file).unwrap();
        large.set_len(FILE_LIMIT + 1).unwrap();
        drop(large);
        assert_eq!(history.keep(&file, &none, None).unwrap(), Kept::TooLarge);
        let secret = file.with_file_name(".env");
        fs::write(&secret, "KEY=1").unwrap();
        assert_eq!(history.keep(&secret, &none, None).unwrap(), Kept::Excluded);
        assert!(history.versions(&file).unwrap().is_empty());
    }

    #[test]
    fn a_private_key_anywhere_in_the_text_stays_out() {
        let (_dir, history, file) = history();
        let none = Rules::default();
        let wide =
            |text: &str| -> Vec<u8> { text.encode_utf16().flat_map(u16::to_le_bytes).collect() };
        for key in [
            "-----BEGIN RSA PRIVATE KEY-----",
            "-----BEGIN PGP PRIVATE KEY BLOCK-----",
        ] {
            // Across the edges of the blocks that are copied, too.
            for before in [0, 8180, 65_520, 200_000] {
                let text = format!("{}\n{key}\n", "a".repeat(before));
                let utf16 = [b"\xff\xfe".to_vec(), wide(&text)].concat();
                for bytes in [text.into_bytes(), utf16] {
                    fs::write(&file, bytes).unwrap();
                    assert_eq!(history.keep(&file, &none, None).unwrap(), Kept::Excluded);
                    let text = Snapshot::of(&FileSource::open(&file).unwrap());
                    let kept = history.keep_text(&file, &text, &none, None).unwrap();
                    assert_eq!(kept, Kept::Excluded, "{key} after {before}");
                }
            }
        }
        // A copy that is cut short could never be taken back.
        let (dir, _) = history.folder(&whole(&file));
        assert!(!dir.exists(), "no part of it was ever written");
        fs::write(&file, b"a\0b").unwrap();
        let text = Snapshot::of(&FileSource::open(&file).unwrap());
        assert_eq!(
            history.keep_text(&file, &text, &none, None).unwrap(),
            Kept::Binary
        );
        let names = fs::read_dir(dir).unwrap().flatten().map(|e| e.file_name());
        assert_eq!(names.collect::<Vec<_>>(), [ORIGIN], "no part of it is left");
        keep(&history, &file, "PRIVATE KEY is only a word here");
    }

    #[test]
    fn rules_name_files_folders_and_patterns() {
        let root = std::env::temp_dir().join("work");
        let folder = root.join("private").to_string_lossy().into_owned();
        let rules = Rules::new(vec![folder, "*.TMP".into(), "draft*.md".into()]);
        for (path, excluded) in [
            ("private/a.txt", true),
            ("private", true),
            ("private2/a.txt", false),
            ("a.tmp", true),
            ("draft-1.md", true),
            ("my draft.md", false),
            ("notes.txt", false),
            ("ID_RSA.pub", true),
            (".ssh/config", true),
            ("server.key", true),
            (".env.local", true),
            ("environment.txt", false),
        ] {
            assert_eq!(rules.excluded(&root.join(path)), excluded, "{path}");
        }
        // However a rule is spelled, it means the same place.
        let sep = std::path::MAIN_SEPARATOR;
        let root = root.to_string_lossy();
        for (rule, path, excluded) in [
            ("a/../b", "b/x.txt", true),
            ("./b/", "b/x.txt", true),
            ("b", "a/../b/x.txt", true),
            ("logs/*.log", "logs/a.log", true),
            ("logs/*.log", "logs/a.txt", false),
            ("cust*", "customer/deep/x.txt", true),
            ("cust*", "other/customer.txt", false),
        ] {
            let rules = Rules::new(vec![format!("{root}{sep}{rule}")]);
            let path = Path::new(&*root).join(path);
            assert_eq!(rules.excluded(&path), excluded, "{rule} {path:?}");
        }
        assert!(matches("a*b*c", "a1b2c") && matches("*", "") && matches("a*", "a"));
        assert!(!matches("a*bc*c", "abc") && !matches("*b", "a"));
    }

    #[test]
    fn utf_16_without_a_mark_is_text_for_who_knows_it() {
        let (_dir, history, file) = history();
        let rules = Rules::default();
        let bytes: Vec<u8> = "one\n".encode_utf16().flat_map(u16::to_le_bytes).collect();
        fs::write(&file, &bytes).unwrap();
        assert_eq!(history.keep(&file, &rules, None).unwrap(), Kept::Binary);
        let wide = Some("UTF-16LE");
        assert!(matches!(
            history.keep(&file, &rules, wide).unwrap(),
            Kept::Yes(_)
        ));
        let text = Snapshot::of(&FileSource::open_as(&file, "UTF-16LE").unwrap());
        let kept = history.keep_text(&file, &text, &rules, wide).unwrap();
        assert!(matches!(kept, Kept::Yes(_)));
        for version in history.versions(&file).unwrap() {
            assert_eq!(fs::read(version.file).unwrap(), bytes);
        }
        fs::write(&file, b"\0\0\0\0").unwrap();
        assert_eq!(history.keep(&file, &rules, wide).unwrap(), Kept::Binary);
    }

    #[test]
    fn old_and_surplus_versions_are_removed() {
        let (_dir, history, file) = history();
        let first = keep(&history, &file, "12345");
        let dir = first.parent().unwrap();
        let now = millis(SystemTime::now());
        for n in 0..60u64 {
            fs::write(dir.join((now + 1000 + n).to_string()), "12345").unwrap();
        }
        history.tidy(SystemTime::now()).unwrap();
        assert_eq!(history.versions(&file).unwrap().len(), VERSIONS);
        assert!(!first.exists(), "the oldest ones go first");
        // Another file shares the space.
        let other = file.with_file_name("other.txt");
        let last = keep(&history, &other, "12345");
        history.tidy_to(SystemTime::now(), 100).unwrap();
        assert_eq!(history.versions(&file).unwrap().len(), 20);
        assert!(!last.exists());
        let later = SystemTime::now() + Duration::from_secs((DAYS + 1) * 86400);
        history.tidy(later).unwrap();
        assert!(history.versions(&file).unwrap().is_empty());
    }

    #[test]
    fn a_clock_that_was_ahead_does_not_cost_the_newest_version() {
        let (_dir, history, file) = history();
        let first = keep(&history, &file, "0");
        let ahead = millis(SystemTime::now()) + 86_400_000;
        for n in 0..VERSIONS as u64 {
            fs::write(first.with_file_name((ahead + n).to_string()), "ahead").unwrap();
        }
        let last = keep(&history, &file, "last");
        history.tidy(SystemTime::now()).unwrap();
        assert!(last.exists(), "it was only just kept");
        assert_eq!(history.versions(&file).unwrap()[0].file, last);
    }

    #[test]
    fn nothing_stays_once_the_last_version_is_gone() {
        let (_dir, history, file) = history();
        let version = keep(&history, &file, "text");
        let dir = version.parent().unwrap();
        fs::remove_file(&version).unwrap();
        history.tidy(SystemTime::now()).unwrap();
        assert!(dir.exists(), "a version may be on its way");
        let later = SystemTime::now() + Duration::from_secs(2 * 86400);
        history.tidy(later).unwrap();
        assert!(!dir.exists());
    }

    #[test]
    fn only_a_copy_that_was_given_up_is_removed() {
        let (_dir, history, file) = history();
        let now = SystemTime::now();
        let draft = history.draft(&whole(&file)).unwrap();
        // The copy of an old file looks as old as the file.
        let old = now - Duration::from_secs(365 * 86400);
        draft.as_file().set_modified(old).unwrap();
        history.tidy(now).unwrap();
        assert!(draft.path().exists(), "it is being written");
        history.tidy(now + Duration::from_secs(2 * 86400)).unwrap();
        assert!(!draft.path().exists());
    }

    #[test]
    fn unsaved_text_becomes_a_version_too() {
        let (_dir, history, file) = history();
        fs::write(&file, "on disk").unwrap();
        let text = Snapshot::of(&FileSource::open(&file).unwrap());
        let none = Rules::default();
        assert!(matches!(
            history.keep_text(&file, &text, &none, None).unwrap(),
            Kept::Yes(_)
        ));
        let versions = history.versions(&file).unwrap();
        assert_eq!(fs::read(&versions[0].file).unwrap(), b"on disk");
        // Without a folder to write to, nothing is lost silently.
        let blocked = History::new(file.join("history"));
        assert!(blocked.keep(&file, &none, None).is_err());
        assert!(blocked.keep_text(&file, &text, &none, None).is_err());
    }
}
