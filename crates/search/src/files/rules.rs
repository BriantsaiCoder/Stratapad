//! What Git is told to ignore.
//!
//! The walk could do that by itself, but it goes wherever a link or a `.git` file in
//! the folder leads, also to another computer. It also keeps several megabytes for
//! each rule, so that a small file can use up the memory. Here a rule takes little
//! more than its text.
use super::*;
use std::{collections::HashMap, fs::File, io::Read as _, sync::RwLock};

/// The most bytes of a file with rules.
const MOST: u64 = 1 << 20;
/// The most bytes to keep of all rules.
const KEPT: usize = 16 << 20;

/// A pattern, by its place in the text.
struct Rule {
    start: u32,
    end: u32,
    /// What matches is not ignored.
    not: bool,
    /// It is about folders only.
    folder: bool,
    /// It is about the name alone, in all folders below.
    name: bool,
}

#[derive(Default)]
struct List {
    text: Vec<u8>,
    rules: Vec<Rule>,
}

/// The rules that are kept in a folder.
pub(super) struct Level {
    /// The first one with an answer counts.
    lists: Vec<List>,
    /// A repository starts here. It knows nothing of the rules above.
    top: bool,
}

pub(super) struct Rules {
    /// What was read of late, and its size. The rest is read again when needed.
    levels: RwLock<(HashMap<PathBuf, Arc<Level>>, usize)>,
    /// Those of the user for all repositories.
    global: List,
    /// The folder above which nothing counts.
    end: PathBuf,
}

impl Rules {
    /// The rules for a folder from those above it. They only count within a
    /// repository.
    pub fn above(folder: &Path, failed: impl Fn(Failure)) -> Self {
        let top = folder.ancestors().find(|p| repository(p).is_some());
        let end = top.unwrap_or(folder);
        let mut global = List::default();
        let path = top.and_then(|_| ignore::gitignore::gitconfig_excludes_path());
        if let Some(path) = path.filter(|path| path.is_file()) {
            match List::read(&path) {
                Ok(list) => global = list,
                Err(error) => failed(Failure { path, error }),
            }
        }
        let rules = Self {
            levels: RwLock::default(),
            global,
            end: end.into(),
        };
        let above = folder.ancestors().skip(1);
        for path in above.take_while(|path| path.starts_with(end)) {
            rules.enter(path, &failed);
        }
        rules
    }

    /// Read the rules of a folder, and tell which of them do not count.
    pub fn enter(&self, folder: &Path, failed: impl Fn(Failure)) -> Arc<Level> {
        let kind = repository(folder);
        let mut paths = vec![folder.join(".gitignore")];
        // A file leads to a folder elsewhere, which is not for this search to open.
        let info = folder.join(".git").join("info");
        if kind.is_some_and(|kind| kind.is_dir())
            && info.symlink_metadata().is_ok_and(|info| info.is_dir())
        {
            paths.push(info.join("exclude"));
        }
        let mut lists = Vec::new();
        for path in paths {
            // Git does not follow a link to `.gitignore` either.
            if !path.symlink_metadata().is_ok_and(|file| file.is_file()) {
                continue;
            }
            match List::read(&path) {
                Ok(list) => lists.push(list),
                Err(error) => failed(Failure { path, error }),
            }
        }
        // Even a folder without rules takes some room.
        let size = lists.iter().map(List::size).sum::<usize>() + 500;
        let top = kind.is_some();
        let level = Arc::new(Level { lists, top });
        let mut levels = self.levels.write().unwrap_or_else(|e| e.into_inner());
        let (kept, all) = &mut *levels;
        *all += size;
        if *all > KEPT {
            kept.clear();
            *all = size;
        }
        kept.insert(folder.into(), level.clone());
        level
    }

    fn level(&self, folder: &Path) -> Arc<Level> {
        let levels = self.levels.read().unwrap_or_else(|e| e.into_inner());
        let kept = levels.0.get(folder).cloned();
        drop(levels);
        // What does not count was told before.
        kept.unwrap_or_else(|| self.enter(folder, |_| {}))
    }

    /// Whether Git ignores a file or folder. The folders that hold it are not.
    pub fn leave_out(&self, path: &Path, folder: bool, cancel: &AtomicBool) -> bool {
        let mut text = Vec::new();
        for part in path.components() {
            text.push(b'/');
            text.extend(part.as_os_str().as_encoded_bytes());
        }
        let after = |text: &[u8]| memchr::memrchr(b'/', text).map_or(0, |at| at + 1);
        // A rule knows the path from the folder that holds it.
        let mut start = after(&text);
        let name = start;
        let answer = |list: &List, start| {
            let (path, name) = (&text[start..], &text[name..]);
            list.leaves_out(path, name, folder, cancel)
        };
        for above in path.ancestors().skip(1) {
            let level = self.level(above);
            if let Some(out) = level.lists.iter().find_map(|list| answer(list, start)) {
                return out;
            }
            if level.top || above == self.end {
                break;
            }
            start = after(&text[..start.saturating_sub(1)]);
        }
        answer(&self.global, start).unwrap_or(false)
    }
}

