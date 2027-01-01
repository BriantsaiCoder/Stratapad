use super::*;
use crate::tests::{NEVER, PLAIN, REGEX, query};
use std::{collections::BTreeMap, fs, sync::Mutex};
use stratapad_core::{Buffer, FileSource};

/// A folder with these files, which is gone after the check.
fn folder(files: &[(&str, &[u8])], check: impl FnOnce(&Path)) {
    use std::sync::atomic::AtomicU32;
    static NEXT: AtomicU32 = AtomicU32::new(0);
    let nth = NEXT.fetch_add(1, Ordering::Relaxed);
    let name = format!("stratapad-files-{}-{nth}", std::process::id());
    let folder = std::env::temp_dir().join(name);
    for (name, data) in files {
        let path = folder.join(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, data).unwrap();
    }
    check(&folder);
    fs::remove_dir_all(folder).unwrap();
}

fn scope(folder: &Path, names: &str) -> Scope {
    Scope {
        folder: folder.into(),
        names: Names::new(folder, names).unwrap(),
        deep: true,
        tracked: true,
        most: None,
    }
}

/// What was found, by the path below the folder.
struct All {
    files: BTreeMap<String, InFile>,
    failed: Vec<Failure>,
    tally: Tally,
}

fn run(query: &Query, scope: &Scope, cancel: &AtomicBool) -> All {
    let (files, failed) = <(Mutex<BTreeMap<_, _>>, Mutex<Vec<_>>)>::default();
    let tally = Tally::default();
    let real = scope.folder.canonicalize().unwrap();
    let each = |found| match found {
        Found::File(file) => {
            let path = file.path.strip_prefix(&scope.folder);
            let path = path.or_else(|_| file.path.strip_prefix(&real)).unwrap();
            let path = path.to_str().unwrap().replace('\\', "/");
            files.lock().unwrap().insert(path, file);
        }
        Found::Failed(failure) => failed.lock().unwrap().push(failure),
    };
    query.files(scope, cancel, &tally, each).unwrap();
    All {
        files: files.into_inner().unwrap(),
        failed: failed.into_inner().unwrap(),
        tally,
    }
}

fn names(scope: &Scope) -> Vec<String> {
    let all = run(&query("hit", PLAIN), scope, &NEVER);
    assert!(all.failed.is_empty(), "{:?}", all.failed);
    all.files.into_keys().collect()
}

#[test]
fn names_choose_the_files() {
    let files = ["A.CS", "b.log", "c.txt", "#d", "sub/e.cs", "sub/deep/f.cs"];
    let files = files.map(|name| (name, b"a hit".as_slice()));
    folder(&files, |folder| {
        let names = |text| names(&scope(folder, text));
        assert_eq!(names("").len(), 6);
        assert_eq!(names(" ; ,").len(), 6);
        assert_eq!(
            names("*.cs; *.log"),
            ["A.CS", "b.log", "sub/deep/f.cs", "sub/e.cs"]
        );
        assert_eq!(names("*.{cs,log}").len(), 4);
        assert_eq!(names("?.CS,c.*").len(), 4);
        assert_eq!(names("*.cs;!sub"), ["A.CS"]);
        assert_eq!(names("*.cs;!sub/deep/"), ["A.CS", "sub/e.cs"]);
        assert_eq!(names("!*.cs"), ["#d", "b.log", "c.txt"]);
        assert_eq!(names(r"sub\*.cs"), ["sub/e.cs"]);
        assert_eq!(names("sub/"), ["sub/deep/f.cs", "sub/e.cs"]);
        assert_eq!(names("./sub/**/*.cs"), ["sub/deep/f.cs", "sub/e.cs"]);
        assert_eq!(names("#d"), ["#d"]);
        assert!(names("nothing").is_empty());
        let wrong = Names::new(folder, "*.cs; [b-a]").err();
        assert_eq!(wrong.as_deref(), Some("[b-a]"));
        let mut scope = scope(folder, "");
        scope.deep = false;
        assert_eq!(
            super::tests::names(&scope),
            ["#d", "A.CS", "b.log", "c.txt"]
        );
    });
}

