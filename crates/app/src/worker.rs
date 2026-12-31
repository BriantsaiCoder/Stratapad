//! What the window asks of a document, and the thread that answers.
use crate::{
    clear, display,
    editor::Command,
    leave::Ended,
    measure,
    platform::{self, text},
    shelf::Shelf,
    show_mode, show_page,
    ui::{self, Pad},
    viewer::{
        BUSY, Before, CHANGED, CHANGED_UNSAVED, Document, Find, Frame, GONE, LISTED, List, Listed,
        Spot, append, unrun,
    },
};
use slint::{ModelRc, SharedString, VecModel};
use std::{
    collections::BTreeSet,
    io,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    time::Instant,
};
use stratapad_core::Viewport;
use stratapad_session::{Entry, Near};

/// Which former version of which file a document shows.
#[derive(Clone, Debug, PartialEq)]
pub struct Origin {
    pub path: PathBuf,
    pub version: PathBuf,
    pub when: String,
    /// The encoding of the file now.
    pub encoding: Option<String>,
}

#[derive(Clone)]
pub struct Request {
    pub closed: bool,
    /// Another tab is in front. Saves and the index go on, but no page is read.
    pub hidden: bool,
    /// None before a file is opened, and for a new document.
    pub path: Option<PathBuf>,
    /// The name of a document that has no file yet.
    pub blank: Option<String>,
    pub origin: Option<Origin>,
    /// Where the caret and the bookmarks are in the text on disk, as far as the
    /// worker knows. Whoever gives up unsaved changes goes on from there.
    pub caret: (u64, usize),
    pub marks: BTreeSet<u64>,
    pub near: Option<Near>,
    /// The window shows the list of bookmarks.
    pub listing: bool,
    /// What to look for while the search bar is open.
    pub find: Option<Arc<Find>>,
    /// The part of the list of matches on screen, if the window shows it.
    pub list: Option<List>,
    /// Counts how often the window started over with an empty list.
    pub lists: u64,
    pub encoding: Option<String>,
    pub generation: u64,
    pub follow: bool,
    pub paused: bool,
    // `view.top` is unused here, because only a read can settle the line.
    pub spot: Spot,
    // The page on screen with its column and encoding, for reads that fail.
    pub shown: (Spot, usize, Option<String>),
    // No page of the current path has been shown yet.
    pub fresh: bool,
    // No page of the current open has reached the screen yet.
    pub unseen: bool,
    // The failed read that the banner reports, not a mistake in the input.
    pub failed: Option<&'static str>,
    pub delta: i32,
    pub entered: Instant,
    pub sent: Instant,
    pub view: Viewport,
    pub total: Option<u64>,
    pub extent: usize,
    pub revision: u64,
    /// The last revision that the reader caused. A new layout asks for a page
    /// too, but answers no message.
    pub input: u64,
    /// The input whose page or error has reached the screen.
    pub answered: u64,
    /// The error that reached the screen last, until a page does.
    pub told: Option<&'static str>,
    /// The last edit, to notice whether there are any after an answer.
    pub typed: u64,
    pub cancel: Arc<AtomicBool>,
    /// Typing and caret moves that no worker has taken yet, in order.
    pub commands: Vec<Command>,
    /// The page has to show the caret.
    pub reveal: bool,
    /// The last edit that no page has answered yet.
    pub edited: Option<u64>,
    /// Whether leaving the current document would lose text, as far as the
    /// worker knows. The window can lag behind, for example while a file dialog
    /// is open.
    pub dirty: bool,
    /// What the reader has not been told yet. Everything that a document has to
    /// say goes through here, and only the tab in front takes it away.
    pub notice: Option<String>,
}

/// What does not hold any more once a save has ended.
pub const ENDED: [&str; 2] = [BUSY, FOLLOW_LATER];
/// What does not hold any more once the text is that of the file.
pub const SETTLED: [&str; 6] = [
    BUSY,
    FOLLOW_LATER,
    FOLLOW_UNSAVED,
    CHANGED,
    CHANGED_UNSAVED,
    GONE,
];
pub const FOLLOW_LATER: &str = "正在儲存。完成後再跟隨檔尾。";
pub const FOLLOW_UNSAVED: &str = "有未儲存的修改，無法跟隨檔尾。請先儲存。";

fn without(text: &str, old: &[&str]) -> String {
    let left = text.lines().filter(|line| !old.contains(line));
    left.collect::<Vec<_>>().join("\n")
}

/// Add a message to those on screen. The next input wipes them.
pub fn say(ui: &Pad, message: &str) {
    ui.set_read_error(append(&ui.get_read_error(), message).into());
}

pub fn unsay(ui: &Pad, old: &[&str]) {
    ui.set_read_error(without(&ui.get_read_error(), old).into());
}

/// More waiting commands than anyone can type mean that the worker is stuck.
pub const BACKLOG: usize = 10_000;

