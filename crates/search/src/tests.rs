use super::*;
use proptest::prelude::*;
use std::path::Path;
use stratapad_core::{Buffer, Edit, FileSource, Viewport};

pub(crate) static NEVER: AtomicBool = AtomicBool::new(false);

fn open(text: &[u8], label: &str, check: impl FnOnce(&mut Buffer)) {
    use std::sync::atomic::AtomicU32;
    static NEXT: AtomicU32 = AtomicU32::new(0);
    let nth = NEXT.fetch_add(1, Ordering::Relaxed);
    let name = format!("stratapad-search-{}-{nth}.txt", std::process::id());
    let path = std::env::temp_dir().join(name);
    std::fs::write(&path, text).unwrap();
    let read = |path: &Path| {
        let source = FileSource::open_as(path, label).unwrap();
        loop {
            // Other tests may use every index slot.
            if let Ok(job) = source.start_index() {
                return Buffer::new(job.finish(&source).unwrap()).unwrap();
            }
            std::thread::yield_now();
        }
    };
    check(&mut read(&path));
    std::fs::remove_file(path).unwrap();
}

pub(crate) fn query(text: &str, options: Options) -> Query {
    Query::new(text, options).unwrap()
}

fn search(query: &Query, buffer: &Buffer) -> Matches {
    let found = Mutex::default();
    query.search(&buffer.now(), &NEVER, &found, |_| {}).unwrap();
    found.into_inner().unwrap()
}

fn all(found: &Matches) -> Vec<Range<u64>> {
    (0..found.rows()).flat_map(|row| found.row(row)).collect()
}

pub(crate) const PLAIN: Options = Options {
    case: true,
    word: false,
    regex: false,
};
pub(crate) const REGEX: Options = Options {
    regex: true,
    ..PLAIN
};

#[test]
fn options_decide_what_matches() {
    let text = "Err error 錯誤 (err) err_1\r\nerr\rERR";
    let find = |text: &str, wanted: &str, options| {
        let mut found = Vec::new();
        open(text.as_bytes(), "utf-8", |buffer| {
            found = all(&search(&query(wanted, options), buffer));
        });
        found
    };
    let starts = |wanted, options| -> Vec<u64> {
        let found = find(text, wanted, options);
        found.iter().map(|m| m.start).collect()
    };
    assert_eq!(starts("err", PLAIN), [4, 18, 23, 30]);
    let any = Options::default();
    assert_eq!(starts("err", any), [0, 4, 18, 23, 30, 34]);
    let word = Options { word: true, ..any };
    assert_eq!(starts("err", word), [0, 18, 30, 34]);
    assert_eq!(starts("(err)", word), [17]);
    // One that is refused does not hide the next one.
    let same = |text: &str| {
        find(
            text,
            "中中",
            Options {
                word: true,
                ..PLAIN
            },
        )
    };
    assert_eq!(
        same("中中中 中中，中中_ é中中 中中\u{301}"),
        std::slice::from_ref(&(10..16))
    );
    assert_eq!(find("a-a-a -a", "a-a", word), std::slice::from_ref(&(0..3)));
    // A lone CR ends a line as well.
    let regex = Options { regex: true, ..any };
    assert_eq!(starts("^err$", regex), [30, 34]);
    assert_eq!(starts(".誤|rr\\w+1", regex), [10, 24]);
    // Nothing goes beyond a line, not even what could take its ending.
    assert_eq!(find("a\r\n b", "[^x]+", REGEX), [0..1, 3..5]);
    // Empty matches are at every place where a caret can be.
    assert_eq!(find("中a\r\n", "x*", REGEX), [0..0, 3..3, 4..4, 6..6]);
}

#[test]
fn a_query_that_cannot_work_says_why() {
    let error = |text: &str, options| Query::new(text, options).err();
    assert_eq!(error("a\nb", PLAIN), Some(QueryError::LineEnding));
    assert_eq!(error("a\\nb", REGEX), Some(QueryError::LineEnding));
    assert_eq!(error("\\Aa", REGEX), Some(QueryError::WholeText));
    assert!(matches!(error("(a", REGEX), Some(QueryError::Syntax(_))));
    assert_eq!(error("(a", PLAIN), None);
    assert_eq!(error(r"(\w{100}){100}", REGEX), Some(QueryError::TooLarge));
    // Without a limit for its size, this would be many times slower.
    assert_eq!(error(r"\w{1000}", REGEX), Some(QueryError::TooLarge));
    assert_eq!(error(&"a".repeat(10_000), PLAIN), None);
    let long = "a".repeat(LONGEST + 1);
    assert_eq!(error(&long, PLAIN), Some(QueryError::TooLarge));
    let groups = query("(?<name>a)(b)", REGEX);
    let error = |text: &str| groups.template(text).err();
    assert_eq!(error("$name ${2}x $$3 $"), None);
    assert_eq!(error("$2x"), Some(QueryError::NoGroup("2x".into())));
    assert_eq!(error("$3"), Some(QueryError::NoGroup("3".into())));
    assert_eq!(error("a\nb"), Some(QueryError::LineEnding));
    assert_eq!(query("a", PLAIN).template("$9").err(), None);
}

