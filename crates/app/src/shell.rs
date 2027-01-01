//! The open documents of the window, and what is remembered about them.
use crate::{
    SHOWN, clear,
    editor::{Command, Go, Rows, Save, Swap},
    leave::{After, Ended, Leave, Step},
    platform::{self, text},
    shelf::{Shelf, UNSET},
    show_page,
    ui::{self, Pad},
    viewer::{BUSY, Find, List, Spot},
    worker::{
        BACKLOG, ENDED, FOLLOW_LATER, FOLLOW_UNSAVED, Origin, Request, SETTLED, say, stop_reads,
        unsay, worker,
    },
};
use slint::{ComponentHandle, Model, ModelRc, SharedString, VecModel};
use std::{
    cell::{Cell, RefCell},
    fs, io,
    path::{Path, PathBuf},
    rc::Rc,
    sync::{
        Arc, Mutex, PoisonError,
        atomic::{AtomicBool, AtomicU64, Ordering},
        mpsc,
    },
    thread::JoinHandle,
    time::{Duration, Instant},
};
use stratapad_search::Options;
use stratapad_session::{Entry, Session, Settings, Store, Version, fold};

const MARKS: i32 = 1;
const HISTORY: i32 = 2;
/// How long the old page may stay while another tab is read.
const PATIENCE: Duration = Duration::from_millis(100);

pub enum Action {
    Reload(String),
    Move(i32),
    Pan(i32),
    Seek(f32),
    Across(f32),
    Jump(u64),
    Follow,
    Pause,
    Do(Command),
    Page(i32, bool),
    Point {
        row: i32,
        column: i32,
        select: bool,
        word: bool,
    },
    /// The bookmark of a row on screen, or of the caret.
    Mark(Option<i32>),
    NextMark(bool),
    /// The search bar or the list of matches changed.
    Find,
    FindNext(bool),
    /// The new text, and whether it is for every match.
    Replace(String, bool),
    /// The first row to show of the list of matches.
    List(usize),
}

struct Tab {
    id: i32,
    requests: Arc<Mutex<Request>>,
    wake: mpsc::SyncSender<()>,
    thread: JoinHandle<()>,
    leave: Leave,
    saving: bool,
}

impl Tab {
    fn request(&self) -> std::sync::MutexGuard<'_, Request> {
        // Windows asks for unsaved changes at sign-out, where a panic would
        // end the program.
        self.requests.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// Tabs that have to be out of the way, one after the other.
struct Plan {
    ids: Vec<i32>,
    /// Close the window at the end. Until then every tab stays, so that
    /// staying after all loses nothing.
    quit: bool,
    /// What the reader gave up: the tabs, each with its last edit.
    given_up: Vec<(i32, u64)>,
    /// The first tab asks whether to close the window after the last messages.
    telling: bool,
}

type Change = Box<dyn Fn(&mut Settings) + Send>;

enum Note {
    /// The newest session waits to be written.
    Session,
    /// A change, and the settings that this window had before.
    Settings(Change, Settings),
    /// Tell the window what is saved. The number tells which look it is.
    Look(i32),
    Flush(mpsc::Sender<()>),
}

/// What the last run left behind, read in the background.
pub struct Loaded {
    store: Store,
    settings: Settings,
    session: Session,
    /// Held while this window may write the session.
    lock: Option<fs::File>,
    trouble: Option<String>,
}

#[derive(Default)]
struct State {
    tabs: Vec<Tab>,
    active: i32,
    next: i32,
    blanks: u32,
    plan: Option<Plan>,
    /// Workers of closed tabs, which may still wait for a slow disk.
    closing: Vec<JoinHandle<()>>,
    /// Closed files, the last one at the end.
    closed: Vec<Entry>,
    recent: Vec<PathBuf>,
    settings: Settings,
    /// The newest look at the saved settings, or a change after it.
    looks: i32,
    store: Option<Store>,
    notes: Option<mpsc::Sender<Note>>,
    /// Only the newest one counts, however long the disk takes.
    newest: Arc<Mutex<Option<Session>>>,
    /// What tabs could not tell before they went away.
    untold: Vec<String>,
    /// Whether this window writes the session.
    keeps: bool,
}

/// Take what the reader of this tab has not been told yet.
fn untold(tab: &Tab) -> Option<String> {
    let mut req = tab.request();
    let notice = req.notice.take()?;
    Some(format!("「{}」{notice}", req.name()))
}

impl State {
    fn tab(&self, id: i32) -> Option<&Tab> {
        self.tabs.iter().find(|tab| tab.id == id)
    }
    fn tab_mut(&mut self, id: i32) -> Option<&mut Tab> {
        self.tabs.iter_mut().find(|tab| tab.id == id)
    }
    fn session(&self) -> Session {
        let mut session = Session {
            recent: self.recent.clone(),
            ..Session::default()
        };
        for tab in &self.tabs {
            if tab.id == self.active {
                session.active = session.tabs.len();
            }
            session.tabs.extend(tab.request().entry());
        }
        session.active = session.active.min(session.tabs.len().saturating_sub(1));
        session
    }
}

pub struct Shell {
    window: slint::Weak<Pad>,
    painter: Option<Arc<text::Painter>>,
    pub probe: bool,
    start: Instant,
    shelf: Shelf,
    state: RefCell<State>,
    /// The versions in the side bar with their file, and which look at them is
    /// the newest.
    versions: Arc<Mutex<(PathBuf, Vec<Version>)>>,
    look: Arc<AtomicU64>,
    /// The version to restore, and whether its original is gone.
    found: Arc<Mutex<Option<(Origin, bool)>>>,
    done: Cell<bool>,
}

/// Take over from the window what to look for.
fn look(ui: &Pad, req: &mut Request) {
    let find = ui.get_finding().then(|| Find {
        text: ui.get_query().into(),
        options: Options {
            case: ui.get_match_case(),
            word: ui.get_whole_word(),
            regex: ui.get_regex(),
        },
    });
    let mut first = req.list.map_or(0, |list| list.first);
    if req.find.as_deref() != find.as_ref() {
        req.find = find.map(Arc::new);
        first = 0;
    }
    let rows = ui.get_list_rows().clamp(1, 512) as usize;
    let columns = ui.get_list_cols().clamp(1, 2048) as usize;
    req.list = ui.get_listed().then_some(List {
        first,
        rows,
        columns,
    });
}

/// Names for the tabs. Files with the same name also get as much of their
/// folder as it takes to tell them apart.
fn titles(tabs: &[(String, Option<PathBuf>)]) -> Vec<String> {
    let tail = |path: &Path, depth: usize| {
        let folders: Vec<_> = path.parent().into_iter().flat_map(Path::iter).collect();
        let from = folders.len().saturating_sub(depth);
        let tail: PathBuf = folders[from..].iter().collect();
        tail.to_string_lossy().into_owned()
    };
    let title = |(name, path): &(String, Option<PathBuf>)| {
        let Some(path) = path else {
            return name.clone();
        };
        let same = |(other, at): &&(String, Option<PathBuf>)| {
            other.to_lowercase() == name.to_lowercase() && at.as_ref().is_some_and(|at| at != path)
        };
        let others: Vec<_> = tabs.iter().filter(same).flat_map(|t| &t.1).collect();
        if others.is_empty() {
            return name.clone();
        }
        let most = path.iter().count();
        let depth = (1..most).find(|&depth| {
            let own = tail(path, depth);
            others.iter().all(|other| tail(other, depth) != own)
        });
        format!("{name}  —  {}", tail(path, depth.unwrap_or(most)))
    };
    tabs.iter().map(title).collect()
}

fn size(bytes: u64) -> String {
    match bytes {
        0..1024 => format!("{bytes} B"),
        1024..1_048_576 => format!("{:.1} KiB", bytes as f64 / 1024.),
        _ => format!("{:.1} MiB", bytes as f64 / 1_048_576.),
    }
}

/// Read what the last run left, away from the window.
pub fn load(window: slint::Weak<Pad>) -> Arc<Mutex<Option<Loaded>>> {
    let slot = Arc::new(Mutex::new(None));
    let found = slot.clone();
    std::thread::spawn(move || {
        *found.lock().expect("session slot") = Store::user().map(read);
        // The window can be gone already.
        let _ = window.upgrade_in_event_loop(|ui| ui.invoke_loaded());
    });
    slot
}

fn read(store: Store) -> Loaded {
    let mut trouble = Vec::new();
    let (settings, bad) = store.settings();
    if bad.is_some() {
        trouble.push(UNSET.to_owned());
    }
    let mut lock = match store.lock() {
        Ok(lock) => {
            if lock.is_none() {
                trouble.push(format!("已有另一個 Stratapad 視窗。{FORGETS}"));
            }
            lock
        }
        Err(e) => {
            tracing::warn!("cannot write to {}: {e}", store.data.display());
            trouble.push(UNKEPT.into());
            None
        }
    };
    let mut session = Session::default();
    if lock.is_some() {
        let bad;
        (session, bad) = store.session();
        if let Some(e) = bad {
            tracing::warn!("cannot restore the open files: {e}");
            trouble.push("上次開啟的檔案清單無法讀取，所以沒有還原。".into());
            if e.kind() != io::ErrorKind::InvalidData {
                // It may be fine next time, so do not replace it.
                lock = None;
                trouble.push(FORGETS.into());
            }
        }
    }
    Loaded {
        store,
        settings,
        session,
        lock,
        trouble: (!trouble.is_empty()).then(|| trouble.join("\n")),
    }
}

const STUCK: &str = "設定檔無法讀取，所以這次的變更沒有儲存，也暫停保留舊版。請確認 settings.json 的權限，再變更一次。";
const UNSAVED: &str = "無法寫入設定的資料夾，所以這次的變更沒有儲存。閱讀和編輯不受影響。請確認資料夾的權限和磁碟空間，再變更一次。";
const UNKEPT: &str = "無法寫入資料位置，開啟的檔案、書籤和最近開啟清單不會保留，也可能無法保留舊版。閱讀和編輯不受影響。請確認資料夾的權限和磁碟空間。";
const FORGETS: &str = "這個視窗的分頁、書籤和最近開啟清單不會保留。";

/// Write settings and sessions away from the window, in order.
fn keeper(
    store: Store,
    lock: Option<fs::File>,
    newest: Arc<Mutex<Option<Session>>>,
    window: slint::Weak<Pad>,
) -> mpsc::Sender<Note> {
    let (notes, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let _lock = lock;
        let tell = |why: &'static str| {
            let _ = window.upgrade_in_event_loop(move |ui| ui.invoke_trouble(why.into()));
        };
        let (mut last, mut told) = (None, false);
        // Changes that are not on disk yet, because an earlier save failed.
        let mut changes: Vec<Change> = Vec::new();
        for note in rx {
            match note {
                Note::Session => {
                    let session = newest.lock().expect("session slot").take();
                    if session.is_none() || session == last {
                        continue;
                    }
                    let result = store.save_session(session.as_ref().expect("checked"));
                    last = session.filter(|_| result.is_ok());
                    if let Err(e) = result
                        && !std::mem::replace(&mut told, true)
                    {
                        tracing::warn!("cannot write to {}: {e}", store.data.display());
                        tell(UNKEPT);
                    }
                }
                Note::Settings(change, before) => {
                    changes.push(change);
                    let all = |now: &mut Settings| changes.iter().for_each(|change| change(now));
                    match store.change_settings(before, all) {
                        Ok(()) => changes.clear(),
                        Err(e) => {
                            tracing::warn!("cannot change the settings: {e}");
                            tell(if store.settings_stuck() {
                                STUCK
                            } else {
                                UNSAVED
                            });
                        }
                    }
                }
                Note::Look(look) => {
                    let mut now = match store.saved_settings() {
                        Ok(Some(now)) => now,
                        // What this window knows is better than the defaults.
                        Ok(None) => continue,
                        Err(e) => {
                            tracing::warn!("cannot read the settings: {e}");
                            // Otherwise the change that failed has told already.
                            if changes.is_empty() {
                                tell(UNSET);
                            }
                            continue;
                        }
                    };
                    changes.iter().for_each(|change| change(&mut now));
                    let saved = changes.is_empty();
                    let _ = window.upgrade_in_event_loop(move |ui| {
                        let rules: Vec<_> = now.exclude.into_iter().map(Into::into).collect();
                        let rules = ModelRc::new(VecModel::from(rules));
                        ui.invoke_settings_read(look, saved, now.restore, now.history, rules);
                    });
                }
                Note::Flush(done) => {
                    let _ = done.send(());
                }
            }
        }
    });
    notes
}