impl Request {
    pub fn initial(start: Instant) -> Self {
        Self {
            closed: false,
            hidden: false,
            path: None,
            blank: None,
            origin: None,
            caret: (1, 0),
            marks: BTreeSet::new(),
            near: None,
            listing: false,
            find: None,
            list: None,
            lists: 0,
            encoding: None,
            generation: 0,
            follow: false,
            paused: false,
            spot: Spot::Line(1),
            shown: (Spot::Line(1), 0, None),
            fresh: false,
            unseen: false,
            failed: None,
            delta: 0,
            entered: start,
            sent: start,
            view: Viewport {
                top: 1,
                left: 0,
                rows: 1,
                width: 1,
            },
            total: None,
            extent: 0,
            revision: 0,
            input: 0,
            answered: 0,
            told: None,
            typed: 0,
            cancel: Arc::default(),
            commands: Vec::new(),
            reveal: false,
            edited: None,
            dirty: false,
            notice: None,
        }
    }
    pub fn open(&mut self, path: PathBuf) {
        self.path = Some(path);
        self.fresh = true;
        self.follow = false;
        self.encoding = None;
        self.spot = Spot::Line(1);
        self.view.left = 0;
        self.extent = 0;
        self.settle();
        self.commands.clear();
        self.reopen();
    }
    /// Go on where the last session ended.
    pub fn resume(&mut self, entry: Entry) {
        self.open(entry.path);
        self.encoding = entry.encoding;
        self.spot = match entry.top {
            0 => Spot::End(0),
            top => Spot::Line(top),
        };
        self.view.left = entry.left;
        self.extent = entry.left;
        self.caret = entry.caret;
        self.marks = entry.marks.into_iter().collect();
        self.near = entry.near;
        self.settle();
    }
    /// What the next session needs. Only files can be opened again.
    pub fn entry(&self) -> Option<Entry> {
        let path = self.path.clone().filter(|_| self.origin.is_none())?;
        Some(Entry {
            path,
            encoding: self.shown.2.clone(),
            top: match self.shown.0 {
                Spot::Line(top) => top,
                Spot::End(_) => 0,
                Spot::Part(_) => 1,
            },
            left: self.shown.1,
            caret: self.caret,
            marks: self.marks.iter().copied().collect(),
            near: self.near.clone(),
        })
    }
    /// The name of the document, without its folder.
    pub fn name(&self) -> String {
        let path = match &self.origin {
            Some(origin) => &origin.path,
            None => match &self.path {
                Some(path) => path,
                None => return self.blank.clone().unwrap_or_default(),
            },
        };
        let name = path.file_name().unwrap_or(path.as_os_str());
        let name = name.to_string_lossy().into_owned();
        match &self.origin {
            Some(origin) => format!("{name}（{} 的版本）", origin.when),
            None => name,
        }
    }
    /// Another tab comes to the front.
    pub fn hide(&mut self) {
        self.hidden = true;
        self.listing = false;
        self.cancel.store(true, Ordering::Relaxed);
        self.cancel = Arc::default();
    }
    /// Read a page as if it was the first one.
    pub fn show(&mut self) {
        self.hidden = false;
        self.fresh = true;
        self.unseen = true;
        self.lists += 1;
        self.revision = self.revision.wrapping_add(1);
        self.input = self.revision;
        self.entered = Instant::now();
        self.sent = self.entered;
    }
    /// The current position and encoding are on screen now.
    pub fn settle(&mut self) {
        self.shown = (self.spot, self.view.left, self.encoding.clone());
    }
    /// Forget movement that never reached the screen. Forget an encoding the
    /// file can never have too, or every later read would fail. Keep it after
    /// other errors, because it works once the file is available again.
    pub fn reject(&mut self, kind: io::ErrorKind, why: &'static str) {
        (self.spot, self.view.left) = (self.shown.0, self.shown.1);
        let refused = kind == io::ErrorKind::InvalidInput && self.encoding != self.shown.2;
        if refused {
            self.encoding = self.shown.2.clone();
        }
        // The next page while following does not answer a refused input.
        self.failed = (!refused).then_some(why);
    }
    /// Read the same path again and stay where the reader was.
    pub fn reopen(&mut self) {
        self.generation += 1;
        self.unseen = true;
        self.paused = false;
        self.total = None;
        // The others belong to the text that is given up.
        self.commands.retain(|command| {
            use Command::{ClearMarks, Mark, Marks};
            matches!(command, Mark(..) | Marks(_) | ClearMarks)
        });
        self.edited = None;
        self.dirty = false;
        self.reveal = false;
        self.forget(&SETTLED);
    }
    /// Leave a message for the next page.
    pub fn tell(&mut self, message: &str) {
        self.notice = Some(append(self.notice.as_deref().unwrap_or_default(), message));
    }

    /// Take over which part of a list is shown, unless the reader has moved it
    /// or looks for something else by now.
    fn scrolled(&mut self, asked: &Self, shown: Option<&Listed>) {
        if self.find == asked.find
            && let (Some(list), Some(shown)) = (&mut self.list, shown)
            && asked.list.is_some_and(|asked| asked.first == list.first)
        {
            list.first = shown.first;
        }
    }