#[test]
fn what_git_ignores_can_be_left_out() {
    let hit = b"a hit".as_slice();
    let files = [
        (".gitignore", b"*.out\n/work/made/\n".as_slice()),
        ("work/.gitignore", b"!keep.out\n"),
        ("work/.ignore", b"*.txt\n"),
        ("work/a.txt", hit),
        ("work/.hidden", hit),
        ("work/b.out", hit),
        ("work/keep.out", hit),
        ("work/made/c.txt", hit),
        ("work/in/d.out", hit),
    ];
    let every = [
        ".hidden",
        "a.txt",
        "b.out",
        "in/d.out",
        "keep.out",
        "made/c.txt",
    ];
    folder(&files, |folder| {
        let mut scope = scope(&folder.join("work"), "");
        // Nobody knows whose file the one above is without a repository.
        assert_eq!(names(&scope), every);
        fs::create_dir(folder.join(".git")).unwrap();
        assert_eq!(names(&scope), [".hidden", "a.txt", "keep.out"]);
        scope.tracked = false;
        assert_eq!(names(&scope), every);
        scope.folder = folder.into();
        fs::write(folder.join(".git/config"), hit).unwrap();
        assert_eq!(names(&scope).len(), 6);
    });
    // Those below the folder count, whether there is a repository or not.
    let files = [
        (".gitignore", b"*.out".as_slice()),
        ("a.out", hit),
        ("b", hit),
    ];
    folder(&files, |folder| {
        assert_eq!(names(&scope(folder, "")), ["b"])
    });
}

#[test]
fn files_that_are_no_text_or_too_large_only_count() {
    let mut late = vec![b'a'; 100_000];
    late.extend(b"\0 hit");
    let files = [
        ("a", b"hit\0".as_slice()),
        ("b", &late),
        ("c", b"a hit and more"),
        ("d", b"hit"),
    ];
    folder(&files, |folder| {
        let mut scope = scope(folder, "");
        scope.most = Some(3);
        let found = run(&query("hit", PLAIN), &scope, &NEVER);
        assert_eq!(found.files.keys().collect::<Vec<_>>(), ["d"]);
        assert_eq!(found.tally.large.into_inner(), 3);
        scope.most = None;
        let found = run(&query("hit", PLAIN), &scope, &NEVER);
        assert_eq!(found.files.keys().collect::<Vec<_>>(), ["c", "d"]);
        let tally = found.tally;
        assert_eq!(tally.binary.into_inner(), 2);
        assert_eq!(
            (tally.files.into_inner(), tally.matches.into_inner()),
            (2, 2)
        );
    });
}

#[test]
fn rows_know_their_lines_in_every_encoding() {
    let text = "一 a\r\n\r二 a a\n\n三\ra 中文\r\n尾 a";
    let long = "中".to_owned() + &"x".repeat(3 << 20) + " a\n中 a";
    let many = "a\r\n中\n".repeat(200_000);
    for text in [text, &long, &many] {
        for label in ["UTF-8", "UTF-16LE", "UTF-16BE", "Big5"] {
            let encoding = encoding(label);
            let data = encoding(text);
            folder(&[("t", &data)], |folder| {
                let found = run(&query("a", REGEX), &scope(folder, ""), &NEVER);
                let file = &found.files["t"];
                assert_eq!(file.encoding, label);
                let source = FileSource::open(&folder.join("t")).unwrap();
                let index = source.start_index().unwrap().finish(&source).unwrap();
                let buffer = Buffer::new(index).unwrap();
                assert_eq!(file.lines.len(), file.matches.rows());
                assert_eq!(file.matches.total(), text.matches('a').count() as u64);
                for (row, &(line, head)) in file.lines.iter().enumerate() {
                    let start = file.matches.row(row)[0].start;
                    assert_eq!(buffer.line(start).unwrap(), line);
                    assert_eq!(buffer.offset(line).unwrap(), head);
                }
            });
        }
    }
}

/// Write text in an encoding, with a mark where that tells it.
fn encoding(label: &'static str) -> impl Fn(&str) -> Vec<u8> {
    move |text| {
        let units = text.encode_utf16();
        match label {
            "UTF-16LE" => [0xff, 0xfe]
                .into_iter()
                .chain(units.flat_map(u16::to_le_bytes))
                .collect(),
            "UTF-16BE" => [0xfe, 0xff]
                .into_iter()
                .chain(units.flat_map(u16::to_be_bytes))
                .collect(),
            "Big5" => text
                .chars()
                .flat_map(|c| match c {
                    '一' => vec![0xa4, 0x40],
                    '二' => vec![0xa4, 0x47],
                    '三' => vec![0xa4, 0x54],
                    '中' => vec![0xa4, 0xa4],
                    '文' => vec![0xa4, 0xe5],
                    '尾' => vec![0xa7, 0xc0],
                    c => vec![u8::try_from(c).unwrap()],
                })
                .collect(),
            _ => text.into(),
        }
    }
}