/// Those of another document may not stay, nor may the side bar say that there
/// are none until that is known.
fn await_marks(ui: &Pad) {
    ui.set_mark_rows(ModelRc::default());
    ui.set_marks_note("正在讀取書籤…".into());
}

impl Shell {
    pub fn new(
        ui: &Pad,
        painter: Option<Arc<text::Painter>>,
        probe: bool,
        start: Instant,
        shelf: Shelf,
    ) -> Rc<Self> {
        Rc::new(Self {
            window: ui.as_weak(),
            painter,
            probe,
            start,
            shelf,
            state: RefCell::default(),
            versions: Arc::default(),
            look: Arc::default(),
            found: Arc::default(),
            done: Cell::new(false),
        })
    }

    fn ui(&self) -> Option<Pad> {
        self.window.upgrade()
    }

    fn active(&self) -> i32 {
        self.state.borrow().active
    }

    fn with<R>(&self, id: i32, run: impl FnOnce(&mut Tab) -> R) -> Option<R> {
        self.state.borrow_mut().tab_mut(id).map(run)
    }

    /// Put a document behind the active tab.
    fn add(&self, request: Request) -> i32 {
        let requests = Arc::new(Mutex::new(Request {
            hidden: true,
            ..request
        }));
        let (wake, rx) = mpsc::sync_channel(1);
        let mut state = self.state.borrow_mut();
        state.next += 1;
        let id = state.next;
        let thread = std::thread::spawn({
            let (window, inbox, send) = (self.window.clone(), requests.clone(), wake.clone());
            let (painter, shelf, probe) = (self.painter.clone(), self.shelf.clone(), self.probe);
            #[cfg(feature = "perf-trace")]
            let start = self.start;
            move || {
                worker(
                    window,
                    id,
                    inbox,
                    rx,
                    send,
                    painter,
                    shelf,
                    probe,
                    #[cfg(feature = "perf-trace")]
                    start,
                )
            }
        });
        let at = state.tabs.iter().position(|tab| tab.id == state.active);
        let at = at.map_or(state.tabs.len(), |at| at + 1);
        let tab = Tab {
            id,
            requests,
            wake,
            thread,
            leave: Leave::default(),
            saving: false,
        };
        state.tabs.insert(at, tab);
        id
    }

    pub fn open(&self, path: PathBuf) {
        let path = std::path::absolute(&path).unwrap_or(path);
        let front = self.active();
        // What could not be read before may be there now. A text that somebody
        // edited stays, because it may exist nowhere else.
        let failed = |tab: &mut Tab| {
            let req = tab.request();
            req.told.is_some() && req.typed == 0
        };
        let again = self.find(&path) == Some(front) && self.with(front, failed) == Some(true);
        self.open_entry(Entry {
            path,
            top: 1,
            caret: (1, 0),
            ..Entry::default()
        });
        if again {
            self.reload(String::new());
        }
    }

    fn open_entry(&self, entry: Entry) {
        let path = entry.path.clone();
        let known = self.find(&path);
        let id = known.unwrap_or_else(|| {
            let mut request = Request::initial(self.start);
            request.resume(entry);
            self.add(request)
        });
        Session::opened(&mut self.state.borrow_mut().recent, &path);
        self.select(id);
        self.refresh();
    }