impl List {
    fn read(path: &Path) -> io::Result<Self> {
        let mut text = Vec::new();
        File::open(path)?.take(MOST + 1).read_to_end(&mut text)?;
        if text.len() as u64 > MOST {
            return Err(io::ErrorKind::FileTooLarge.into());
        }
        Ok(Self::new(text))
    }

    fn new(text: Vec<u8>) -> Self {
        let mut rules = Vec::new();
        let mut next = if text.starts_with(b"\xef\xbb\xbf") {
            3
        } else {
            0
        };
        while next < text.len() {
            let mut start = next;
            let line = memchr::memchr(b'\n', &text[start..]);
            let line = &text[start..line.map_or(text.len(), |len| start + len)];
            next += line.len() + 1;
            if line.starts_with(b"#") {
                continue;
            }
            let line = trim(line.strip_suffix(b"\r").unwrap_or(line));
            let mut end = start + line.len();
            let mut first = |mark| {
                let found = text[start..end].starts_with(mark);
                start += usize::from(found);
                found
            };
            let (not, rooted) = (first(b"!"), first(b"/"));
            let folder = text[start..end].ends_with(b"/");
            end -= usize::from(folder);
            if start < end {
                rules.push(Rule {
                    start: start as u32,
                    end: end as u32,
                    not,
                    folder,
                    name: !rooted && !text[start..end].contains(&b'/'),
                });
            }
        }
        Self { text, rules }
    }

    fn size(&self) -> usize {
        self.text.capacity() + self.rules.capacity() * size_of::<Rule>()
    }

    /// What the last rule that matches says. A search that is over needs no answer.
    fn leaves_out(
        &self,
        path: &[u8],
        name: &[u8],
        folder: bool,
        cancel: &AtomicBool,
    ) -> Option<bool> {
        let rule = self.rules.iter().rev().find(|rule| {
            let text = if rule.name { name } else { path };
            cancel.load(Ordering::Relaxed)
                || (folder || !rule.folder)
                    && matches(&self.text[rule.start as usize..rule.end as usize], text)
        });
        rule.map(|rule| !rule.not)
    }
}

/// A line without the spaces at its end. One after a backslash stays.
fn trim(line: &[u8]) -> &[u8] {
    let (mut at, mut end) = (0, 0);
    while let Some(c) = line.get(at) {
        at += if *c == b'\\' { 2 } else { 1 };
        if *c != b' ' {
            end = at.min(line.len());
        }
    }
    &line[..end]
}

/// Whether a pattern fits a whole path, in the way of Git. It goes back only to the
/// last star, and to the last `**/`, so the time stays small for any pattern.
fn matches(pattern: &[u8], text: &[u8]) -> bool {
    let (mut p, mut t) = (0, 0);
    // The pattern after it, and how much of the text it took so far.
    let (mut star, mut folders) = (None, None);
    loop {
        let c = text.get(t);
        let wild = c.filter(|c| **c != b'/');
        let next = match pattern.get(p) {
            None if c.is_none() => return true,
            None => None,
            Some(b'*') => {
                let after = pattern[p..].iter().position(|c| *c != b'*');
                let after = after.map_or(pattern.len(), |len| p + len);
                let whole = after > p + 1 && (p == 0 || pattern[p - 1] == b'/');
                p = after;
                match pattern.get(p) {
                    None if whole => return true,
                    Some(b'/') if whole => {
                        p += 1;
                        (star, folders) = (None, Some((p, t)));
                    }
                    _ => star = Some((p, t)),
                }
                continue;
            }
            Some(b'?') => wild.map(|_| p + 1),
            Some(b'[') => wild
                .and_then(|c| class(&pattern[p + 1..], *c))
                .map(|len| p + 1 + len),
            Some(b'\\') => pattern
                .get(p + 1)
                .filter(|same| c == Some(same))
                .map(|_| p + 2),
            same => (c == same).then_some(p + 1),
        };
        if let Some(next) = next {
            (p, t) = (next, t + 1);
        } else if let Some((after, at)) = star
            && text.get(at).is_some_and(|c| *c != b'/')
        {
            (p, t) = (after, at + 1);
            star = Some((p, t));
        } else if let Some((after, at)) = folders
            && let Some(len) = memchr::memchr(b'/', &text[at..])
        {
            (p, t) = (after, at + len + 1);
            (star, folders) = (None, Some((p, t)));
        } else {
            return false;
        }
    }
}

/// The length of a class like `a-z]` if it holds the byte.
fn class(pattern: &[u8], c: u8) -> Option<usize> {
    let not = matches!(pattern.first(), Some(b'!' | b'^'));
    let (mut at, mut found) = (usize::from(not), false);
    let start = at;
    loop {
        if at > start && pattern.get(at) == Some(&b']') {
            return (found != not).then_some(at + 1);
        }
        let one = |at: &mut usize| {
            *at += usize::from(pattern.get(*at) == Some(&b'\\')) + 1;
            pattern.get(*at - 1).copied()
        };
        let low = one(&mut at)?;
        let high = match pattern.get(at..) {
            Some([b'-', end, ..]) if *end != b']' => {
                at += 1;
                one(&mut at)?
            }
            _ => low,
        };
        // The start counts even if the range is the wrong way round.
        found |= c == low || (low..=high).contains(&c);
    }
}

