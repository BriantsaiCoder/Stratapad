use super::*;
use crate::editor::Go;

const VIEW: Viewport = Viewport {
    top: 1,
    left: 0,
    rows: 4,
    width: 40,
};
const ROWS: Rows = Some((1, 4));

struct Desk {
    doc: Document,
    dir: tempfile::TempDir,
}

fn find(text: &str, options: Options) -> Option<Arc<Find>> {
    let text = text.into();
    Some(Arc::new(Find { text, options }))
}

fn regex() -> Options {
    Options {
        regex: true,
        ..Options::default()
    }
}

impl Desk {
    fn new(text: impl AsRef<[u8]>) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.txt");
        fs::write(&path, text).unwrap();
        let (tx, _rx) = std::sync::mpsc::sync_channel(1);
        let mut doc = Document::open(&path, None, tx).unwrap();
        doc.finder.room = Room(Box::leak(Box::default()));
        Self { doc, dir }
    }

    fn look(&mut self, text: &str, options: Options) -> Frame {
        let list = Some(List {
            first: 0,
            rows: 5,
            ..List::default()
        });
        self.doc.look_for(&find(text, options), list, false);
        self.settle()
    }

    fn frame(&mut self) -> Frame {
        let cancel = AtomicBool::new(false);
        let top = self.doc.home().0;
        self.doc
            .frame(VIEW, Spot::Line(top), false, false, true, &cancel)
            .unwrap()
    }

    /// The list where it has room for that many columns.
    fn listed(&mut self, columns: usize) -> Arc<Vec<Line>> {
        let list = self.doc.finder.list.as_mut().unwrap();
        list.columns = columns;
        self.frame().found.list.unwrap().lines
    }

    /// Wait until nothing goes on in the background.
    fn settle(&mut self) -> Frame {
        let start = Instant::now();
        loop {
            assert!(start.elapsed() < Duration::from_secs(10));
            self.doc.advance().unwrap();
            let frame = self.frame();
            let finder = &self.doc.finder;
            if frame.ready && finder.due.is_none() && finder.going.is_none() && !frame.found.busy {
                return frame;
            }
            frame.notice.iter().for_each(|told| self.doc.tell(told));
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    fn run(&mut self, command: Command) -> Frame {
        self.doc.run(vec![command], false).unwrap();
        self.settle()
    }

    fn next(&mut self, forward: bool) -> (Range<u64>, String) {
        let frame = self.run(Command::FindNext {
            forward,
            rows: ROWS,
        });
        (self.doc.caret.range(), frame.found.note)
    }

    fn swap(&self, text: &str) -> Swap {
        Swap {
            find: self.doc.finder.find.clone(),
            text: text.into(),
        }
    }

    /// Only the first match is known, as if the search had been stopped there.
    fn stop_after(&mut self, first: u64) {
        let finder = &mut self.doc.finder;
        let mut hits = finder.hits.lock().unwrap();
        hits.shift(&(first + 1..u64::MAX), 0);
        assert_eq!(hits.total(), 1);
        finder.state = State::Stopped;
    }

    fn text(&self) -> String {
        let buffer = self.doc.index.as_ref().unwrap();
        let all = 0..buffer.len();
        buffer.text(all, &AtomicBool::new(false)).unwrap()
    }
}

#[test]
fn matches_are_marked_listed_and_visited_in_a_circle() {
    let mut desk = Desk::new("one two\nthree\nOne\tone\n");
    let frame = desk.look("one", Options::default());
    assert_eq!(frame.found.note, "共 3 筆");
    assert_eq!(frame.looks[0].found, [(0, 3)]);
    // A tab goes to the next stop.
    assert_eq!(frame.looks[2].found, [(0, 3), (4, 7)]);
    let list = frame.found.list.unwrap();
    assert_eq!((list.total, list.current), (2, None));
    assert_eq!(list.lines[1].number, 3);
    assert_eq!(list.lines[1].spots, [(0, 3), (4, 7)]);
    assert_eq!(desk.next(true), (0..3, "第 1 / 3 筆".into()));
    let frame = desk.frame();
    // The selection says it already.
    assert!(frame.looks[0].found.is_empty() && frame.looks[0].select == Some((0, 3)));
    assert_eq!(desk.next(true).0, 14..17);
    assert_eq!(desk.next(true).0, 18..21);
    assert_eq!(desk.next(true), (0..3, "第 1 / 3 筆（從頭繼續）".into()));
    assert_eq!(
        desk.next(false),
        (18..21, "第 3 / 3 筆（從結尾繼續）".into())
    );
    assert_eq!(desk.frame().found.list.unwrap().current, Some(1));
    assert_eq!(desk.next(false), (14..17, "第 2 / 3 筆".into()));
    // From the list.
    let list = desk.doc.finder.version;
    desk.run(Command::GoMatch(0, list));
    assert_eq!(desk.doc.caret.range(), 0..3);
    // Upper and lower case count once the reader says so.
    let case = Options {
        case: true,
        ..Options::default()
    };
    assert_eq!(desk.look("One", case).found.note, "共 1 筆");
    let frame = desk.look("none", case);
    assert_eq!(frame.found.note, "沒有符合");
    assert_eq!(desk.next(true), (0..3, "沒有符合".into()));
}

#[test]
fn matches_without_text_do_not_hold_anyone_up() {
    let mut desk = Desk::new("a\n\nb");
    let frame = desk.look("^", regex());
    assert_eq!(frame.looks[1].found, [(0, 0)]);
    let starts: Vec<_> = (0..4).map(|_| desk.next(true).0.start).collect();
    // The caret is at the first one already.
    assert_eq!(starts, [2, 3, 0, 2]);
    let starts: Vec<_> = (0..3).map(|_| desk.next(false).0.start).collect();
    assert_eq!(starts, [0, 3, 2]);
}

#[test]
fn typing_moves_the_matches_and_searches_again() {
    let mut desk = Desk::new("ab ab\nab");
    desk.look("ab", Options::default());
    desk.doc
        .run(vec![Command::Insert("ab".into())], false)
        .unwrap();
    // The others stay in place until the text rests.
    let frame = desk.frame();
    assert_eq!(frame.found.note, "共 2 筆");
    assert_eq!(desk.settle().found.note, "共 4 筆");
    desk.run(Command::Undo);
    assert_eq!(desk.frame().found.note, "共 3 筆");
    desk.run(Command::Redo);
    assert_eq!(desk.frame().found.note, "共 4 筆");
}

#[test]
fn one_match_after_the_other_is_replaced() {
    let mut desk = Desk::new("x1 x2\nx3 x1");
    desk.look(r"x(\d)", regex());
    let replace = |desk: &mut Desk, with: &str| {
        desk.run(Command::ReplaceNext(desk.swap(with), ROWS));
        (desk.text(), desk.doc.caret.range())
    };
    // The first time only shows what would be replaced.
    assert_eq!(replace(&mut desk, "<$1>"), ("x1 x2\nx3 x1".into(), 0..2));
    assert_eq!(replace(&mut desk, "<$1>"), ("<1> x2\nx3 x1".into(), 4..6));
    assert_eq!(replace(&mut desk, ""), ("<1> \nx3 x1".into(), 5..7));
    desk.run(Command::Undo);
    assert_eq!(desk.text(), "<1> x2\nx3 x1");
    let told = desk.run(Command::ReplaceNext(desk.swap("$2"), ROWS)).notice;
    assert!(told.unwrap().contains("沒有群組「2」"));
    desk.run(Command::Allow(false));
    let told = desk.run(Command::ReplaceNext(desk.swap("y"), ROWS)).notice;
    assert!(told.unwrap().contains("唯讀"));
    assert_eq!(desk.text(), "<1> x2\nx3 x1");
}

#[test]
fn a_place_without_text_is_filled_only_once() {
    let mut desk = Desk::new("a\n".repeat(6));
    desk.look("$", regex());
    let run = |desk: &mut Desk, swaps: usize| {
        let swap = Command::ReplaceNext(desk.swap(";"), ROWS);
        desk.stop_after(1);
        // Nobody waits for the next one in between.
        desk.doc.run(vec![swap; swaps], false).unwrap();
        desk.settle();
        (desk.text(), desk.doc.caret.range())
    };
    assert!(desk.doc.select(2..2));
    let text = |filled: usize| format!("a\n{}{}", "a;\n".repeat(filled), "a\n".repeat(5 - filled));
    assert_eq!(run(&mut desk, 1), (text(0), 3..3));
    assert_eq!(run(&mut desk, 1), (text(1), 6..6));
    assert_eq!(run(&mut desk, 3), (text(2), 9..9));
    // Nor when the search goes away and comes back, unless it is another one.
    let swap = Command::ReplaceNext(desk.swap(";"), ROWS);
    desk.stop_after(1);
    desk.doc.run(vec![swap.clone()], false).unwrap();
    desk.doc.look_for(&None, None, false);
    desk.look("$", regex());
    assert_eq!(run(&mut desk, 1), (text(3), 12..12));
    desk.stop_after(1);
    desk.doc.run(vec![swap], false).unwrap();
    desk.look("a?$", regex());
    desk.run(Command::ReplaceNext(desk.swap("!"), ROWS));
    assert_eq!(desk.text(), "a\na;\na;\na;\na;!\na\n");
}

#[test]
fn no_place_is_passed_when_the_new_text_is_empty() {
    let mut desk = Desk::new("\n".repeat(6));
    desk.look("$", regex());
    assert!(desk.doc.select(1..1));
    let swap = Command::ReplaceNext(desk.swap(""), ROWS);
    let mut places = Vec::new();
    for _ in 0..3 {
        desk.stop_after(0);
        desk.run(swap.clone());
        places.push(desk.doc.caret.range().start);
    }
    assert!(places.windows(2).all(|p| p[1] == p[0] + 1), "{places:?}");
}

#[test]
fn everything_is_replaced_and_restored_in_one_step() {
    let mut desk = Desk::new("ab ab\r\nab".repeat(500));
    desk.settle();
    let before = desk.text();
    desk.look("ab", Options::default());
    desk.run(Command::Insert("ab".into()));
    let all = Command::ReplaceAll(desk.swap("中文"));
    desk.doc.run(vec![all.clone()], false).unwrap();
    // Until that is done nothing else may change or be saved.
    let more = [
        Command::Insert("y".into()),
        Command::Save(Save::default()),
        Command::Restore("old".into()),
        all,
    ];
    desk.doc.run(more.to_vec(), false).unwrap();
    assert_eq!(desk.doc.take_ended().unwrap().0, Ended::Cancelled);
    let told = desk.settle().notice.unwrap();
    for part in ["無法編輯", "沒有儲存", "沒有還原", "已取代 1,501 筆"] {
        assert!(told.contains(part), "{told}");
    }
    assert_eq!(desk.text(), format!("ab{before}").replace("ab", "中文"));
    assert_eq!(desk.frame().found.note, "沒有符合");
    desk.run(Command::Undo);
    assert_eq!(desk.text(), format!("ab{before}"));
    assert_eq!(desk.frame().found.note, "共 1,501 筆");
    desk.run(Command::Undo);
    assert!(desk.text() == before && !desk.doc.dirty());
    // Stopping leaves everything as it was.
    desk.doc
        .run(
            vec![Command::ReplaceAll(desk.swap("x")), Command::StopSearch],
            false,
        )
        .unwrap();
    assert!(desk.settle().notice.unwrap().contains("已停止全部取代"));
    assert!(desk.text() == before && !desk.doc.dirty());
    let told = desk.run(Command::ReplaceAll(desk.swap("a\nb"))).notice;
    assert!(told.unwrap().contains("不能包含換行"));
    desk.look("nothing", Options::default());
    let told = desk.run(Command::ReplaceAll(desk.swap("x"))).notice;
    assert!(told.unwrap().contains("沒有需要取代"));
}

#[test]
fn a_match_beside_the_page_leaves_no_mark() {
    let mut desk = Desk::new(format!("{}ab{}ab", "x".repeat(38), "y".repeat(38)));
    desk.look("ab", Options::default());
    let marks = |desk: &mut Desk, left| {
        let cancel = AtomicBool::new(false);
        let view = Viewport { left, ..VIEW };
        let frame = desk
            .doc
            .frame(view, Spot::Line(1), false, false, false, &cancel);
        frame.unwrap().looks[0].found.clone()
    };
    assert_eq!(marks(&mut desk, 0), [(38, 40)]);
    assert_eq!(marks(&mut desk, 39), [(0, 1), (39, 40)]);
    assert_eq!(marks(&mut desk, 40), [(38, 40)]);
    // The edge of a page belongs to it for a caret, and so it does for a match
    // without text.
    desk.look("$", regex());
    assert_eq!(marks(&mut desk, 40), [(40, 40)]);
}

#[test]
fn the_list_is_exported_with_line_numbers() {
    let mut desk = Desk::new("ab ab\nc\n中ab");
    let path = desk.dir.path().join("out.txt");
    let file = desk.doc.path().to_owned();
    let start = Instant::now();
    // A disk may only know the time of the last tick.
    std::thread::sleep(Duration::from_millis(50));
    let export = |path: &Path, replace: bool| {
        let pause = Duration::from_millis(if replace { 50 } else { 0 });
        std::thread::sleep(pause);
        Command::Export {
            path: path.into(),
            asked: if replace { Instant::now() } else { start },
            open: vec![file.clone()],
        }
    };
    assert!(
        desk.run(export(&path, false))
            .notice
            .unwrap()
            .contains("沒有可以匯出")
    );
    desk.look("ab", Options::default());
    let told = desk.run(export(&path, false)).notice.unwrap();
    assert!(told.starts_with("已匯出 2 行到"), "{told}");
    let end = platform::newline();
    let expected = format!("1\tab ab{end}3\t中ab{end}");
    assert_eq!(fs::read_to_string(&path).unwrap(), expected);
    // It was not there when the reader chose the name.
    let told = desk.run(export(&path, false)).notice.unwrap();
    assert!(
        told.contains("沒有匯出") && told.contains("沒有覆蓋"),
        "{told}"
    );
    desk.doc.finder.state = State::Failed("");
    let told = desk.run(export(&path, true)).notice.unwrap();
    assert!(told.contains("搜尋沒有完成"), "{told}");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let folder = desk.dir.path().to_owned();
        let allow = |mode| fs::set_permissions(&folder, fs::Permissions::from_mode(mode)).unwrap();
        allow(0o500);
        let told = desk.run(export(&path, true)).notice.unwrap();
        allow(0o700);
        assert!(told.contains("沒有寫入權限"), "{told}");
    }
    // Another name for the file in the tab is no way around that.
    let alias = desk.dir.path().join("alias.txt");
    fs::hard_link(&file, &alias).unwrap();
    let told = desk.run(export(&alias, true)).notice.unwrap();
    assert!(told.contains("開啟在分頁中"), "{told}");
    // Where the former file went is told even after a stop.
    let (kept, source) = ("kept.old".into(), io::ErrorKind::AlreadyExists.into());
    let moved = SaveError::Moved { kept, source };
    exported(Err(moved), &path, "", true, |told| desk.doc.tell(told));
    assert!(desk.doc.take_notice().unwrap().contains("kept.old"));
    let nowhere = desk.dir.path().join("gone/out.txt");
    let told = desk.run(export(&nowhere, false)).notice.unwrap();
    assert!(told.contains("沒有匯出") && told.contains("找不到存放位置"));
}