    fn find(&self, path: &Path) -> Option<i32> {
        let wanted = fold(path);
        let state = self.state.borrow();
        let same = |tab: &&Tab| {
            let req = tab.request();
            req.origin.is_none() && req.path.as_ref().is_some_and(|p| fold(p) == wanted)
        };
        state.tabs.iter().find(same).map(|tab| tab.id)
    }

    pub fn new_file(&self) {
        let mut request = Request::initial(self.start);
        {
            let mut state = self.state.borrow_mut();
            state.blanks += 1;
            request.blank = Some(format!("未命名 {}", state.blanks));
        }
        request.generation = 1;
        let id = self.add(request);
        self.select(id);
        self.refresh();
    }

    /// Bring a tab to the front. The old page stays until the new one is
    /// there, so that nothing flickers.
    pub fn select(&self, id: i32) {
        let Some(ui) = self.ui() else { return };
        {
            let mut state = self.state.borrow_mut();
            if state.active == id || state.tab(id).is_none() {
                drop(state);
                ui.invoke_focus_document();
                return;
            }
            if let Some(old) = state.tab(state.active) {
                old.request().hide();
                let _ = old.wake.try_send(());
            }
            state.active = id;
            let Some(tab) = state.tab(id) else { return };
            ui.set_saving(tab.saving);
            let mut req = tab.request();
            req.view.rows = ui.get_rows().clamp(1, 512) as usize;
            req.view.width = ui.get_cols().clamp(1, 2048) as usize;
            req.listing = ui.get_panel() == MARKS;
            look(&ui, &mut req);
            req.show();
            ui.set_dirty(req.unsaved());
            ui.set_old(req.origin.is_some());
            drop(req);
            let _ = tab.wake.try_send(());
        }
        ui.set_read_error(SharedString::default());
        await_marks(&ui);
        let (weak, requests) = (self.window.clone(), self.requests(id));
        let painter = self.painter.clone();
        slint::Timer::single_shot(PATIENCE, move || {
            let (Some(ui), Some(requests)) = (weak.upgrade(), requests) else {
                return;
            };
            let req = requests.lock().expect("request mutex");
            if req.fresh && !req.hidden && !req.closed {
                clear(&ui);
                drop(req);
                show_page(&ui, painter.as_deref(), 0, None);
            }
        });
        self.refresh();
        self.list_versions();
        ui.invoke_focus_document();
    }

    fn requests(&self, id: i32) -> Option<Arc<Mutex<Request>>> {
        Some(self.state.borrow().tab(id)?.requests.clone())
    }

    /// Show the tabs as they are now, and remember them.
    pub fn refresh(&self) {
        let Some(ui) = self.ui() else { return };
        let state = self.state.borrow();
        let known = |tab: &Tab| {
            let req = tab.request();
            let path = match &req.origin {
                Some(origin) => Some(origin.path.clone()),
                None => req.path.clone(),
            };
            (req.name(), path)
        };
        let names: Vec<_> = state.tabs.iter().map(known).collect();
        let row = |((tab, title), (name, path)): ((&Tab, String), &(String, Option<PathBuf>))| {
            let tip = path
                .as_ref()
                .map_or(name.clone(), |p| p.display().to_string());
            let req = tab.request();
            // A tab has no room for the seconds and the year of a version.
            let short = req.origin.as_ref().and_then(|origin| {
                let file = origin.path.file_name()?.to_string_lossy();
                Some(format!("{file}（{}）", origin.when.get(5..16)?))
            });
            ui::Tab {
                id: tab.id,
                name: short.unwrap_or(title).into(),
                tip: tip.into(),
                dirty: req.unsaved(),
                saving: tab.saving,
            }
        };
        let rows = state.tabs.iter().zip(titles(&names)).zip(&names).map(row);
        let rows: Vec<_> = rows.collect();
        let at = state.tabs.iter().position(|tab| tab.id == state.active);
        if let Some(at) = at {
            let (name, path) = &names[at];
            let folder = path.as_ref().and_then(|path| path.parent());
            let full = folder.map_or(name.clone(), |f| f.join(name).display().to_string());
            ui.set_label(name.into());
            ui.set_full(full.into());
        } else {
            ui.set_label(SharedString::default());
        }
        ui.set_placed(at.is_some_and(|at| names[at].1.is_some()));
        // Keep the items, because the pointer may hold one of them.
        let model = ui.get_tabs();
        if model.row_count() == rows.len() && !rows.is_empty() {
            for (i, row) in rows.into_iter().enumerate() {
                if model.row_data(i).as_ref() != Some(&row) {
                    model.set_row_data(i, row);
                }
            }
        } else {
            ui.set_tabs(ModelRc::new(VecModel::from(rows)));
        }
        ui.set_active(state.active);
        ui.set_active_index(at.map_or(-1, |at| at as i32));
        let recent = state.recent.iter().map(|p| p.display().to_string().into());
        let recent: Vec<SharedString> = recent.collect();
        if !ui.get_recent().iter().eq(recent.iter().cloned()) {
            // A menu takes a single one for the mark of a shortcut.
            let titles = recent.iter().map(|path| path.replace('&', "&&").into());
            ui.set_recent_titles(ModelRc::new(VecModel::from_iter(titles)));
            ui.set_recent(ModelRc::new(VecModel::from(recent)));
        }
        drop(state);
        self.remember();
    }

    /// Let the next run start from here.
    fn remember(&self) {
        let state = self.state.borrow();
        if state.keeps {
            let session = Some(state.session());
            let before =
                std::mem::replace(&mut *state.newest.lock().expect("session slot"), session);
            if before.is_none() {
                self.note(&state, Note::Session);
            }
        }
    }

    fn note(&self, state: &State, note: Note) {
        if let Some(notes) = &state.notes {
            // The thread only ends along with the window.
            let _ = notes.send(note);
        }
    }

    /// Write what is open now, but never make the reader wait for a stalled disk.
    fn flush(&self) {
        self.remember();
        self.written(Duration::from_secs(1));
    }

    /// Return whether everything was written within this time.
    pub fn written(&self, limit: Duration) -> bool {
        let (done, written) = mpsc::channel();
        self.note(&self.state.borrow(), Note::Flush(done));
        // Without a thread the sender is gone and this returns at once.
        written.recv_timeout(limit) != Err(mpsc::RecvTimeoutError::Timeout)
    }

    pub fn move_tab(&self, from: usize, to: usize) {
        {
            let mut state = self.state.borrow_mut();
            if from.max(to) >= state.tabs.len() {
                return;
            }
            let tab = state.tabs.remove(from);
            state.tabs.insert(to, tab);
        }
        self.refresh();
    }

    pub fn next_tab(&self, forward: bool) {
        let state = self.state.borrow();
        let count = state.tabs.len();
        let at = state.tabs.iter().position(|tab| tab.id == state.active);
        let Some(at) = at else { return };
        let step = if forward { 1 } else { count - 1 };
        let id = state.tabs[(at + step) % count].id;
        drop(state);
        self.select(id);
    }

    pub fn reopen_tab(&self) {
        let entry = self.state.borrow_mut().closed.pop();
        match entry {
            Some(entry) => self.open_entry(entry),
            None => self.tell("沒有剛關閉的分頁。"),
        }
    }

    pub fn open_recent(&self, at: usize) {
        let path = self.state.borrow().recent.get(at).cloned();
        if let Some(path) = path {
            self.open(path);
        }
    }

    pub fn tell(&self, message: &str) {
        let Some(ui) = self.ui() else { return };
        let said = self.with(self.active(), |tab| tab.request().say(&ui, message));
        if said.is_none() {
            say(&ui, message);
        }
    }