/// What marks a folder as a repository, if anything does.
fn repository(folder: &Path) -> Option<std::fs::FileType> {
    let mark = folder.join(".git").symlink_metadata();
    mark.ok().map(|mark| mark.file_type())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::NEVER;

    /// What one list says about a path, which is a folder if it ends with a slash.
    fn ignored(list: &List, path: &str) -> Option<bool> {
        let text = path.trim_end_matches('/');
        let name = text.rsplit('/').next().unwrap();
        let folder = path.ends_with('/');
        list.leaves_out(text.as_bytes(), name.as_bytes(), folder, &NEVER)
    }

    #[test]
    fn a_pattern_fits_as_in_git() {
        for (rule, yes, no) in [
            ("a", "a b/a a/ b/a/", "ab b/ab A"),
            ("/a", "a", "b/a"),
            ("a/", "a/ b/a/", "a b/a"),
            ("a/b", "a/b", "c/a/b b"),
            ("*.o", "a.o .o c/a.o", "a.ob a.o/b"),
            ("a*c", "ac abc abcc", "ab abcd a/c"),
            ("/a*/b", "a/b ac/b", "a/c/b ab"),
            ("a?c", "abc", "ac a/c abbc"),
            ("**/a", "a b/a c/b/a", "ab b/ab"),
            ("a/**", "a/b a/b/c", "a b/a/b"),
            ("a/**/b", "a/b a/c/b a/c/d/b", "ab a/cb c/a/b"),
            ("**/a/**/b*c", "a/bc x/a/b/a/bxc a/x/a/y/bc", "a/b/x bc"),
            ("a**b", "ab axb", "a/b"),
            ("/a**/b", "a/b axx/b", "a/x/b"),
            ("[a-c]x", "ax cx", "dx -x x"),
            ("[!a-c]x", "dx -x", "ax x"),
            ("[^a]", "b", "a"),
            ("[]-]", "] -", "["),
            ("[a\\]b]", "a b ]", "\\"),
            ("a[/]b", "", "a/b a[/]b"),
            ("[c-a]", "c", "a b"),
            ("[a", "", "a [a"),
            ("\\*", "*", "a \\*"),
            ("\\#a", "#a", "a"),
            ("\\!a", "!a", "a"),
            ("a\\", "", "a a\\"),
            ("{a,b}", "{a,b}", "a b"),
            ("中*", "中 中文", "文"),
        ] {
            let list = List::new(rule.into());
            for path in yes.split_whitespace() {
                assert_eq!(ignored(&list, path), Some(true), "{rule}: {path}");
            }
            for path in no.split_whitespace() {
                assert_eq!(ignored(&list, path), None, "{rule}: {path}");
            }
        }
    }

    #[test]
    fn the_last_line_that_matches_counts() {
        let text = "\u{feff}a*\r\n\r\n# no\n!ab\n  \n/\n!\nx \ny\\ \n!z/";
        let list = List::new(text.into());
        for (path, expected) in [
            ("a", Some(true)),
            ("ab", Some(false)),
            ("x", Some(true)),
            ("x ", None),
            ("y ", Some(true)),
            ("y", None),
            ("z", None),
            ("z/", Some(false)),
            ("# no", None),
        ] {
            assert_eq!(ignored(&list, path), expected, "{path}");
        }
    }

    #[test]
    fn a_hard_pattern_takes_little_time_and_room() {
        let text = "a".repeat(200) + &"/a".repeat(2000);
        let hard = "*a".repeat(100) + "b\n" + &"**/a*a/".repeat(100) + "b\n";
        let list = List::new(hard.repeat(20).into());
        assert!(list.size() < 100_000);
        let start = std::time::Instant::now();
        assert_eq!(ignored(&list, &text), None);
        assert!(start.elapsed().as_secs() < 5);
    }

    #[test]
    fn rules_are_read_again_when_there_are_too_many_to_keep() {
        let folder = std::env::temp_dir().join(format!("stratapad-rules-{}", std::process::id()));
        let some = b"#".repeat(MOST as usize - 2);
        for n in 0..20 {
            let path = folder.join(n.to_string());
            std::fs::create_dir_all(&path).unwrap();
            std::fs::write(path.join(".gitignore"), [&some[..], b"\na"].concat()).unwrap();
        }
        let rules = Rules::above(&folder, |e| panic!("{e:?}"));
        for n in (0..20).chain(0..20) {
            let path = folder.join(n.to_string()).join("a");
            assert!(rules.leave_out(&path, false, &NEVER), "{n}");
            assert!(rules.levels.read().unwrap().1 <= KEPT);
        }
        std::fs::remove_dir_all(folder).unwrap();
    }
}