#[test]
fn matches_that_an_edit_parts_are_exported_with_both_lines() {
    let mut desk = Desk::new("ab ab");
    desk.look("ab", Options::default());
    let to = Go::Right;
    let mut commands = vec![Command::Go { to, select: false }; 2];
    commands.extend([Command::Insert("\n".into()), Command::StopSearch]);
    desk.doc.run(commands, false).unwrap();
    let path = desk.dir.path().join("out.txt");
    let (asked, open) = (Instant::now(), Vec::new());
    let command = Command::Export { path, asked, open };
    let told = desk.run(command).notice.unwrap();
    assert!(told.starts_with("已匯出 2 行到"), "{told}");
}

#[test]
fn the_list_shows_a_line_from_its_start_unless_the_match_is_far_away() {
    let near = format!("{}ab", "x".repeat(100));
    let far = format!("{}ab", "x".repeat(101));
    let mut desk = Desk::new(format!("{near}\n{far}"));
    desk.look("ab", Options::default());
    let lines = desk.listed(120);
    assert_eq!(
        (&lines[0].text, &lines[0].spots[..]),
        (&near, &[(100, 102)][..])
    );
    let short = format!("…{}ab", "x".repeat(40));
    assert_eq!(
        (&lines[1].text, &lines[1].spots[..]),
        (&short, &[(41, 43)][..])
    );
    // Tabs before it do not push it out of sight.
    let mut desk = Desk::new("\t".repeat(60) + "ab");
    desk.look("ab", Options::default());
    let lines = desk.listed(120);
    assert_eq!(lines[0].spots.len(), 1);
    assert!(lines[0].spots[0].0 <= NEAR as usize + 1, "{:?}", lines[0]);
    // An end without text is marked there, too.
    let mut desk = Desk::new("ab\n\nabc");
    let lines = desk.look("$", regex()).found.list.unwrap().lines;
    let spots: Vec<_> = lines.iter().map(|line| line.spots[..].to_vec()).collect();
    assert_eq!(spots, [[(2, 2)], [(0, 0)], [(3, 3)]]);
}