#[test]
fn rows_show_each_line_once_unless_it_is_long() {
    let far = format!("x x\nx{}x x\n", " ".repeat(300));
    open(far.as_bytes(), "utf-8", |buffer| {
        let found = search(&query("x", PLAIN), buffer);
        let rows: Vec<_> = (0..found.rows()).map(|row| found.row(row).len()).collect();
        assert_eq!(rows, [2, 1, 2]);
        assert_eq!(
            [0, 1, 2, 3, 4].map(|nth| found.row_of(nth)),
            [0, 0, 1, 2, 2]
        );
    });
    // A line that is read in parts is still one line.
    let long = format!("{}xx{}", "a".repeat((1 << 20) + 100), "b".repeat(3 << 20));
    open(long.as_bytes(), "utf-8", |buffer| {
        let found = search(&query("a?x", REGEX), buffer);
        assert_eq!((found.total(), found.rows()), (2, 1));
    });
}

#[test]
fn a_neighbour_is_found_in_the_list_and_without_it() {
    open("x1 x2\nx3 中x4".as_bytes(), "utf-8", |buffer| {
        let query = query("x", PLAIN);
        let found = search(&query, buffer);
        for at in 0..=buffer.len() {
            let now = buffer.now();
            let seek = |forward| query.seek(&now, (0, at), forward, false, &NEVER).unwrap();
            assert_eq!(seek(true), found.after(at), "after {at}");
            // From the start of its line on, nobody counts those before.
            let line = if at < 6 { 0 } else { 6 };
            let near = query.seek(&now, (line, at), true, false, &NEVER).unwrap();
            let place = |hit: Option<Hit>| hit.map(|hit| (hit.start, hit.len));
            assert_eq!(place(near), place(seek(true)), "near {at}");
            assert_eq!(seek(false), found.before(at), "before {at}");
        }
        assert_eq!(found.nth(&(6..7)), Some(2));
        assert_eq!(found.nth(&(6..8)), None);
        assert_eq!(found.last(), found.before(99));
    });
    open(b"xa", "utf-8", |buffer| {
        let seek = |text, at, filled| {
            let found = query(text, REGEX).seek(&buffer.now(), (0, at), true, filled, &NEVER);
            found.unwrap().map(|hit| (hit.start, hit.len))
        };
        assert_eq!(seek("x*$", 2, false), Some((2, 0)));
        assert_eq!(seek("x*$", 2, true), None);
        assert_eq!(seek("x*", 0, true), Some((0, 1)));
    });
}

#[test]
fn an_edit_moves_the_matches_that_it_does_not_touch() {
    open(b"ab ab ab\nab", "utf-8", |buffer| {
        let mut found = search(&query("ab", PLAIN), buffer);
        found.shift(&(4..4), 3);
        assert_eq!(all(&found), [0..2, 9..11, 12..14]);
        assert_eq!((found.total(), found.rows()), (3, 2));
        found.shift(&(9..13), 0);
        assert_eq!(all(&found), std::slice::from_ref(&(0..2)));
        assert_eq!(found.rows(), 1);
        found.shift(&(0..20), 1);
        assert_eq!((found.total(), found.rows()), (0, 0));
    });
}

#[test]
fn too_much_new_text_is_refused() {
    open("a".repeat(300).as_bytes(), "utf-8", |buffer| {
        let query = query("a", PLAIN);
        let new = query.template(&"b".repeat(1 << 20)).unwrap();
        let (cancel, progress) = Default::default();
        let result = query.replace(&buffer.now(), &new, &cancel, &progress);
        assert!(matches!(result, Err(ReplaceError::TooLong)));
    });
}

