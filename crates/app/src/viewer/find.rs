//! Search in one document, the list of what it found, and replacements.
use super::*;
use std::sync::{Mutex, atomic::AtomicUsize};
use stratapad_core::{Change, Excerpt, Replacement};
use stratapad_search::{
    Hit, KEPT, MOST, Matches, Options, Query, QueryError, ReplaceError, Template,
};

/// How long the text has to rest before it is searched again.
const REST: Duration = Duration::from_millis(500);
/// While somebody types what to look for, a large file is not read each time.
const TYPING: Duration = Duration::from_millis(250);
const QUICK: u64 = 64 << 20;
/// How much of a line the list shows around its first match.
const BEFORE: u64 = 40;
/// A match this close to the start of its line shows all of what is before it.
const NEAR: u64 = 100;
/// How many columns a window with less room than that keeps for the match. Even
/// the smallest one has room for that and `BEFORE`.
const ROOM: usize = 20;
pub const AFTER: u64 = 600;
const WIDTH: usize = 400;
/// A longer selection is hardly what somebody wants to look for.
const SHORT: u64 = 1000;
const SAME: &str = "沒有取代，內容沒有變更。";
pub const ROUGH: &str = "有超長的行只能分段搜尋，結果可能不完整。";

/// Which list, the first and last row of it, and how far to the right a match
/// can be.
type Listing = (u64, usize, usize, u64);

/// What the reader looks for.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Find {
    pub text: String,
    pub options: Options,
}

/// The part of the list that is on screen.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct List {
    pub first: usize,
    pub rows: usize,
    pub columns: usize,
}