#[test]
fn a_narrow_list_still_shows_the_match() {
    let mut text: String = (0..=100).map(|n| "x".repeat(n) + "keyword\n").collect();
    text += &("\t".repeat(30) + "keyword");
    let mut desk = Desk::new(text);
    let list = Some(List {
        first: 0,
        rows: 200,
        columns: 120,
    });
    let what = find("keyword", Options::default());
    desk.doc.look_for(&what, list, false);
    let wide = desk.settle().found.list.unwrap().lines;
    assert_eq!((wide.len(), wide[100].spots[0]), (102, (100, 107)));
    for width in [91, 61, 60] {
        for line in desk.listed(width).iter() {
            assert!(line.spots[0].1 <= width, "{width}: {line:?}");
        }
    }
    // A wider one has room for the start of the line again.
    assert_eq!(desk.listed(120), wide);
    // What counts is the room that the text takes, not its bytes.
    let mut desk = Desk::new("中".repeat(32) + "keyword");
    desk.look("keyword", Options::default());
    assert_eq!(desk.listed(91)[0].spots[..], [(64, 71)]);
    assert!(desk.listed(60)[0].text.starts_with('…'));
}

#[test]
fn what_cannot_be_searched_says_why() {
    let mut desk = Desk::new("ab(\n");
    for (text, why) in [
        ("(", "正規表示式不完整"),
        (r"(\w{100}){100}", "太複雜"),
        (r"\Aa", "不支援"),
        (r"a\nb", "不能包含換行"),
    ] {
        let found = desk.look(text, regex()).found;
        assert!(found.wrong && found.note.contains(why), "{found:?}");
    }
    let found = desk.look(&escape("b("), regex()).found;
    assert!(!found.wrong && found.note == "共 1 筆", "{found:?}");
    // An empty field looks for nothing.
    let found = desk.look("", regex()).found;
    assert_eq!((found.note.as_str(), found.busy), ("", false));
    // While the end is followed only the page is looked at.
    let cancel = AtomicBool::new(false);
    let doc = &mut desk.doc;
    doc.look_for(&find("ab", Options::default()), None, true);
    let frame = doc
        .frame(VIEW, Spot::End(0), true, false, false, &cancel)
        .unwrap();
    assert_eq!(frame.looks[0].found, [(0, 2)]);
    assert_eq!(frame.found.note, "跟隨檔尾時只標示畫面");
    let mut desk = Desk::new(b"a\0b");
    let list = Some(List {
        first: 0,
        rows: 5,
        ..List::default()
    });
    desk.doc
        .look_for(&find("a", Options::default()), list, false);
    let found = desk.frame().found;
    assert!(found.wrong && found.note.contains("二進位檔"));
}

#[test]
fn a_short_selection_is_offered_for_the_search() {
    let mut desk = Desk::new("one two\nthree");
    desk.settle();
    let word = Command::Word { line: 1, column: 5 };
    assert_eq!(desk.run(word).picked.as_deref(), Some("two"));
    assert_eq!(desk.run(Command::SelectAll).picked, None);
    // The match itself is what is looked for already.
    desk.look("t", Options::default());
    assert_eq!(desk.next(true).0, 4..5);
    assert_eq!(desk.frame().picked, None);
}

#[test]
fn a_reader_without_a_caret_goes_on_from_the_page() {
    let mut desk = Desk::new("ab\n".repeat(100));
    desk.settle();
    desk.run(Command::Allow(false));
    desk.look("ab", Options::default());
    let at = |line: u64| Command::FindNext {
        forward: true,
        rows: Some((line, 4)),
    };
    desk.run(at(50));
    assert_eq!(desk.doc.caret.at.0, 50);
    // The page of the last answer may still be on its way.
    desk.run(at(40));
    assert_eq!(desk.doc.caret.at.0, 51);
    // A stopped search can still go on step by step.
    desk.doc
        .look_for(&find("b", Options::default()), None, false);
    desk.doc.run(vec![Command::StopSearch], false).unwrap();
    assert!(desk.frame().found.note.starts_with("已停止"));
    desk.doc.finder.due = Some(Instant::now());
    desk.doc.step_search();
    let note = desk.frame().found.note;
    assert!(!note.starts_with("已停止") && note.contains('筆'), "{note}");
    desk.doc.run(vec![Command::StopSearch], false).unwrap();
    desk.run(at(52));
    assert_eq!(desk.doc.caret.range(), 154..155);
}

#[test]
fn a_file_that_changed_ends_what_reads_it() {
    let mut desk = Desk::new("ab\n".repeat(100_000));
    desk.look("ab", Options::default());
    let path = desk.dir.path().join("out.txt");
    let file = desk.doc.path().to_owned();
    let change = |desk: &mut Desk, text: &str| {
        fs::write(&file, text).unwrap();
        assert!(desk.doc.changed(true));
        // Nothing is left that would have to be asked for again and again.
        assert!(desk.doc.interval(false) > Duration::from_secs(1));
        assert!(!desk.doc.finder.busy());
        desk.doc.take_notice().unwrap_or_default()
    };
    desk.doc
        .run(
            vec![Command::Export {
                path: path.clone(),
                asked: Instant::now(),
                open: Vec::new(),
            }],
            false,
        )
        .unwrap();
    let told = change(&mut desk, "ab");
    // It can have been faster.
    assert!(told.contains("已停止匯出") != path.exists(), "{told}");
    let mut desk = Desk::new("ab\n".repeat(100_000));
    let file = desk.doc.path().to_owned();
    desk.look("ab", Options::default());
    let all = Command::ReplaceAll(desk.swap("x"));
    desk.doc.run(vec![Command::StopSearch, all], false).unwrap();
    fs::write(&file, "ab").unwrap();
    assert!(desk.doc.changed(true));
    assert!(desk.doc.interval(false) > Duration::from_secs(1));
    let told = desk.doc.take_notice().unwrap();
    assert!(told.contains("內容沒有變更"), "{told}");
}

#[test]
fn the_last_request_for_a_match_counts() {
    let mut desk = Desk::new("ab ".repeat(200_000));
    desk.look("ab", Options::default());
    let find = |forward| Command::FindNext {
        forward,
        rows: ROWS,
    };
    desk.run(find(true));
    // Without a list each step reads the text.
    desk.look("b ", Options::default());
    let caret = Command::Word { line: 1, column: 4 };
    desk.run(caret.clone());
    desk.doc.finder.state = State::Stopped;
    desk.doc.finder.hits = Arc::default();
    desk.doc.run(vec![find(true), find(false)], false).unwrap();
    desk.settle();
    assert_eq!(desk.doc.caret.range(), 1..3);
    desk.run(caret);
    desk.doc.run(vec![find(true)], false).unwrap();
    let away = Command::Word { line: 1, column: 7 };
    desk.doc.run(vec![away], false).unwrap();
    desk.settle();
    assert_eq!(desk.doc.caret.range(), 6..8);
    // A bookmark, too.
    desk.run(Command::Mark(Some(1), ROWS));
    desk.doc.run(vec![find(true)], false).unwrap();
    let mark = Command::NextMark {
        forward: true,
        rows: ROWS,
    };
    desk.doc.run(vec![mark], false).unwrap();
    desk.settle();
    assert_eq!(desk.doc.caret.range(), 0..0);
    // The caret stays where everything is replaced.
    let all = Command::ReplaceAll(desk.swap("b "));
    desk.doc.run(vec![find(true), all], false).unwrap();
    desk.settle();
    assert_eq!(desk.doc.caret.range(), 0..0);
}