    /// Close tabs, or the window, once nothing in them would be lost.
    pub fn close(&self, ids: Vec<i32>, quit: bool) {
        let running = {
            let mut state = self.state.borrow_mut();
            if state.plan.is_none() || quit {
                state.plan = Some(Plan {
                    ids: Vec::new(),
                    quit,
                    given_up: Vec::new(),
                    telling: false,
                });
                state.tabs.iter_mut().for_each(|tab| tab.leave.withdraw());
                false
            } else {
                true
            }
        };
        // Tabs that wait already go on waiting, behind these.
        let (busy, idle): (Vec<_>, _) = ids.into_iter().partition(|id| !running || self.busy(*id));
        if let Some(plan) = &mut self.state.borrow_mut().plan {
            plan.ids.retain(|id| !busy.contains(id));
            plan.ids.splice(..0, busy);
        }
        for id in idle {
            self.drop_tab(id);
        }
        self.go_on();
    }

    pub fn close_others(&self, all: bool) {
        let state = self.state.borrow();
        let ids = state.tabs.iter().map(|tab| tab.id);
        let ids = ids.filter(|id| all || *id != state.active).collect();
        drop(state);
        self.close(ids, false);
    }

    /// Return whether the window can close at once.
    pub fn quit(&self) -> bool {
        let ids = self.state.borrow().tabs.iter().map(|tab| tab.id).collect();
        self.close(ids, true);
        self.done.get()
    }

    fn go_on(&self) {
        loop {
            let (next, quit, messages) = {
                let mut state = self.state.borrow_mut();
                let Some(mut plan) = state.plan.take() else {
                    drop(state);
                    self.tell_rest();
                    return;
                };
                plan.ids.retain(|id| state.tab(*id).is_some());
                if plan.quit && plan.ids.is_empty() {
                    // Answering takes time, and the tabs could be used meanwhile.
                    let open = |tab: &&Tab| {
                        let req = tab.request();
                        let given_up = plan.given_up.contains(&(tab.id, req.typed));
                        tab.saving || req.unsaved() && !given_up
                    };
                    plan.ids = state.tabs.iter().filter(open).map(|tab| tab.id).collect();
                }
                let mut messages = Vec::new();
                if plan.quit && plan.ids.is_empty() && !state.tabs.is_empty() {
                    let last: Vec<_> = state.tabs.iter().filter_map(untold).collect();
                    state.untold.extend(last);
                    messages.clone_from(&state.untold);
                    plan.telling = !messages.is_empty();
                    plan.ids.extend(plan.telling.then_some(state.active));
                }
                let next = (plan.ids.first().copied(), plan.quit, messages);
                state.plan = Some(plan);
                next
            };
            let Some(id) = next else {
                self.state.borrow_mut().plan = None;
                if quit {
                    self.finish();
                } else {
                    self.tell_rest();
                }
                return;
            };
            if !messages.is_empty() {
                self.with(id, |tab| tab.leave.end(&messages));
                self.present();
                return;
            }
            if self.busy(id) {
                // The question waits while text is composed in another tab.
                if self.ui().is_some_and(|ui| !ui.get_composing()) {
                    self.select(id);
                }
                self.leave(id, After::Close);
                return;
            }
            self.settle(id);
        }
    }

    /// Tell what closed tabs left behind.
    fn tell_rest(&self) {
        let untold = std::mem::take(&mut self.state.borrow_mut().untold);
        if !untold.is_empty() {
            self.tell(&untold.join("\n"));
        }
    }

    fn busy(&self, id: i32) -> bool {
        let busy = self.with(id, |tab| tab.saving || tab.request().unsaved());
        busy.unwrap_or(false)
    }

    /// Nothing in this tab needs to be kept any more.
    fn settle(&self, id: i32) {
        let quit = {
            let mut state = self.state.borrow_mut();
            state.plan.as_mut().is_some_and(|plan| {
                plan.ids.retain(|other| *other != id);
                plan.quit
            })
        };
        if !quit {
            self.drop_tab(id);
        }
    }

    fn drop_tab(&self, id: i32) {
        let next = {
            let mut state = self.state.borrow_mut();
            let Some(at) = state.tabs.iter().position(|tab| tab.id == id) else {
                return;
            };
            let tab = state.tabs.remove(at);
            let entry = tab.request().entry();
            state.closed.extend(entry);
            state.untold.extend(untold(&tab));
            stop_reads(&tab.requests, &tab.wake);
            state.closing.retain(|thread| !thread.is_finished());
            state.closing.push(tab.thread);
            if state.active != id {
                None
            } else {
                state.active = 0;
                let next = state.tabs.get(at).or(state.tabs.last());
                Some(next.map(|tab| tab.id))
            }
        };
        match next {
            Some(Some(next)) => self.select(next),
            Some(None) => self.show_nothing(),
            None => {}
        }
        self.refresh();
    }

    fn show_nothing(&self) {
        let Some(ui) = self.ui() else { return };
        clear(&ui);
        ui.set_panel(0);
        ui.set_ready(false);
        ui.set_editable(false);
        ui.set_dirty(false);
        ui.set_saving(false);
        ui.set_old(false);
        ui.set_indexing(false);
        ui.set_paused(false);
        ui.set_following(false);
        ui.set_progress(SharedString::default());
        ui.set_read_error(SharedString::default());
        show_page(&ui, self.painter.as_deref(), 0, None);
    }

    fn finish(&self) {
        self.flush();
        for tab in &self.state.borrow().tabs {
            stop_reads(&tab.requests, &tab.wake);
        }
        self.done.set(true);
        if let Err(e) = slint::quit_event_loop() {
            tracing::error!("cannot end the event loop: {e}");
        }
    }

    /// Stop everything and return the threads to wait for.
    pub fn threads(&self) -> Vec<JoinHandle<()>> {
        let mut state = self.state.borrow_mut();
        let tabs = std::mem::take(&mut state.tabs);
        let mut threads = std::mem::take(&mut state.closing);
        for tab in tabs {
            stop_reads(&tab.requests, &tab.wake);
            threads.push(tab.thread);
        }
        threads
    }

    /// Whether signing out would lose something. Otherwise be ready for it.
    pub fn holds(&self) -> bool {
        // A file dialog of this window can be open right now.
        let Ok(state) = self.state.try_borrow() else {
            return true;
        };
        let busy = |tab: &Tab| tab.saving || tab.request().unsaved();
        if state.tabs.iter().any(busy) {
            return true;
        }
        drop(state);
        self.flush();
        false
    }

    /// Every way out of a document goes through here, so that nothing unsaved
    /// is lost without a question.
    fn leave(&self, id: i32, after: After) {
        let step = self.with(id, |tab| {
            let (name, unsaved) = {
                let req = tab.request();
                (req.name(), req.unsaved())
            };
            tab.leave.request(after, &name, unsaved, tab.saving)
        });
        if let Some(step) = step {
            self.proceed(id, step);
        }
    }

    pub fn reload(&self, label: String) {
        self.leave(self.active(), After::Reload(label));
    }

    pub fn save(&self) {
        self.proceed(self.active(), Step::Save(Save::default()));
    }

    pub fn save_as(&self) {
        self.proceed(self.active(), Step::SaveAs { utf8: false });
    }

    pub fn answer(&self, choice: usize) {
        let id = self.active();
        let step = self.with(id, |tab| (tab.leave.answer(choice), tab.request().typed));
        let Some((step, typed)) = step else { return };
        {
            let mut state = self.state.borrow_mut();
            let State { plan, untold, .. } = &mut *state;
            if let Some(plan) = plan {
                if step == Step::Go(After::Close) {
                    plan.given_up.push((id, typed));
                }
                if plan.ids.first() == Some(&id) && std::mem::take(&mut plan.telling) {
                    // The reader has seen them, and may stay all the same.
                    untold.clear();
                }
            }
        }
        self.proceed(id, step);
    }