    /// Whether the reader has seen this error already. A dismissed one returns
    /// only for a new input, another message or after a page.
    fn repeats(&self, error: Option<&'static str>) -> bool {
        let answered = self.answered == self.input && self.notice.is_none();
        answered && error.is_some() && error == self.told
    }
    /// Drop messages that are not true any more.
    pub fn forget(&mut self, old: &[&str]) {
        let left = self.notice.take().map(|notice| without(&notice, old));
        self.notice = left.filter(|left| !left.is_empty());
    }
    /// Show a message at once. A page on its way would wipe it, so that has to
    /// bring it again.
    pub fn say(&mut self, ui: &Pad, message: &str) {
        if self.answered != self.input {
            self.tell(message);
        }
        say(ui, message);
    }
    /// An edit counts as soon as it is typed.
    pub fn unsaved(&self) -> bool {
        self.dirty || self.edited.is_some()
    }
    /// Whether there is unsaved text after a save that ended at `revision`.
    fn left(&self, ended: Ended, revision: u64) -> bool {
        // Input that no one took yet may still be refused, so a failure cannot
        // say that it was kept.
        self.dirty || ended != Ended::Failed && self.edited.is_some_and(|r| r > revision)
    }
    /// Saving can give the document another name or encoding.
    pub fn saved(&mut self, path: &Path, encoding: &str) {
        let mut chosen = self.encoding.take();
        if self.path.as_deref() != Some(path) {
            chosen = chosen.or(self.origin.take().and_then(|origin| origin.encoding));
            self.blank = None;
        }
        self.path = Some(path.into());
        let same = |label: &String| label.eq_ignore_ascii_case(encoding);
        self.encoding = chosen.filter(same);
        self.shown.2 = self.encoding.clone();
    }
    pub fn scroll(&mut self, delta: i32) {
        self.reveal = false;
        self.delta = self.delta.saturating_add(delta);
        let delta = i64::from(delta);
        self.spot = match self.spot {
            Spot::End(back) if self.total.is_none() => {
                Spot::End(back.saturating_add_signed(-delta))
            }
            spot => {
                let top = spot.line(self.total, self.view.rows).unwrap_or(1);
                Spot::Line(top.saturating_add_signed(delta).max(1))
            }
        };
    }
    pub fn seek(&mut self, fraction: f32) {
        self.spot = if fraction >= 1. {
            Spot::End(0)
        } else {
            Spot::Part(fraction)
        };
    }
    pub fn take_pending(&mut self) -> Option<Self> {
        if self.closed {
            return None;
        }
        let commands = std::mem::take(&mut self.commands);
        let req = Self {
            commands,
            ..self.clone()
        };
        self.delta = 0;
        Some(req)
    }
}

pub fn stop_reads(requests: &Mutex<Request>, wake: &mpsc::SyncSender<()>) {
    let mut req = requests.lock().expect("request mutex");
    req.closed = true;
    req.cancel.store(true, Ordering::Relaxed);
    let _ = wake.try_send(());
}

/// The file is not the one that was opened any more.
fn outdated(e: &io::Error) -> bool {
    matches!(
        e.kind(),
        io::ErrorKind::InvalidData | io::ErrorKind::UnexpectedEof
    )
}

/// Whether a page has to be read. `renew` opens a changed file again instead of
/// reporting it: following wants the new content, and a page that has not
/// reached the screen would be lost under the message.
fn ready(
    document: &mut Option<Document>,
    timed: bool,
    manual: bool,
    renew: bool,
    told: &mut Option<String>,
) -> io::Result<bool> {
    let Some(doc) = document else {
        return Ok(true);
    };
    let changed = doc.changed(timed);
    let progress = if changed {
        Err(io::ErrorKind::InvalidData.into())
    } else {
        doc.advance()
    };
    match progress {
        Ok(progress) => Ok(manual || progress),
        Err(e) if renew && outdated(&e) => {
            *told = leave(document);
            Ok(true)
        }
        Err(e) => Err(e),
    }
}

/// Give up a document. Return what the reader should still know about it.
fn leave(document: &mut Option<Document>) -> Option<String> {
    let mut doc = document.take()?;
    doc.halt();
    doc.take_notice()
}

/// A page or an error on its way to the window, and whether it answers an input.
type Delivery = (Request, Instant, Instant, io::Result<Frame>, bool);

/// Replace a page that is still waiting. Return whether one was. Index progress
/// can overtake the page that answers an input, and then answers it as well.
fn post(slot: &mut Option<Delivery>, mut next: Delivery) -> bool {
    let Some((req, _, _, _, manual)) = slot.take() else {
        *slot = Some(next);
        return false;
    };
    next.4 |= manual && req.revision == next.0.revision;
    *slot = Some(next);
    true
}

/// Show the bookmarks of the document in the side bar, with the start of their
/// lines if that could be read.
fn show_marks(
    window: &slint::Weak<Pad>,
    requests: &Arc<Mutex<Request>>,
    marks: &BTreeSet<u64>,
    text: Option<Vec<(u64, String)>>,
) -> bool {
    let mut note = String::new();
    if marks.len() > LISTED {
        note = format!("共 {} 個書籤，只列出前 {LISTED} 個。", marks.len());
    }
    if text.is_none() && !marks.is_empty() {
        note.push_str("檔案讀取後才會顯示行內容。");
    }
    let bare = || marks.iter().take(LISTED).map(|line| (*line, String::new()));
    let rows = text.unwrap_or_else(|| bare().collect());
    let latest = requests.clone();
    let show = move |ui: Pad| {
        if latest.lock().expect("request mutex").listing {
            let row = |(line, text): (u64, String)| ui::MarkRow {
                line: line.to_string().into(),
                text: text.trim().into(),
            };
            let rows: Vec<_> = rows.into_iter().map(row).collect();
            ui.set_mark_rows(ModelRc::new(VecModel::from(rows)));
            ui.set_marks_note(note.into());
        }
    };
    window.upgrade_in_event_loop(show).is_ok()
}