#[test]
fn undoing_a_small_edit_keeps_the_other_matches() {
    let mut desk = Desk::new("ab\n".repeat(1000));
    desk.look("ab", Options::default());
    desk.run(Command::Word {
        line: 500,
        column: 0,
    });
    desk.run(Command::Insert("x".into()));
    assert_eq!(desk.frame().found.note, "共 999 筆");
    for command in [Command::Undo, Command::Redo, Command::Undo] {
        desk.doc.run(vec![command], false).unwrap();
        assert_eq!(desk.frame().found.note, "共 999 筆");
    }
    assert_eq!(desk.settle().found.note, "第 500 / 1,000 筆");
}

#[test]
fn a_very_long_match_is_replaced_if_all_of_it_is_known() {
    let mut desk = Desk::new("a".repeat(256 << 10));
    desk.look("a+", regex());
    desk.next(true);
    let one = Command::ReplaceNext(desk.swap("x"), ROWS);
    desk.run(one);
    assert_eq!(desk.text(), "x");
    let mut desk = Desk::new("a".repeat(17 << 20));
    desk.look("a+", regex());
    desk.next(true);
    let one = Command::ReplaceNext(desk.swap("x"), ROWS);
    assert!(desk.run(one).notice.unwrap().contains("內容太長"));
    // The rest of the line looks like another one.
    assert_eq!(desk.next(true).0, 16 << 20..17 << 20);
    let one = Command::ReplaceNext(desk.swap("x"), ROWS);
    assert!(desk.run(one).notice.unwrap().contains("內容太長"));
    assert_eq!(desk.text().len(), 17 << 20);
}

#[test]
fn a_file_that_turns_out_to_be_no_text_is_not_searched() {
    let mut desk = Desk::new([&b"ab\n".repeat(200_000)[..], b"\0"].concat());
    let list = Some(List {
        first: 0,
        rows: 5,
        ..List::default()
    });
    desk.doc
        .look_for(&find("ab", Options::default()), list, false);
    assert!(desk.doc.finder.query.is_some());
    let start = Instant::now();
    while desk.doc.finder.query.is_some() {
        assert!(start.elapsed() < Duration::from_secs(10));
        desk.frame();
        desk.doc.advance().unwrap();
        std::thread::sleep(Duration::from_millis(1));
    }
    let frame = desk.frame();
    assert_eq!(frame.found.note, "二進位檔不能搜尋");
    assert!(frame.found.wrong && frame.looks.iter().all(|look| look.found.is_empty()));
}

#[test]
fn nothing_is_replaced_for_an_older_request() {
    let mut desk = Desk::new("ab c");
    desk.look("ab", Options::default());
    desk.next(true);
    let new = desk.swap("x");
    desk.look("a", Options::default());
    for command in [
        Command::ReplaceNext(new.clone(), ROWS),
        Command::ReplaceAll(new),
    ] {
        assert!(desk.run(command).notice.unwrap().contains("剛剛變更"));
        assert_eq!(desk.text(), "ab c");
    }
}

#[test]
fn undoing_everything_does_not_claim_that_nothing_matches() {
    let mut desk = Desk::new("ab ab\nab");
    desk.look("ab", Options::default());
    let frame = desk.run(Command::ReplaceAll(desk.swap("x")));
    assert!(frame.notice.unwrap().contains("已取代 3 筆"));
    assert_eq!(desk.frame().found.note, "沒有符合");
    desk.doc.run(vec![Command::Undo], false).unwrap();
    assert_eq!(desk.frame().found.note, "等候搜尋…");
    // Nobody who asks for a match has to wait until the text rests.
    let next = Command::FindNext {
        forward: true,
        rows: ROWS,
    };
    desk.doc.run(vec![next], false).unwrap();
    let start = Instant::now();
    desk.settle();
    assert!(start.elapsed() < REST / 2);
    assert_eq!(desk.doc.caret.range(), 0..2);
}

#[test]
fn a_match_far_behind_the_start_of_its_line_is_replaced_only_if_it_is_one() {
    // Nothing tells where a character starts in Big5, so the line is read.
    let mut text = b"a".repeat(3000);
    text.extend(b"b \xa4\xa4b");
    let mut desk = Desk::new(&text);
    desk.doc = Document::open(desk.doc.path(), Some("big5"), desk.doc.wake.clone()).unwrap();
    desk.look(r"\bb", regex());
    let b = desk.doc.index.as_ref().unwrap().len() - 1;
    for at in [3000, b] {
        assert!(desk.doc.select(at..at + 1));
        desk.run(Command::ReplaceNext(desk.swap("x"), ROWS));
        assert!(!desk.text().contains('x'));
    }
}

#[test]
fn a_reader_who_scrolls_while_waiting_goes_on_from_the_new_page() {
    let mut desk = Desk::new("ab\n".repeat(200_000));
    desk.settle();
    desk.run(Command::Allow(false));
    desk.look("ab", Options::default());
    desk.doc.finder.state = State::Stopped;
    desk.doc.finder.hits = Arc::default();
    let at = |line: u64| Command::FindNext {
        forward: true,
        rows: Some((line, 4)),
    };
    desk.doc.run(vec![at(1), at(100_000)], false).unwrap();
    desk.settle();
    assert_eq!(desk.doc.caret.at.0, 100_000);
}

#[test]
fn damaged_bytes_beside_a_match_stay_as_they_are() {
    let raw = |desk: &Desk| {
        let mut raw = Vec::new();
        let now = desk.doc.index.as_ref().unwrap().now();
        now.read(&AtomicBool::new(false), false, |chunk| {
            raw.extend_from_slice(chunk.text);
            std::ops::ControlFlow::Continue(chunk.text.len())
        })
        .unwrap();
        raw
    };
    let read = |text: &[u8]| {
        let mut desk = Desk::new(text);
        let wake = desk.doc.wake.clone();
        desk.doc = Document::open(desk.doc.path(), Some("utf-8"), wake).unwrap();
        desk
    };
    let mut desk = read(b"a\xffb c");
    desk.look(r"\S+", regex());
    for want in [&b"a\xffb c"[..], b"x\xffb c", b"x\xffx c"] {
        desk.run(Command::ReplaceNext(desk.swap("x"), ROWS));
        assert_eq!(raw(&desk), want);
    }
    // They cannot go into the new text either.
    let mut desk = read(b"a\xffb");
    desk.look("a(?-u:(.))b", regex());
    desk.next(true);
    let told = desk
        .run(Command::ReplaceNext(desk.swap("[$1]"), ROWS))
        .notice;
    assert!(told.unwrap().contains("無法解讀"));
    assert_eq!(raw(&desk), b"a\xffb");
}

#[test]
fn a_replacement_can_start_at_the_very_end() {
    let wide: Vec<u8> = "ab\n".encode_utf16().flat_map(u16::to_le_bytes).collect();
    for (text, label) in [
        (&b"ab\n"[..], "utf-8"),
        (b"ab\n", "big5"),
        (&wide, "utf-16le"),
    ] {
        let mut desk = Desk::new(text);
        let wake = desk.doc.wake.clone();
        desk.doc = Document::open(desk.doc.path(), Some(label), wake).unwrap();
        desk.look("ab", Options::default());
        let end = desk.doc.index.as_ref().unwrap().len();
        assert!(desk.doc.select(end..end));
        let one = Command::ReplaceNext(desk.swap("x"), ROWS);
        desk.run(one);
        assert_eq!(
            (desk.text().as_str(), desk.doc.caret.range().start),
            ("ab\n", 0),
            "{label}"
        );
    }
}

