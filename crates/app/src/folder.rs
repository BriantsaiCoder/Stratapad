//! Search in the files of a folder, and the list of what it found.
use crate::{
    platform,
    viewer::{
        AFTER, Find, Goal, Line, List, ROUGH, agreed, ended, exported, grouped, line_from, near,
        wrong,
    },
};
use std::{
    io,
    ops::Range,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex, MutexGuard, PoisonError,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, RecvTimeoutError, SyncSender},
    },
    thread::JoinHandle,
    time::{Duration, Instant},
};
use stratapad_core::{Encoding, FileSource, SaveError, Saved, Snapshot, write_file};
use stratapad_search::{Failure, Found, InFile, KEPT, Names, Query, Scope, Tally};
use stratapad_session::Near;

/// How often to look after what runs in the background.
const SOON: Duration = Duration::from_millis(50);
/// More failures than this only count.
const LISTED: usize = 1000;
/// A search that is given up can still be busy with a single file for a while,
/// so there are only so many of them at a time.
const MAX_LEFT: usize = 2;

/// Where to look, as the reader wrote it.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Place {
    pub folder: PathBuf,
    pub names: String,
    pub deep: bool,
    pub tracked: bool,
    /// The largest file, in megabytes as somebody wrote it.
    pub most: String,
}

/// The largest file in bytes. Nothing means that every size will do.
fn most(megabytes: &str) -> Option<Option<u64>> {
    let text = megabytes.trim();
    if text.is_empty() {
        return Some(None);
    }
    let most: u64 = text.parse().ok().filter(|most| *most > 0)?;
    Some(Some(most.saturating_mul(1024 * 1024)))
}

/// A row on screen.
#[derive(Clone, Debug, PartialEq)]
pub enum Row {
    /// What the rows below it belong to, and whether these are shown.
    Head(String, bool),
    Line(Line, PathBuf, Goal),
    /// A line that is not there any more, or a file that cannot be read.
    Note(String),
}

/// What the window shows of a search.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Page {
    /// The request that it answers.
    seq: u64,
    /// Counts the searches.
    pub nth: u64,
    /// What the list is about. A newer search can still be refused.
    pub find: Option<Arc<Find>>,
    pub folder: PathBuf,
    /// Counts how often the rows became others.
    pub version: u64,
    pub first: usize,
    pub total: usize,
    pub current: Option<usize>,
    pub rows: Arc<Vec<Row>>,
    pub note: String,
    /// The note is about a mistake in what to look for.
    pub wrong: bool,
    /// Something is running that can be stopped.
    pub busy: bool,
}

impl Page {
    /// Another list takes the place of this one.
    fn begin(&mut self, next: &Next) {
        (self.version, self.nth) = (self.version + 1, self.nth + 1);
        self.find = Some(next.find.clone());
        self.folder.clone_from(&next.scope.folder);
    }
}

/// Where to write the list, and when the reader agreed to replace a file there.
pub struct Export {
    /// The search that was shown when the reader asked.
    pub nth: u64,
    pub path: PathBuf,
    pub asked: Instant,
    /// The files in the tabs. Another path can lead to one of them.
    pub open: Vec<PathBuf>,
}

/// What the window wants.
#[derive(Default)]
struct Ask {
    closed: bool,
    start: Option<(Arc<Find>, Place)>,
    stop: bool,
    /// Show or hide the rows below this one, in this version of the list.
    toggle: Option<(u64, usize)>,
    export: Option<Export>,
    list: List,
    current: Option<usize>,
    seq: u64,
    /// Stops reading the rows for an earlier request.
    cancel: Arc<AtomicBool>,
}

/// The side of the window.
pub struct Folder {
    asks: Arc<Mutex<Ask>>,
    wake: SyncSender<()>,
    thread: JoinHandle<()>,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Takes a page, or what the reader should know. Return whether there is still
/// a window.
pub trait Show: Fn(Result<Page, String>) -> bool + Send + 'static {}
impl<T: Fn(Result<Page, String>) -> bool + Send + 'static> Show for T {}

impl Folder {
    pub fn new(show: impl Show) -> Self {
        let asks = Arc::<Mutex<Ask>>::default();
        let (wake, rx) = mpsc::sync_channel(1);
        let thread = std::thread::spawn({
            let (asks, wake) = (asks.clone(), wake.clone());
            move || {
                let mut desk = Desk::new(wake);
                loop {
                    let wait = if desk.busy() { SOON } else { Duration::MAX };
                    if rx.recv_timeout(wait) == Err(RecvTimeoutError::Disconnected) {
                        break;
                    }
                    if !desk.step(&asks, &show) {
                        break;
                    }
                }
                desk.end();
            }
        });
        Self { asks, wake, thread }
    }

