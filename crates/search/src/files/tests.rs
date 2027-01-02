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

/// Enough of it for these tests.
fn compose(text: &str) -> Option<String> {
    Some(text.replace("e\u{301}", "é"))
}

fn scope(folder: &Path, names: &str) -> Scope {
    Scope {
        folder: folder.into(),
        names: Names::new(folder, names, compose).unwrap(),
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
        let wrong = Names::new(folder, "*.cs; [b-a]", compose).err();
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
fn names_that_read_the_same_are_the_same() {
    let apart = ["cafe\u{301}.txt", "re\u{301}/a.txt", "b.txt"];
    folder(&apart.map(|name| (name, b"hit".as_slice())), |folder| {
        let names = |text| names(&scope(folder, text));
        for text in ["café.txt", "cafe\u{301}.*"] {
            // The path stays as it is.
            assert_eq!(names(text), ["cafe\u{301}.txt"]);
        }
        assert_eq!(names("ré/"), ["re\u{301}/a.txt"]);
        assert_eq!(names("!café.*;!ré"), ["b.txt"]);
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
fn a_wrong_rule_for_git_is_no_failure() {
    let wrong = b"[b\n*.out\n".as_slice();
    let files = [
        (".gitignore", wrong),
        ("work/.gitignore", wrong),
        ("work/a.out", b"hit"),
        ("work/b", b"hit"),
    ];
    folder(&files, |folder| {
        fs::create_dir(folder.join(".git")).unwrap();
        assert_eq!(names(&scope(&folder.join("work"), "")), ["b"]);
    });
}

#[test]
fn rules_come_from_the_repository_alone() {
    let hit = b"hit".as_slice();
    let files = [
        ("else/info/exclude", b"a\n".as_slice()),
        ("else/commondir", b"."),
        ("work/a", hit),
        ("work/b", hit),
        ("work/in/a", hit),
        ("work/in/b", hit),
    ];
    folder(&files, |folder| {
        let (work, other) = (folder.join("work"), folder.join("else"));
        let scope = scope(&work, "");
        let every = ["a", "b", "in/a", "in/b"];
        // A file can name any place, also one on another computer.
        let named = format!("gitdir: {}\n", other.display());
        for place in ["", "in"] {
            let file = work.join(place).join(".git");
            fs::write(&file, &named).unwrap();
            assert_eq!(names(&scope), every, "{place}");
            fs::remove_file(file).unwrap();
        }
        #[cfg(unix)]
        {
            let link = |from: &Path, name| {
                let link = work.join(name);
                std::os::unix::fs::symlink(from, &link).unwrap();
                assert_eq!(names(&scope), every, "{name}");
                fs::remove_file(link).unwrap();
            };
            link(&other.join("info/exclude"), ".gitignore");
            link(&other, ".git");
            fs::create_dir(work.join(".git")).unwrap();
            link(&other.join("info"), ".git/info");
            fs::create_dir(work.join(".git/info")).unwrap();
            link(&other.join("info/exclude"), ".git/info/exclude");
        }
        // The rules of this repository end where the one in the folder starts.
        fs::create_dir_all(work.join(".git/info")).unwrap();
        fs::write(work.join(".git/info/exclude"), "a\n").unwrap();
        assert_eq!(names(&scope), ["b", "in/b"]);
        fs::create_dir(work.join("in/.git")).unwrap();
        assert_eq!(names(&scope), ["b", "in/a", "in/b"]);
    });
}

#[test]
fn too_many_rules_for_git_are_told_and_not_used() {
    let many = b"a?\n".repeat(400_000);
    let files = [
        (".gitignore", b"*.out\n".as_slice()),
        ("a1", b"hit"),
        ("b.out", b"hit"),
        ("in/.gitignore", &many),
        ("in/a2", b"hit"),
        ("in/b.out", b"hit"),
    ];
    folder(&files, |folder| {
        let mut scope = scope(folder, "");
        let found = run(&query("hit", PLAIN), &scope, &NEVER);
        assert_eq!(found.files.keys().collect::<Vec<_>>(), ["a1", "in/a2"]);
        let [failure] = &found.failed[..] else {
            panic!("{:?}", found.failed)
        };
        assert_eq!(failure.path, folder.join("in/.gitignore"));
        assert_eq!(failure.error.kind(), io::ErrorKind::FileTooLarge);
        // Nothing is told about a folder that is not searched.
        scope.deep = false;
        assert_eq!(names(&scope), ["a1"]);
    });
}

#[cfg(windows)]
#[test]
fn the_size_of_a_file_is_what_it_has_now() {
    use io::Write;
    folder(&[("a", b"hit")], |folder| {
        // The folder learns the size when the file is closed.
        let mut file = fs::File::options()
            .append(true)
            .open(folder.join("a"))
            .unwrap();
        file.write_all(&[b' '; 100]).unwrap();
        let mut scope = scope(folder, "");
        scope.most = Some(50);
        let found = run(&query("hit", PLAIN), &scope, &NEVER);
        assert!(found.files.is_empty());
        assert_eq!(found.tally.large.into_inner(), 1);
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
fn a_zero_within_a_match_that_goes_on_in_the_next_part_is_seen() {
    // The first part of a long line ends 64 KiB before what is read of it.
    let end = (1 << 20) - (64 << 10);
    let mut data = vec![b'a'; 3 << 20];
    data[end - 3] = b'x';
    data[end + 3] = b'y';
    for zero in [end - 1, end + 1] {
        data[zero] = 0;
        folder(&[("a", &data)], |folder| {
            let found = run(&query("x.....y", REGEX), &scope(folder, ""), &NEVER);
            assert!(found.files.is_empty());
            assert_eq!(found.tally.binary.into_inner(), 1);
        });
        data[zero] = b'a';
    }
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
                assert_eq!(file.encoding.name(), label);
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
fn the_encoding_can_show_late_in_a_file() {
    let plain = "INFO ok\r\n".repeat(20_000);
    let big5 = [plain.as_bytes(), &encoding("Big5")("中文 ok\r\n一")].concat();
    let long = [[b'x'; 70_000].as_slice(), &encoding("Big5")(" 中文 ok")].concat();
    // Damage alone is no reason to read the rest in another way.
    let utf8 = [
        plain.as_bytes(),
        b"\xff ",
        "中文 ok\r\n".repeat(3).as_bytes(),
    ]
    .concat();
    let files = [("big5", &big5[..]), ("long", &long), ("utf8", &utf8)];
    folder(&files, |folder| {
        let found = run(&query("中文 ok", PLAIN), &scope(folder, ""), &NEVER);
        let told = |name| {
            let file = &found.files[name];
            let (line, head) = file.lines[0];
            let start = file.matches.starts()[0];
            let total = file.matches.total();
            (file.encoding.name(), total, line, head, start)
        };
        assert_eq!(told("big5"), ("Big5", 1, 20_001, 180_000, 180_000));
        assert_eq!(told("long"), ("Big5", 1, 1, 0, 70_001));
        assert_eq!(told("utf8"), ("UTF-8", 3, 20_001, 180_000, 180_002));
        // What was found before that counts once.
        let found = run(&query("ok", PLAIN), &scope(folder, "big5"), &NEVER);
        let matches = &found.files["big5"].matches;
        assert_eq!((matches.total(), matches.starts().len()), (20_001, 20_001));
        assert_eq!(found.tally.kept.into_inner(), 20_001);
    });
}

#[test]
fn a_file_without_results_takes_no_room() {
    let mut late = b"a\n".repeat(800_000);
    late.push(0);
    folder(&[("late", &late)], |folder| {
        let found = run(&query("a", PLAIN), &scope(folder, ""), &NEVER);
        assert!(found.files.is_empty());
        assert_eq!(found.tally.kept.into_inner(), 0);
    });
    let all = AtomicUsize::new(KEPT - 1);
    let mut room = Room::new(&all);
    assert!(room.take() && !room.take());
    // A file never leaves out matches between others.
    all.store(1, Ordering::Relaxed);
    assert!(!room.take());
    drop(room);
    assert_eq!(all.into_inner(), 0);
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
        let link = scope(&folder.join("link"), "");
        assert_eq!(names(&link), ["a"]);
        // The reader knows nothing of the other path.
        let found = run(&query("hit", PLAIN), &link, &NEVER);
        assert_eq!(found.files["a"].path, folder.join("link/a"));
        assert_eq!(names(&scope(&folder.join("link"), "a")), ["a"]);
    });
}