#[test]
fn all_files_share_the_room_for_matches() {
    let text = "a\n".repeat(KEPT / 2 + 1);
    let files = ["1", "2", "3"].map(|name| (name, text.as_bytes()));
    folder(&files, |folder| {
        let found = run(&query("a", PLAIN), &scope(folder, ""), &NEVER);
        let files = found.files.into_values();
        let (mut kept, mut total) = (0, 0);
        for file in files {
            kept += file.matches.starts().len();
            total += file.matches.total();
            assert_eq!(file.lines.len(), file.matches.rows());
        }
        assert_eq!((kept, total), (KEPT, 3 * (KEPT as u64 / 2 + 1)));
        assert_eq!(found.tally.matches.into_inner(), total);
    });
}

#[test]
fn what_cannot_be_read_is_told_and_stops_nothing() {
    let files = [("a", b"hit".as_slice()), ("no/b", b"hit"), ("c", b"hit")];
    folder(&files, |folder| {
        #[cfg(unix)]
        let (bad, count) = {
            use std::os::unix::fs::PermissionsExt;
            let mode = |name: &str, mode| {
                fs::set_permissions(folder.join(name), PermissionsExt::from_mode(mode)).unwrap();
            };
            mode("no", 0);
            mode("c", 0);
            (move || mode("no", 0o700), 2)
        };
        #[cfg(windows)]
        let (bad, count) = {
            use std::os::windows::fs::OpenOptionsExt;
            let path = folder.join("c");
            let lock = fs::File::options()
                .read(true)
                .share_mode(0)
                .open(path)
                .unwrap();
            (move || drop(lock), 1)
        };
        let found = run(&query("hit", PLAIN), &scope(folder, ""), &NEVER);
        bad();
        assert!(found.files.contains_key("a"));
        assert_eq!(found.failed.len(), count, "{:?}", found.failed);
        let c = found.failed.iter().find(|f| f.path.ends_with("c")).unwrap();
        // Another program has the file on Windows, which is no lack of rights.
        assert!(cfg!(windows) || c.error.kind() == io::ErrorKind::PermissionDenied);
        assert!(cfg!(windows) || found.failed.iter().any(|f| f.path.ends_with("no")));
    });
    let gone = std::env::temp_dir().join("stratapad-files-none");
    let (query, tally) = (query("hit", PLAIN), Tally::default());
    let e = query.files(&scope(&gone, ""), &NEVER, &tally, |_| {});
    assert_eq!(e.unwrap_err().kind(), io::ErrorKind::NotFound);
}

#[test]
fn a_search_in_files_can_be_stopped() {
    let names: Vec<_> = (0..500).map(|i| i.to_string()).collect();
    let files: Vec<_> = names
        .iter()
        .map(|n| (n.as_str(), b"hit".as_slice()))
        .collect();
    folder(&files, |folder| {
        let (cancel, tally) = (AtomicBool::new(false), Tally::default());
        let each = |_| cancel.store(true, Ordering::Relaxed);
        let query = query("hit", PLAIN);
        query
            .files(&scope(folder, ""), &cancel, &tally, each)
            .unwrap();
        // Each thread may finish the file it is at.
        assert!(tally.files.into_inner() <= 8);
    });
}

#[cfg(unix)]
#[test]
fn links_are_not_followed_except_to_the_folder_itself() {
    use std::os::unix::fs::symlink;
    folder(&[("real/a", b"hit")], |folder| {
        symlink(folder.join("real/a"), folder.join("real/b")).unwrap();
        symlink(folder, folder.join("real/loop")).unwrap();
        symlink(folder.join("real"), folder.join("link")).unwrap();
        assert_eq!(names(&scope(folder, "")), ["real/a"]);
        assert_eq!(names(&scope(&folder.join("link"), "")), ["a"]);
        assert_eq!(names(&scope(&folder.join("link"), "a")), ["a"]);
    });
}