    fn ask(&self, change: impl FnOnce(&mut Ask)) {
        let mut ask = lock(&self.asks);
        ask.cancel.store(true, Ordering::Relaxed);
        ask.cancel = Arc::default();
        ask.seq += 1;
        change(&mut ask);
        drop(ask);
        let _ = self.wake.try_send(());
    }

    pub fn start(&self, find: Arc<Find>, place: Place, list: List) {
        self.ask(|ask| {
            ask.start = Some((find, place));
            (ask.stop, ask.toggle) = (false, None);
            (ask.list, ask.current) = (list, None);
        });
    }

    pub fn stop(&self) {
        self.ask(|ask| (ask.start, ask.stop) = (None, true));
    }

    /// Show another part of the list.
    pub fn look(&self, list: List, current: Option<usize>) {
        self.ask(|ask| (ask.list, ask.current) = (list, current));
    }

    pub fn toggle(&self, version: u64, row: usize) {
        self.ask(|ask| ask.toggle = Some((version, row)));
    }

    pub fn export(&self, export: Export) {
        self.ask(|ask| ask.export = Some(export));
    }

    /// Whether the page answers the last request. Then the list goes on from it.
    pub fn takes(&self, page: &Page) -> bool {
        let mut ask = lock(&self.asks);
        let last = ask.seq == page.seq;
        if last {
            (ask.list.first, ask.current) = (page.first, page.current);
        }
        last
    }

    /// Stop everything and return the thread to wait for.
    pub fn close(self) -> JoinHandle<()> {
        self.ask(|ask| ask.closed = true);
        self.thread
    }
}

/// A file with its first row in the list.
struct Group {
    file: Arc<InFile>,
    row: usize,
    open: bool,
}

impl Group {
    fn rows(&self) -> usize {
        1 + if self.open { self.file.lines.len() } else { 0 }
    }
}

#[derive(Default)]
struct Results {
    groups: Vec<Group>,
    /// The rows of the groups.
    rows: usize,
    /// The matches in all of them, and how many of these are in the list.
    found: u64,
    kept: u64,
    failures: Vec<Failure>,
    failed: u64,
    /// The failures are at the end of the list once that is complete.
    complete: bool,
    hides_failures: bool,
}

/// What a row stands for, without its text.
enum Seen {
    File(Arc<InFile>, bool),
    Line(Arc<InFile>, usize),
    Failures(bool),
    Failure(String),
}

impl Results {
    /// Return whether it is the first thing in the list.
    fn add(&mut self, found: Found) -> bool {
        match found {
            Found::File(file) => {
                self.found += file.matches.total();
                self.kept += file.matches.starts().len() as u64;
                let group = Group {
                    file: Arc::new(file),
                    row: self.rows,
                    open: true,
                };
                self.rows += group.rows();
                self.groups.push(group);
                self.groups.len() == 1
            }
            Found::Failed(failure) => {
                self.failed += 1;
                if self.failures.len() < LISTED {
                    self.failures.push(failure);
                }
                false
            }
        }
    }

    fn total(&self) -> usize {
        let shown = self.complete && !self.failures.is_empty();
        let below = if self.hides_failures {
            0
        } else {
            self.failures.len()
        };
        self.rows + if shown { 1 + below } else { 0 }
    }

    fn count(&mut self) {
        self.rows = 0;
        for group in &mut self.groups {
            group.row = self.rows;
            self.rows += group.rows();
        }
    }

    /// The group that holds a row.
    fn group(&self, row: usize) -> Option<usize> {
        let at = self.groups.partition_point(|group| group.row <= row);
        at.checked_sub(1).filter(|_| row < self.rows)
    }