#[test]
fn a_group_is_not_put_in_more_often_than_there_is_room() {
    open("a".repeat(1000).as_bytes(), "utf-8", |buffer| {
        let query = query("a+", REGEX);
        let new = query.template(&"$0".repeat(MOST / 1000 + 1)).unwrap();
        let one = query.expand(&buffer.now(), 0, 0..1000, &new, &NEVER);
        assert!(matches!(one, Err(ReplaceError::TooLong)));
        let all = query.replace(&buffer.now(), &new, &NEVER, &AtomicU64::new(0));
        assert!(matches!(all.err(), Some(ReplaceError::TooLong)));
    });
}

#[test]
fn groups_fill_the_new_text() {
    open("2026-12-31 中-文\r\n1-2-3".as_bytes(), "utf-8", |buffer| {
        let query = query(r"(\w+)-(?<b>\w+)", REGEX);
        let new = query.template("${b}/$1$$").unwrap();
        let expand = |range| query.expand(&buffer.now(), 0, range, &new, &NEVER).unwrap();
        assert_eq!(expand(11..18).unwrap(), "文/中$");
        assert_eq!(expand(11..14), None);
        let progress = AtomicU64::new(0);
        let (all, count) = query
            .replace(&buffer.now(), &new, &NEVER, &progress)
            .unwrap();
        buffer.replace(all, 0..0, (1, 0)).unwrap();
        let text = buffer.text(0..buffer.len(), &NEVER).unwrap();
        assert_eq!((count, text.as_str()), (3, "12/2026$-31 文/中$\r\n2/1$-3"));
    });
}

#[test]
fn groups_have_names_of_any_language() {
    open("中-文".as_bytes(), "utf-8", |buffer| {
        let query = query(r"(?<左>\w)-(?<r.1>\w)", REGEX);
        let expand = |new| {
            let new = query.template(new).unwrap();
            query.expand(&buffer.now(), 0, 0..7, &new, &NEVER).unwrap()
        };
        assert_eq!(expand("${r.1}${左}${1}$2").unwrap(), "文中中文");
        // A sign that stands for itself, and brackets that hold no name.
        assert_eq!(expand("$${左} $左 ${} ${左").unwrap(), "${左} $左 ${} ${左");
        // No name can hold these, so the brackets are text around a group.
        assert_eq!(
            expand("${$1} ${x:-$2} ${a b}").unwrap(),
            "${中} ${x:-文} ${a b}"
        );
        // Nothing closes any of these. To look for it again at each is endless.
        let open = "${".repeat(1 << 19);
        assert!(expand(&open).unwrap() == open);
        let missing = |new: &str| match query.template(new).err() {
            Some(QueryError::NoGroup(name)) => name,
            other => panic!("{other:?}"),
        };
        assert_eq!(missing("a${右}"), "右");
        assert_eq!(missing("${左}${3}"), "3");
    });
}

#[test]
fn a_group_with_damaged_text_replaces_nothing() {
    open(b"ok\na\xffb", "utf-8", |buffer| {
        let query = query(r"a(?-u:(.))", REGEX);
        let new = query.template("$1").unwrap();
        let progress = AtomicU64::new(0);
        let failed = query.replace(&buffer.now(), &new, &NEVER, &progress);
        assert!(matches!(failed.err(), Some(ReplaceError::Damaged(3))));
    });
}

#[test]
fn a_sign_for_damaged_text_never_becomes_text() {
    // Half a surrogate pair between two letters.
    open(b"a\0\0\xd8b\0", "utf-16le", |buffer| {
        let query = query("a(.)b", REGEX);
        let replace = |new| {
            let new = query.template(new).unwrap();
            let done = query.replace(&buffer.now(), &new, &NEVER, &AtomicU64::new(0));
            done.map(|done| done.1)
        };
        assert!(matches!(replace("[$1]"), Err(ReplaceError::Damaged(0))));
        assert!(matches!(replace("\u{fffd}$$"), Ok(1)));
    });
}

#[test]
fn one_code_for_two_characters_stays_whole() {
    open(b"\x88\x62b\n\x88\x66b", "big5", |buffer| {
        let find = |text| all(&search(&query(text, REGEX), buffer));
        assert_eq!(find("\u{304}b"), []);
        assert_eq!(find("\u{ca}"), std::slice::from_ref(&(4..6)));
        assert_eq!(find("\u{ca}\u{304}"), std::slice::from_ref(&(0..2)));
        assert_eq!(find("\u{ca}.?b"), [0..3, 4..7]);
        assert_eq!(find("\u{304}?b"), [2..3, 6..7]);
    });
}