#[test]
fn a_match_that_an_edit_ended_is_not_gone_to() {
    let mut desk = Desk::new("cat dog cat cat");
    let word = Options {
        word: true,
        ..Options::default()
    };
    desk.look("cat", word);
    assert!(desk.doc.select(3..3));
    let back = Command::FindNext {
        forward: false,
        rows: ROWS,
    };
    desk.doc
        .run(vec![Command::Insert("s".into()), back], false)
        .unwrap();
    assert_eq!(desk.frame().found.note, "正在找下一筆…");
    desk.settle();
    assert_eq!(desk.doc.caret.range(), 13..16);
    // Whoever exports what is left from before gets to know it.
    let path = desk.dir.path().join("out.txt");
    let export = Command::Export {
        path,
        asked: Instant::now(),
        open: Vec::new(),
    };
    let edit = Command::Insert("x".into());
    desk.doc
        .run(vec![edit, Command::StopSearch], false)
        .unwrap();
    let told = desk.run(export).notice.unwrap();
    assert!(told.contains("編輯前"), "{told}");
}

#[test]
fn nothing_is_put_behind_a_match_that_reaches_the_caret() {
    let mut desk = Desk::new("abc");
    desk.look(".*", regex());
    assert!(desk.doc.select(3..3));
    desk.run(Command::ReplaceNext(desk.swap("x"), ROWS));
    assert_eq!(desk.text(), "abc");
}

#[test]
fn a_part_of_a_long_line_has_no_start_and_end_of_its_own() {
    let mut desk = Desk::new(format!("b{}b", "a".repeat(300_000)));
    let mut found = |text| {
        desk.look(text, regex());
        let view = Viewport {
            left: 150_000,
            ..VIEW
        };
        let cancel = AtomicBool::new(false);
        let frame = desk
            .doc
            .frame(view, Spot::Line(1), false, false, true, &cancel);
        frame.unwrap().looks[0].found.clone()
    };
    assert_eq!(found("a+"), [(0, 40)]);
    assert_eq!(found("^a+"), []);
    assert_eq!(found("a+$"), []);
}

#[test]
fn a_document_with_a_replacement_on_its_way_is_not_left_without_asking() {
    let mut desk = Desk::new("ab\n".repeat(100_000));
    desk.look("ab", Options::default());
    let all = Command::ReplaceAll(desk.swap("x"));
    desk.doc.run(vec![all.clone()], false).unwrap();
    // Whoever follows the file now would lose what comes in a moment.
    assert!(desk.doc.unsaved() && !desk.doc.dirty());
    desk.run(Command::StopSearch);
    if !desk.doc.dirty() {
        assert!(!desk.doc.unsaved());
        desk.run(all);
    }
    assert!(desk.doc.unsaved() && desk.doc.dirty());
}

#[test]
fn a_match_that_could_not_be_replaced_stays_selected() {
    let mut desk = Desk::new("ab ab");
    desk.look("ab", Options::default());
    assert_eq!(desk.next(true).0, 0..2);
    let one = Command::ReplaceNext(desk.swap("x"), ROWS);
    let writer = fs::File::options()
        .append(true)
        .open(desk.doc.path())
        .unwrap();
    let told = desk.run(one.clone()).notice;
    if desk.text() != "ab ab" {
        // Only Windows can keep others from writing while a document is edited.
        return;
    }
    assert!(told.unwrap().contains("正在寫入"));
    assert_eq!(
        (desk.text().as_str(), desk.doc.caret.range()),
        ("ab ab", 0..2)
    );
    drop(writer);
    desk.run(one);
    assert_eq!(
        (desk.text().as_str(), desk.doc.caret.range()),
        ("x ab", 2..4)
    );
}

#[test]
fn a_caret_far_into_a_line_does_not_hold_up_the_text() {
    let mut desk = Desk::new("xa".repeat(200_000));
    desk.settle();
    let end = desk.doc.index.as_ref().unwrap().len();
    for text in ["x.*y|a", "(x.*y|a)?"] {
        // Both the way there and the rest of the line are long.
        // The search itself takes long, so it does not get to start here.
        desk.doc.look_for(&find(text, regex()), None, false);
        assert!(desk.doc.select(end..end));
        let start = Instant::now();
        let one = Command::ReplaceNext(desk.swap("-"), ROWS);
        desk.doc.run(vec![one], false).unwrap();
        assert!(start.elapsed() < Duration::from_secs(4), "{text}");
        assert!(!desk.doc.dirty());
    }
}

#[test]
fn only_so_many_searches_run_at_a_time() {
    let mut desk = Desk::new("ab ab");
    desk.settle();
    let room = desk.doc.finder.room;
    let others: Vec<_> = std::iter::from_fn(|| room.start()).collect();
    assert_eq!(others.len(), MAX_RUNNING);
    let list = Some(List {
        first: 0,
        rows: 5,
        ..List::default()
    });
    desk.doc
        .look_for(&find("ab", Options::default()), list, false);
    let next = Command::FindNext {
        forward: true,
        rows: ROWS,
    };
    desk.doc.run(vec![next], false).unwrap();
    desk.doc.advance().unwrap();
    let finder = &desk.doc.finder;
    let none = finder.job.is_none() && finder.seek.is_none();
    assert!(none && finder.due.is_some());
    drop(others);
    assert_eq!(desk.settle().found.note, "第 1 / 2 筆");
}

#[test]
fn an_edit_during_the_first_search_leaves_no_doubt_about_the_next() {
    let mut desk = Desk::new("ab\n".repeat(100_000));
    desk.settle();
    desk.doc
        .look_for(&find("ab", Options::default()), None, false);
    desk.doc.advance().unwrap();
    let start = Instant::now();
    while desk.doc.finder.hits.lock().unwrap().total() == 0 {
        assert!(start.elapsed() < Duration::from_secs(10));
    }
    let edit = Command::Insert("x".into());
    desk.doc.run(vec![edit], false).unwrap();
    assert!(desk.doc.finder.stale);
    desk.settle();
    assert!(desk.doc.finder.state == State::Done && !desk.doc.finder.stale);
}

#[test]
fn marks_that_take_long_can_be_given_up() {
    let mut desk = Desk::new(format!("{}\n", "xa".repeat(30_000)).repeat(40));
    desk.settle();
    // Each attempt reads the rest of the line.
    desk.doc.look_for(&find("x.*y|a", regex()), None, false);
    let cancel = AtomicBool::new(false);
    std::thread::scope(|scope| {
        scope.spawn(|| {
            std::thread::sleep(Duration::from_millis(200));
            cancel.store(true, Ordering::Relaxed);
        });
        let start = Instant::now();
        let view = Spot::Line(1);
        let frame = desk.doc.frame(VIEW, view, false, false, true, &cancel);
        let failed = frame.err().map(|e| e.kind());
        assert_eq!(failed, Some(io::ErrorKind::Interrupted));
        assert!(start.elapsed() < Duration::from_secs(2));
    });
}

#[test]
fn a_match_that_a_replacement_made_is_not_passed() {
    let mut desk = Desk::new("xfoo foo");
    desk.look(r"x|\bfoo", regex());
    assert_eq!(desk.next(true).0, 0..1);
    let one = Command::ReplaceNext(desk.swap(" "), ROWS);
    desk.run(one.clone());
    assert_eq!(
        (desk.text().as_str(), desk.doc.caret.range()),
        (" foo foo", 1..4)
    );
    desk.run(one);
    assert_eq!(
        (desk.text().as_str(), desk.doc.caret.range()),
        ("   foo", 3..6)
    );
}

#[test]
fn a_match_that_was_just_typed_is_not_passed() {
    let mut desk = Desk::new("ab -- ab");
    desk.look("ab", Options::default());
    assert!(desk.doc.select(3..3));
    let first = |doc: &mut Document| doc.select(0..2);
    desk.doc
        .run(vec![Command::Insert("ab".into())], false)
        .unwrap();
    assert!(first(&mut desk.doc));
    let one = Command::ReplaceNext(desk.swap("x"), ROWS);
    desk.run(one);
    assert_eq!(
        (desk.text().as_str(), desk.doc.caret.range()),
        ("x ab-- ab", 2..4)
    );
}

