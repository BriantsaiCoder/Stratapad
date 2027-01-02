use super::*;
use std::{cell::Cell, fs, sync::mpsc::Receiver};
use stratapad_search::KEPT;

struct Desk {
    folder: Folder,
    news: Receiver<Result<Page, String>>,
    dir: tempfile::TempDir,
    /// The search that was shown last.
    nth: Cell<u64>,
}

const LIST: List = List {
    first: 0,
    rows: 10,
    columns: 80,
};

fn find(text: &str) -> Arc<Find> {
    let mut find = Find {
        text: text.into(),
        ..Find::default()
    };
    find.options.regex = true;
    Arc::new(find)
}

impl Desk {
    fn new(files: &[(&str, &str)]) -> Self {
        let (tx, news) = mpsc::channel();
        let desk = Self {
            folder: Folder::new(move |news| tx.send(news).is_ok()),
            news,
            dir: tempfile::tempdir().unwrap(),
            nth: Cell::default(),
        };
        for (name, text) in files {
            desk.write(name, text);
        }
        desk
    }

    fn path(&self, name: &str) -> PathBuf {
        self.dir.path().join("files").join(name)
    }

    fn write(&self, name: &str, text: &str) {
        let path = self.path(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }

    fn place(&self) -> Place {
        Place {
            folder: self.path(""),
            deep: true,
            ..Place::default()
        }
    }

    /// The first answer to the last request that fits.
    #[track_caller]
    fn until(&self, done: impl Fn(&Page) -> bool) -> Page {
        loop {
            let page = self.news.recv_timeout(Duration::from_secs(10)).unwrap();
            if let Ok(page) = page
                && self.folder.takes(&page)
                && done(&page)
            {
                self.nth.set(page.nth);
                return page;
            }
        }
    }

    #[track_caller]
    fn told(&self) -> String {
        loop {
            let news = self.news.recv_timeout(Duration::from_secs(10)).unwrap();
            if let Err(told) = news {
                return told;
            }
        }
    }

    #[track_caller]
    fn search(&self, text: &str) -> Page {
        self.folder.start(find(text), self.place(), LIST);
        self.until(|page| !page.busy)
    }

    fn export(&self, name: &str, open: &[PathBuf]) -> String {
        // A disk may only know the time of the last tick.
        std::thread::sleep(Duration::from_millis(50));
        self.folder.export(Export {
            nth: self.nth.get(),
            path: self.dir.path().join(name),
            asked: Instant::now(),
            open: open.to_vec(),
        });
        self.told()
    }
}

/// What the rows say, with the sign or the number in front.
fn texts(page: &Page) -> Vec<String> {
    let row = |row: &Row| match row {
        Row::Head(text, open) => format!("{} {text}", if *open { "-" } else { "+" }),
        Row::Line(line, ..) => format!("{} {}", line.number, line.text),
        Row::Note(text) => text.clone(),
    };
    page.rows.iter().map(row).collect()
}

fn head(name: &str, count: usize) -> String {
    let name = name.replace('/', std::path::MAIN_SEPARATOR_STR);
    format!("- {count} 筆   {name}")
}

#[test]
fn files_are_in_order_and_hide_their_lines() {
    let desk = Desk::new(&[
        ("b.txt", "one hit\nno\nhit hit\n"),
        ("a/z.txt", "a hit"),
        ("none.txt", "nothing"),
    ]);
    let page = desk.search("h.t");
    let (a, b) = (head("a/z.txt", 1), head("b.txt", 3));
    let all = [&a, "1 a hit", &b, "1 one hit", "3 hit hit"];
    assert_eq!(
        (texts(&page), page.total),
        (all.map(String::from).into(), 5)
    );
    assert_eq!(page.note, "4 筆，2 個檔案 · 已搜尋 3 個檔案");
    let Row::Line(line, path, goal) = &page.rows[4] else {
        panic!("{:?}", page.rows);
    };
    assert_eq!(line.spots, [(0, 3), (4, 7)]);
    assert_eq!((path, goal.near.line), (&desk.path("b.txt"), 3));
    assert_eq!((goal.at.clone(), goal.near.at), (11..14, 11));
    // A press on an older list does nothing.
    desk.folder.toggle(page.version - 1, 0);
    desk.folder.toggle(page.version, 0);
    let less = desk.until(|page| page.total == 4);
    assert_eq!(texts(&less)[0], a.replace('-', "+"));
    assert_eq!(texts(&less)[1], b);
    // The end of the list is as far as it goes.
    let list = List {
        first: 90,
        rows: 2,
        ..LIST
    };
    desk.folder.look(list, Some(3));
    let end = desk.until(|page| page.first == 2);
    assert_eq!(texts(&end), ["1 one hit", "3 hit hit"]);
    assert_eq!(end.current, Some(3));
    desk.folder.close().join().unwrap();
}

#[test]
fn a_mistake_leaves_the_last_results_alone() {
    let desk = Desk::new(&[("a.txt", "hit")]);
    let before = desk.search("hit");
    let wrong = |text: &str, place: Place| {
        desk.folder.start(find(text), place, LIST);
        let page = desk.until(|page| page.wrong);
        assert_eq!((page.nth, &page.rows), (before.nth, &before.rows));
        assert_eq!((&page.find, &page.folder), (&before.find, &before.folder));
        page.note
    };
    assert!(wrong("(", desk.place()).contains("正規表示式"));
    let names = "[".into();
    let place = desk.place();
    assert!(wrong("hit", Place { names, ..place }).contains("檔名篩選「[」"));
    let place = desk.place();
    let folder = desk.path("gone");
    assert!(wrong("hit", Place { folder, ..place }).contains("已不存在"));
    let place = desk.place();
    let folder = desk.path("a.txt");
    assert!(wrong("hit", Place { folder, ..place }).contains("不是資料夾"));
    assert!(wrong("hit", Place::default()).contains("請先選擇"));
    let place = desk.place();
    let most = "0".into();
    assert!(wrong("hit", Place { most, ..place }).contains("大於 0 的整數"));
    let after = desk.search("none");
    assert_eq!((after.nth, after.total), (before.nth + 1, 0));
    assert_eq!(
        (after.find, after.folder),
        (Some(find("none")), desk.path(""))
    );
    assert!(after.note.starts_with("沒有符合 · "), "{}", after.note);
}

#[test]
fn lines_of_a_changed_file_are_checked_again() {
    let desk = Desk::new(&[("a.log", "hit 1\nno\nhit 2\n"), ("b.txt", "hit")]);
    let page = desk.search("hit");
    let look = |rows| {
        desk.folder.look(List { rows, ..LIST }, None);
        texts(&desk.until(|page| page.rows.len() == rows.min(5)))
    };
    // A log goes on at its end.
    desk.write("a.log", "hit 1\nno\nhit 2\nhit 3\n");
    look(1);
    assert_eq!(look(10), texts(&page));
    desk.write("a.log", "hit 1\nno, no hit\n");
    fs::remove_file(desk.path("b.txt")).unwrap();
    look(1);
    let now = look(10);
    assert_eq!(now[1], "1 hit 1");
    assert_eq!(now[2], "（這一行在搜尋後已變更）");
    assert_eq!(now[4], "（無法讀取：已不存在）");
    // What is exported is what the files hold now.
    let told = desk.export("out.txt", &[]);
    for part in [
        "已匯出 2 行",
        "1 個檔案在搜尋後已變更",
        "1 個檔案無法完整讀取",
    ] {
        assert!(told.contains(part), "{told}");
    }
    let path = desk.path("a.log").display().to_string();
    let end = platform::newline();
    let text = fs::read_to_string(desk.dir.path().join("out.txt")).unwrap();
    let lines = format!("{path}\t1\thit 1{end}{path}\t2\tno, no hit{end}");
    assert_eq!(text, lines);
}

#[test]
fn a_changed_line_shows_only_what_still_matches() {
    let desk = Desk::new(&[("a.txt", "hit hit\n")]);
    desk.search("hit");
    desk.write("a.txt", "hit xyz, hit\n");
    desk.folder.look(List { rows: 1, ..LIST }, None);
    desk.until(|page| page.rows.len() == 1);
    desk.folder.look(LIST, None);
    let page = desk.until(|page| page.rows.len() == 2);
    let Row::Line(line, ..) = &page.rows[1] else {
        panic!("{:?}", page.rows);
    };
    assert_eq!(line.spots, [(0, 3), (9, 12)]);
}

#[test]
fn a_long_match_is_still_there_after_its_log_went_on() {
    let row = format!("BEGIN{}END hit\n", "-".repeat(5000));
    let desk = Desk::new(&[("a.log", &row)]);
    let page = desk.search("^BEGIN.*END");
    desk.write("a.log", &format!("{row}more\n"));
    desk.folder.look(List { rows: 1, ..LIST }, None);
    desk.until(|page| page.rows.len() == 1);
    desk.folder.look(LIST, None);
    let now = desk.until(|page| page.rows.len() == 2);
    assert_eq!(now.rows, page.rows);
    // Without its end it is another text.
    desk.write("a.log", &row.replace("END", "and"));
    desk.folder.look(List { rows: 1, ..LIST }, None);
    desk.until(|page| page.rows.len() == 1);
    desk.folder.look(LIST, None);
    let now = desk.until(|page| page.rows.len() == 2);
    assert_eq!(texts(&now)[1], "（這一行在搜尋後已變更）");
}

#[test]
fn a_line_that_starts_elsewhere_or_matches_otherwise_is_another_one() {
    let desk = Desk::new(&[("a.txt", "b\nhit\n"), ("b.txt", "a hit\n")]);
    desk.search("hit|a+");
    desk.write("a.txt", "bbhit\nmore\n");
    desk.write("b.txt", "aaa hit\n");
    desk.folder.look(List { rows: 1, ..LIST }, None);
    desk.until(|page| page.rows.len() == 1);
    desk.folder.look(LIST, None);
    let now = texts(&desk.until(|page| page.rows.len() == 4));
    // The list marks nothing that a click could not select.
    for row in [1, 3] {
        assert_eq!(now[row], "（這一行在搜尋後已變更）");
    }
}

#[test]
fn an_export_is_of_the_search_that_was_shown() {
    let desk = Desk::new(&[("a.txt", "hit\nother\n")]);
    desk.search("hit");
    let shown = desk.nth.get();
    desk.search("other");
    let path = desk.dir.path().join("out.txt");
    fs::write(&path, "older list").unwrap();
    let now = desk.nth.replace(shown);
    let told = desk.export("out.txt", &[]);
    assert!(
        told.starts_with("沒有匯出。") && told.contains("另一次搜尋"),
        "{told}"
    );
    assert_eq!(fs::read_to_string(&path).unwrap(), "older list");
    desk.nth.set(now);
    assert!(desk.export("out.txt", &[]).starts_with("已匯出"));
}

#[test]
fn an_export_of_nothing_replaces_no_file() {
    let desk = Desk::new(&[("a.txt", "hit")]);
    desk.search("hit");
    let path = desk.dir.path().join("out.txt");
    fs::write(&path, "older list").unwrap();
    desk.write("a.txt", "other");
    let told = desk.export("out.txt", &[]);
    assert!(told.contains("沒有可以匯出的內容"), "{told}");
    fs::remove_file(desk.path("a.txt")).unwrap();
    let told = desk.export("out.txt", &[]);
    assert!(told.contains("沒有可以匯出的內容"), "{told}");
    assert_eq!(fs::read_to_string(&path).unwrap(), "older list");
    assert_eq!(fs::read_dir(desk.dir.path()).unwrap().count(), 2);
}

/// Windows does not let anybody cut a file that is being read from a local disk.
#[cfg(unix)]
#[test]
fn an_export_that_breaks_off_inside_a_line_replaces_no_file() {
    let desk = Desk::new(&[("a.txt", "hit"), ("b.txt", "")]);
    let long = fs::File::options().append(true).open(desk.path("b.txt"));
    let mut long = long.unwrap();
    std::io::Write::write_all(&mut long, b"hit").unwrap();
    let blank = vec![b'-'; 1 << 20];
    for _ in 0..48 {
        std::io::Write::write_all(&mut long, &blank).unwrap();
    }
    desk.search("hit");
    let path = desk.dir.path().join("out.txt");
    fs::write(&path, "older list").unwrap();
    // A disk may only know the time of the last tick.
    std::thread::sleep(Duration::from_millis(50));
    std::thread::scope(|scope| {
        scope.spawn(|| {
            // The new file has some of the line.
            let some = |entry: std::io::Result<fs::DirEntry>| {
                let found = entry.ok().and_then(|entry| entry.metadata().ok());
                found.is_some_and(|found| found.is_file() && found.len() > 1 << 20)
            };
            let start = Instant::now();
            while !fs::read_dir(desk.dir.path()).unwrap().any(some) {
                assert!(start.elapsed() < Duration::from_secs(10));
            }
            long.set_len(100).unwrap();
        });
        desk.folder.export(Export {
            nth: desk.nth.get(),
            path: path.clone(),
            asked: Instant::now(),
            open: Vec::new(),
        });
        let told = desk.told();
        let why = "沒有匯出。讀取「";
        assert!(told.starts_with(why) && told.contains("b.txt"), "{told}");
    });
    assert_eq!(fs::read_to_string(&path).unwrap(), "older list");
}

#[test]
fn an_export_tells_if_a_changed_file_holds_more_than_it_writes() {
    let desk = Desk::new(&[("a.txt", "h\n")]);
    desk.search("h");
    let row = format!("{}\n", "h".repeat(1000));
    desk.write("a.txt", &row.repeat(1000));
    let told = desk.export("out.txt", &[]);
    assert!(told.contains("已變更") && !told.contains("只含"), "{told}");
    desk.write("a.txt", &row.repeat(1001));
    let told = desk.export("more.txt", &[]);
    assert!(
        told.contains("1 個變更過的檔案只含前 1,000,000 筆"),
        "{told}"
    );
}

#[test]
fn text_is_shown_and_exported_in_an_encoding_that_shows_late() {
    let desk = Desk::new(&[("a.log", "")]);
    let plain = b"INFO ok\n".repeat(20_000);
    let line = b"\xa4\xa4\xa4\xe5 ERROR\n";
    fs::write(desk.path("a.log"), [&plain[..], line].concat()).unwrap();
    let page = desk.search("中文|ERROR");
    assert_eq!(texts(&page)[1], "20001 中文 ERROR");
    let Row::Line(_, _, goal) = &page.rows[1] else {
        panic!("{:?}", page.rows);
    };
    assert_eq!((goal.encoding, goal.at.clone()), ("Big5", 160_000..160_004));
    let path = desk.path("a.log").display().to_string();
    let end = platform::newline();
    let exported = |name: &str| {
        desk.export(name, &[]);
        fs::read_to_string(desk.dir.path().join(name)).unwrap()
    };
    let text = format!("{path}\t20001\t中文 ERROR{end}");
    assert_eq!(exported("one.txt"), text);
    // So it is once the log goes on.
    fs::write(desk.path("a.log"), [&plain[..], line, line].concat()).unwrap();
    desk.folder.look(List { rows: 1, ..LIST }, None);
    desk.until(|page| page.rows.len() == 1);
    desk.folder.look(LIST, None);
    let page = desk.until(|page| page.rows.len() == 2);
    assert_eq!(texts(&page)[1], "20001 中文 ERROR");
    let more = format!("{text}{path}\t20002\t中文 ERROR{end}");
    assert_eq!(exported("two.txt"), more);
    // In another encoding the same bytes are no match any more.
    let other = "中文 ERROR\n".repeat(9);
    fs::write(desk.path("a.log"), [&plain[..], other.as_bytes()].concat()).unwrap();
    desk.folder.look(List { rows: 1, ..LIST }, None);
    desk.until(|page| page.rows.len() == 1);
    desk.folder.look(LIST, None);
    let page = desk.until(|page| page.rows.len() == 2);
    assert_eq!(texts(&page)[1], "（這一行在搜尋後已變更）");
}

#[test]
fn a_list_that_is_not_complete_tells_how_much_it_holds() {
    let desk = Desk::new(&[("a.txt", &"a\n".repeat(KEPT + 1))]);
    let note = desk.search("a").note;
    let all = "1,000,001 筆，1 個檔案";
    assert!(note.starts_with(all), "{note}");
    assert!(note.ends_with("只列出與匯出其中 1,000,000 筆"), "{note}");
    let told = desk.export("out.txt", &[]);
    assert!(told.contains("只含其中 1,000,000 筆符合"), "{told}");
}

#[test]
fn an_export_replaces_no_file_of_a_tab_and_needs_results() {
    let desk = Desk::new(&[("a.txt", "hit")]);
    let told = desk.export("out.txt", &[]);
    assert!(told.contains("沒有可以匯出"), "{told}");
    desk.search("hit");
    let path = desk.dir.path().join("open.txt");
    fs::write(&path, "mine").unwrap();
    let told = desk.export("open.txt", std::slice::from_ref(&path));
    assert!(told.contains("開啟在分頁中"), "{told}");
    assert_eq!(fs::read_to_string(&path).unwrap(), "mine");
    assert!(desk.export("open.txt", &[]).contains("已匯出 1 行"));
    assert_ne!(fs::read_to_string(&path).unwrap(), "mine");
}

#[test]
fn a_stopped_search_keeps_what_it_found() {
    let desk = Desk::new(&[]);
    for n in 0..3000 {
        desk.write(&format!("{n}.txt"), &"hit\n".repeat(50));
    }
    desk.folder.start(find("hit"), desk.place(), LIST);
    let some = desk.until(|page| page.total > 0);
    assert!(some.busy);
    desk.folder.stop();
    let page = desk.until(|page| !page.busy);
    assert!(page.note.starts_with("已停止 · "), "{}", page.note);
    assert!(page.total > 0 && page.total < 3000 * 51);
    // Nothing comes after that.
    std::thread::sleep(Duration::from_millis(200));
    desk.folder.look(List { rows: 5, ..LIST }, None);
    assert_eq!(desk.until(|_| true).total, page.total);
    assert!(desk.export("out.txt", &[]).contains("可能還有符合"));
    // Each of many searches in a row gives up the one before.
    for _ in 0..20 {
        desk.folder.start(find("hit"), desk.place(), LIST);
    }
    let all = desk.until(|page| !page.busy);
    assert_eq!(all.total, 3000 * 51);
}

#[test]
fn a_stopped_export_opens_no_more_files() {
    let desk = Desk::new(&[("a.txt", "hit")]);
    let scope = Scope {
        folder: desk.path(""),
        names: Names::new(&desk.path(""), "", |_| None).unwrap(),
        deep: true,
        tracked: false,
        most: None,
    };
    let query = Query::new("hit", Default::default()).unwrap();
    let (files, tally) = (Mutex::new(Vec::new()), Tally::default());
    let each = |found| {
        if let Found::File(file) = found {
            lock(&files).push(Arc::new(file));
        }
    };
    let cancel = AtomicBool::new(false);
    query.files(&scope, &cancel, &tally, each).unwrap();
    let files = files.into_inner().unwrap();
    // Nothing in it is read, so nothing else would notice the stop.
    desk.write("a.txt", "binary\0");
    cancel.store(true, Ordering::Relaxed);
    let export = Export {
        nth: 0,
        path: desk.dir.path().join("out.txt"),
        asked: Instant::now(),
        open: Vec::new(),
    };
    let end = write(&export, &files, &query, &cancel);
    assert!(
        matches!(&end, Err(SaveError::Io(e)) if e.kind() == io::ErrorKind::Interrupted),
        "{:?}",
        end.map(|end| end.map(|(count, ..)| count))
    );
    assert_eq!(fs::read_dir(desk.dir.path()).unwrap().count(), 1);
}

/// As with a level that leaves the message out.
#[test]
fn the_end_waits_for_an_export_whatever_is_logged() {
    let (wake, _wakes) = mpsc::sync_channel(1);
    let (cancel, gone) = (Arc::<AtomicBool>::default(), Arc::<AtomicBool>::default());
    let thread = std::thread::spawn({
        let (cancel, gone) = (cancel.clone(), gone.clone());
        move || {
            while !cancel.load(Ordering::Relaxed) {
                std::thread::yield_now();
            }
            std::thread::sleep(Duration::from_millis(100));
            gone.store(true, Ordering::Relaxed);
            Err(io::Error::from(io::ErrorKind::Interrupted).into())
        }
    });
    let mut desk = super::Desk::new(wake);
    desk.writing = Some(Writing {
        thread,
        cancel,
        path: "out.txt".into(),
        note: String::new(),
    });
    let quiet = tracing::subscriber::NoSubscriber::default();
    tracing::subscriber::with_default(quiet, || desk.end());
    assert!(gone.load(Ordering::Relaxed));
}

#[test]
fn what_cannot_be_read_is_at_the_end_and_rows_move_with_their_files() {
    let desk = Desk::new(&[("a.txt", "hit"), ("b.txt", "hit\nhit")]);
    let scope = Scope {
        folder: desk.path(""),
        names: Names::new(&desk.path(""), "", |_| None).unwrap(),
        deep: true,
        tracked: false,
        most: None,
    };
    let found = Mutex::new(Vec::new());
    let query = Query::new("hit", Default::default()).unwrap();
    let cancel = AtomicBool::new(false);
    let each = |file| lock(&found).push(file);
    query
        .files(&scope, &cancel, &Tally::default(), each)
        .unwrap();
    let mut found = found.into_inner().unwrap();
    let name = |found: &Found| match found {
        Found::File(file) => file.path.clone(),
        Found::Failed(failure) => failure.path.clone(),
    };
    found.sort_by_key(|found| std::cmp::Reverse(name(found)));
    let mut results = Results::default();
    let failure = Failure {
        path: "locked".into(),
        error: io::ErrorKind::PermissionDenied.into(),
    };
    assert!(!results.add(Found::Failed(failure)));
    let first: Vec<_> = found.into_iter().map(|found| results.add(found)).collect();
    assert_eq!(first, [true, false]);
    assert_eq!(results.total(), 5);
    // The second line of b.txt and the head of a.txt.
    let (mut one, mut two) = (2, 3);
    results.complete = true;
    results.sort([&mut one, &mut two]);
    assert_eq!((one, two, results.total()), (4, 0, 7));
    let seen = results.seen(4..9);
    assert!(matches!(
        &seen[..],
        [Seen::Line(_, 1), Seen::Failures(true), Seen::Failure(why)] if why == "沒有讀取權限：locked"
    ));
    results.toggle(5);
    results.toggle(0);
    assert_eq!(results.total(), 5);
    assert!(matches!(results.seen(4..5)[..], [Seen::Failures(false)]));
}

#[test]
fn the_largest_size_is_a_number_of_megabytes_or_nothing() {
    assert_eq!(most(" "), Some(None));
    assert_eq!(most(" 100 "), Some(Some(100 << 20)));
    for wrong in ["0", "-1", "1.5", "x"] {
        assert_eq!(most(wrong), None, "{wrong}");
    }
}