    pub fn saved(&self, id: i32, code: i32, why: &str, dirty: bool) {
        let Some(ui) = self.ui() else { return };
        let ended = Ended::from_code(code);
        let old = match ended {
            Ended::Saved => &SETTLED[..],
            _ => &ENDED,
        };
        if id == self.active() {
            ui.set_saving(false);
            unsay(&ui, old);
        }
        let step = self.with(id, |tab| {
            tab.saving = false;
            let name = {
                let mut req = tab.request();
                req.forget(old);
                req.name()
            };
            tab.leave.saved(ended, why, &name, dirty)
        });
        let Some(step) = step else { return };
        if ended == Ended::Saved {
            let path = self.with(id, |tab| tab.request().entry()).flatten();
            if let Some(entry) = path {
                Session::opened(&mut self.state.borrow_mut().recent, &entry.path);
            }
        }
        if id == self.active() {
            let old = self.with(id, |tab| tab.request().origin.is_some());
            ui.set_old(old.unwrap_or(false));
            self.list_versions();
        }
        self.refresh();
        self.proceed(id, step);
        if id == self.active() {
            self.with(id, |tab| {
                let mut req = tab.request();
                if let Some(notice) = req.notice.take() {
                    req.say(&ui, &notice);
                }
            });
        }
    }

    fn proceed(&self, id: i32, step: Step) {
        let Some(ui) = self.ui() else { return };
        let Some((saving, blank)) = self.with(id, |tab| (tab.saving, tab.request().path.is_none()))
        else {
            return;
        };
        let step = match step {
            // It has no place yet.
            Step::Save(save) if save.path.is_none() && blank => Step::SaveAs { utf8: save.utf8 },
            step => step,
        };
        let writes = matches!(step, Step::Save(_) | Step::SaveAs { .. } | Step::Restore(_));
        if writes && saving {
            // The answers after a failure belong to the save that is running.
            self.present();
            self.tell(BUSY);
            return;
        }
        let mut gone = false;
        match step {
            Step::Ask | Step::Done => {}
            Step::Go(After::Close) | Step::End => {
                self.settle(id);
                gone = true;
            }
            Step::Go(After::Reload(label)) => {
                self.submit_to(id, Action::Reload(label));
            }
            Step::Save(save) => self.send(id, save),
            Step::Restore(version) => {
                self.submit_to(id, Action::Do(Command::Restore(version)));
            }
            Step::StopSaving => {
                self.submit_to(id, Action::Do(Command::StopSaving));
            }
            Step::SaveAs { utf8 } => self.pick_name(&ui, id, utf8),
        }
        if gone {
            self.present();
            self.go_on();
            return;
        }
        {
            let mut state = self.state.borrow_mut();
            let current = state.plan.as_ref().and_then(|plan| plan.ids.first());
            let stays = !state.tab(id).is_some_and(|tab| tab.leave.waiting());
            if current == Some(&id) && stays {
                let plan = state.plan.take();
                if plan.is_some_and(|plan| plan.quit) {
                    // The window stays, and so do the tabs that still wait.
                    for tab in &mut state.tabs {
                        tab.leave.abandon();
                    }
                }
            }
        }
        if writes {
            self.refresh();
        }
        self.present();
        if self.state.borrow().plan.is_none() {
            self.tell_rest();
        }
    }

    fn send(&self, id: i32, save: Save) {
        self.with(id, |tab| tab.leave.sending(&save));
        if !self.submit_to(id, Action::Do(Command::Save(save))) {
            // No answer will come, so nothing may wait for one.
            self.with(id, |tab| tab.leave.abandon());
        }
    }

    fn pick_name(&self, ui: &Pad, id: i32, utf8: bool) {
        let current = || {
            self.with(id, |tab| {
                let req = tab.request();
                let path = match &req.origin {
                    Some(origin) => Some(origin.path.clone()),
                    None => req.path.clone(),
                };
                let name = || req.blank.as_ref().map(|name| format!("{name}.txt").into());
                (path.or_else(name).unwrap_or_default(), req.generation)
            })
        };
        let Some((path, generation)) = current() else {
            return;
        };
        self.present();
        // The dialog runs its own event loop, so hold nothing here.
        let picked = platform::pick(ui.window(), Some(&path));
        let abandon = || self.with(id, |tab| tab.leave.abandon());
        match picked {
            // The name was picked for the document of that time.
            Ok(Some(_)) if current().is_none_or(|now| now.1 != generation) => {
                abandon();
                self.tell("文件已經更換，沒有另存。請再試一次。");
            }
            Ok(Some(path)) => self.send(
                id,
                Save {
                    utf8,
                    // The dialog asked before it returned a name in use. A
                    // file that shows up later was never agreed to.
                    overwrite: path.exists(),
                    path: Some(std::path::absolute(&path).unwrap_or(path)),
                },
            ),
            Ok(None) => {
                abandon();
            }
            Err(()) => {
                abandon();
                self.tell("無法開啟另存新檔視窗，檔案尚未儲存。");
            }
        }
        ui.invoke_focus_document();
    }

    /// Show the question of the active tab, or else that of another one.
    fn present(&self) {
        let Some(ui) = self.ui() else { return };
        let waiting = {
            let state = self.state.borrow();
            let asks = |tab: &&Tab| tab.leave.asking();
            let front = state.tab(state.active).filter(asks);
            front.or(state.tabs.iter().find(asks)).map(|tab| tab.id)
        };
        if let Some(id) = waiting
            && id != self.active()
        {
            if ui.get_composing() {
                // The text that is being composed belongs to the tab in front.
                let weak = self.window.clone();
                slint::Timer::single_shot(Duration::from_millis(200), move || {
                    if let Some(ui) = weak.upgrade() {
                        ui.invoke_answer(-1);
                    }
                });
                return;
            }
            self.select(id);
        }
        let state = self.state.borrow();
        let front = state.tab(state.active);
        let labels = front.into_iter().flat_map(|tab| tab.leave.labels());
        let labels: Vec<SharedString> = labels.map(Into::into).collect();
        if let Some(tab) = front.filter(|tab| tab.leave.asking()) {
            ui.set_question(tab.leave.question.as_str().into());
            ui.set_choice(tab.leave.first as i32);
        }
        if !labels.is_empty() || ui.get_choices().row_count() > 0 {
            ui.set_choices(ModelRc::new(VecModel::from(labels)));
        }
    }

    pub fn submit(&self, action: Action) -> bool {
        self.submit_to(self.active(), action)
    }