/// A match in a file on disk, which can be another one by now.
#[derive(Clone, Debug, PartialEq)]
pub struct Goal {
    pub at: Range<u64>,
    /// Its line, and the file at that time.
    pub near: Near,
    pub encoding: &'static str,
    /// What was looked for. The document can look for something else.
    pub find: Arc<Find>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Line {
    pub number: u64,
    pub text: String,
    pub spots: Vec<(usize, usize)>,
}

/// What a page tells about the search.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Found {
    pub note: String,
    /// The note is about a mistake in the query.
    pub wrong: bool,
    /// Something is running that can be stopped.
    pub busy: bool,
    pub list: Option<Listed>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Listed {
    pub version: u64,
    pub first: usize,
    pub total: usize,
    /// There are more matches than the list keeps.
    pub cut: bool,
    pub lines: Arc<Vec<Line>>,
    /// The row that holds the selected match.
    pub current: Option<usize>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
enum State {
    /// Nothing was looked for since the text or the query is new.
    #[default]
    New,
    Done,
    /// The reader did not want to wait for the rest.
    Stopped,
    Failed(&'static str),
}

struct Job {
    thread: JoinHandle<io::Result<()>>,
    cancel: Arc<AtomicBool>,
    done: Arc<AtomicU64>,
    /// How much of that the reader knows.
    shown: u64,
    size: u64,
    /// The matches of a text that changed. Until all are there, the former
    /// ones stay.
    next: Option<Arc<Mutex<Matches>>>,
}

/// Looks for the next match without the list.
struct Seek {
    thread: JoinHandle<io::Result<Option<(Hit, bool)>>>,
    cancel: Arc<AtomicBool>,
}

enum Work {
    Replace(JoinHandle<Result<(Replacement, usize), ReplaceError>>),
    /// Along with what the reader should know about the result.
    Export(JoinHandle<Result<(u64, Saved), SaveError>>, PathBuf, String),
}

struct Task {
    work: Work,
    cancel: Arc<AtomicBool>,
    progress: Arc<AtomicU64>,
    /// How much of that the reader knows.
    shown: u64,
    size: u64,
}

/// Whether there is more of it now than the reader knows.
fn went_on(done: &AtomicU64, shown: &mut u64) -> bool {
    let now = done.load(Ordering::Relaxed);
    std::mem::replace(shown, now) != now
}

/// How long the text waits for a single match.
const PATIENCE: Duration = Duration::from_secs(1);
/// How often to look after what runs in the background.
const SOON: Duration = Duration::from_millis(50);

/// A thread that searches. One that is given up can still be busy with a single
/// match for minutes, so there are only so many of them at a time.
struct Running(Room);
const MAX_RUNNING: usize = 8;

/// Counts the threads. All tabs share one, but each test has its own.
#[derive(Clone, Copy)]
struct Room(&'static AtomicUsize);

impl Default for Room {
    fn default() -> Self {
        static RUNNING: AtomicUsize = AtomicUsize::new(0);
        Self(&RUNNING)
    }
}

impl Room {
    fn start(self) -> Option<Running> {
        let more = |n| (n < MAX_RUNNING).then_some(n + 1);
        let order = Ordering::Relaxed;
        self.0.try_update(order, order, more).ok()?;
        Some(Running(self))
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        self.0.0.fetch_sub(1, Ordering::Relaxed);
    }
}

/// Do something that hardly takes any time except in a very long line. Then it
/// is given up, because a save has to wait for it, too.
fn within<T: Send + 'static>(
    room: Room,
    stop: &AtomicBool,
    work: impl FnOnce(&AtomicBool) -> T + Send + 'static,
) -> Option<T> {
    let running = room.start()?;
    let cancel = Arc::<AtomicBool>::default();
    let (done, result) = std::sync::mpsc::sync_channel(1);
    std::thread::spawn({
        let cancel = cancel.clone();
        move || {
            let result = work(&cancel);
            drop(running);
            let _ = done.send(result);
        }
    });
    let end = Instant::now() + PATIENCE;
    let result = loop {
        let found = result.recv_timeout(Duration::from_millis(5));
        if found.is_ok() || stop.load(Ordering::Relaxed) || Instant::now() > end {
            break found.ok();
        }
    };
    cancel.store(true, Ordering::Relaxed);
    result
}

#[derive(Default)]
pub struct Finder {
    pub(super) find: Option<Arc<Find>>,
    query: Option<Arc<Query>>,
    wrong: String,
    hits: Arc<Mutex<Matches>>,
    state: State,
    /// The matches are those of the text before an edit. Some can be none now,
    /// and others can be missing, so they only tell the reader where to look.
    stale: bool,
    room: Room,
    job: Option<Job>,
    seek: Option<Seek>,
    task: Option<Task>,
    /// When to search, if that is still to be done.
    due: Option<Instant>,
    /// The end of the file is followed, so only the page is looked at.
    follow: bool,
    /// The reader waits for the next match in this direction.
    going: Option<(bool, Rows)>,
    /// The match that was gone to, and whether that led past an end.
    current: Option<Hit>,
    turned: Option<bool>,
    /// Where the text ends that came in place of the last match, and what was
    /// looked for. A match without text would be found there again and again.
    filled: Option<(u64, Option<Arc<Find>>)>,
    /// Another search found the match that was gone to, the one in the folder.
    foreign: bool,
    /// A single match took too long for a page, so there are no more marks.
    tough: bool,
    /// Whoever looks for marks holds one. A match can keep them after their page
    /// is gone, and the searches need room, too.
    marking: Arc<()>,
    /// The caret went to a match, so the page has to show it.
    pub(super) reached: bool,
    /// The list has to show it, too.
    pointing: bool,
    pub(super) list: Option<List>,
    /// Counts how often the list became another one.
    version: u64,
    /// The lines read last, and for which list and rows.
    listed: Option<(Listing, Arc<Vec<Line>>)>,
}

impl Drop for Finder {
    fn drop(&mut self) {
        self.stop();
        self.cancel_task();
        if let Some(Task {
            work: Work::Export(thread, ..),
            ..
        }) = self.task.take()
        {
            // It has to remove the unfinished file before the program ends.
            match ended(thread) {
                Err(e @ SaveError::Moved { .. }) => tracing::error!("{e}"),
                Ok((
                    _,
                    Saved {
                        left: Some(left), ..
                    },
                )) => {
                    tracing::warn!("an earlier version is now {}", left.display());
                }
                _ => {}
            }
        }
    }
}

pub fn ended<T, E: From<io::Error>>(thread: JoinHandle<Result<T, E>>) -> Result<T, E> {
    let gone = |_| Err(io::Error::other("the work stopped unexpectedly").into());
    thread.join().unwrap_or_else(gone)
}

/// Whether both paths lead to the same file, as links can.
fn same(a: &Path, b: &Path) -> bool {
    let id = |path| Stamp::of(path).ok().and_then(|found| found.id);
    let real = |path: &Path| path.canonicalize().ok();
    (id(a).is_some() && id(a) == id(b)) || (real(a).is_some() && real(a) == real(b))
}

/// The version that the reader has just agreed to replace. A newer one can have
/// come after the question, and nothing may replace a file that is `open`.
pub fn agreed(to: &Path, asked: Instant, open: &[PathBuf]) -> io::Result<Expected> {
    match Stamp::unless_new(to, asked) {
        Ok(Some(_)) if open.iter().any(|path| same(path, to)) => {
            Err(io::ErrorKind::ResourceBusy.into())
        }
        Ok(Some(old)) => Ok(Expected::Untouched(old, asked)),
        Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
        _ => Ok(Expected::Free),
    }
}

pub fn grouped(n: u64) -> String {
    let digits = n.to_string();
    let mut out = String::new();
    for (i, digit) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(digit);
    }
    out
}

/// Signs of a pattern that have to stand for themselves.
pub fn escape(text: &str) -> String {
    let mut out = String::new();
    for c in text.chars() {
        if r"\.+*?()|[]{}^$#&-~".contains(c) {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

pub fn wrong(e: &QueryError) -> String {
    match e {
        QueryError::LineEnding => "搜尋和取代都逐行進行，不能包含換行。".into(),
        QueryError::WholeText => "不支援 \\A 和 \\z。請用 ^ 和 $ 比對每行的開頭和結尾。".into(),
        QueryError::NoGroup(name) => {
            format!("搜尋文字沒有群組「{name}」。要取代成 $ 本身，請寫 $$。")
        }
        // What it says holds the pattern, which is nothing for a log.
        QueryError::Syntax(_) => "正規表示式不完整或寫錯了。".into(),
        QueryError::TooLarge => {
            "搜尋文字太長或太複雜。有重複次數時，請減少 {100} 這類數字。".into()
        }
    }
}

impl Finder {
    /// Give up what is running. The matches so far stay.
    fn stop(&mut self) {
        if let Some(job) = self.job.take() {
            job.cancel.store(true, Ordering::Relaxed);
            if job.next.is_none() {
                // The thread may add a few more before it notices.
                let hits = std::mem::take(&mut *self.hits.lock().expect("matches"));
                self.hits = Arc::new(Mutex::new(hits));
            }
        }
        self.cancel_seek();
    }

    fn clear(&mut self) {
        self.stop();
        self.hits = Arc::default();
        (self.state, self.stale) = (State::New, false);
        (self.current, self.turned) = (None, None);
        self.version += 1;
        self.listed = None;
    }

    /// The caret goes somewhere else, so nobody waits for the next match.
    pub(super) fn stay(&mut self) {
        self.going = None;
        self.cancel_seek();
    }

    fn cancel_seek(&mut self) {
        if let Some(seek) = self.seek.take() {
            seek.cancel.store(true, Ordering::Relaxed);
        }
    }

    /// Go on with the task of a document that is read again.
    pub(super) fn take_over(&mut self, old: &mut Self) {
        std::mem::swap(&mut self.task, &mut old.task);
        self.version = old.version + 1;
    }

    /// The matches follow an edit until the text rests.
    pub(super) fn edited(&mut self, change: &Change) {
        self.filled = None;
        if self.query.is_none() {
            return;
        }
        self.stop();
        let left = {
            let mut hits = self.hits.lock().expect("matches");
            hits.shift(&change.old, change.added);
            hits.total()
        };
        (self.current, self.turned) = (None, None);
        self.stale = true;
        self.version += 1;
        if left == 0 {
            // The new text can hold some, so do not tell that there is none.
            self.clear();
        }
        self.due = Some(Instant::now() + REST);
    }

    pub(super) fn replacing(&self) -> bool {
        let task = self.task.as_ref().map(|task| &task.work);
        matches!(task, Some(Work::Replace(_)))
    }

    /// Something is running that can be stopped.
    fn busy(&self) -> bool {
        self.job.is_some() || self.seek.is_some() || self.task.is_some() || self.going.is_some()
    }

    /// How soon there can be something new, if at all.
    pub(super) fn interval(&self, ready: bool) -> Option<Duration> {
        if self.task.is_some() || ready && self.busy() {
            return Some(SOON);
        }
        let due = self.due.filter(|_| ready && !self.follow)?;
        Some(due.saturating_duration_since(Instant::now()))
    }

    fn launch(&mut self, buffer: &Buffer, wake: &SyncSender<()>) {
        self.due = None;
        let Some(query) = self.query.clone() else {
            return;
        };
        let Some(running) = self.room.start() else {
            self.due = Some(Instant::now() + SOON);
            return;
        };
        self.stop();
        let next = (self.state != State::New).then(Arc::default);
        let hits: Arc<Mutex<Matches>> = next.clone().unwrap_or_default();
        if next.is_none() {
            // An earlier search may have found a part of them.
            (self.hits, self.stale) = (hits.clone(), false);
            self.version += 1;
        }
        let (cancel, done) = <(Arc<AtomicBool>, Arc<AtomicU64>)>::default();
        let (text, size, wake) = (buffer.now(), buffer.len(), wake.clone());
        let thread = std::thread::spawn({
            let (cancel, done) = (cancel.clone(), done.clone());
            move || {
                let tick = |at| done.store(at, Ordering::Relaxed);
                let result = query.search(&text, &cancel, &hits, tick);
                drop((text, running));
                let _ = wake.try_send(());
                result
            }
        });
        self.job = Some(Job {
            thread,
            cancel,
            done,
            shown: 0,
            size,
            next,
        });
    }

    /// Where the next match is, or None if that takes more time. Without any
    /// match the inner one is None.
    fn neighbour(
        &mut self,
        buffer: &Buffer,
        wake: &SyncSender<()>,
        from: &Range<u64>,
        forward: bool,
    ) -> Option<Option<(Hit, bool)>> {
        let hits = self.hits.lock().expect("matches");
        let whole = self.state == State::Done && hits.complete();
        let here = self.current.is_some_and(|hit| span(&hit) == *from);
        let at = if !forward {
            from.start
        } else if !from.is_empty() {
            from.end
        } else {
            // An empty match stays where it is, unless an edit came before it.
            let known = !self.stale && hits.nth(from).is_some();
            from.start + u64::from(here || known)
        };
        let done = self
            .job
            .as_ref()
            .map(|job| job.done.load(Ordering::Relaxed));
        let found = if forward {
            hits.after(at)
        } else {
            // Those that are known have to reach up to there.
            let known = whole || hits.after(at).is_some();
            hits.before(at).filter(|_| known)
        };
        if let Some(hit) = found.filter(|_| !self.stale) {
            return Some(Some((hit, false)));
        }
        if !self.stale
            && self.state == State::Done
            && (whole || !forward && hits.before(at).is_none())
        {
            let end = if forward { hits.first() } else { hits.last() };
            return Some(end.map(|hit| (hit, true)));
        }
        drop(hits);
        if self.state == State::New && (done.is_some() || self.due.is_some()) {
            // Nobody has to rest while the reader waits.
            self.due = self.due.map(|_| Instant::now());
            return None;
        }
        let query = self.query.clone()?;
        let running = self.room.start()?;
        // Everything at `from` is already passed if the search starts behind it.
        let filled = forward && at == from.start && self.filled(from);
        // Each line has its own matches. The list counts those before it, unless
        // that has to wait for a new search anyway.
        let line = if forward && self.stale {
            let line = buffer.line(at.min(buffer.len()));
            line.and_then(|line| buffer.offset(line)).unwrap_or(0)
        } else {
            0
        };
        let (text, wake) = (buffer.now(), wake.clone());
        let cancel = Arc::<AtomicBool>::default();
        let thread = std::thread::spawn({
            let cancel = cancel.clone();
            move || {
                let first = query.seek(&text, (line, at), forward, filled, &cancel);
                let result = first.and_then(|hit| match hit {
                    Some(hit) => Ok(Some((hit, false))),
                    None => {
                        let end = if forward { 0 } else { u64::MAX };
                        let hit = query.seek(&text, (0, end), forward, false, &cancel)?;
                        Ok(hit.map(|hit| (hit, true)))
                    }
                });
                drop((text, running));
                let _ = wake.try_send(());
                result
            }
        });
        self.seek = Some(Seek { thread, cancel });
        None
    }

    /// The marks of each part of a page. What is left without marks after a
    /// while would hold up everything else.
    fn marks<T: Send + 'static>(
        &mut self,
        parts: Vec<T>,
        cancel: &AtomicBool,
        find: impl Fn(&Query, &T, &dyn Fn() -> bool) -> Vec<(usize, usize)> + Send + 'static,
    ) -> Vec<Vec<(usize, usize)>> {
        let Some(query) = self.query.clone() else {
            return Vec::new();
        };
        let start = Instant::now();
        let all = move |cancel: &AtomicBool| {
            let late = || cancel.load(Ordering::Relaxed) || start.elapsed() > PATIENCE / 2;
            let row = |part| match late() {
                true => Vec::new(),
                false => find(&query, part, &late),
            };
            parts.iter().map(row).collect()
        };
        let regex = self.find.as_ref().is_some_and(|find| find.options.regex);
        if !regex {
            return all(cancel);
        }
        if Arc::strong_count(&self.marking) > 2 {
            return Vec::new();
        }
        // A single match can take minutes, and nothing ends that.
        let one = self.marking.clone();
        let found = within(self.room, cancel, move |cancel| {
            let _one = one;
            all(cancel)
        });
        self.tough = found.is_none() && start.elapsed() > PATIENCE;
        found.unwrap_or_default()
    }

    /// The caret is still behind the text that was put in for this search.
    fn filled(&self, at: &Range<u64>) -> bool {
        let last = self.filled.as_ref();
        at.is_empty() && last.is_some_and(|(end, find)| *end == at.start && *find == self.find)
    }

    /// Tell how far the search is, for the caret or selection at `at`.
    fn note(&self, at: &Range<u64>) -> String {
        if let Some(task) = &self.task {
            let done = task.progress.load(Ordering::Relaxed).min(task.size);
            return match task.work {
                Work::Replace(_) => {
                    format!("全部取代中 {}%", done * 100 / task.size.max(1))
                }
                Work::Export(..) => "匯出中…".into(),
            };
        }
        if !self.wrong.is_empty() {
            return self.wrong.clone();
        }
        if self.query.is_none() {
            return String::new();
        }
        if self.follow {
            return "跟隨檔尾時只標示畫面".into();
        }
        if self.seek.is_some() {
            return "正在找下一筆…".into();
        }
        let hits = self.hits.lock().expect("matches");
        let total = grouped(hits.total());
        match (self.state, &self.job) {
            (State::New | State::Stopped | State::Failed(_), Some(job)) => {
                let done = job.done.load(Ordering::Relaxed).min(job.size);
                format!("已找到 {total} 筆 · {}%", done * 100 / job.size.max(1))
            }
            (State::New, None) => "等候搜尋…".into(),
            (State::Failed(why), _) => why.into(),
            (State::Stopped, _) => format!("已停止 · 找到 {total} 筆"),
            (State::Done, _) if hits.total() == 0 && !hits.rough() => "沒有符合".into(),
            (State::Done, _) => {
                let nth = self.current.filter(|hit| span(hit) == *at);
                let nth = nth.and_then(|hit| hit.nth).or_else(|| hits.nth(at));
                // The list is from before the edit, and the place is not.
                let nth = nth.filter(|_| !self.stale);
                let turned = match self.turned {
                    Some(true) => "（從頭繼續）",
                    Some(false) => "（從結尾繼續）",
                    None => "",
                };
                let rough = if hits.rough() {
                    format!("。{ROUGH}")
                } else {
                    String::new()
                };
                match nth {
                    Some(n) => format!("第 {} / {total} 筆{turned}{rough}", grouped(n + 1)),
                    None => format!("共 {total} 筆{rough}"),
                }
            }
        }
    }
}

fn span(hit: &Hit) -> Range<u64> {
    hit.start..hit.start + u64::from(hit.len)
}

impl Document {
    /// Take over what the reader looks for now.
    pub fn look_for(&mut self, find: &Option<Arc<Find>>, list: Option<List>, follow: bool) {
        self.finder.list = list;
        if follow && self.finder.replacing() {
            self.cancel_work();
        }
        let finder = &mut self.finder;
        if finder.find == *find && finder.follow == follow {
            return;
        }
        finder.follow = follow;
        finder.clear();
        (finder.query, finder.due, finder.going) = (None, None, None);
        finder.tough = false;
        finder.wrong.clear();
        finder.find.clone_from(find);
        let Some(find) = find.as_ref().filter(|find| !find.text.is_empty()) else {
            return;
        };
        match Query::new(&find.text, find.options) {
            Ok(query) => finder.query = Some(Arc::new(query)),
            Err(e) => {
                finder.wrong = wrong(&e);
                return;
            }
        }
        if self.no_text() {
            return;
        }
        let finder = &mut self.finder;
        let rest = if self.source.bytes() > QUICK {
            TYPING
        } else {
            Duration::ZERO
        };
        finder.due = Some(Instant::now() + rest);
    }

    /// Give up if this is no text. That can turn out during the search, too.
    pub(super) fn no_text(&mut self) -> bool {
        let finder = &mut self.finder;
        if !self.source.binary() || finder.query.is_none() {
            return false;
        }
        finder.clear();
        (finder.query, finder.due, finder.going) = (None, None, None);
        finder.wrong = "二進位檔不能搜尋".into();
        true
    }

    /// Go on with whatever runs in the background. Return whether there is
    /// something new to show.
    pub(super) fn step_search(&mut self) -> bool {
        let mut new = self.finish_task(false);
        let Some(buffer) = self.index.as_ref() else {
            return new;
        };
        let finder = &mut self.finder;
        if finder.follow {
            return new;
        }
        if finder.due.is_some_and(|due| due <= Instant::now()) {
            finder.launch(buffer, &self.wake);
            new = true;
        }
        if let Some(job) = finder.job.take_if(|job| job.thread.is_finished()) {
            finder.state = match ended(job.thread) {
                Ok(()) => State::Done,
                Err(e) => {
                    tracing::warn!("cannot search {}: {e}", self.path.display());
                    State::Failed("搜尋沒有完成，檔案可能無法讀取")
                }
            };
            if let Some(next) = job.next {
                finder.hits = next;
                (finder.current, finder.stale) = (None, false);
            }
            finder.version += 1;
            new = true;
        }
        if let Some(job) = &mut finder.job {
            new |= went_on(&job.done, &mut job.shown);
        }
        if let Some(seek) = finder.seek.take_if(|seek| seek.thread.is_finished()) {
            new = true;
            match ended(seek.thread) {
                Ok(found) => {
                    if let Some((forward, _)) = finder.going.take() {
                        self.go_to(found, forward);
                    }
                }
                Err(e) => {
                    self.finder.going = None;
                    self.tell(platform::read_error(&e));
                }
            }
        } else if finder.seek.is_none() && finder.going.is_some() {
            new |= self.go_on();
        }
        new
    }

    /// Look for the match that the reader waits for. Return whether that ended.
    fn go_on(&mut self) -> bool {
        let Some((forward, rows)) = self.finder.going else {
            return false;
        };
        let from = match self.search_from(rows) {
            Ok(Some(from)) => from,
            Ok(None) => return false,
            Err(e) => {
                self.finder.going = None;
                self.tell(platform::edit_error(&e));
                return true;
            }
        };
        let Some(buffer) = self.index.as_ref() else {
            return false;
        };
        let found = self.finder.neighbour(buffer, &self.wake, &from, forward);
        let Some(found) = found else { return false };
        self.finder.going = None;
        self.go_to(found, forward);
        true
    }

    /// The selection, or the top of the page if the reader is somewhere else.
    fn search_from(&self, rows: Rows) -> io::Result<Option<Range<u64>>> {
        let Some(buffer) = self.index.as_ref() else {
            return Ok(None);
        };
        let top = self.here(rows).filter(|line| *line != self.home().0);
        // Pages may still be on their way while somebody goes on quickly.
        let top = top.filter(|_| !self.on_match());
        Ok(Some(match top {
            Some(top) => {
                let at = buffer.offset(top)?;
                at..at
            }
            None => self.caret.range(),
        }))
    }

    fn go_to(&mut self, found: Option<(Hit, bool)>, forward: bool) {
        let Some((hit, turned)) = found else {
            self.finder.turned = None;
            return;
        };
        if self.select(span(&hit)) {
            (self.finder.current, self.finder.filled) = (Some(hit), None);
            self.finder.foreign = false;
            self.finder.turned = turned.then_some(forward);
        }
    }

    fn select(&mut self, range: Range<u64>) -> bool {
        let Some(buffer) = self.index.as_mut() else {
            return false;
        };
        if let Err(e) = self.caret.select(buffer, range) {
            self.tell(platform::edit_error(&e));
            return false;
        }
        self.moved = true;
        (self.finder.reached, self.finder.pointing) = (true, true);
        true
    }

    /// The match that was gone to is still selected.
    pub(super) fn on_match(&self) -> bool {
        let range = self.caret.range();
        self.finder.current.is_some_and(|hit| span(&hit) == range)
    }

    /// Whether the caret went to a match since the last call.
    pub fn take_reached(&mut self) -> bool {
        std::mem::take(&mut self.finder.reached)
    }

    pub(super) fn find_next(&mut self, forward: bool, rows: Rows, follow: bool) {
        if follow {
            self.tell("跟隨檔尾時無法跳到其他符合。請先停止跟隨。");
        } else if self.finder.query.is_some() {
            if self
                .finder
                .going
                .is_some_and(|going| going != (forward, rows))
            {
                self.finder.stay();
            }
            self.finder.going = Some((forward, rows));
            if self.finder.seek.is_none() {
                self.go_on();
            }
        }
    }

    /// Go to the first match of a row in the list.
    pub(super) fn go_match(&mut self, row: usize, list: u64) {
        if self.finder.version != list {
            return self.tell("搜尋結果剛剛更新。請再選一次。");
        }
        let hit = {
            let hits = self.finder.hits.lock().expect("matches");
            if row < hits.rows() {
                hits.row(row)
                    .first()
                    .and_then(|first| hits.after(first.start))
            } else {
                None
            }
        };
        let Some(hit) = hit else { return };
        self.finder.stay();
        if self.finder.stale {
            // Only the place is certain, and not that it still matches.
            let at = self.index.as_mut().map(|b| b.edge(hit.start, false));
            let at = at.and_then(Result::ok).unwrap_or(hit.start);
            self.select(at..at);
        } else {
            self.go_to(Some((hit, false)), true);
        }
    }

    /// Go to a match that was found in the file on disk.
    pub(super) fn show(&mut self, goal: Goal) {
        self.finder.stay();
        if self.index.is_none() {
            let line = goal.near.line;
            (self.home, self.leap) = ((line, 0), Some(line));
            self.goal = Some(goal);
        } else if self.take_goal(&goal) {
            (self.moved, self.finder.reached) = (true, true);
        }
    }

    /// Select the match, or go to its line if it is not there any more.
    pub(super) fn take_goal(&mut self, goal: &Goal) -> bool {
        let there = self.has(goal).unwrap_or(false);
        let Some(buffer) = self.index.as_mut() else {
            return false;
        };
        let done = if there {
            // The page shows a selected match even if its text may not be edited.
            self.finder.foreign = true;
            self.finder.current = Some(Hit {
                nth: None,
                start: goal.at.start,
                len: (goal.at.end - goal.at.start) as u32,
            });
            self.caret.select(buffer, goal.at.clone())
        } else {
            self.caret.place(buffer, (goal.near.line, 0))
        };
        if let Err(e) = done {
            self.tell(platform::edit_error(&e));
            return false;
        }
        if !there {
            self.tell(self.other_than(goal));
        }
        true
    }

    /// Why a match is not in the text any more.
    fn other_than(&self, goal: &Goal) -> &'static str {
        if self.unsaved() {
            "文件有未存的修改，已移到原本的行號。存檔後重新搜尋可更新結果。"
        } else if self.encoding() != goal.encoding {
            "文件目前的編碼和搜尋時不同，已移到原本的行號。"
        } else if self.apart(goal) {
            "文件編輯過，已移到原本的行號。重新載入後可移到符合的文字。"
        } else {
            "內容和搜尋時不同，已移到原本的行號。重新搜尋可更新結果。"
        }
    }

    /// Whether the text was edited and takes other numbers of bytes than in the
    /// file, where it is in UTF-8 only if it says so.
    fn apart(&self, goal: &Goal) -> bool {
        let read = self.index.as_ref().map(|b| b.index.encoding.name());
        self.detached() && (goal.encoding != "UTF-8" || read != Some("UTF-8"))
    }

    /// Whether the match is still in the text.
    fn has(&self, goal: &Goal) -> io::Result<bool> {
        let (near, stamp) = (&goal.near, &self.stamp);
        if self.apart(goal) || self.unsaved() || self.encoding() != goal.encoding {
            return Ok(false);
        }
        if (near.bytes, near.modified) == (stamp.bytes, stamp.modified) {
            return Ok(true);
        }
        // A log only goes on at its end.
        let query = Query::new(&goal.find.text, goal.find.options);
        let (Some(buffer), Ok(query)) = (&self.index, query) else {
            return Ok(false);
        };
        let at = goal.at.clone();
        if at.end > buffer.len() || buffer.line(at.start)? != near.line {
            return Ok(false);
        }
        let (text, line) = (buffer.now(), buffer.offset(near.line)?);
        let never = AtomicBool::new(false);
        let found = within(self.finder.room, &never, move |cancel| {
            query.finds(&text, line, at, cancel)
        });
        found.unwrap_or(Ok(false))
    }

    /// Stop before anything else happens. What was ready in the meantime would
    /// change the text after the reader said no.
    pub fn stop_first(&mut self, commands: Option<&mut Vec<Command>>) {
        let Some(commands) = commands.filter(|_| self.finder.replacing()) else {
            return;
        };
        if let Some(at) = commands.iter().position(|c| *c == Command::StopSearch) {
            // It does not stop the search, too, but whatever starts before it.
            let more = |c: &Command| matches!(c, Command::ReplaceAll(_) | Command::Export { .. });
            if !commands[..at].iter().any(more) {
                commands.remove(at);
            }
            self.cancel_work();
        }
    }

    pub(super) fn stop_search(&mut self) {
        if self.finder.task.is_some() {
            return self.cancel_work();
        }
        let finder = &mut self.finder;
        if finder.job.is_some() || finder.due.is_some() {
            finder.state = State::Stopped;
        }
        finder.stop();
        (finder.due, finder.going) = (None, None);
        finder.version += 1;
    }

    fn template(&self, new: &Swap) -> Option<Result<(Arc<Query>, Template), String>> {
        if self.finder.find != new.find {
            return Some(Err("搜尋的內容剛剛變更，沒有取代。請再按一次。".into()));
        }
        let query = self.finder.query.clone()?;
        let new = query.template(&new.text).map_err(|e| wrong(&e));
        Some(new.map(|new| (query, new)))
    }

    /// Replace the selection if it is a match, and go to the next one.
    pub(super) fn replace_next(&mut self, new: &Swap, rows: Rows, follow: bool) {
        if let Some(why) = self.locked(follow) {
            return self.tell(&refusal(why));
        }
        let (query, new) = match self.template(new) {
            None => return,
            Some(Err(why)) => return self.tell(&why),
            Some(Ok(both)) => both,
        };
        match self.replacement(query, new) {
            Ok(Some(new)) if self.is_same(&new) => {}
            Ok(Some(new)) => {
                // It is no part of what was typed before.
                self.index.iter_mut().for_each(Buffer::seal);
                if !self.apply(Command::Insert(new), false, follow) {
                    return;
                }
                self.index.iter_mut().for_each(Buffer::seal);
                self.finder.filled = Some((self.caret.range().end, self.finder.find.clone()));
            }
            Ok(None) => {}
            Err(e) => return self.unreplaced(e),
        }
        self.find_next(true, rows, follow);
    }

    /// Whether this text is selected already.
    fn is_same(&self, new: &str) -> bool {
        let (range, cancel) = (self.caret.range(), AtomicBool::new(false));
        let index = self.index.as_ref();
        // A sign can stand for damaged bytes, so it is never the same.
        range.end - range.start <= new.len() as u64 * 2
            && !new.contains('\u{fffd}')
            && index.is_some_and(|b| b.text(range, &cancel).is_ok_and(|old| old == new))
    }

    /// The text for the selection, if that is a match.
    fn replacement(
        &self,
        query: Arc<Query>,
        new: Template,
    ) -> Result<Option<String>, ReplaceError> {
        let range = self.caret.range();
        let index = self.index.as_ref();
        let Some(buffer) = index.filter(|_| !self.finder.filled(&range)) else {
            return Ok(None);
        };
        let line = buffer.offset(buffer.line(range.start)?)?;
        let sure = self.on_match() && !self.finder.foreign;
        let (text, at) = (buffer.now(), range.start);
        let found = within(self.finder.room, &AtomicBool::new(false), move |cancel| {
            let found = query.expand(&text, line, range.clone(), &new, cancel)?;
            let there = sure || found.is_some() && query.finds(&text, line, range, cancel)?;
            Ok(found.filter(|_| there))
        });
        match found.unwrap_or(Err(ReplaceError::LongLine(at))) {
            // It does not have to be one.
            Err(ReplaceError::LongLine(_)) if !sure => Ok(None),
            result => result,
        }
    }

    pub(super) fn replace_all(&mut self, new: &Swap, follow: bool) {
        if let Some(why) = self.locked(follow) {
            return self.tell(&refusal(why));
        }
        if self.finder.task.is_some() {
            return self.tell(WORKING);
        }
        if self.saving.is_some() {
            return self.tell(BUSY);
        }
        let (query, new) = match self.template(new) {
            None => return,
            Some(Err(why)) => return self.tell(&why),
            Some(Ok(both)) => both,
        };
        let Some(running) = self.finder.room.start() else {
            return self.tell("先前停止的搜尋還沒結束，沒有取代。請稍後再試。");
        };
        let Some(buffer) = self.index.as_mut() else {
            return;
        };
        buffer.seal();
        let (text, size) = (buffer.now(), buffer.len());
        self.finder.stay();
        self.finder
            .start(size, &self.wake, move |cancel, progress| {
                let result = query.replace(&text, &new, cancel, progress);
                drop((text, running));
                result
            });
    }

    /// Write the lines with a match to a text file.
    pub(super) fn export(&mut self, path: PathBuf, asked: Instant, open: Vec<PathBuf>) {
        let finder = &mut self.finder;
        if finder.task.is_some() {
            return self.tell(WORKING);
        }
        let waits = finder.due.is_some() || finder.job.is_some();
        if waits && finder.query.is_some() {
            return self.tell("搜尋還沒完成。請等它完成或先停止，再匯出結果。");
        }
        let (starts, all, rough) = {
            let hits = finder.hits.lock().expect("matches");
            (hits.starts().to_vec(), hits.complete(), hits.rough())
        };
        let mut note = String::new();
        if !all {
            note = format!("只含前 {} 筆符合。", grouped(KEPT as u64));
        }
        if matches!(finder.state, State::Stopped | State::Failed(_)) {
            note.push_str("搜尋沒有完成，後面的內容可能還有符合。");
        }
        if finder.stale {
            note.push_str("其中可能有編輯前的符合。");
        }
        if rough {
            note.push_str(ROUGH);
        }
        let Some(buffer) = self.index.as_ref().filter(|_| !starts.is_empty()) else {
            return self.tell("沒有可以匯出的結果。");
        };
        let (text, to) = (buffer.now(), path.clone());
        let (cancel, progress) = <(Arc<AtomicBool>, Arc<AtomicU64>)>::default();
        let wake = self.wake.clone();
        let thread = std::thread::spawn({
            let cancel = cancel.clone();
            move || {
                let result = agreed(&to, asked, &open).map_err(SaveError::from);
                let result = result.and_then(|expected| {
                    text.export(&to, &expected, platform::newline(), starts, &cancel)
                });
                drop(text);
                let _ = wake.try_send(());
                result
            }
        });
        finder.task = Some(Task {
            work: Work::Export(thread, path, note),
            cancel,
            progress,
            shown: 0,
            size: 1,
        });
    }

    /// Stop what runs in the background, and tell what did not happen.
    pub fn halt(&mut self) {
        self.finder.stop();
        (self.finder.due, self.finder.going) = (None, None);
        self.finder.cancel_task();
        self.finish_task(true);
    }

    fn cancel_work(&mut self) {
        self.finder.cancel_task();
        self.finish_task(false);
    }

    fn finish_task(&mut self, wait: bool) -> bool {
        let Some(task) = &mut self.finder.task else {
            return false;
        };
        let new = went_on(&task.progress, &mut task.shown);
        let cancelled = task.cancel.load(Ordering::Relaxed);
        let finished = wait
            || match &task.work {
                // It can be busy with a single match for minutes.
                Work::Replace(thread) => cancelled || thread.is_finished(),
                Work::Export(thread, ..) => thread.is_finished(),
            };
        if let Some(task) = self.finder.task.take_if(|_| finished) {
            match task.work {
                Work::Replace(_) if cancelled => {
                    self.tell("已停止全部取代，內容沒有變更。");
                }
                Work::Replace(thread) => self.replaced(ended(thread)),
                Work::Export(thread, path, note) => {
                    exported(ended(thread), &path, &note, cancelled, |told| {
                        self.tell(told)
                    });
                }
            }
        }
        new || finished
    }

    /// Tell why nothing was replaced.
    fn unreplaced(&mut self, e: ReplaceError) {
        let line = |at| {
            let line = self.index.as_ref().and_then(|b| b.line(at).ok());
            line.map_or_else(String::new, |n| format!("第 {n} 行的"))
        };
        let why = match e {
            ReplaceError::TooMany => format!(
                "符合超過 {} 筆。請用更明確的文字縮小範圍。",
                grouped(KEPT as u64)
            ),
            ReplaceError::TooLong => format!(
                "新的文字合計超過 {} MB。請縮短取代文字，或用更明確的文字縮小範圍。",
                MOST >> 20
            ),
            ReplaceError::Damaged(at) => {
                format!("{}群組含有無法解讀的資料，不能放進取代文字。", line(at))
            }
            ReplaceError::LongLine(at) => format!(
                "{}內容太長，無法確定符合到哪裡為止。請改用不含 *、+、{{ 的搜尋文字。",
                line(at)
            ),
            ReplaceError::Io(e) => {
                tracing::warn!("cannot replace in {}: {e}", self.path.display());
                platform::edit_error(&e).into()
            }
        };
        self.tell(SAME);
        self.tell(&why);
    }

    fn replaced(&mut self, result: Result<(Replacement, usize), ReplaceError>) {
        let (new, count) = match result {
            Ok(done) => done,
            Err(e) => return self.unreplaced(e),
        };
        if count == 0 {
            return self.tell("沒有需要取代的文字，內容沒有變更。");
        }
        if let Some(why) = self.locked(false) {
            self.tell(SAME);
            return self.tell(&refusal(why));
        }
        let Some(buffer) = self.index.as_mut() else {
            return;
        };
        if !buffer.dirty() {
            self.places = (self.caret.at, buffer.marks.clone());
        }
        let after = match buffer.replace(new, self.caret.ends(), self.caret.at) {
            Ok(after) => after,
            Err(e) => {
                self.tell(SAME);
                return self.tell(platform::edit_error(&e));
            }
        };
        if let Err(e) = self.caret.select(buffer, after..after) {
            self.tell(platform::edit_error(&e));
        }
        self.edits += 1;
        self.finder.clear();
        self.finder.filled = None;
        self.finder.due = Some(Instant::now());
        let count = grouped(count as u64);
        self.tell(&format!("已取代 {count} 筆。按「復原」可一次還原。"));
    }

    /// Where the matches are on a page, in cells from its left edge.
    pub(super) fn marked(
        &mut self,
        page: &Page,
        view: Viewport,
        numbered: bool,
        cancel: &AtomicBool,
    ) -> io::Result<Vec<Vec<(usize, usize)>>> {
        if self.finder.query.is_none() || self.finder.tough {
            return Ok(Vec::new());
        }
        let index = self
            .index
            .as_mut()
            .filter(|_| numbered && !self.finder.follow);
        let Some(buffer) = index else {
            let rows = page.rows.clone();
            return Ok(self.finder.marks(rows, cancel, |query, text, late| {
                let found = query.find(text, (false, false), late);
                let mut spots = stratapad_core::spans(text, 0, &found);
                spots.dedup();
                spots
            }));
        };
        let parts = buffer.excerpts(view, cancel)?;
        let found = self.finder.marks(parts, cancel, move |query, part, late| {
            let shown = |at: usize| at.saturating_sub(view.left).min(view.width);
            let spots = part
                .columns(&query.find(part.text(), part.cut, late))
                .into_iter();
            let right = view.left + view.width;
            // One without text is a line, which can be at either edge.
            let inside = spots.filter(|s| match s.0 == s.1 {
                true => (view.left..=right).contains(&s.0),
                false => s.1 > view.left && s.0 < right,
            });
            let mut spots: Vec<_> = inside.map(|s| (shown(s.0), shown(s.1))).collect();
            // Many can be in one place if their characters have no width.
            spots.dedup();
            spots
        });
        if cancel.load(Ordering::Relaxed) {
            return Err(io::ErrorKind::Interrupted.into());
        }
        Ok(found)
    }

    /// What to tell about the search along with a page.
    pub(super) fn found(&mut self) -> io::Result<Found> {
        let at = self.caret.range();
        let list = match self.finder.list {
            Some(list) if self.finder.query.is_some() => Some(self.list(list, &at)?),
            Some(_) => Some(Listed::default()),
            None => None,
        };
        let finder = &self.finder;
        let mut note = finder.note(&at);
        let idle = finder.query.is_some() && !finder.follow && finder.task.is_none();
        if idle && self.index.is_none() {
            note = if self.job.is_some() || self.waiting {
                "行索引完成後開始搜尋"
            } else {
                "沒有行索引，無法搜尋"
            }
            .into();
        }
        Ok(Found {
            note,
            wrong: !finder.wrong.is_empty() && finder.task.is_none(),
            busy: finder.busy(),
            list,
        })
    }

    fn list(&mut self, list: List, at: &Range<u64>) -> io::Result<Listed> {
        let near = near(list.columns);
        let finder = &mut self.finder;
        let (total, cut, current, first, rows) = {
            let hits = finder.hits.lock().expect("matches");
            let (total, cut) = (hits.rows(), !hits.complete());
            let current = hits.nth(at).map(|nth| hits.row_of(nth as usize));
            let last = total.saturating_sub(list.rows);
            let mut first = list.first.min(last);
            if let Some(row) = current.filter(|_| std::mem::take(&mut finder.pointing)) {
                first = first.clamp((row + 1).saturating_sub(list.rows), row);
            }
            let end = (first + list.rows).min(total);
            let known = Some((finder.version, first, end, near));
            let rows: Vec<_> = if finder.listed.as_ref().map(|l| l.0) == known {
                Vec::new()
            } else {
                (first..end).map(|row| hits.row(row)).collect()
            };
            (total, cut, current, first, rows)
        };
        let end = (first + list.rows).min(total);
        let key = (finder.version, first, end, near);
        if let (Some(buffer), false) = (&self.index, rows.is_empty()) {
            let mut lines = Vec::with_capacity(rows.len());
            for spots in &rows {
                lines.push(line_of(buffer, spots, near)?);
            }
            finder.listed = Some((key, Arc::new(lines)));
        }
        let lines = finder.listed.as_ref().filter(|listed| listed.0 == key);
        Ok(Listed {
            version: key.0,
            first,
            total,
            cut,
            lines: lines.map(|listed| listed.1.clone()).unwrap_or_default(),
            current,
        })
    }

    /// A short selection within a line that is not a match already.
    pub(super) fn picked(&self) -> Option<String> {
        let range = self.caret.range();
        let buffer = self.index.as_ref()?;
        if range.is_empty() || range.end - range.start > SHORT || self.on_match() {
            return None;
        }
        let text = buffer.text(range, &AtomicBool::new(false)).ok()?;
        (!text.contains(['\r', '\n'])).then_some(text)
    }
}

const WORKING: &str = "全部取代或匯出還在進行。請等它完成或先停止。";

impl Finder {
    fn cancel_task(&self) {
        if let Some(task) = &self.task {
            task.cancel.store(true, Ordering::Relaxed);
        }
    }

    fn start(
        &mut self,
        size: u64,
        wake: &SyncSender<()>,
        run: impl FnOnce(&AtomicBool, &AtomicU64) -> Result<(Replacement, usize), ReplaceError>
        + Send
        + 'static,
    ) {
        let (cancel, progress) = <(Arc<AtomicBool>, Arc<AtomicU64>)>::default();
        let thread = std::thread::spawn({
            let (cancel, progress, wake) = (cancel.clone(), progress.clone(), wake.clone());
            move || {
                let result = run(&cancel, &progress);
                let _ = wake.try_send(());
                result
            }
        });
        self.task = Some(Task {
            work: Work::Replace(thread),
            cancel,
            progress,
            shown: 0,
            size,
        });
    }
}

/// How far to the right a match can be in a list with so many columns.
pub fn near(columns: usize) -> u64 {
    (columns.saturating_sub(ROOM) as u64).clamp(BEFORE, NEAR)
}

fn line_of(buffer: &Buffer, spots: &[Range<u64>], near: u64) -> io::Result<Line> {
    let Some(first) = spots.first() else {
        return Ok(Line::default());
    };
    let number = buffer.line(first.start)?;
    let row = buffer.row(number)?;
    let take = |before| buffer.around(row, first.start, before, AFTER);
    Ok(line_from((number, row.start), spots, near, take)?.0)
}

/// Tell how an export ended.
pub fn exported(
    result: Result<(u64, Saved), SaveError>,
    path: &Path,
    note: &str,
    cancelled: bool,
    mut tell: impl FnMut(&str),
) {
    let e = match result {
        Ok((lines, saved)) => {
            let (lines, path) = (grouped(lines), path.display());
            tell(&format!("已匯出 {lines} 行到「{path}」。{note}"));
            if let Some(left) = &saved.left {
                tell(&leftover(left, saved.foreign));
            }
            return;
        }
        Err(e) => e,
    };
    if cancelled && !matches!(e, SaveError::Moved { .. }) {
        return tell("已停止匯出，沒有產生檔案。");
    }
    tracing::warn!("cannot export to {}: {e}", path.display());
    tell("沒有匯出。");
    match &e {
        SaveError::Changed => {
            tell("其他程式剛剛建立或變更了這個檔案，沒有覆蓋它。請選擇其他檔名。");
        }
        // The text could not be read, so the new file is not the reason.
        SaveError::Io(e)
            if matches!(
                e.kind(),
                io::ErrorKind::InvalidData | io::ErrorKind::UnexpectedEof
            ) =>
        {
            tell(platform::read_error(e));
        }
        SaveError::Io(e) if e.kind() == io::ErrorKind::ResourceBusy => {
            tell("這個檔案開啟在分頁中，或正由其他程式使用。請選擇其他檔名。");
        }
        SaveError::Io(e) if e.kind() == io::ErrorKind::Unsupported => {
            tell("這個磁碟無法確認檔案剛剛有沒有被換掉，沒有覆蓋它。請選擇其他檔名。");
        }
        _ => tell(&trouble(&e, cancelled).1),
    }
}

/// What the list shows of a line with matches. `take` reads the text around the
/// first one from so many bytes before it. Return that, too.
pub fn line_from(
    (number, start): (u64, u64),
    spots: &[Range<u64>],
    near: u64,
    take: impl Fn(u64) -> io::Result<Excerpt>,
) -> io::Result<(Line, Excerpt)> {
    let first = spots.first().ok_or(io::ErrorKind::InvalidInput)?;
    let ahead = first.start.saturating_sub(start);
    let mut before = if ahead > NEAR { BEFORE } else { ahead };
    // Tabs take more columns than bytes, and most other characters fewer.
    let part = loop {
        let part = take(before)?;
        let at = part.find(first.start);
        let place = part.columns(std::slice::from_ref(&(at..at)));
        if before == 0 || place.iter().all(|s| s.0 as u64 <= near) {
            break part;
        }
        before = if before > BEFORE { BEFORE } else { before / 2 };
    };
    let cut = part.offset(0) > start;
    let end = part.offset(part.text().len());
    let known = spots
        .iter()
        .take_while(|s| s.start < end || s.is_empty() && s.start == end);
    let places: Vec<_> = known
        .map(|s| part.find(s.start)..part.find(s.end))
        .collect();
    let shift = |(from, to): (usize, usize)| {
        let at = |column: usize| (column + usize::from(cut)).min(WIDTH);
        (at(from), at(to))
    };
    let text = part.shown(WIDTH);
    let line = Line {
        number,
        text: if cut { format!("…{text}") } else { text },
        spots: part.columns(&places).into_iter().map(shift).collect(),
    };
    Ok((line, part))
}

#[cfg(test)]
mod tests;