#[test]
fn a_search_that_ends_keeps_no_matches() {
    let mut desk = Desk::new("ab ab");
    desk.look("ab", Options::default());
    assert_eq!(desk.doc.finder.hits.lock().unwrap().total(), 2);
    desk.doc.look_for(&None, None, false);
    assert_eq!(desk.doc.finder.hits.lock().unwrap().total(), 0);
    assert!(desk.doc.finder.query.is_none() && !desk.doc.finder.busy());
}

#[test]
fn a_replacement_is_undone_without_what_was_typed_before() {
    let mut desk = Desk::new("");
    desk.settle();
    for c in ["a", "b", "c"] {
        desk.run(Command::Insert(c.into()));
    }
    desk.look("$", regex());
    desk.run(Command::ReplaceNext(desk.swap(";"), ROWS));
    assert_eq!(desk.text(), "abc;");
    desk.run(Command::Undo);
    assert_eq!(desk.text(), "abc");
}

#[test]
fn nothing_in_the_place_of_nothing_is_no_change() {
    let mut desk = Desk::new("ab\nc");
    desk.look("^", regex());
    let told = desk.run(Command::ReplaceAll(desk.swap(""))).notice;
    assert!(told.unwrap().contains("內容沒有變更"));
    assert!(!desk.doc.dirty());
    // Neither is the same text again.
    desk.look("[a-c]+", regex());
    let told = desk.run(Command::ReplaceAll(desk.swap("$0"))).notice;
    assert!(told.unwrap().contains("內容沒有變更"));
    assert!(!desk.doc.dirty());
}

#[test]
fn a_page_does_not_wait_for_all_marks_if_they_take_long() {
    // Each line alone takes a part of the second on a fast computer, too.
    let rows = 200;
    let mut desk = Desk::new(format!("{}\n", "xaxxaaaxaa".repeat(1600)).repeat(rows));
    desk.settle();
    desk.doc
        .look_for(&find("x[xa]*x[xa]{100}y|a", regex()), None, false);
    let (view, cancel) = (Viewport { rows, ..VIEW }, AtomicBool::new(false));
    let frame = desk
        .doc
        .frame(view, Spot::Line(1), false, false, true, &cancel);
    let looks = frame.unwrap().looks;
    assert_eq!(looks.len(), rows);
    assert!(!looks[0].found.is_empty() && looks[rows - 1].found.is_empty());
}

#[test]
fn a_replacement_that_was_stopped_holds_up_nothing() {
    // Without a match, this is a single step that nothing can interrupt. The
    // text does not repeat itself, so that every character takes its time.
    let long = if cfg!(debug_assertions) {
        7_000
    } else {
        100_000
    };
    let bit = |i: u32| if i.count_ones() & 1 == 0 { '0' } else { '1' };
    let mut desk = Desk::new((0..long).map(bit).collect::<String>());
    desk.settle();
    let slow = find("[01]*1[01]{5000}[23]", regex());
    desk.doc.look_for(&slow, None, false);
    let all = Command::ReplaceAll(desk.swap("x"));
    desk.doc.run(vec![all], false).unwrap();
    std::thread::sleep(Duration::from_millis(50));
    assert!(desk.doc.unsaved() && desk.doc.finder.replacing());
    let start = Instant::now();
    let edit = Command::Insert("ab".into());
    desk.doc
        .run(vec![Command::StopSearch, edit], false)
        .unwrap();
    assert!(start.elapsed() < Duration::from_millis(300));
    assert!(desk.doc.take_notice().unwrap().contains("已停止全部取代"));
    assert_eq!(desk.doc.index.as_ref().unwrap().len(), u64::from(long) + 2);
    // The thread still counts.
    assert_eq!(desk.doc.finder.room.0.load(Ordering::Relaxed), 1);
}

#[test]
fn an_end_that_an_edit_moved_behind_a_match_is_no_other_one() {
    let mut desk = Desk::new("a\n");
    desk.look(".*", regex());
    assert!(desk.doc.select(1..2));
    let cut = Command::Erase {
        forward: true,
        word: false,
    };
    desk.doc.run(vec![cut], false).unwrap();
    desk.doc.go_match(1, desk.doc.finder.version);
    assert_eq!(desk.doc.caret.range(), 1..1);
    desk.run(Command::ReplaceNext(desk.swap("x"), ROWS));
    assert_eq!(desk.text(), "a");
}

#[test]
fn a_part_of_a_character_shows_as_selected() {
    let mut desk = Desk::new("xe\u{301}z");
    desk.look("e", Options::default());
    assert_eq!(desk.next(true).0, 1..2);
    let looks = desk.frame().looks;
    assert_eq!(looks[0].select, Some((1, 2)));
}

#[test]
fn a_row_of_a_former_list_leads_nowhere() {
    let mut desk = Desk::new("ab\nab\nab");
    let list = desk.look("ab", Options::default()).found.list.unwrap();
    assert!(desk.doc.select(0..2));
    desk.run(Command::Insert("x".into()));
    let at = desk.doc.caret.range();
    let told = desk.run(Command::GoMatch(1, list.version)).notice;
    assert!(told.unwrap().contains("再選一次"));
    assert_eq!(desk.doc.caret.range(), at);
    let list = desk.frame().found.list.unwrap();
    desk.run(Command::GoMatch(1, list.version));
    assert_eq!(desk.doc.caret.range(), 5..7);
}

#[test]
fn the_next_match_after_a_replacement_is_one_of_the_list() {
    let mut desk = Desk::new("aaaaa");
    desk.look("aa", Options::default());
    assert_eq!(desk.next(true).0, 0..2);
    let one = Command::ReplaceNext(desk.swap("a"), ROWS);
    desk.doc.run(vec![one], false).unwrap();
    desk.settle();
    assert_eq!(
        (desk.text().as_str(), desk.doc.caret.range()),
        ("aaaa", 2..4)
    );
}

#[test]
fn the_caret_is_at_the_same_end_after_undoing_everything() {
    let mut desk = Desk::new("ab ab");
    desk.look("ab", Options::default());
    assert!(desk.doc.select(3..3));
    let to = Go::Home;
    desk.run(Command::Go { to, select: true });
    assert!(desk.doc.caret.ends().start > desk.doc.caret.ends().end);
    desk.run(Command::ReplaceAll(desk.swap("x")));
    desk.run(Command::Undo);
    assert!(desk.doc.caret.ends().start > desk.doc.caret.ends().end);
}

#[test]
fn a_page_reads_only_so_much_of_characters_without_a_width() {
    let mut desk = Desk::new(format!("x{}\nx", "\u{200b}".repeat(1 << 17)));
    desk.look("\u{200b}", Options::default());
    let looks = desk.frame().looks;
    assert!(looks[0].found.len() <= 1, "{}", looks[0].found.len());
    let index = desk.doc.index.as_mut().unwrap();
    let never = AtomicBool::new(false);
    let rows = index.excerpts(VIEW, &never).unwrap();
    assert!(rows[0].text().len() < 3 << 17 && rows[0].cut.1);
}

#[test]
fn a_row_from_before_an_edit_only_leads_to_its_place() {
    let mut desk = Desk::new("cat\ncat");
    let word = Options {
        word: true,
        ..Options::default()
    };
    desk.look("cat", word);
    assert!(desk.doc.select(3..3));
    desk.doc
        .run(vec![Command::Insert("s".into())], false)
        .unwrap();
    desk.frame();
    assert!(desk.doc.finder.stale);
    // It leads to the place, but selects nothing that may be no match.
    desk.doc.go_match(0, desk.doc.finder.version);
    assert_eq!(desk.doc.caret.range(), 0..0);
    desk.run(Command::ReplaceNext(desk.swap("x"), ROWS));
    assert_eq!(desk.text(), "cats\ncat");
    assert_eq!(desk.doc.caret.range(), 5..8);
}