#[test]
fn a_match_never_splits_a_character() {
    open("中b\nc".as_bytes(), "utf-8", |buffer| {
        let bytes = query("(?-u:.)", REGEX);
        assert_eq!(all(&search(&bytes, buffer)), [3..4, 5..6]);
        assert_eq!(
            bytes.find("中b", (false, false), || false),
            std::slice::from_ref(&(3..4))
        );
        let second = query("(?-u:[\\x80-\\xbf]b)", REGEX);
        assert_eq!(all(&search(&second, buffer)), []);
        let new = bytes.template("${0}!").unwrap();
        assert_eq!(
            bytes.expand(&buffer.now(), 0, 0..1, &new, &NEVER).unwrap(),
            None
        );
        let (all, count) = bytes
            .replace(&buffer.now(), &new, &NEVER, &AtomicU64::new(0))
            .unwrap();
        buffer.replace(all, 0..0, (1, 0)).unwrap();
        let text = buffer.text(0..buffer.len(), &NEVER).unwrap();
        assert_eq!((count, text.as_str()), (2, "中b!\nc!"));
    });
}

#[test]
fn damaged_bytes_hide_no_match_beside_them() {
    // Such as text in another encoding that is read as UTF-8.
    open(b"ab\x80ab\n\xe4\xb8ab\x80\x80", "utf-8", |buffer| {
        let found = all(&search(&query("ab", PLAIN), buffer));
        assert_eq!(found, [0..2, 3..5, 8..10]);
        // Half a character is shown as one sign, so it counts as one.
        let bytes = query("(?-u:[\\x80-\\xff])", REGEX);
        let found = all(&search(&bytes, buffer));
        assert_eq!(found, [2..3, 10..11, 11..12]);
    });
}

/// The text is read in parts, and a line can be the first one of a part.
#[test]
fn damaged_bytes_hide_no_match_at_the_start_of_a_part() {
    let options = Options {
        word: true,
        ..REGEX
    };
    let lines = 200_000;
    let text = b"\x80\xe4\xb8\xad 123456789A\n".repeat(lines);
    open(&text, "utf-8", |buffer| {
        let found = search(&query("中", options), buffer);
        // Nothing before the first line tells where a character starts.
        assert_eq!(found.total(), lines as u64 - 1);
    });
}

#[test]
fn damaged_bytes_are_passed_one_by_one() {
    open(
        b"-\x80a\n\xe4\xb8\x80\x80\n\xc3\xa9\x80ab",
        "utf-8",
        |buffer| {
            let find = |text, options| all(&search(&query(text, options), buffer));
            let starts: Vec<_> = find("x*", REGEX).iter().map(|m| m.start).collect();
            assert_eq!(starts, [0, 1, 2, 3, 4, 7, 8, 9, 11, 12, 13, 14]);
            assert_eq!(find("(?-u:\\x80)", REGEX), [1..2, 7..8, 11..12]);
            // The letter before the damaged byte is not a part of this word.
            let word = Options {
                word: true,
                ..PLAIN
            };
            assert_eq!(find("ab", word), std::slice::from_ref(&(12..14)));
        },
    );
}

#[test]
fn one_match_is_judged_like_all_of_them() {
    // What is before the line decides how a damaged byte is read.
    open(b"\n\x80\xf0\x9f\x98\x80", "utf-8", |buffer| {
        let query = query("\\B.", REGEX);
        let new = query.template("x").unwrap();
        for m in all(&search(&query, buffer)) {
            let done = query
                .expand(&buffer.now(), 1, m.clone(), &new, &NEVER)
                .unwrap();
            assert_eq!(done.as_deref(), Some("x"), "{m:?}");
        }
        assert_eq!(all(&search(&query, buffer)), std::slice::from_ref(&(2..6)));
    });
}

#[test]
fn a_part_of_a_match_is_none_that_a_search_finds() {
    for label in ["utf-8", "big5"] {
        open(b"x\nabc aaa", label, |buffer| {
            let finds = |text, range| {
                let query = query(text, REGEX);
                query.finds(&buffer.now(), 2, range, &NEVER).unwrap()
            };
            assert!(finds(r"\w+", 2..5) && finds("aa", 6..8));
            assert!(!finds(r"\w+", 3..5) && !finds(r"\w+", 2..4) && !finds("aa", 7..9));
        });
    }
}