#[allow(clippy::too_many_arguments, reason = "one call, on its own thread")]
pub fn worker(
    window: slint::Weak<Pad>,
    id: i32,
    requests: Arc<Mutex<Request>>,
    rx: mpsc::Receiver<()>,
    wake: mpsc::SyncSender<()>,
    painter: Option<Arc<text::Painter>>,
    shelf: Shelf,
    probe: bool,
    #[cfg(feature = "perf-trace")] start: Instant,
) {
    let mut document: Option<Document> = None;
    let mut generation = 0;
    let mut revision = 0;
    let mut follow = false;
    let mut saving = false;
    let mut unsaved = false;
    // The list of bookmarks on screen, and what stops reading a new one.
    let mut listed = None;
    // The version of a text that cannot be read.
    const UNREAD: (u64, bool) = (u64::MAX, false);
    let mut listing: Option<(Arc<AtomicBool>, u64)> = None;
    let mailbox = Arc::new(Mutex::new(None));
    loop {
        if let (Some(doc), Some((cancel, lists))) = (&mut document, &listing) {
            let now = (doc.marks().clone(), doc.version_of_text(), *lists);
            if listed.as_ref() != Some(&now) {
                match doc.list_marks(cancel) {
                    Ok(Some(rows)) => {
                        if !show_marks(&window, &requests, &now.0, Some(rows)) {
                            break;
                        }
                        listed = Some(now);
                    }
                    // The next input is waiting already.
                    Ok(None) => {}
                    // The page reports what is wrong with the file.
                    Err(e) => {
                        tracing::warn!("cannot list the bookmarks: {e}");
                        let now = Some((now.0, UNREAD, now.2));
                        if listed != now {
                            if !show_marks(&window, &requests, doc.marks(), None) {
                                break;
                            }
                            listed = now;
                        }
                    }
                }
            }
        }
        let timed = if let Some(doc) = &document {
            match rx.recv_timeout(doc.interval(follow)) {
                Ok(()) => false,
                Err(mpsc::RecvTimeoutError::Timeout) => true,
                Err(_) => break,
            }
        } else {
            if follow {
                matches!(
                    rx.recv_timeout(std::time::Duration::from_millis(500)),
                    Err(mpsc::RecvTimeoutError::Timeout)
                )
            } else if rx.recv().is_err() {
                break;
            } else {
                false
            }
        };
        let received = Instant::now();
        let Some(mut req) = requests.lock().expect("request mutex").take_pending() else {
            break;
        };
        if req.path.is_none() && req.blank.is_none() {
            continue;
        }
        // Until they run.
        let mut waiting = Some(std::mem::take(&mut req.commands));
        let commands = waiting.as_deref().unwrap_or_default();
        let to_save = commands.iter().any(|c| matches!(c, Command::Save(_)));
        let to_restore = commands.iter().any(|c| matches!(c, Command::Restore(_)));
        let manual = revision != req.revision;
        revision = req.revision;
        // Typed into the text that was read before, not into what is there now.
        let typed = |c: &Command| c.edits() || matches!(c, Command::Save(_));
        let typed = document.is_some() && commands.iter().any(typed);
        follow = req.follow && !req.hidden;
        listing = (req.listing && !req.hidden).then(|| (req.cancel.clone(), req.lists));
        if listing.is_none() {
            listed = None;
        }
        let mut told = None;
        if generation != req.generation {
            generation = req.generation;
            told = leave(&mut document);
        }
        if follow && document.as_ref().is_some_and(Document::detached) {
            // Follow the file that was saved, not the one before.
            told = leave(&mut document);
        }
        let started = received.max(req.sent);
        let idle = commands.is_empty();
        // Tabs behind the active one hold no matches.
        let find = req.find.clone().filter(|_| !req.hidden);
        if let Some(doc) = &mut document {
            if req.hidden {
                doc.put_away();
            }
            // This comes before `ready`, which puts in a finished replacement.
            doc.stop_first(waiting.as_mut());
            // Nobody goes to a match of what was looked for before.
            doc.look_for(&find, req.list, follow);
        }
        let mut read = || -> io::Result<Option<Frame>> {
            let renew = follow || !typed && (req.unseen || req.hidden);
            if !ready(&mut document, timed, manual, renew, &mut told)?
                || req.hidden && document.is_none() && idle
                || probe && document.is_some() && !manual
            {
                return Ok(None);
            }
            if document.is_none() {
                let hint = req.origin.as_ref().and_then(|o| o.encoding.as_deref());
                let mut doc = match &req.path {
                    Some(path) if let Some(hint) = hint.filter(|_| req.encoding.is_none()) => {
                        Document::open_as(path, hint, wake.clone())?
                    }
                    Some(path) => Document::open(path, req.encoding.as_deref(), wake.clone())?,
                    None => Document::blank(wake.clone())?,
                };
                doc.resume(Before {
                    caret: req.caret,
                    marks: req.marks.clone(),
                    near: req.near.clone(),
                    version: req.origin.is_some(),
                    shelf: shelf.clone(),
                });
                document = Some(doc);
            }
            let doc = document.as_mut().unwrap();
            doc.look_for(&find, req.list, follow);
            doc.run(waiting.take().unwrap_or_default(), follow)?;
            if req.hidden {
                return Ok(None);
            }
            let (view, spot, paused) = (req.view, req.spot, req.paused);
            doc.frame(view, spot, follow, paused, req.reveal, &req.cancel)
                .map(Some)
        };
        let mut result = read();
        let reached = document.as_mut().is_some_and(Document::take_reached);
        let mut ended = document.as_mut().and_then(Document::take_ended);
        let busy = document.as_ref().is_some_and(Document::saving);
        if to_restore && !busy && ended.is_none() {
            // The page tells what is wrong with the file.
            ended = Some((Ended::Cancelled, String::new()));
        }
        if (saving || to_save) && !busy && ended.is_none() {
            // Whoever waits for this save has to hear that it did not happen.
            let changed = "儲存途中原檔已在外部變更。";
            let why = result.as_ref().err().map_or(changed, platform::read_error);
            ended = Some((Ended::Failed, why.into()));
        }
        saving = busy;
        req.dirty = document.as_ref().is_some_and(Document::unsaved);
        // This page may never be shown, but the messages have to be.
        let mut notice = Vec::from_iter(told);
        notice.extend(match &mut result {
            Ok(Some(frame)) => frame.notice.take(),
            _ => document.as_mut().and_then(Document::take_notice),
        });
        let mut settled = false;
        let mut latest = requests.lock().expect("request mutex");
        // Otherwise the reader has left this document in the meantime.
        if latest.generation == generation {
            latest.dirty = req.dirty;
            // This page may be given up for a later one, which has to show it, too.
            latest.reveal |= reached;
            if latest.hidden && latest.edited.is_some_and(|r| r <= req.revision) {
                // No page will come that answers it.
                latest.edited = None;
                settled = true;
            }
            if let (Some(lost), Err(e)) = (waiting.as_deref().and_then(unrun), &result) {
                notice.push(lost.into());
                if latest.hidden {
                    // No page will tell what is wrong with the file.
                    notice.push(platform::read_error(e).into());
                }
            }
            if let Some(doc) = &document {
                let (caret, marks) = doc.places();
                latest.caret = *caret;
                if latest.marks != *marks {
                    latest.marks = marks.clone();
                }
                if let Ok(Some(frame)) = &result {
                    // This page may be given up, but the list went on.
                    latest.scrolled(&req, frame.found.list.as_ref());
                    if let Some(near) = doc.near(frame.spot) {
                        latest.near = Some(near);
                    }
                }
            }
            if let (Some((Ended::Saved, _)), Some(doc)) = (&ended, &document) {
                // Whatever comes next reads the file that was written.
                latest.saved(doc.path(), doc.encoding());
            }
        }
        if ended.is_none() {
            notice.drain(..).for_each(|told| latest.tell(&told));
            if latest.generation != generation {
                latest.forget(&SETTLED);
            }
        }
        let error = result.as_ref().err().map(platform::read_error);
        let repeated = latest.repeats(error);
        let unread = listing.as_ref().filter(|_| document.is_none());
        let unread = unread.map(|(_, lists)| (latest.marks.clone(), UNREAD, *lists));
        drop(latest);
        if let Some(now) = unread.filter(|now| listed.as_ref() != Some(now)) {
            if !show_marks(&window, &requests, &now.0, None) {
                break;
            }
            listed = Some(now);
        }
        if std::mem::replace(&mut unsaved, req.dirty) != req.dirty || settled {
            let tell = |ui: Pad| ui.invoke_tabs_changed();
            if window.upgrade_in_event_loop(tell).is_err() {
                break;
            }
        }
        if let Some((ended, why)) = ended {
            let (latest, revision) = (requests.clone(), req.revision);
            let tell = move |ui: Pad| {
                let dirty = {
                    let mut req = latest.lock().expect("request mutex");
                    notice.iter().for_each(|told| req.tell(told));
                    req.left(ended, revision)
                };
                ui.invoke_save_done(id, ended as i32, why.into(), dirty);
            };
            if window.upgrade_in_event_loop(tell).is_err() {
                break;
            }
        }
        let result = match result {
            Ok(None) => continue,
            Ok(Some(frame)) => {
                follow = frame.following;
                Ok(frame)
            }
            // The tab reports it once it is in front again.
            Err(_) if req.hidden || req.cancel.load(Ordering::Relaxed) => continue,
            // The log shrank or was replaced between opening and reading. Keep
            // the page and open it again shortly.
            Err(e) if follow && outdated(&e) => {
                if let Some(told) = leave(&mut document) {
                    requests.lock().expect("request mutex").tell(&told);
                }
                if manual {
                    revision = 0; // The request is still unanswered.
                }
                continue;
            }
            Err(e) => Err(e),
        };
        if repeated {
            continue;
        }
        let finished = Instant::now();
        let ahead = (manual && result.is_ok() && !follow && !req.paused)
            .then(|| (req.cancel.clone(), req.sent));
        let next = (req, started, finished, result, manual);
        if post(&mut mailbox.lock().expect("frame mutex"), next) {
            continue;
        }
        let queued = mailbox.clone();
        let latest = requests.clone();
        let painter = painter.clone();
        let deliver = move |ui: Pad| {
            let arrived = Instant::now();
            let (req, started, finished, result, manual) = queued
                .lock()
                .expect("frame mutex")
                .take()
                .expect("queued viewport");
            let mut pending = latest.lock().expect("request mutex");
            if pending.closed || pending.hidden || pending.revision != req.revision {
                return;
            }
            // The tab counted the edit as a change until now.
            let undone = pending.edited.take().is_some() && !req.dirty;
            let asked = pending.answered != pending.input;
            pending.answered = pending.input;
            pending.told = result.as_ref().err().map(platform::read_error);
            // Nothing but the next input wipes a message about the last one.
            let failed = pending.failed.take();
            if asked {
                ui.set_read_error(SharedString::default());
            } else if let Some(why) = failed {
                unsay(&ui, &[why]);
            }
            if let Some(notice) = pending.notice.take() {
                say(&ui, &notice);
            }
            // Only the message about its end ends a save.
            ui.set_dirty(req.dirty);
            match result {
                Ok(frame) => {
                    pending.fresh = false;
                    pending.unseen = false;
                    pending.follow = frame.following;
                    pending.spot = frame.spot;
                    pending.view.left = frame.left;
                    pending.extent = frame.page.columns.saturating_sub(req.view.width);
                    pending.total = frame.total;
                    // The caret is on this page, so later ones may stay as they are.
                    pending.reveal = false;
                    pending.settle();
                    show_mode(&ui, &pending);
                    drop(pending);
                    display(&ui, &req, frame);
                    show_page(
                        &ui,
                        painter.as_deref(),
                        req.delta,
                        manual.then_some(req.sent),
                    );
                    if manual {
                        measure::update([
                            req.entered,
                            req.sent,
                            started,
                            finished,
                            arrived,
                            Instant::now(),
                        ]);
                    }
                }
                Err(e) => {
                    pending.reject(e.kind(), platform::read_error(&e));
                    show_mode(&ui, &pending);
                    drop(pending);
                    if !req.dirty {
                        // Nothing can be typed until the file is read again.
                        ui.set_editable(false);
                        ui.set_ready(false);
                        ui.set_conflict(false);
                        ui.set_status(SharedString::default());
                    }
                    if probe {
                        measure::benchmark_line(format_args!("viewer failed: {e}"));
                        ui.invoke_close_window();
                        return;
                    }
                    if req.fresh {
                        // Never leave another file's text under the new error.
                        clear(&ui);
                        show_page(&ui, painter.as_deref(), 0, None);
                    }
                    say(&ui, platform::read_error(&e));
                    if outdated(&e) && req.find.as_ref().is_some_and(|f| !f.text.is_empty()) {
                        ui.set_find_busy(false);
                        ui.set_find_note("檔案已變更，請重新載入".into());
                    }
                    ui.set_progress(if req.fresh { "" } else { "畫面未更新" }.into());
                    ui.set_indexing(false);
                }
            }
            if undone {
                ui.invoke_tabs_changed();
            }
        };
        if window.upgrade_in_event_loop(deliver).is_err() {
            break;
        }
        if let Some((cancel, _sent)) = ahead
            && let Some(doc) = document.as_mut()
        {
            #[cfg(feature = "perf-trace")]
            let before = Instant::now();
            if let Some(_status) = doc.prefetch(&cancel) {
                #[cfg(feature = "perf-trace")]
                crate::perf::prefetch(start, _sent, before, _status);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn closing_during_open_skips_the_viewport_read() {
        let mut request = Request::initial(Instant::now());
        let active = request.take_pending().unwrap();
        let requests = Mutex::new(request);
        let (tx, _) = mpsc::sync_channel(1);
        stop_reads(&requests, &tx);
        assert!(active.cancel.load(Ordering::Relaxed));
    }

    #[test]
    fn closing_wakes_a_worker_that_is_busy_or_idle() {
        for queued in [true, false] {
            let requests = Mutex::new(Request::initial(Instant::now()));
            let (tx, rx) = mpsc::sync_channel(1);
            if queued {
                requests.lock().unwrap().revision = 1;
                tx.send(()).unwrap();
            }
            stop_reads(&requests, &tx);
            rx.try_recv().expect("queued or idle worker must wake");
            assert!(requests.lock().unwrap().take_pending().is_none());
        }
    }

    #[test]
    fn a_session_entry_brings_back_the_same_request() {
        let entry = Entry {
            path: "dir/a.log".into(),
            encoding: Some("big5".into()),
            top: 501,
            left: 7,
            caret: (510, 3),
            marks: vec![3, 500],
            near: Some(Near {
                line: 1,
                at: 0,
                bytes: 9,
                modified: None,
            }),
        };
        let mut req = Request::initial(Instant::now());
        req.resume(entry.clone());
        assert_eq!(req.entry(), Some(entry.clone()));
        // It is not lost if the file cannot be read this time.
        req.show();
        req.scroll(3);
        req.reject(io::ErrorKind::NotFound, "gone");
        assert_eq!(req.entry(), Some(entry.clone()));
        let end = Entry { top: 0, ..entry };
        req.resume(end.clone());
        assert_eq!((req.spot, req.entry()), (Spot::End(0), Some(end)));
        // Neither a former version nor a document without a file comes back.
        req.origin = Some(Origin {
            path: "dir/a.log".into(),
            version: "history/1".into(),
            when: "12-29 22:00".into(),
            encoding: None,
        });
        assert!(req.entry().is_none());
        assert_eq!(req.name(), "a.log（12-29 22:00 的版本）");
        req.saved(Path::new("b.log"), "UTF-8");
        assert_eq!(req.name(), "b.log");
        let mut blank = Request::initial(Instant::now());
        blank.blank = Some("未命名 1".into());
        assert!(blank.entry().is_none() && blank.name() == "未命名 1");
    }

    #[test]
    fn a_new_open_does_not_inherit_the_previous_position_or_mode() {
        let mut req = Request::initial(Instant::now());
        req.follow = true;
        req.spot = Spot::Line(501);
        (req.view.left, req.extent) = (42, 90);
        let state = |req: &Request| (req.follow, req.spot, req.view.left, req.extent);
        req.reopen();
        assert_eq!(
            state(&req),
            (true, Spot::Line(501), 42, 90),
            "reload stays put"
        );
        req.tell("still true");
        req.tell(GONE);
        (req.dirty, req.edited) = (true, Some(1));
        assert!(req.unsaved());
        req.open("next.log".into());
        assert_eq!(state(&req), (false, Spot::Line(1), 0, 0));
        assert_eq!(req.notice.as_deref(), Some("still true"));
        assert!(!req.unsaved());
    }

    #[test]
    fn a_reload_keeps_only_the_bookmarks_that_wait() {
        let mut req = Request::initial(Instant::now());
        let kept = [
            Command::Mark(Some(3), None),
            Command::ClearMarks,
            Command::Marks(vec![5]),
        ];
        let fill = |req: &mut Request| {
            req.commands = vec![Command::Insert("lost".into()), Command::Undo];
            req.commands.extend(kept.clone());
        };
        fill(&mut req);
        req.reopen();
        assert_eq!(req.commands, kept);
        // Those of another file mean nothing.
        fill(&mut req);
        req.open("next.log".into());
        assert!(req.commands.is_empty());
    }

    #[test]
    fn a_failed_save_does_not_vouch_for_input_that_nobody_took() {
        let mut req = Request::initial(Instant::now());
        for (typed, dirty, ended, left) in [
            (Some(3), false, Ended::Failed, false),
            (Some(3), true, Ended::Failed, true),
            // Whoever goes on after the save would lose it.
            (Some(3), false, Ended::Saved, true),
            (Some(3), false, Ended::Cancelled, true),
            (Some(2), false, Ended::Saved, false),
        ] {
            (req.edited, req.dirty) = (typed, dirty);
            assert_eq!(req.left(ended, 2), left, "{ended:?} {typed:?} {dirty}");
        }
    }

    #[test]
    fn a_change_before_the_page_is_shown_reads_the_file_again() {
        let path =
            std::env::temp_dir().join(format!("stratapad-unseen-{}.log", std::process::id()));
        std::fs::write(&path, "one\n").unwrap();
        let (tx, _rx) = mpsc::sync_channel(1);
        let mut req = Request::initial(Instant::now());
        req.open(path.clone());
        assert!(req.unseen);
        let mut document = Some(Document::open(&path, None, tx).unwrap());
        std::fs::write(&path, "one\ntwo\n").unwrap();
        // The page is on screen: keep it and tell the reader.
        let e = ready(&mut document, true, false, false, &mut None).unwrap_err();
        assert_eq!(e.kind(), io::ErrorKind::InvalidData);
        // Nothing is on screen: the message would replace the pending page.
        assert!(ready(&mut document, true, false, req.unseen, &mut None).unwrap());
        assert!(document.is_none());
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn a_reload_after_a_save_reads_the_file_that_was_written() {
        let mut req = Request::initial(Instant::now());
        req.open("a.txt".into());
        for (label, written, kept) in [
            (None, "UTF-8", None),
            (Some("big5"), "Big5", Some("big5")),
            (Some("Big5"), "UTF-8", None),
        ] {
            req.encoding = label.map(Into::into);
            req.settle();
            req.saved(Path::new("b.txt"), written);
            assert_eq!(req.path.as_deref(), Some(Path::new("b.txt")));
            assert_eq!(
                (req.encoding.as_deref(), &req.shown.2),
                (kept, &req.encoding)
            );
        }
        // A former version got its encoding from the file it belongs to.
        for (written, kept) in [("Big5", Some("big5")), ("UTF-8", None)] {
            let mut req = Request::initial(Instant::now());
            req.open("version".into());
            req.origin = Some(Origin {
                path: "c.txt".into(),
                version: "version".into(),
                when: String::new(),
                encoding: Some("big5".into()),
            });
            req.saved(Path::new("c.txt"), written);
            assert_eq!(req.encoding.as_deref(), kept);
        }
    }

    #[test]
    fn a_failed_read_returns_to_the_page_on_screen() {
        let mut req = Request::initial(Instant::now());
        req.open("a.log".into());
        req.spot = Spot::Line(500);
        req.settle();
        for _ in 0..10 {
            req.scroll(-19);
        }
        req.reject(io::ErrorKind::NotFound, "gone");
        assert_eq!(req.spot, Spot::Line(500));
        req.open("missing.log".into());
        req.scroll(19);
        req.reject(io::ErrorKind::NotFound, "gone");
        assert_eq!(req.spot, Spot::Line(1));
    }

    #[test]
    fn an_encoding_the_file_cannot_have_does_not_block_later_reads() {
        let path = std::env::temp_dir().join(format!("stratapad-bom-{}.txt", std::process::id()));
        std::fs::write(&path, "\u{feff}中文").unwrap();
        let (tx, _rx) = mpsc::sync_channel(1);
        let open = |req: &Request| Document::open(&path, req.encoding.as_deref(), tx.clone());
        let mut req = Request::initial(Instant::now());
        req.open(path.clone());
        assert!(open(&req).is_ok());
        req.encoding = Some("big5".into());
        req.reject(open(&req).err().unwrap().kind(), "refused");
        assert!(open(&req).is_ok());
        assert!(req.failed.is_none(), "a later page keeps the message");
        // Nobody chose this one just now: the file changed under it.
        req.encoding = Some("big5".into());
        req.settle();
        req.reject(io::ErrorKind::InvalidInput, "refused");
        assert!(req.failed.is_some(), "the next page clears the message");
        // A busy file says nothing about the encoding.
        req.encoding = Some("big5".into());
        req.reject(io::ErrorKind::PermissionDenied, "busy");
        assert_eq!(req.encoding.as_deref(), Some("big5"));
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn an_error_is_told_once_until_something_else_happens() {
        let (gone, busy) = (Some("gone"), Some("busy"));
        let mut req = Request::initial(Instant::now());
        assert!(!req.repeats(gone) && !req.repeats(None));
        req.told = gone;
        assert!(req.repeats(gone) && !req.repeats(busy) && !req.repeats(None));
        req.input += 1;
        assert!(!req.repeats(gone), "it answers the next input");
        req.answered = req.input;
        req.tell("another");
        assert!(!req.repeats(gone), "it brings the message");
    }

    #[test]
    fn the_list_goes_on_from_the_match_unless_the_reader_moved_it() {
        let mut req = Request::initial(Instant::now());
        req.find = Some(Arc::default());
        req.list = Some(List {
            first: 3,
            rows: 5,
            ..List::default()
        });
        let asked = req.clone();
        let shown = Listed {
            first: 40,
            ..Listed::default()
        };
        req.scrolled(&asked, Some(&shown));
        assert_eq!(req.list.unwrap().first, 40);
        req.list = Some(List {
            first: 7,
            rows: 5,
            ..List::default()
        });
        req.scrolled(&asked, Some(&shown));
        assert_eq!(req.list.unwrap().first, 7);
        // The list of another search starts at its top.
        req.list = asked.list;
        req.find = None;
        req.scrolled(&asked, Some(&shown));
        assert_eq!(req.list.unwrap().first, 3);
    }

    #[test]
    fn progress_that_overtakes_an_answer_counts_as_the_answer() {
        let now = Instant::now();
        let page = |revision, manual| {
            let mut req = Request::initial(now);
            req.revision = revision;
            let gone = Err(io::ErrorKind::NotFound.into());
            (req, now, now, gone, manual)
        };
        let mut slot = None;
        assert!(!post(&mut slot, page(1, true)));
        assert!(post(&mut slot, page(1, false)));
        assert!(slot.as_ref().unwrap().4);
        assert!(post(&mut slot, page(2, false)));
        assert!(!slot.unwrap().4, "another input is not answered yet");
    }

    #[test]
    fn a_rejected_move_away_from_the_followed_end_keeps_the_end() {
        let path = std::env::temp_dir().join(format!("stratapad-stop-{}.log", std::process::id()));
        std::fs::write(&path, "1\n2\n3\n4\n5").unwrap();
        let (tx, _rx) = mpsc::sync_channel(1);
        let mut req = Request::initial(Instant::now());
        req.open(path.clone());
        req.view = Viewport {
            rows: 2,
            width: 9,
            ..req.view
        };
        let show = |req: &mut Request| {
            let mut doc = Document::open(&path, None, tx.clone()).unwrap();
            let frame = doc
                .frame(req.view, req.spot, req.follow, true, false, &req.cancel)
                .unwrap();
            req.spot = frame.spot;
            req.settle();
            frame.page.rows
        };
        req.follow = true;
        assert_eq!(show(&mut req), ["4", "5"]);
        for away in [Spot::End(0), Spot::Part(0.5), Spot::Line(2)] {
            req.follow = false;
            req.spot = away;
            // The writer was faster, so the read failed.
            req.reject(io::ErrorKind::InvalidData, "changed");
            req.reopen();
            assert_eq!(show(&mut req), ["4", "5"], "{away:?}");
        }
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn scrolling_from_an_unnumbered_end_moves_relative_to_the_end() {
        let mut req = Request::initial(Instant::now());
        req.seek(1.);
        req.scroll(-3);
        req.scroll(-3);
        req.scroll(1);
        assert_eq!(req.spot, Spot::End(5));
        req.scroll(9);
        assert_eq!(req.spot, Spot::End(0));
        // The line total arrived, so ordinary line numbers take over.
        req.total = Some(100);
        req.view.rows = 10;
        req.scroll(-3);
        assert_eq!(req.spot, Spot::Line(88));
    }
}