    fn toggle(&mut self, row: usize) {
        if let Some(at) = self.group(row) {
            let group = &mut self.groups[at];
            group.open = !group.open;
            self.count();
        } else if row == self.rows {
            self.hides_failures = !self.hides_failures;
        }
    }

    /// Put the files in order. The given rows move along with what they show.
    fn sort(&mut self, rows: [&mut usize; 2]) {
        let places = rows.map(|row| {
            let at = self.group(*row);
            let at = at.map(|at| (self.groups[at].file.clone(), *row - self.groups[at].row));
            (row, at)
        });
        self.groups.sort_by(|a, b| a.file.path.cmp(&b.file.path));
        self.count();
        for (row, place) in places {
            let Some((file, below)) = place else { continue };
            let same = |group: &&Group| Arc::ptr_eq(&group.file, &file);
            if let Some(group) = self.groups.iter().find(same) {
                *row = group.row + below;
            }
        }
    }

    fn seen(&self, rows: Range<usize>) -> Vec<Seen> {
        let mut seen = Vec::with_capacity(rows.len());
        for row in rows {
            seen.push(if let Some(at) = self.group(row) {
                let group = &self.groups[at];
                match row - group.row {
                    0 => Seen::File(group.file.clone(), group.open),
                    below => Seen::Line(group.file.clone(), below - 1),
                }
            } else if row == self.rows {
                Seen::Failures(!self.hides_failures)
            } else if let Some(failure) = self.failures.get(row - self.rows - 1) {
                let why = platform::unread(&failure.error);
                Seen::Failure(format!("{why}：{}", failure.path.display()))
            } else {
                break;
            });
        }
        seen
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
enum State {
    #[default]
    Running,
    Done,
    /// The reader did not want to wait for the rest.
    Stopped,
    Failed(&'static str),
}

/// A search that is about to start.
struct Next {
    find: Arc<Find>,
    query: Arc<Query>,
    scope: Scope,
}

struct Hunt {
    find: Arc<Find>,
    cancel: Arc<AtomicBool>,
    thread: Option<JoinHandle<io::Result<()>>>,
    tally: Arc<Tally>,
    results: Arc<Mutex<Results>>,
    query: Arc<Query>,
    folder: PathBuf,
    state: State,
}

impl Drop for Hunt {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}

/// The number of lines, the new file, and what to tell about it.
type Written = (u64, Saved, String);

struct Writing {
    thread: JoinHandle<Result<Result<Written, String>, SaveError>>,
    cancel: Arc<AtomicBool>,
    path: PathBuf,
    note: String,
}

/// Which rows were read last: the version, the first and the last one, and how
/// far to the right a match can be.
type Key = (u64, usize, usize, u64);

/// The side of the thread.
struct Desk {
    wake: SyncSender<()>,
    hunt: Option<Hunt>,
    /// Searches that were given up and still run.
    left: Vec<JoinHandle<io::Result<()>>>,
    waiting: Option<Next>,
    writing: Option<Writing>,
    wrong: String,
    read: Option<(Key, Arc<Vec<Row>>)>,
    page: Page,
}

impl Desk {
    fn new(wake: SyncSender<()>) -> Self {
        Self {
            wake,
            hunt: None,
            left: Vec::new(),
            waiting: None,
            writing: None,
            wrong: String::new(),
            read: None,
            page: Page::default(),
        }
    }

    fn busy(&self) -> bool {
        self.hunt.as_ref().is_some_and(|hunt| hunt.thread.is_some())
            || self.waiting.is_some()
            || self.writing.is_some()
    }

    /// Do what the window asks for and show how everything goes on. Return
    /// whether there is still a window.
    fn step(&mut self, asks: &Mutex<Ask>, show: &impl Show) -> bool {
        let mut ask = lock(asks);
        if ask.closed {
            return false;
        }
        let (start, stop) = (ask.start.take(), std::mem::take(&mut ask.stop));
        let (toggle, export) = (ask.toggle.take(), ask.export.take());
        let (list, current) = (ask.list, ask.current);
        let (seq, cancel) = (ask.seq, ask.cancel.clone());
        drop(ask);
        let mut page = self.page.clone();
        if seq != page.seq {
            (page.seq, page.first, page.current) = (seq, list.first, current);
        }
        if stop {
            self.stop();
        }
        if let Some((find, place)) = start {
            self.prepare(find, place);
        }
        self.launch(&mut page);
        if let Some((_, row)) = toggle.filter(|toggle| toggle.0 == page.version)
            && let Some(hunt) = &self.hunt
        {
            lock(&hunt.results).toggle(row);
            page.version += 1;
        }
        self.finish_hunt(&mut page);
        let written = self.finish_writing();
        let refused = export.and_then(|export| self.export(export, page.nth));
        for told in written.into_iter().chain(refused) {
            if !show(Err(told)) {
                return false;
            }
        }
        if !self.list(list, &mut page, &cancel) {
            // The next request is there already.
            self.page.version = page.version;
            self.page.nth = page.nth;
            (self.page.find, self.page.folder) = (page.find, page.folder);
            return true;
        }
        page.note = self.note();
        page.wrong = !self.wrong.is_empty();
        page.busy = self.busy();
        if page != self.page {
            self.page = page;
            return show(Ok(self.page.clone()));
        }
        true
    }

    fn stop(&mut self) {
        if let Some(writing) = &self.writing {
            writing.cancel.store(true, Ordering::Relaxed);
        } else if self.waiting.take().is_none()
            && let Some(hunt) = &mut self.hunt
            && let Some(thread) = hunt.thread.take()
        {
            hunt.cancel.store(true, Ordering::Relaxed);
            hunt.state = State::Stopped;
            // What it finds before it notices would change the list.
            let mut results = lock(&hunt.results);
            let now = std::mem::take(&mut *results);
            drop(results);
            hunt.results = Arc::new(Mutex::new(now));
            self.left.push(thread);
        }
    }

    /// Find out what to look for. What is wrong leaves the last results alone.
    fn prepare(&mut self, find: Arc<Find>, place: Place) {
        self.wrong.clear();
        self.waiting = None;
        if place.folder.as_os_str().is_empty() {
            self.wrong = "請先選擇要搜尋的資料夾。".into();
            return;
        }
        let Some(most) = most(&place.most) else {
            self.wrong = "檔案大小上限請輸入大於 0 的整數（MB），留空表示不限。".into();
            return;
        };
        let query = match Query::new(&find.text, find.options) {
            Ok(query) => query,
            Err(e) => {
                self.wrong = wrong(&e);
                return;
            }
        };
        let real = match place.folder.metadata() {
            Ok(found) if !found.is_dir() => Err(io::ErrorKind::NotADirectory.into()),
            // Names are compared with the paths behind a link.
            Ok(_) if place.folder.is_symlink() => place.folder.canonicalize(),
            Ok(_) => Ok(place.folder.clone()),
            Err(e) => Err(e),
        };
        let real = match real {
            Ok(real) => real,
            Err(e) => {
                self.wrong = format!("無法搜尋這個資料夾：{}。", platform::unread(&e));
                return;
            }
        };
        let names = match Names::new(&real, &place.names, platform::compose) {
            Ok(names) => names,
            Err(part) => {
                self.wrong = format!("檔名篩選「{part}」寫錯了。例如 *.cs;*.log。");
                return;
            }
        };
        let scope = Scope {
            folder: place.folder,
            names,
            deep: place.deep,
            tracked: place.tracked,
            most,
        };
        let query = Arc::new(query);
        self.waiting = Some(Next { find, query, scope });
    }

    fn launch(&mut self, page: &mut Page) {
        if let Some(next) = &self.waiting
            && let Some(hunt) = self.hunt.take()
        {
            // A new search replaces the last one at once.
            hunt.cancel.store(true, Ordering::Relaxed);
            let mut hunt = hunt;
            self.left.extend(hunt.thread.take());
            page.begin(next);
        }
        self.left.retain(|thread| !thread.is_finished());
        if self.left.len() >= MAX_LEFT {
            return;
        }
        let Some(next) = self.waiting.take() else {
            return;
        };
        if page.nth == self.page.nth {
            page.begin(&next);
        }
        let Next { find, query, scope } = next;
        let (cancel, tally) = (Arc::<AtomicBool>::default(), Arc::<Tally>::default());
        let results = Arc::<Mutex<Results>>::default();
        let folder = scope.folder.clone();
        let thread = std::thread::spawn({
            let (query, cancel, wake) = (query.clone(), cancel.clone(), self.wake.clone());
            let (tally, results) = (tally.clone(), results.clone());
            move || {
                let result = query.files(&scope, &cancel, &tally, |found| {
                    if lock(&results).add(found) {
                        // Nobody has to wait for the first one.
                        let _ = wake.try_send(());
                    }
                });
                drop(results);
                let _ = wake.try_send(());
                result
            }
        });
        self.hunt = Some(Hunt {
            find,
            cancel,
            thread: Some(thread),
            tally,
            results,
            query,
            folder,
            state: State::Running,
        });
    }

    /// Put the list in order once it is complete.
    fn finish_hunt(&mut self, page: &mut Page) {
        let Some(hunt) = &mut self.hunt else { return };
        if let Some(thread) = hunt.thread.take_if(|thread| thread.is_finished()) {
            hunt.state = match ended(thread) {
                Ok(()) => State::Done,
                Err(e) => {
                    tracing::warn!("cannot search {}: {e}", hunt.folder.display());
                    State::Failed(platform::unread(&e))
                }
            };
        }
        let mut results = lock(&hunt.results);
        if hunt.thread.is_some() || results.complete {
            return;
        }
        results.complete = true;
        page.version += 1;
        // Somebody at the start of the list stays there.
        let at_start = page.first == 0 && page.current.is_none_or(|row| row == 0);
        let (mut first, mut current) = (page.first, page.current.unwrap_or(usize::MAX));
        let above = current.checked_sub(first);
        results.sort([&mut first, &mut current]);
        if at_start {
            return;
        }
        page.first = match above.filter(|_| page.current.is_some()) {
            // It stays where it is on screen.
            Some(above) => current.saturating_sub(above),
            None => first,
        };
        page.current = page.current.map(|_| current);
    }

    fn note(&self) -> String {
        if !self.wrong.is_empty() {
            return self.wrong.clone();
        }
        if self.writing.is_some() {
            return "匯出中…".into();
        }
        if self.waiting.is_some() {
            return "等候先前的搜尋結束…".into();
        }
        let Some(hunt) = &self.hunt else {
            return String::new();
        };
        let results = lock(&hunt.results);
        let tally = &hunt.tally;
        let count = |n: &std::sync::atomic::AtomicU64| n.load(Ordering::Relaxed);
        let mut parts = Vec::new();
        match hunt.state {
            State::Running => parts.push("搜尋中…".into()),
            State::Stopped => parts.push("已停止".into()),
            State::Failed(why) => parts.push(format!("搜尋沒有完成：{why}")),
            State::Done => {}
        }
        let files = results.groups.len() as u64;
        if files > 0 {
            let (found, files) = (grouped(results.found), grouped(files));
            parts.push(format!("{found} 筆，{files} 個檔案"));
        } else if hunt.state == State::Done {
            parts.push("沒有符合".into());
        }
        parts.push(format!("已搜尋 {} 個檔案", grouped(count(&tally.files))));
        let skipped = [
            (&tally.binary, "個二進位檔"),
            (&tally.large, "個過大的檔案"),
        ];
        for (n, what) in skipped {
            if count(n) > 0 {
                parts.push(format!("略過 {} {what}", grouped(count(n))));
            }
        }
        if results.failed > 0 {
            parts.push(format!("{} 個項目無法讀取", grouped(results.failed)));
        }
        if results.found > results.kept {
            let kept = grouped(results.kept);
            parts.push(format!("只列出與匯出其中 {kept} 筆"));
        }
        if tally.rough.load(Ordering::Relaxed) {
            parts.push(ROUGH.trim_end_matches('。').into());
        }
        parts.join(" · ")
    }

    /// Read the rows on screen. Return false if that was given up.
    fn list(&mut self, list: List, page: &mut Page, cancel: &AtomicBool) -> bool {
        let Some(hunt) = &self.hunt else {
            (page.first, page.total, page.current) = (0, 0, None);
            page.rows = Arc::default();
            return true;
        };
        let results = lock(&hunt.results);
        page.total = results.total();
        page.first = page.first.min(page.total.saturating_sub(list.rows));
        page.current = page.current.filter(|row| *row < page.total);
        let end = (page.first + list.rows).min(page.total);
        let key = (page.version, page.first, end, near(list.columns));
        if let Some((known, rows)) = &self.read
            && *known == key
        {
            page.rows = rows.clone();
            return true;
        }
        let (seen, failed) = (results.seen(page.first..end), results.failed);
        let few = results.failures.len() as u64 == failed;
        drop(results);
        let mut rows = Vec::with_capacity(seen.len());
        let mut at = 0;
        while let Some(next) = seen.get(at) {
            if cancel.load(Ordering::Relaxed) {
                return false;
            }
            at += 1;
            rows.push(match next {
                Seen::File(file, open) => {
                    let path = file.path.strip_prefix(&hunt.folder);
                    let path = path.unwrap_or(&file.path).display();
                    let count = grouped(file.matches.total());
                    // A long path may not fit, so what it is about comes first.
                    Row::Head(format!("{count} 筆   {path}"), *open)
                }
                Seen::Line(file, first) => {
                    let of_file =
                        |seen: &&Seen| matches!(seen, Seen::Line(f, _) if Arc::ptr_eq(f, file));
                    let count = 1 + seen[at..].iter().take_while(of_file).count();
                    at += count - 1;
                    let lines = *first..*first + count;
                    match read(file, lines, key.3, (&hunt.find, &hunt.query), cancel) {
                        Ok(read) => rows.extend(read),
                        Err(_) if cancel.load(Ordering::Relaxed) => return false,
                        Err(e) => {
                            let why = format!("（無法讀取：{}）", platform::unread(&e));
                            rows.extend(std::iter::repeat_n(Row::Note(why), count));
                        }
                    }
                    continue;
                }
                Seen::Failures(open) => {
                    let mut text = format!("無法讀取   {} 個項目", grouped(failed));
                    if !few {
                        text.push_str(&format!("，只列出前 {} 個", grouped(LISTED as u64)));
                    }
                    Row::Head(text, *open)
                }
                Seen::Failure(text) => Row::Note(text.clone()),
            });
        }
        if cancel.load(Ordering::Relaxed) {
            // Some lines may not have been looked at.
            return false;
        }
        page.rows = Arc::new(rows);
        self.read = Some((key, page.rows.clone()));
        true
    }

    /// Write the list to a file. Return what to tell if that is not possible.
    fn export(&mut self, export: Export, nth: u64) -> Option<String> {
        if self.writing.is_some() {
            return Some("匯出還在進行。請等它完成或先停止。".into());
        }
        let hunt = self.hunt.as_ref();
        if self.waiting.is_some() || hunt.is_some_and(|hunt| hunt.thread.is_some()) {
            return Some("搜尋還沒完成。請等它完成或先停止，再匯出結果。".into());
        }
        if export.nth != nth {
            let text = "沒有匯出。選擇檔名時清單已換成另一次搜尋的結果，請核對後再匯出一次。";
            return Some(text.into());
        }
        let files: Vec<_> = hunt.map_or_else(Vec::new, |hunt| {
            let results = lock(&hunt.results);
            results.groups.iter().map(|g| g.file.clone()).collect()
        });
        let Some(hunt) = hunt.filter(|_| !files.is_empty()) else {
            return Some("沒有可以匯出的結果。".into());
        };
        let mut note = String::new();
        let (found, kept, failed) = {
            let results = lock(&hunt.results);
            (results.found, results.kept, results.failed)
        };
        if found > kept {
            note = format!("只含其中 {} 筆符合。", grouped(kept));
        }
        if hunt.state != State::Done || failed > 0 {
            note.push_str("有些檔案沒有搜尋，可能還有符合。");
        }
        if hunt.tally.rough.load(Ordering::Relaxed) {
            note.push_str(ROUGH);
        }
        let cancel = Arc::<AtomicBool>::default();
        let path = export.path.clone();
        let thread = std::thread::spawn({
            let (cancel, query, wake) = (cancel.clone(), hunt.query.clone(), self.wake.clone());
            move || {
                let result = write(&export, &files, &query, &cancel);
                let _ = wake.try_send(());
                result
            }
        });
        self.writing = Some(Writing {
            thread,
            cancel,
            path,
            note,
        });
        None
    }

    fn finish_writing(&mut self) -> Option<String> {
        let writing = self.writing.take_if(|writing| writing.thread.is_finished());
        writing.map(Writing::end)
    }

    /// The program ends, or the window is gone.
    fn end(&mut self) {
        self.hunt = None;
        if let Some(writing) = self.writing.take() {
            writing.cancel.store(true, Ordering::Relaxed);
            // It has to remove the unfinished file before the program ends.
            let told = writing.end();
            tracing::info!("{told}");
        }
    }
}

impl Writing {
    /// Return what to tell about it.
    fn end(self) -> String {
        let cancelled = self.cancel.load(Ordering::Relaxed);
        let mut note = self.note;
        let result = match ended(self.thread) {
            Ok(Ok((lines, saved, more))) => {
                note.push_str(&more);
                Ok((lines, saved))
            }
            Ok(Err(why)) => return why,
            Err(e) => Err(e),
        };
        let mut all = String::new();
        exported(result, &self.path, &note, cancelled, |told| {
            all.push_str(told);
        });
        all
    }
}

/// Whether the file is the one that was searched.
fn same(source: &FileSource, file: &InFile) -> bool {
    (source.bytes(), source.modified()) == (file.bytes, file.modified)
}

/// Whether the text is in another encoding now. All of a changed file can have
/// a say in that.
fn recoded(source: &FileSource, file: &InFile, cancel: &AtomicBool) -> io::Result<bool> {
    Ok(!same(source, file)
        && source.encoding() != file.encoding
        && source.settled(cancel)? != file.encoding)
}

/// The text of some rows of a file.
fn read(
    file: &InFile,
    rows: Range<usize>,
    near: u64,
    (find, query): (&Arc<Find>, &Query),
    cancel: &AtomicBool,
) -> io::Result<Vec<Row>> {
    let source = FileSource::open(&file.path)?;
    source.allow_growth(true);
    let same = same(&source, file);
    let gone = || Row::Note("（這一行在搜尋後已變更）".into());
    let mut read: Vec<_> = rows.clone().map(|_| gone()).collect();
    if source.binary() || recoded(&source, file, cancel)? {
        return Ok(read);
    }
    let spots: Vec<_> = rows.clone().map(|row| file.matches.row(row)).collect();
    let lines = &file.lines[rows];
    let places: Vec<_> = lines
        .iter()
        .zip(&spots)
        .map(|(line, spots)| (line.1, spots[0].start))
        .collect();
    let mut failed = Ok(());
    let text = Snapshot::of_as(&source, file.encoding);
    text.visit(&places, cancel, |chunk, i| {
        let ((number, head), spots) = (lines[i], &spots[i]);
        let take = |before| Ok(chunk.excerpt(head, spots[0].start, before, AFTER as usize));
        let mut shown = line_from((number, head), spots, near, take);
        if !same && let Ok((_, part)) = &shown {
            let late = || cancel.load(Ordering::Relaxed);
            let found = query.find(part.text(), part.cut, late);
            let found = found
                .iter()
                .map(|m| part.offset(m.start)..part.offset(m.end));
            let mut now: Vec<_> = found.skip_while(|m| m.start < spots[0].start).collect();
            let same = now.first() == Some(&spots[0]);
            let there = || {
                // A log only goes on at its end, so most lines are as they were.
                if !source.starts_line(file.bom as u64 + head)? {
                    return Ok(false);
                }
                // What is shown can be a part of the line that matches otherwise.
                let whole = part.offset(0) == head && !part.cut.1;
                Ok(same && whole || query.finds(&text, head, spots[0].clone(), cancel)?)
            };
            match there() {
                Ok(true) if !same => now = vec![spots[0].clone()],
                Ok(true) => {}
                Ok(false) => return,
                Err(e) => {
                    failed = Err(e);
                    return;
                }
            }
            shown = line_from((number, head), &now, near, take);
        }
        let line = match shown {
            Ok((line, _)) => line,
            Err(e) => {
                failed = Err(e);
                return;
            }
        };
        let goal = Goal {
            find: find.clone(),
            at: spots[0].clone(),
            near: Near {
                line: number,
                at: file.bom as u64 + head,
                bytes: file.bytes,
                modified: file.modified,
            },
            encoding: file.encoding.name(),
        };
        read[i] = Row::Line(line, file.path.clone(), goal);
    })?;
    failed?;
    Ok(read)
}

/// What to tell if no file has a match any more, or none can be read.
const NOTHING: &str = "沒有匯出。找到的檔案在搜尋後都已變更或無法讀取，沒有可以匯出的內容。";

/// Write every line with a match behind its path and number. Return how many
/// there are, and what to tell about files that are others now, or why there is
/// no list. An empty or broken one replaces no file.
fn write(
    export: &Export,
    files: &[Arc<InFile>],
    query: &Query,
    cancel: &AtomicBool,
) -> Result<Result<Written, String>, SaveError> {
    let expected = agreed(&export.path, export.asked, &export.open)?;
    let ending = platform::newline();
    let (mut count, mut changed, mut unread) = (0_u64, 0_u64, 0_u64);
    let (mut cut, mut rough) = (0_u64, false);
    let mut why = None;
    let saved = write_file(&export.path, &expected, cancel, |out| {
        for file in files {
            // An empty file is read without a look at this.
            if cancel.load(Ordering::Relaxed) {
                return Err(io::Error::from(io::ErrorKind::Interrupted).into());
            }
            // What goes wrong with the new file ends it. A file that cannot be
            // read only leaves its lines out.
            let (mut broken, before) = (None, count);
            let mut lines = || -> io::Result<()> {
                let source = FileSource::open(&file.path)?;
                source.allow_growth(true);
                let again = if same(&source, file) {
                    None
                } else {
                    changed += 1;
                    Some(query.again(&source, cancel)?)
                };
                let (matches, encoding): (_, &Encoding) = match &again {
                    None => (&file.matches, file.encoding),
                    Some(Some((now, encoding))) => {
                        cut += u64::from(!now.complete());
                        rough |= now.rough();
                        (now, encoding)
                    }
                    Some(None) => return Ok(()),
                };
                let starts = matches.starts().iter().copied();
                Snapshot::of_as(&source, encoding).lines(starts, cancel, |line, text| {
                    let mut put = || {
                        if line > 0 {
                            if count > 0 {
                                out.write_all(ending.as_bytes())?;
                            }
                            count += 1;
                            write!(out, "{}\t{line}\t", file.path.display())?;
                        }
                        // Damaged bytes become signs, as on the page.
                        out.write_all(String::from_utf8_lossy(text).as_bytes())
                    };
                    put().map_err(|e| {
                        broken = Some(e);
                        io::ErrorKind::Interrupted.into()
                    })
                })
            };
            let result = lines();
            if let Some(e) = broken {
                return Err(e.into());
            }
            if let Err(e) = result {
                if cancel.load(Ordering::Relaxed) {
                    return Err(e.into());
                }
                tracing::warn!("cannot export from {}: {e}", file.path.display());
                if count > before {
                    // Its last line may not be complete.
                    let (path, e) = (file.path.display(), platform::unread(&e));
                    why = Some(format!("沒有匯出。讀取「{path}」時中斷：{e}。"));
                    return Err(io::Error::other("a file ended early").into());
                }
                unread += 1;
            }
        }
        if count == 0 {
            why = Some(NOTHING.into());
            return Err(io::Error::other("nothing is left to export").into());
        }
        out.write_all(ending.as_bytes())?;
        Ok(())
    });
    let saved = match saved {
        Err(SaveError::Io(_)) if why.is_some() => return Ok(Err(why.unwrap_or_default())),
        saved => saved?,
    };
    let mut note = String::new();
    if changed > 0 {
        let changed = grouped(changed);
        note = format!("{changed} 個檔案在搜尋後已變更，匯出的是它們現在的內容。");
    }
    if cut > 0 {
        let (cut, kept) = (grouped(cut), grouped(KEPT as u64));
        note.push_str(&format!("{cut} 個變更過的檔案只含前 {kept} 筆。"));
    }
    if rough {
        note.push_str(&format!("變更過的檔案{ROUGH}"));
    }
    if unread > 0 {
        note.push_str(&format!("{} 個檔案無法完整讀取。", grouped(unread)));
    }
    Ok(Ok((count, saved, note)))
}

/// The name of an exported list of this folder.
pub fn export_name(folder: &Path) -> PathBuf {
    let name = folder.file_name().unwrap_or_default().to_string_lossy();
    PathBuf::from(format!("{name}-搜尋結果.txt"))
}

#[cfg(test)]
mod tests;