#[test]
fn no_match_without_text_follows_another_at_its_end() {
    for label in ["utf-8", "big5"] {
        open(b"e\nabc\n\nx", label, |buffer| {
            let query = query(".*", REGEX);
            let new = query.template("x").unwrap();
            let found = all(&search(&query, buffer));
            for (line, at) in [(0, 1), (2, 5), (6, 6), (7, 8)] {
                let now = buffer.now();
                assert!(
                    query
                        .expand(&now, line, at..at, &new, &NEVER)
                        .unwrap()
                        .is_some()
                );
                let there = query.finds(&now, line, at..at, &NEVER).unwrap();
                assert_eq!(there, found.contains(&(at..at)), "{at}");
            }
        });
    }
}

#[test]
fn a_search_can_be_stopped_within_a_line() {
    // Each attempt reads the rest of the line and is refused in the end.
    let text = "中".repeat(1 << 20);
    open(text.as_bytes(), "utf-8", |buffer| {
        let query = query("(?-u:.*\\xe4)", REGEX);
        let (now, cancel) = (buffer.now(), AtomicBool::new(false));
        std::thread::scope(|scope| {
            let run = scope.spawn(|| query.search(&now, &cancel, &Mutex::default(), |_| {}));
            std::thread::sleep(std::time::Duration::from_millis(200));
            assert!(!run.is_finished());
            cancel.store(true, Ordering::Relaxed);
            let start = std::time::Instant::now();
            assert!(run.join().unwrap().is_err());
            assert!(start.elapsed().as_secs() < 2);
        });
    });
}

#[test]
fn a_long_line_is_searched_like_a_short_one() {
    // Words in two alphabets, so that a cut can fall anywhere in them.
    let text = "ab 中文b_a é".repeat(75_000);
    let text = format!("{text}\r\nab é");
    open(text.as_bytes(), "utf-8", |buffer| {
        for pattern in ["\\bab?\\b", "^ab", "a$|é$", "b_a", "\\B文|", "[^ab]?"] {
            let query = query(pattern, REGEX);
            let mut start = 0;
            let mut want = Vec::new();
            for line in text.split("\r\n") {
                let found = query.find(line, (false, false), || false);
                want.extend(
                    found
                        .iter()
                        .map(|m| start + m.start as u64..start + m.end as u64),
                );
                start += line.len() as u64 + 2;
            }
            let found = Mutex::default();
            query.search(&buffer.now(), &NEVER, &found, |_| {}).unwrap();
            let found = found.into_inner().unwrap();
            assert_eq!(found.total(), want.len() as u64, "{pattern}");
            assert!(all(&found) == want[..want.len().min(KEPT)], "{pattern}");
        }
    });
}

#[test]
fn a_match_in_a_long_line_is_whole() {
    let long = format!("x\nerror{}\ny", "a".repeat(3 << 20));
    let gone = |pattern, count| {
        open(long.as_bytes(), "utf-8", |buffer| {
            let query = query(pattern, REGEX);
            let found = search(&query, buffer);
            assert_eq!((found.total(), found.rough()), (count, false), "{pattern}");
            let (all, replaced) = query
                .replace(
                    &buffer.now(),
                    &query.template("").unwrap(),
                    &NEVER,
                    &AtomicU64::new(0),
                )
                .unwrap();
            assert_eq!(replaced as u64, count);
            buffer.replace(all, 0..0, (1, 0)).unwrap();
            assert!(buffer.len() < 10, "{pattern}");
        });
    };
    gone("error.*", 1);
    gone(".*", 3);
    // Before each other character, and one more for all of them.
    gone("a*", 10);
    // Without an end for the match, only so much of a line is looked at.
    let long = format!("x\n{}\ny", "a".repeat(17 << 20));
    open(long.as_bytes(), "utf-8", |buffer| {
        let now = buffer.now();
        let replace = |pattern| {
            let query = query(pattern, REGEX);
            let new = query.template("").unwrap();
            let result = query.replace(&now, &new, &NEVER, &AtomicU64::new(0));
            result.map(|r| r.1)
        };
        assert!(matches!(replace("x.*"), Err(ReplaceError::LongLine(2))));
        assert!(matches!(replace("x"), Ok(1)));
        assert!(search(&query("x.*", REGEX), buffer).rough());
        assert!(!search(&query("x", REGEX), buffer).rough());
    });
}