#[test]
fn a_new_place_is_not_counted_in_an_old_list() {
    let mut desk = Desk::new("a a");
    desk.look("a", Options::default());
    let typed = Command::Insert("a a ".into());
    desk.doc.run(vec![typed], false).unwrap();
    let due = desk.doc.finder.due.take();
    assert_eq!(desk.next(true).0, 4..5);
    assert!(desk.doc.finder.stale);
    assert_eq!(desk.frame().found.note, "共 1 筆");
    desk.doc.finder.due = due;
    assert_eq!(desk.settle().found.note, "第 3 / 4 筆");
}

#[test]
fn a_match_without_text_shows_where_nothing_can_be_typed() {
    let mut desk = Desk::new("ab\nc");
    desk.run(Command::Allow(false));
    desk.look("$", regex());
    let shown = |desk: &mut Desk| {
        let frame = desk.frame();
        let carets = frame.looks.iter().map(|look| look.caret);
        (carets.collect::<Vec<_>>(), frame.caret)
    };
    assert_eq!(shown(&mut desk), (vec![None, None], None));
    desk.next(true);
    assert_eq!(shown(&mut desk), (vec![Some(2), None], Some((1, 2))));
    desk.next(true);
    assert_eq!(shown(&mut desk), (vec![None, Some(1)], Some((2, 1))));
}

#[test]
fn a_list_tells_if_it_does_not_hold_all_matches() {
    for (more, cut) in [(0, false), (1, true)] {
        let mut desk = Desk::new("a".repeat(KEPT + more));
        let frame = desk.look("a", Options::default());
        assert_eq!(frame.found.list.unwrap().cut, cut);
    }
}

#[test]
fn the_same_text_for_a_match_is_no_edit() {
    let mut desk = Desk::new("ab ab");
    desk.look("a(b)", regex());
    desk.next(true);
    desk.run(Command::ReplaceNext(desk.swap("a$1"), ROWS));
    assert_eq!(desk.doc.caret.range(), 3..5);
    assert!(!desk.doc.dirty());
    desk.run(Command::Undo);
    assert_eq!(desk.text(), "ab ab");
    assert!(!desk.doc.dirty());
}

#[test]
fn letters_that_join_what_follows_stay_in_the_order_of_typing() {
    let go = |to| Command::Go { to, select: false };
    let back = Command::Erase {
        forward: false,
        word: false,
    };
    let type_at = |text: &str, place: [Go; 2], keys: [Command; 2]| {
        let mut desk = Desk::new(text);
        let commands = place.map(go).into_iter().chain(keys);
        commands.for_each(|command| drop(desk.run(command)));
        desk.text()
    };
    let key = |text: &str| Command::Insert(text.into());
    let (word, second) = ("सकष", [Go::Right, Go::Right]);
    let typed = type_at(word, second, [key("\u{94d}"), key("र")]);
    assert_eq!(typed, "सक\u{94d}रष");
    let typed = type_at(word, second, [key("\u{94d}"), back.clone()]);
    // This takes the whole letter that was just completed, and no other one.
    assert_eq!(typed, "सष");
    let (accent, below) = ("z\n\u{301}", [Go::Rows(1), Go::Home]);
    let typed = type_at(accent, below, [key("a"), key("b")]);
    assert_eq!(typed, "z\nab\u{301}");
    assert_eq!(type_at(accent, below, [key("a"), back]), accent);
}

#[test]
fn a_part_of_a_match_is_not_replaced() {
    let mut desk = Desk::new("abc d");
    desk.look(r"\w+", regex());
    assert!(desk.doc.select(1..3));
    desk.run(Command::ReplaceNext(desk.swap("x"), ROWS));
    assert_eq!(
        (desk.text().as_str(), desk.doc.caret.range()),
        ("abc d", 4..5)
    );
    assert!(desk.doc.select(0..3));
    desk.run(Command::ReplaceNext(desk.swap("x"), ROWS));
    assert_eq!(desk.text(), "x d");
    // Now this one belongs to a longer one.
    let mut desk = Desk::new("a b");
    desk.look(r"\w+", regex());
    assert!(desk.doc.select(1..2));
    desk.doc
        .run(vec![Command::Insert("c".into())], false)
        .unwrap();
    desk.doc.go_match(1, desk.doc.finder.version);
    assert_eq!(desk.doc.caret.range(), 2..2);
    desk.next(true);
    assert_eq!(desk.doc.caret.range(), 0..3);
}

/// What a search in the folder found at this place of the file.
fn goal(doc: &Document, line: u64, at: Range<u64>) -> Goal {
    Goal {
        at,
        near: Near {
            line,
            at: 0,
            bytes: doc.stamp.bytes,
            modified: doc.stamp.modified,
        },
        encoding: doc.encoding(),
        find: find("hit", Options::default()).unwrap(),
    }
}

#[test]
fn a_match_in_a_file_that_was_converted_is_not_looked_for_at_its_place() {
    let chinese = b"\xa4\xa4\xa4\xe5\xb4\xfa\xb8\xd5\xa4\xba\xaee\xa1A\xb3o\xacO\xa4\x40\xad\xd3\xc0\xc9\xae\xd7\xa1C";
    let mut desk = Desk::new([chinese, &b"hit, and more\n"[..]].concat());
    assert_eq!(desk.settle().encoding, "Big5");
    desk.run(Command::Insert("😀".into()));
    desk.run(Command::Save(crate::editor::Save {
        utf8: true,
        ..Default::default()
    }));
    while desk.doc.saving() {
        desk.settle();
    }
    assert!(!desk.doc.unsaved() && desk.doc.encoding() == "UTF-8");
    let now = fs::read_to_string(desk.dir.path().join("a.txt")).unwrap();
    let at = now.find("hit").unwrap() as u64;
    let hit = goal(&desk.doc, 1, at..at + 3);
    let told = "文件編輯過，已移到原本的行號。重新載入後可移到符合的文字。";
    assert_eq!(desk.doc.other_than(&hit), told);
    desk.run(Command::Show(hit));
    assert!(desk.doc.caret.range().is_empty());
}

#[test]
fn a_match_of_the_folder_stays_while_the_document_looks_for_something_else() {
    let mut desk = Desk::new("no\nhit\nmore\n");
    desk.look("more", Options::default());
    let mut hit = goal(&desk.doc, 2, 3..6);
    // The log went on after the search in the folder.
    hit.near.bytes -= 5;
    desk.run(Command::Show(hit));
    assert_eq!(desk.doc.caret.range(), 3..6);
    let mut gone = goal(&desk.doc, 3, 7..10);
    gone.near.bytes -= 5;
    desk.run(Command::Show(gone));
    assert_eq!(desk.doc.caret.range(), 7..7);
}

#[test]
fn a_match_from_the_folder_is_replaced_only_if_the_document_has_it_too() {
    let mut desk = Desk::new("abc d");
    desk.look(r"\w+", regex());
    let part = goal(&desk.doc, 1, 1..3);
    desk.run(Command::Show(part));
    assert_eq!(desk.doc.caret.range(), 1..3);
    desk.run(Command::ReplaceNext(desk.swap("x"), ROWS));
    assert_eq!(desk.text(), "abc d");
    let whole = goal(&desk.doc, 1, 0..3);
    desk.run(Command::Show(whole));
    desk.run(Command::ReplaceNext(desk.swap("x"), ROWS));
    assert_eq!(desk.text(), "x d");
}