    fn submit_to(&self, id: i32, action: Action) -> bool {
        let entered = Instant::now();
        let Some(ui) = self.ui() else { return false };
        let mut state = self.state.borrow_mut();
        let Some(tab) = state.tab_mut(id) else {
            return false;
        };
        let refuse = |req: &mut Request, why: &str| {
            req.say(&ui, why);
            false
        };
        let requests = tab.requests.clone();
        let mut req = requests.lock().expect("request mutex");
        if req.closed {
            return false;
        }
        req.view.rows = ui.get_rows().clamp(1, 512) as usize;
        req.view.width = ui.get_cols().clamp(1, 2048) as usize;
        look(&ui, &mut req);
        let layout = matches!(action, Action::Move(0) | Action::Find | Action::List(_));
        let mut command = None;
        // The numbered page on screen.
        let top = req.shown.0.line(req.total, req.view.rows);
        let rows: Rows = top.filter(|_| !req.follow).map(|top| (top, req.view.rows));
        match action {
            Action::Reload(label) => {
                if !label.is_empty() {
                    req.encoding = (label != "auto").then_some(label);
                    if let Some(origin) = &mut req.origin {
                        origin.encoding = None;
                    }
                    // Lines can end elsewhere in another encoding.
                    req.near = None;
                }
                req.reopen();
            }
            Action::Move(delta) if delta != 0 => {
                if req.follow {
                    return false;
                }
                req.scroll(delta);
            }
            Action::Move(_) => {}
            Action::Pan(delta) => {
                req.reveal = false;
                req.view.left = req
                    .view
                    .left
                    .saturating_add_signed(delta as isize)
                    .min(req.extent)
            }
            Action::Seek(p) => {
                req.follow = false;
                req.paused = false;
                req.reveal = false;
                req.seek(p);
            }
            Action::Across(p) => {
                req.reveal = false;
                req.view.left = (req.extent as f64 * f64::from(p.clamp(0., 1.))).round() as usize
            }
            Action::Jump(line) => {
                if line == 0 || req.total.is_some_and(|max| line > max) {
                    return refuse(&mut req, "請輸入檔案範圍內的正整數行號。");
                }
                req.follow = false;
                command = Some(Command::Point {
                    line,
                    column: 0,
                    select: false,
                });
                req.reveal = false;
                req.spot = Spot::Line(line);
            }
            Action::Follow if !req.follow && req.unsaved() => {
                return refuse(&mut req, FOLLOW_UNSAVED);
            }
            Action::Follow if !req.follow && tab.saving => {
                return refuse(&mut req, FOLLOW_LATER);
            }
            Action::Follow => {
                req.reveal = false;
                req.follow = !req.follow;
                req.paused = false;
                req.seek(1.);
                req.view.left = 0;
            }
            Action::Pause => {
                req.paused = !req.paused;
                // Reading the file again would drop what was typed meanwhile.
                if !req.paused && !req.unsaved() && !tab.saving {
                    req.generation += 1;
                }
            }
            // The reader points at the list on screen, not at one on its way.
            Action::Do(Command::GoMatch(..)) if req.fresh => return false,
            Action::Do(next) => {
                // Selecting everything must not lead away from what is being read.
                req.reveal = next != Command::SelectAll && (req.reveal || next.reveals());
                command = Some(next);
            }
            Action::Page(rows, select) => {
                req.scroll(rows);
                req.reveal = true;
                let to = Go::Rows(rows.into());
                command = Some(Command::Go { to, select });
            }
            Action::Find => {}
            Action::List(first) => {
                req.list.iter_mut().for_each(|list| list.first = first);
            }
            Action::FindNext(forward) => {
                command = Some(Command::FindNext { forward, rows });
            }
            // The bar may still tell of the tab that was left, or of the text before it was read again.
            Action::Replace(..) if req.unseen => {
                return refuse(&mut req, "文件還沒顯示，沒有取代。請等文件顯示後再試。");
            }
            Action::Replace(text, all) => {
                let find = req.find.clone();
                let new = Swap { find, text };
                command = Some(if all {
                    Command::ReplaceAll(new)
                } else {
                    Command::ReplaceNext(new, rows)
                });
            }
            Action::Mark(row) => {
                let line = match (row, rows) {
                    (Some(_), _) if req.fresh => return false,
                    (Some(row), Some((top, _))) => Some(top.saturating_add_signed(row.into())),
                    _ => None,
                };
                command = Some(Command::Mark(line, rows));
            }
            Action::NextMark(forward) => {
                req.reveal = true;
                command = Some(Command::NextMark { forward, rows });
            }
            Action::Point {
                row,
                column,
                select,
                word,
            } => {
                // The reader points at the page on screen, not at one on its way.
                let Some(top) = top.filter(|_| !req.fresh) else {
                    return false;
                };
                let line = top.saturating_add_signed(row.into()).max(1);
                let column = if select { column } else { column.max(0) };
                let column = req.shown.1.saturating_add_signed(column as isize);
                command = Some(if word {
                    Command::Word { line, column }
                } else {
                    Command::Point {
                        line,
                        column,
                        select,
                    }
                });
                req.reveal = !word;
            }
        }
        if let Some(command) = command {
            if req.commands.len() >= BACKLOG {
                return refuse(
                    &mut req,
                    "檔案沒有回應，最後的輸入沒有套用。請確認磁碟和連線。",
                );
            }
            if command.edits() {
                req.typed = req.revision.wrapping_add(1);
                req.edited = Some(req.typed);
            }
            if matches!(command, Command::Save(_) | Command::Restore(_)) {
                tab.saving = true;
                if id == ui.get_active() {
                    ui.set_saving(true);
                }
            }
            req.commands.push(command);
        }
        req.cancel.store(true, Ordering::Relaxed);
        req.cancel = Arc::<AtomicBool>::default();
        req.revision = req.revision.wrapping_add(1);
        if !layout {
            req.input = req.revision;
        }
        req.entered = entered;
        let wake = tab.wake.try_send(());
        req.sent = Instant::now();
        drop(req);
        if let Err(mpsc::TrySendError::Disconnected(_)) = wake {
            tab.saving = false;
            ui.set_saving(false);
            say(&ui, "讀取程序已結束，請重新開啟程式。");
            return false;
        }
        true
    }

    /// The input method started. Its text appears at the caret, so that has to
    /// be on screen.
    pub fn composing(&self) {
        let shown = SHOWN.with_borrow(|shown| shown.rows.iter().any(|r| r.look.caret.is_some()));
        if !shown {
            self.submit(Action::Do(Command::Reveal));
        }
    }

    /// Save the lines with a match to a text file.
    pub fn export(&self) {
        let Some(ui) = self.ui() else { return };
        let id = self.active();
        let known = self.with(id, |tab| {
            let req = tab.request();
            // The list on screen may still belong to another text.
            if req.unseen {
                return None;
            }
            let origin = req.origin.as_ref().map(|origin| origin.path.clone());
            let path = origin.or_else(|| req.path.clone()).unwrap_or_default();
            let name = path.file_stem().map(|name| name.to_string_lossy().into());
            let name: String = name.unwrap_or_else(|| req.name());
            let path = path.with_file_name(format!("{name}-搜尋結果.txt"));
            Some((path, req.generation))
        });
        let Some((path, generation)) = known.flatten() else {
            return self.tell("文件還沒顯示，沒有匯出。請等文件顯示後再試。");
        };
        let asked = Instant::now();
        // The dialog runs its own event loop, so hold nothing here.
        match platform::pick(ui.window(), Some(&path)) {
            Ok(Some(path)) => {
                let path = std::path::absolute(&path).unwrap_or(path);
                if self.find(&path).is_some() {
                    self.tell("沒有匯出，因為這個檔案開啟在分頁中。請選擇其他檔名。");
                } else if self.active() == id
                    && self.with(id, |tab| tab.request().generation) == Some(generation)
                {
                    let state = self.state.borrow();
                    let open = state
                        .tabs
                        .iter()
                        .filter_map(|tab| tab.request().path.clone());
                    let open = open.collect();
                    drop(state);
                    self.submit(Action::Do(Command::Export { path, asked, open }));
                } else {
                    self.tell("文件已經更換，沒有匯出。請再試一次。");
                }
            }
            Ok(None) => {}
            Err(()) => self.tell("無法開啟另存新檔視窗，沒有匯出。"),
        }
        ui.invoke_focus_document();
    }

    pub fn panel_changed(&self) {
        let Some(ui) = self.ui() else { return };
        self.with(self.active(), |tab| {
            let mut req = tab.request();
            req.listing = ui.get_panel() == MARKS;
            req.lists += 1;
            drop(req);
            let _ = tab.wake.try_send(());
        });
        await_marks(&ui);
        self.list_versions();
    }

    /// The file whose versions the side bar shows.
    fn current(&self) -> Option<PathBuf> {
        let state = self.state.borrow();
        let req = state.tab(state.active)?.request();
        let origin = req.origin.as_ref().map(|origin| origin.path.clone());
        origin.or_else(|| req.path.clone())
    }