#[test]
fn a_part_of_a_match_in_a_long_line_is_not_replaced() {
    // Where the search has to cut the line depends on what is before it.
    let short = "a\n".repeat(320 << 10);
    let text = format!("{short}{}\n中", "中".repeat(1_000 << 10));
    let bytes: Vec<u8> = text.encode_utf16().flat_map(u16::to_le_bytes).collect();
    open(&bytes, "utf-16le", |buffer| {
        let query = query("中+", REGEX);
        let new = query.template("X").unwrap();
        let hits = all(&search(&query, buffer));
        assert_eq!(hits.len(), 3);
        let (now, line) = (buffer.now(), hits[0].start);
        for hit in &hits[..2] {
            let one = query.expand(&now, line, hit.clone(), &new, &NEVER);
            assert!(matches!(one, Err(ReplaceError::LongLine(_))), "{hit:?}");
        }
        let last = hits[2].clone();
        let one = query.expand(&now, last.start, last, &new, &NEVER);
        assert_eq!(one.unwrap().unwrap(), "X");
    });
}

#[test]
fn short_lines_behind_a_long_one_do_not_count_as_part_of_it() {
    let line = "a".repeat(31 << 19) + "XX\n";
    let text = line.clone() + &"b\n".repeat(1 << 20);
    open(text.as_bytes(), "utf-8", |buffer| {
        let query = query("X+", REGEX);
        let new = query.template("y").unwrap();
        let hits = all(&search(&query, buffer));
        let end = line.len() as u64 - 1;
        assert_eq!(hits, std::slice::from_ref(&(end - 2..end)));
        let one = query.expand(&buffer.now(), 0, hits[0].clone(), &new, &NEVER);
        assert_eq!(one.unwrap().unwrap(), "y");
    });
}

#[test]
fn looking_for_matches_in_a_line_can_be_stopped() {
    let query = query("x.*y|a", REGEX);
    let find = |stop| query.find("xaxa", (false, false), || stop);
    assert_eq!((find(false).len(), find(true).len()), (2, 0));
    let looks = Cell::new(0);
    let once = || looks.replace(looks.get() + 1) > 0;
    assert_eq!(query.find("xaxa", (false, false), once).len(), 1);
}

/// The library only asks for the sides of a match, so the two ways to look for
/// a word have to agree.
#[test]
fn a_literal_word_is_the_same_as_in_a_pattern() {
    let text = "中文 a中 中_ é中,中 \u{200d}中 ‿中 中\u{301} 1中 (中) 中\n中";
    for wanted in ["中", "a中", "é"] {
        let word = Options {
            word: true,
            ..PLAIN
        };
        let find = |options| query(wanted, options).find(text, (false, false), || false);
        assert_eq!(
            find(word),
            find(Options {
                regex: true,
                ..word
            }),
            "{wanted}"
        );
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(if cfg!(windows) { 64 } else { 256 }))]

    /// Whatever the encoding and the edits, the matches are those that a plain
    /// search of each line finds.
    #[test]
    fn matches_are_those_of_the_lines(
        text in "[abé中\r\n ]{0,50}",
        typed in "[ab中\r\n]{0,5}",
        encoding in prop::sample::select(vec!["utf-8", "utf-16le", "gb18030"]),
        pattern in prop::sample::select(vec!["a", "a|中b*", "^", "$", "\\bb", "é?", "[^a]+$"]),
    ) {
        let data = match encoding {
            "utf-8" => text.clone().into_bytes(),
            "utf-16le" => text.encode_utf16().flat_map(u16::to_le_bytes).collect(),
            _ => {
                let mut data = Vec::new();
                for c in text.chars() {
                    match c {
                        '中' => data.extend(b"\xd6\xd0"),
                        'é' => data.extend(b"\xa8\xa6"),
                        c => data.push(c as u8),
                    }
                }
                data
            }
        };
        open(&data, encoding, |buffer| {
            let middle = buffer.row(buffer.lines().div_ceil(2)).unwrap().end;
            buffer.edit(middle..middle, &typed, Edit::Other, 0..0).unwrap();
            let query = query(pattern, REGEX);
            let found = search(&query, buffer);
            let mut want = Vec::new();
            let whole = Viewport {
                top: 1,
                left: 0,
                rows: 99,
                width: 999,
            };
            for part in buffer.excerpts(whole, &NEVER).unwrap() {
                let found = query.find(part.text(), part.cut, || false);
                want.extend(found.iter().map(|m| part.offset(m.start)..part.offset(m.end)));
            }
            assert_eq!(all(&found), want, "{pattern} in {text:?} with {typed:?}");
        });
    }
}