#[test]
fn a_match_far_to_the_right_comes_into_view_once_the_index_is_there() {
    // A file of that size is shown before its index is there.
    let lines = "line\n".repeat(1 << 20);
    let text = format!("{}{}hit\n{lines}", "line\n".repeat(9), "-".repeat(200));
    let at = text.find("hit").unwrap() as u64;
    // The reader waits, or goes on before the match can be selected.
    for moves in [false, true] {
        let mut desk = Desk::new(&text);
        let hit = goal(&desk.doc, 10, at..at + 3);
        desk.doc.run(vec![Command::Show(hit)], false).unwrap();
        let (mut view, mut spot) = (VIEW, Spot::Line(1));
        let mut frame = |desk: &mut Desk, top: Option<u64>| {
            spot = top.map_or(spot, Spot::Line);
            let cancel = AtomicBool::new(false);
            let doc = &mut desk.doc;
            let frame = doc.frame(view, spot, false, false, false, &cancel);
            let frame = frame.unwrap();
            (view.left, spot) = (frame.left, frame.spot);
            (frame.spot, frame.left, frame.ready)
        };
        assert_eq!(frame(&mut desk, None), (Spot::Line(8), 0, false));
        assert_eq!(frame(&mut desk, None), (Spot::Line(8), 0, false));
        if moves {
            frame(&mut desk, Some(9));
        }
        let start = Instant::now();
        while desk.doc.index.is_none() {
            assert!(start.elapsed() < Duration::from_secs(10));
            desk.doc.advance().unwrap();
        }
        assert_eq!(desk.doc.caret.range(), at..at + 3);
        let (top, left) = if moves { (9, 0) } else { (8, 163) };
        assert_eq!(frame(&mut desk, None), (Spot::Line(top), left, true));
        assert_eq!(desk.doc.take_reached(), !moves);
        // It stays wherever the reader goes from there.
        assert_eq!(frame(&mut desk, Some(1)).0, Spot::Line(1));
    }
}

#[test]
fn a_match_comes_into_view_although_its_first_page_was_given_up() {
    let lines = "line\n".repeat(1 << 20);
    let text = format!("{}{}hit\n{lines}", "line\n".repeat(9), "-".repeat(200));
    let at = text.find("hit").unwrap() as u64;
    // The page is stopped, or the window gets it after the index is there.
    for stopped in [true, false] {
        let mut desk = Desk::new(&text);
        let hit = goal(&desk.doc, 10, at..at + 3);
        desk.doc.run(vec![Command::Show(hit)], false).unwrap();
        let (asked, go) = (Spot::Line(10), AtomicBool::new(false));
        let doc = &mut desk.doc;
        let first = doc.frame(VIEW, asked, false, false, false, &AtomicBool::new(stopped));
        assert_eq!(first.is_err(), stopped);
        // This one starts the index, if the first did not come that far.
        if stopped {
            let page = doc.frame(VIEW, asked, false, false, false, &go).unwrap();
            assert_eq!((page.spot, page.ready), (Spot::Line(8), false));
        }
        let start = Instant::now();
        while doc.index.is_none() {
            assert!(start.elapsed() < Duration::from_secs(10));
            doc.advance().unwrap();
        }
        let page = doc.frame(VIEW, asked, false, false, false, &go).unwrap();
        assert_eq!((page.spot, page.left), (Spot::Line(8), 163));
    }
}

#[test]
fn a_search_without_news_shows_no_other_page() {
    let mut desk = Desk::new("01".repeat(10_000));
    desk.settle();
    let slow = find("[01]*1[01]{5000}[23]", regex());
    desk.doc.look_for(&slow, None, false);
    let busy = |desk: &Desk| desk.doc.finder.job.is_some();
    assert!(desk.doc.step_search() && busy(&desk));
    assert!(!desk.doc.step_search() && busy(&desk));
}

#[test]
fn a_single_match_that_takes_long_holds_up_no_page() {
    let mut desk = Desk::new("ab");
    desk.look("a|b", regex());
    desk.settle();
    let slow = |finder: &mut Finder, cancel: &AtomicBool| {
        let start = Instant::now();
        let found = finder.marks(vec![()], cancel, |_, _, _| {
            std::thread::sleep(3 * PATIENCE);
            Vec::new()
        });
        assert!(found.is_empty());
        start.elapsed()
    };
    // A page that nobody wants any more ends at once, and leaves room.
    let gone = AtomicBool::new(true);
    for _ in 0..9 {
        assert!(slow(&mut desk.doc.finder, &gone) < PATIENCE / 2);
    }
    assert_eq!(Arc::strong_count(&desk.doc.finder.marking), 3);
    assert!(!desk.doc.finder.tough);
    desk.doc.finder.marking = Arc::default();
    let took = slow(&mut desk.doc.finder, &AtomicBool::new(false));
    assert!((PATIENCE..2 * PATIENCE).contains(&took) && desk.doc.finder.tough);
    // The next page does not try again, but another search does.
    assert!(desk.frame().looks.iter().all(|look| look.found.is_empty()));
    desk.look("b", regex());
    assert!(!desk.frame().looks[0].found.is_empty());
}

#[test]
fn a_caret_never_stays_inside_a_character() {
    let go = |to| Command::Go { to, select: false };
    let mut desk = Desk::new("ae\u{301}b");
    desk.look("e", Options::default());
    assert_eq!(desk.next(true).0, 1..2);
    desk.run(go(Go::Right));
    assert_eq!(desk.doc.caret.range(), 4..4);
    desk.look("\u{301}", Options::default());
    desk.next(true);
    desk.run(go(Go::Left));
    assert_eq!(desk.doc.caret.range(), 1..1);
    // A row from before an edit leads to the same place.
    desk.settle();
    desk.doc
        .run(vec![go(Go::Home), Command::Insert("x".into())], false)
        .unwrap();
    assert!(desk.doc.finder.stale);
    desk.doc.go_match(0, desk.doc.finder.version);
    assert_eq!(desk.doc.caret.range(), 2..2);
}

#[test]
fn a_file_that_is_to_be_read_again_is_not_searched() {
    let mut desk = Desk::new("ab");
    desk.settle();
    desk.doc.stale = true;
    desk.doc
        .look_for(&find("ab", Options::default()), None, false);
    assert!(desk.doc.finder.due.is_some());
    assert!(desk.doc.interval(false) >= Duration::from_secs(1));
}

#[test]
fn a_replacement_that_is_ready_can_still_be_stopped() {
    let ready = |doc: &Document| match doc.finder.task.as_ref().map(|task| &task.work) {
        Some(Work::Replace(thread)) => thread.is_finished(),
        _ => panic!("no replacement"),
    };
    for again in [false, true] {
        let mut desk = Desk::new("ab ab");
        desk.look("ab", Options::default());
        let all = Command::ReplaceAll(desk.swap("x"));
        desk.doc.run(vec![all.clone()], false).unwrap();
        while !ready(&desk.doc) {
            std::thread::yield_now();
        }
        let mut commands = if again { vec![all] } else { Vec::new() };
        commands.push(Command::StopSearch);
        desk.doc.stop_first(Some(&mut commands));
        // Alone it leaves the search alone, but one more must not start.
        assert_eq!(commands.len(), if again { 2 } else { 0 });
        desk.doc.run(commands, false).unwrap();
        let told = desk.settle().notice.unwrap();
        assert!(told.contains("已停止全部取代"), "{told}");
        assert_eq!(desk.text(), "ab ab");
    }
}

#[test]
fn a_match_from_before_an_edit_does_not_hide_one_at_the_caret() {
    let mut desk = Desk::new(" foo\nfoo");
    desk.look(r"^foo|\b", regex());
    desk.settle();
    desk.run(Command::Go {
        to: Go::Home,
        select: false,
    });
    let cut = Command::Erase {
        forward: true,
        word: false,
    };
    desk.doc.run(vec![cut], false).unwrap();
    assert!(desk.doc.finder.stale);
    assert_eq!(desk.next(true).0, 0..3);
}

#[test]
fn typing_over_a_match_takes_all_of_a_character() {
    let type_x = |text: &str, times: usize, over: &str| {
        for closed in [false, true] {
            let mut desk = Desk::new("ae\u{301}b");
            desk.look(text, regex());
            (0..times).for_each(|_| drop(desk.next(true)));
            assert!(desk.doc.on_match());
            if closed {
                desk.look("", regex());
            }
            desk.run(Command::Insert("x".into()));
            assert_eq!(desk.text(), over);
        }
    };
    type_x("e", 1, "axb");
    type_x("\u{301}", 1, "axb");
    // The third place without text is between the letter and its accent.
    type_x("q*", 2, "axe\u{301}b");
    // A copy takes all of it as well, and the match can still be replaced.
    let mut desk = Desk::new("ae\u{301}b");
    desk.look("e", regex());
    desk.next(true);
    let doc = &mut desk.doc;
    let whole = doc.caret.whole(doc.index.as_mut().unwrap()).unwrap();
    assert!(whole == (1..4) && doc.caret.range() == (1..2) && doc.on_match());
}