    fn list_versions(&self) {
        let Some(ui) = self.ui() else { return };
        let look = self.look.fetch_add(1, Ordering::Relaxed) + 1;
        if ui.get_panel() != HISTORY {
            return;
        }
        let store = self.state.borrow().store.clone();
        let path = self.current();
        let known = Some(self.versions.lock().expect("versions").0.clone());
        if store.is_none() || path != known {
            // Those of another file must not stay in reach until the new ones come.
            *self.versions.lock().expect("versions") = Default::default();
            ui.set_picked(-1);
            ui.set_versions(ModelRc::default());
            ui.set_versions_note(SharedString::default());
        }
        let (store, path) = match (store, path) {
            (Some(store), Some(path)) => (store, path),
            (_, None) => {
                ui.set_versions_note("文件儲存成檔案後，才會保留舊版。".into());
                return;
            }
            (None, _) => {
                ui.set_versions_note(if ui.get_starting() {
                    "正在讀取帳戶的資料，完成後會列出舊版。".into()
                } else {
                    "找不到帳戶的資料位置，無法保留舊版。".into()
                });
                return;
            }
        };
        let shelf = self.shelf.clone();
        let (done, written) = mpsc::channel();
        self.note(&self.state.borrow(), Note::Flush(done));
        let (newest, shown) = (self.look.clone(), self.versions.clone());
        let window = self.window.clone();
        std::thread::spawn(move || {
            // Another window may keep nothing. What this one changed has to be
            // on disk before that is known.
            let _ = written.recv_timeout(Duration::from_secs(1));
            let settings = shelf.settings();
            let kept = matches!(&settings, Ok(Some((_, now))) if now.history);
            let (found, note) = match store.history().versions(&path) {
                Ok(found) if settings.is_err() => (found, UNSET),
                Ok(found) if found.is_empty() && kept => (
                    found,
                    "還沒有舊版。儲存時會保留儲存前的內容，已排除的檔案除外。",
                ),
                Ok(found) if !kept => (found, "目前不保留舊版。可到「設定 → 資料與隱私」開啟。"),
                Ok(found) => (found, ""),
                Err(e) if e.kind() == io::ErrorKind::NotFound => (
                    Vec::new(),
                    "找不到檔案原本的資料夾，無法確認有沒有舊版。請先恢復磁碟或資料夾的連線。",
                ),
                Err(e) => {
                    tracing::warn!("cannot list the versions: {e}");
                    (Vec::new(), "無法讀取舊版清單。請確認資料位置的權限。")
                }
            };
            let row = |version: &Version| ui::VersionRow {
                when: platform::local_time(version.written).into(),
                size: size(version.bytes).into(),
            };
            let rows: Vec<_> = found.iter().map(row).collect();
            let show = move |ui: Pad| {
                if newest.load(Ordering::Relaxed) == look {
                    *shown.lock().expect("versions") = (path, found);
                    // The same row may be another version by now.
                    ui.set_picked(-1);
                    ui.set_versions(ModelRc::new(VecModel::from(rows)));
                    ui.set_versions_note(note.into());
                }
            };
            // The window can be gone already.
            let _ = window.upgrade_in_event_loop(show);
        });
    }

    /// The version in a row of the side bar, or that of the active tab.
    fn version(&self, row: i32) -> Option<Origin> {
        let Ok(row) = usize::try_from(row) else {
            return self.with(self.active(), |tab| tab.request().origin.clone())?;
        };
        let (path, version) = {
            let versions = self.versions.lock().expect("versions");
            (versions.0.clone(), versions.1.get(row).cloned()?)
        };
        let encoding = self.with(self.active(), |tab| {
            let req = tab.request();
            let origin = req.origin.as_ref().and_then(|o| o.encoding.clone());
            origin.or_else(|| req.encoding.clone())
        });
        Some(Origin {
            path,
            when: platform::local_time(version.written),
            version: version.file,
            encoding: encoding.flatten(),
        })
    }

    pub fn view_version(&self, row: i32) {
        if let Some(origin) = self.version(row) {
            self.view(origin);
        }
    }

    fn view(&self, origin: Origin) {
        let known = {
            let state = self.state.borrow();
            let same = |tab: &&Tab| {
                let shown = &tab.request().origin;
                shown.as_ref().is_some_and(|o| o.version == origin.version)
            };
            state.tabs.iter().find(same).map(|tab| tab.id)
        };
        let id = known.unwrap_or_else(|| {
            let mut request = Request::initial(self.start);
            request.open(origin.version.clone());
            request.origin = Some(origin);
            self.add(request)
        });
        self.select(id);
    }

    pub fn restore_version(&self, row: i32) {
        let Some(origin) = self.version(row) else {
            return;
        };
        let edited = |id| self.with(id, |tab| tab.request().unsaved());
        if self.find(&origin.path).and_then(edited) == Some(true) {
            self.ask_to_restore(origin);
            return;
        }
        let (found, window) = (self.found.clone(), self.window.clone());
        std::thread::spawn(move || {
            let gone = matches!(origin.path.try_exists(), Ok(false));
            *found.lock().expect("found original") = Some((origin, gone));
            // The window can be gone already.
            let _ = window.upgrade_in_event_loop(|ui| ui.invoke_original_found());
        });
    }

    /// Go on with the restore once it is known whether there is a file.
    pub fn original_found(&self) {
        let found = self.found.lock().expect("found original").take();
        // The reader went on meanwhile. That may not change under their hands.
        let busy = {
            let state = self.state.borrow();
            let asks = |tab: &Tab| tab.leave.waiting() || tab.leave.asking();
            state.plan.is_some() || state.tabs.iter().any(asks)
        };
        if busy && found.is_some() {
            self.tell("沒有還原，因為另一個動作還在等待。請完成後再還原一次。");
            return;
        }
        match found {
            Some((origin, true)) => {
                // There is nothing to replace, so the name is all that is needed.
                self.view(origin);
                self.tell("找不到原檔。這是該版本的內容，按「另存新檔…」可以存回原處。");
            }
            Some((origin, false)) => self.ask_to_restore(origin),
            None => {}
        }
    }

    fn ask_to_restore(&self, origin: Origin) {
        match self.find(&origin.path) {
            Some(id) => self.select(id),
            None => self.open(origin.path),
        }
        let id = self.active();
        let step = self.with(id, |tab| {
            let (name, unsaved) = {
                let req = tab.request();
                (req.name(), req.unsaved())
            };
            tab.leave
                .restore(origin.version, &name, &origin.when, unsaved)
        });
        if let Some(step) = step {
            self.proceed(id, step);
        }
    }

    /// Take over what the last run left behind.
    pub fn loaded(&self, loaded: Option<Loaded>) {
        let Some(ui) = self.ui() else { return };
        ui.set_starting(false);
        let Some(loaded) = loaded else {
            self.list_versions();
            self.tell("找不到帳戶的資料位置，開啟的檔案、書籤、最近開啟清單、設定和舊版不會保留。");
            return;
        };
        self.shelf
            .set(loaded.store.clone(), loaded.settings.clone());
        self.shelf.saved();
        self.shelf.tidy();
        ui.set_settings_folder(loaded.store.config.display().to_string().into());
        ui.set_data_folder(loaded.store.data.display().to_string().into());
        let keeps = loaded.lock.is_some();
        let newest = self.state.borrow().newest.clone();
        let notes = keeper(
            loaded.store.clone(),
            loaded.lock,
            newest,
            self.window.clone(),
        );
        let session = loaded.session;
        {
            let mut state = self.state.borrow_mut();
            state.keeps = keeps;
            state.notes = Some(notes);
            state.store = Some(loaded.store);
            // A file from the command line is open already.
            let mut recent = session.recent;
            for path in std::mem::take(&mut state.recent).iter().rev() {
                Session::opened(&mut recent, path);
            }
            state.recent = recent;
            state.settings = loaded.settings;
        }
        self.show_settings();
        if self.state.borrow().settings.restore {
            self.restore(session.tabs, session.active);
        }
        self.refresh();
        self.list_versions();
        if let Some(trouble) = loaded.trouble {
            self.tell(&trouble);
        }
    }

