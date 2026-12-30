use super::*;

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
        let doc = Document::open(&path, None, tx).unwrap();
        Self { doc, dir }
    }

    fn look(&mut self, text: &str, options: Options) -> Frame {
        let list = Some(List { first: 0, rows: 5 });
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

    /// Wait until nothing goes on in the background.
    fn settle(&mut self) -> Frame {
        let start = Instant::now();
        loop {
            assert!(start.elapsed() < Duration::from_secs(10));
            let told = self.doc.take_notice();
            self.doc.advance().unwrap();
            told.iter().for_each(|told| self.doc.tell(told));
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
    desk.run(Command::GoMatch(0));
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
        desk.run(Command::ReplaceNext(with.into(), ROWS));
        (desk.text(), desk.doc.caret.range())
    };
    // The first time only shows what would be replaced.
    assert_eq!(replace(&mut desk, "<$1>"), ("x1 x2\nx3 x1".into(), 0..2));
    assert_eq!(replace(&mut desk, "<$1>"), ("<1> x2\nx3 x1".into(), 4..6));
    assert_eq!(replace(&mut desk, ""), ("<1> \nx3 x1".into(), 5..7));
    desk.run(Command::Undo);
    assert_eq!(desk.text(), "<1> x2\nx3 x1");
    let told = desk.run(Command::ReplaceNext("$2".into(), ROWS)).notice;
    assert!(told.unwrap().contains("沒有群組「2」"));
    desk.run(Command::Allow(false));
    let told = desk.run(Command::ReplaceNext("y".into(), ROWS)).notice;
    assert!(told.unwrap().contains("唯讀"));
    assert_eq!(desk.text(), "<1> x2\nx3 x1");
}

#[test]
fn everything_is_replaced_and_restored_in_one_step() {
    let mut desk = Desk::new("ab ab\r\nab".repeat(500));
    desk.settle();
    let before = desk.text();
    desk.look("ab", Options::default());
    desk.run(Command::Insert("ab".into()));
    let all = Command::ReplaceAll("中文".into());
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
            vec![Command::ReplaceAll("x".into()), Command::StopSearch],
            false,
        )
        .unwrap();
    assert!(desk.settle().notice.unwrap().contains("已停止全部取代"));
    assert!(desk.text() == before && !desk.doc.dirty());
    let told = desk.run(Command::ReplaceAll("a\nb".into())).notice;
    assert!(told.unwrap().contains("不能包含換行"));
    desk.look("nothing", Options::default());
    let told = desk.run(Command::ReplaceAll("x".into())).notice;
    assert!(told.unwrap().contains("沒有符合"));
}

#[test]
fn the_list_is_exported_with_line_numbers() {
    let mut desk = Desk::new("ab ab\nc\n中ab");
    let path = desk.dir.path().join("out.txt");
    let export = Command::Export(path.clone());
    assert!(
        desk.run(export.clone())
            .notice
            .unwrap()
            .contains("沒有可以匯出")
    );
    desk.look("ab", Options::default());
    let told = desk.run(export).notice.unwrap();
    assert!(told.starts_with("已匯出 2 行到"), "{told}");
    let end = platform::newline();
    let expected = format!("1\tab ab{end}3\t中ab{end}");
    assert_eq!(fs::read_to_string(&path).unwrap(), expected);
    let nowhere = desk.dir.path().join("gone/out.txt");
    let told = desk.run(Command::Export(nowhere)).notice.unwrap();
    assert!(told.contains("沒有匯出") && told.contains("找不到存放位置"));
}

#[test]
fn the_list_shows_a_line_from_its_start_unless_the_match_is_far_away() {
    let near = format!("{}ab", "x".repeat(100));
    let far = format!("{}ab", "x".repeat(101));
    let mut desk = Desk::new(format!("{near}\n{far}"));
    desk.look("ab", Options::default());
    let lines = desk.frame().found.list.unwrap().lines;
    assert_eq!(
        (&lines[0].text, &lines[0].spots[..]),
        (&near, &[(100, 102)][..])
    );
    let short = format!("…{}ab", "x".repeat(40));
    assert_eq!(
        (&lines[1].text, &lines[1].spots[..]),
        (&short, &[(41, 43)][..])
    );
}

#[test]
fn what_cannot_be_searched_says_why() {
    let mut desk = Desk::new("ab(\n");
    for (text, why) in [
        ("(", "正規表示式"),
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
    let list = Some(List { first: 0, rows: 5 });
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
    desk.run(at(52));
    assert_eq!(desk.doc.caret.range(), 154..155);
}