    fn restore(&self, entries: Vec<Entry>, active: usize) {
        let first = self.active();
        let (mut before, mut front) = (Vec::new(), None);
        for (i, entry) in entries.into_iter().enumerate() {
            if let Some(id) = self.find(&entry.path) {
                // Two tabs can have ended up with one file.
                front = front.or((i == active).then_some(id));
                self.go_back(id, entry);
                continue;
            }
            let mut request = Request::initial(self.start);
            request.resume(entry);
            before.push(self.add(request));
            front = front.or(before.last().copied().filter(|_| i == active));
        }
        // The files of the last time come first, in their order.
        let place = |tab: &Tab| before.iter().position(|id| *id == tab.id);
        let mut state = self.state.borrow_mut();
        state
            .tabs
            .sort_by_key(|tab| place(tab).unwrap_or(usize::MAX));
        drop(state);
        if first == 0
            && let Some(id) = front.or(before.first().copied())
        {
            self.select(id);
        }
    }

    /// Bring a tab that was opened just now to where the last session ended.
    fn go_back(&self, id: i32, entry: Entry) {
        let marks = entry.marks.clone();
        let untouched = self.with(id, |tab| {
            let mut req = tab.request();
            let start = (Spot::Line(1), 0, None);
            let untouched = req.spot == start.0
                && req.shown == start
                && req.caret == (1, 0)
                && req.marks.is_empty()
                && req.encoding.is_none()
                && req.commands.is_empty()
                && !(req.follow || req.paused || req.unsaved() || tab.saving);
            if untouched {
                let (hidden, listing) = (req.hidden, req.listing);
                req.hide();
                req.resume(entry);
                req.show();
                (req.hidden, req.listing) = (hidden, listing);
                let _ = tab.wake.try_send(());
            }
            untouched
        });
        if untouched == Some(false) {
            // The reader is somewhere already, so only the bookmarks are missing.
            self.submit_to(id, Action::Do(Command::Marks(marks)));
        }
    }

    /// Another window may have changed them.
    pub fn read_settings(&self) {
        let mut state = self.state.borrow_mut();
        state.looks += 1;
        self.note(&state, Note::Look(state.looks));
    }

    pub fn settings_read(&self, look: i32, saved: bool, now: Settings) {
        {
            let mut state = self.state.borrow_mut();
            if look != state.looks {
                // This window has changed them since, or looks again.
                return;
            }
            if let Some(store) = &state.store {
                self.shelf.set(store.clone(), now.clone());
                if saved {
                    self.shelf.saved();
                }
            }
            state.settings = now;
            if saved && let Some(ui) = self.ui() {
                // They can be read and written again.
                let old = [UNSET, STUCK, UNSAVED];
                state.tabs.iter().for_each(|tab| tab.request().forget(&old));
                unsay(&ui, &old);
            }
        }
        self.show_settings();
        self.list_versions();
    }

    fn show_settings(&self) {
        let Some(ui) = self.ui() else { return };
        let settings = self.state.borrow().settings.clone();
        ui.set_restore(settings.restore);
        ui.set_history(settings.history);
        let rules: Vec<SharedString> = settings.exclude.iter().map(Into::into).collect();
        ui.set_exclude(ModelRc::new(VecModel::from(rules)));
    }

    pub fn change(&self, change: impl Fn(&mut Settings) + Send + 'static) {
        {
            let mut state = self.state.borrow_mut();
            let before = state.settings.clone();
            state.looks += 1;
            change(&mut state.settings);
            let settings = state.settings.clone();
            if let Some(store) = &state.store {
                self.shelf.set(store.clone(), settings);
            }
            self.note(&state, Note::Settings(Box::new(change), before));
            // Another window may have changed more, and this gave up an earlier look.
            self.note(&state, Note::Look(state.looks));
        }
        self.show_settings();
        self.list_versions();
    }

    /// Return why the rule was not taken, or nothing.
    pub fn exclude(&self, rule: &str) -> &'static str {
        let rule = rule.trim().trim_matches('"');
        if rule.is_empty() {
            return "請輸入檔名規則或完整路徑。";
        }
        if !Path::new(rule).is_absolute() && rule.contains(['/', '\\', ':']) {
            // Part of a path would never match anything.
            return "沒有加入。資料夾請用完整路徑，檔名規則不能含有 /、\\ 或 :。";
        }
        if rule.contains(['<', '>', '|', '?', '"']) || rule.ends_with('.') {
            // Windows has no such names, so the rule would keep nothing out.
            return "沒有加入。檔名不能含有 <、>、|、? 或引號，也不能以句點結尾。萬用字元只有 *。";
        }
        self.keep_out(rule.to_owned());
        ""
    }

    fn keep_out(&self, rule: String) {
        self.change(move |settings| {
            if !settings.exclude.contains(&rule) {
                settings.exclude.push(rule.clone());
            }
        });
    }

    pub fn include(&self, at: usize) {
        let rule = self.state.borrow().settings.exclude.get(at).cloned();
        if let Some(rule) = rule {
            self.change(move |settings| settings.exclude.retain(|known| *known != rule));
        }
    }

    pub fn exclude_current(&self, folder: bool) {
        let path = self.current();
        let path = path.and_then(|path| match folder {
            true => path.parent().map(Path::to_path_buf),
            false => Some(path),
        });
        if let Some(path) = path {
            self.keep_out(path.to_string_lossy().into_owned());
        }
    }

    pub fn clear_recent(&self) {
        self.state.borrow_mut().recent.clear();
        self.refresh();
    }

    pub fn show_folder(&self, data: bool) {
        let store = self.state.borrow().store.clone();
        let Some(store) = store else { return };
        let folder = if data { store.data } else { store.config };
        // Nothing may have been written yet.
        let shown = fs::create_dir_all(&folder).and_then(|()| platform::show_folder(&folder));
        if let Err(e) = shown {
            tracing::warn!("cannot open {}: {e}", folder.display());
            self.tell("無法開啟資料夾。請確認資料夾的權限和磁碟空間。");
        }
    }
}

#[cfg(test)]
mod gui;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_window_that_keeps_nothing_always_says_so() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store {
            config: dir.path().join("config"),
            data: dir.path().join("data"),
        };
        // The list of open files cannot be read or moved away.
        fs::create_dir_all(store.data.join("session.json")).unwrap();
        fs::create_dir_all(store.data.join("session.bad/x")).unwrap();
        let told = |loaded: &Loaded| loaded.trouble.clone().unwrap_or_default();
        let first = read(store.clone());
        assert!(first.lock.is_none() && told(&first).contains("不會保留"));
        fs::remove_dir(store.data.join("session.json")).unwrap();
        // Two things can be wrong at once.
        let first = read(store.clone());
        assert!(first.lock.is_some() && first.trouble.is_none());
        fs::create_dir_all(&store.config).unwrap();
        fs::write(store.config.join("settings.json"), "{").unwrap();
        let second = told(&read(store));
        assert!(second.contains("設定檔") && second.contains("另一個"));
    }

    #[test]
    fn files_with_one_name_are_told_apart_by_their_folders() {
        let file = |path: &str| {
            let path = Path::new(path);
            let name = path.file_name().unwrap().to_string_lossy();
            (name.into_owned(), Some(path.to_path_buf()))
        };
        let join = |parts: &[&str]| parts.iter().collect::<PathBuf>().display().to_string();
        let tabs = [
            file("/work/a/main.rs"),
            file("/work/b/main.rs"),
            file("/work/notes.txt"),
            ("未命名 1".into(), None),
        ];
        let expected = ["main.rs  —  a", "main.rs  —  b", "notes.txt", "未命名 1"];
        assert_eq!(titles(&tabs), expected);
        let tabs = [
            file("/one/src/lib.rs"),
            file("/two/src/lib.rs"),
            file("/two/src/LIB.rs"),
        ];
        let long = join(&["one", "src"]);
        assert_eq!(titles(&tabs)[0], format!("lib.rs  —  {long}"));
        // The same file twice has no difference to show, and must not hang.
        let twice = [file("/a/x"), file("/a/x")];
        assert_eq!(titles(&twice), ["x", "x"]);
    }
}
