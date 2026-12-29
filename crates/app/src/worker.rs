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
    viewer::{Before, Document, Frame, Spot},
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
    // The banner reports a failed read, not a mistake in the input.
    pub failed: bool,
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
    /// Something to tell the reader with the next page.
    pub notice: Option<String>,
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
            encoding: None,
            generation: 0,
            follow: false,
            paused: false,
            spot: Spot::Line(1),
            shown: (Spot::Line(1), 0, None),
            fresh: false,
            unseen: false,
            failed: false,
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
        self.notice = None;
        self.spot = Spot::Line(1);
        self.view.left = 0;
        self.extent = 0;
        self.settle();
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
    pub fn reject(&mut self, kind: io::ErrorKind) {
        (self.spot, self.view.left) = (self.shown.0, self.shown.1);
        let refused = kind == io::ErrorKind::InvalidInput && self.encoding != self.shown.2;
        if refused {
            self.encoding = self.shown.2.clone();
        }
        // The next page while following does not answer a refused input.
        self.failed = !refused;
    }
    /// Read the same path again and stay where the reader was.
    pub fn reopen(&mut self) {
        self.generation += 1;
        self.unseen = true;
        self.paused = false;
        self.total = None;
        // They belong to the document that is given up.
        self.commands.clear();
        self.edited = None;
        self.dirty = false;
        self.reveal = false;
        self.notice = None;
    }
    /// Leave a message for the next page. One that waits already counts too.
    pub fn tell(&mut self, message: String) {
        match &mut self.notice {
            Some(known) if known.lines().any(|line| line == message) => {}
            Some(known) => {
                known.push('\n');
                known.push_str(&message);
            }
            None => self.notice = Some(message),
        }
    }
    /// An edit counts as soon as it is typed.
    pub fn unsaved(&self) -> bool {
        self.dirty || self.edited.is_some()
    }
    /// Saving can give the document another name or encoding.
    pub fn saved(&mut self, path: &Path, encoding: &str) {
        if self.path.as_deref() != Some(path) {
            (self.origin, self.blank) = (None, None);
        }
        self.path = Some(path.into());
        let same = |label: &String| label.eq_ignore_ascii_case(encoding);
        self.encoding = self.encoding.take().filter(same);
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
            *document = None;
            Ok(true)
        }
        Err(e) => Err(e),
    }
}

/// Whether the reader has seen this message already. A dismissed one returns
/// only for a new input, another message or after a page.
fn repeated(told: &mut Option<&'static str>, now: Option<&'static str>, asked: bool) -> bool {
    let before = std::mem::replace(told, now);
    !asked && now.is_some() && now == before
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

/// Show the bookmarks of the document in the side bar.
fn show_marks(
    window: &slint::Weak<Pad>,
    requests: &Arc<Mutex<Request>>,
    rows: Vec<(u64, String)>,
) -> bool {
    let latest = requests.clone();
    let show = move |ui: Pad| {
        if latest.lock().expect("request mutex").listing {
            let row = |(line, text): (u64, String)| ui::MarkRow {
                line: line.to_string().into(),
                text: text.trim().into(),
            };
            let rows: Vec<_> = rows.into_iter().map(row).collect();
            ui.set_mark_rows(ModelRc::new(VecModel::from(rows)));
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
    let mut input = 0;
    let mut follow = false;
    let mut told = None;
    let mut saving = false;
    let mut unsaved = false;
    // The list of bookmarks on screen, and what stops reading a new one.
    let mut listed = None;
    let mut listing: Option<Arc<AtomicBool>> = None;
    let mailbox = Arc::new(Mutex::new(None));
    loop {
        if let (Some(doc), Some(cancel)) = (&mut document, &listing) {
            let now = (doc.marks().clone(), doc.version_of_text());
            if listed.as_ref() != Some(&now) {
                match doc.list_marks(cancel) {
                    Ok(Some(rows)) => {
                        listed = Some(now);
                        if !show_marks(&window, &requests, rows) {
                            break;
                        }
                    }
                    // The next input is waiting already.
                    Ok(None) => {}
                    // The page reports what is wrong with the file.
                    Err(e) => tracing::warn!("cannot list the bookmarks: {e}"),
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
        let commands = std::mem::take(&mut req.commands);
        let to_save = commands.iter().any(|c| matches!(c, Command::Save(_)));
        let to_restore = commands.iter().any(|c| matches!(c, Command::Restore(_)));
        let manual = revision != req.revision;
        revision = req.revision;
        let asked = std::mem::replace(&mut input, req.input) != req.input;
        // Typed into the text that was read before, not into what is there now.
        let typed = |c: &Command| c.edits() || matches!(c, Command::Save(_));
        let typed = document.is_some() && commands.iter().any(typed);
        follow = req.follow && !req.hidden;
        listing = (req.listing && !req.hidden).then(|| req.cancel.clone());
        if listing.is_none() {
            listed = None;
        }
        if generation != req.generation {
            generation = req.generation;
            document = None;
        }
        if follow && document.as_ref().is_some_and(Document::detached) {
            document = None; // Follow the file that was saved, not the one before.
        }
        let started = received.max(req.sent);
        let read = || -> io::Result<Option<Frame>> {
            let renew = follow || !typed && (req.unseen || req.hidden);
            if !ready(&mut document, timed, manual, renew)?
                || req.hidden && document.is_none() && commands.is_empty()
                || probe && document.is_some() && !manual
            {
                return Ok(None);
            }
            if document.is_none() {
                let hint = req.origin.as_ref().and_then(|o| o.encoding.as_deref());
                let mut doc = match &req.path {
                    Some(path) if let Some(hint) = hint.filter(|_| req.encoding.is_none()) => {
                        Document::open_like(path, hint, wake.clone())?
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
            doc.run(commands, follow)?;
            if req.hidden {
                doc.put_away();
                return Ok(None);
            }
            let (view, spot, paused) = (req.view, req.spot, req.paused);
            doc.frame(view, spot, follow, paused, req.reveal, &req.cancel)
                .map(Some)
        };
        let mut result = read();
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
        req.dirty = document.as_ref().is_some_and(Document::dirty);
        // This page may never be shown, but the message has to be.
        let mut notice = match (&mut result, &mut document) {
            (Ok(Some(frame)), _) => frame.notice.take(),
            // Nor may there be a page at all.
            (_, Some(doc)) if ended.is_some() => doc.take_notice(),
            (Err(e), _) if req.hidden && typed => {
                Some(format!("最後的輸入沒有套用。{}", platform::read_error(e)))
            }
            _ => None,
        };
        let mut settled = false;
        let mut latest = requests.lock().expect("request mutex");
        // Otherwise the reader has left this document in the meantime.
        if latest.generation == generation {
            latest.dirty = req.dirty;
            if latest.hidden && latest.edited.is_some_and(|r| r <= req.revision) {
                // No page will come that answers it.
                latest.edited = None;
                settled = true;
            }
            if let Some(doc) = &document {
                let (caret, marks) = doc.places();
                latest.caret = *caret;
                if latest.marks != *marks {
                    latest.marks = marks.clone();
                }
                if let Ok(Some(frame)) = &result
                    && let Some(near) = doc.near(frame.spot)
                {
                    latest.near = Some(near);
                }
            }
            if ended.is_none() {
                notice.take().into_iter().for_each(|told| latest.tell(told));
            }
            if let (Some((Ended::Saved, _)), Some(doc)) = (&ended, &document) {
                // Whatever comes next reads the file that was written.
                latest.saved(doc.path(), doc.encoding());
            }
        }
        drop(latest);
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
                    notice.into_iter().for_each(|told| req.tell(told));
                    req.dirty || req.edited.is_some_and(|r| r > revision)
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
                document = None;
                if manual {
                    (revision, input) = (0, 0); // The input is still unanswered.
                }
                continue;
            }
            Err(e) => Err(e),
        };
        let error = result.as_ref().err().map(platform::read_error);
        if repeated(&mut told, error, asked) {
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
                    // Nothing but the next input wipes a message about the last one.
                    if std::mem::take(&mut pending.failed) || asked {
                        ui.set_read_error(SharedString::default());
                    }
                    if let Some(notice) = pending.notice.take() {
                        ui.set_read_error(notice.into());
                    }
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
                    pending.reject(e.kind());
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
                    ui.set_read_error(platform::read_error(&e).into());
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
        req.reject(io::ErrorKind::NotFound);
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
        req.notice = Some("the file before".into());
        (req.dirty, req.edited) = (true, Some(1));
        assert!(req.unsaved());
        req.open("next.log".into());
        assert_eq!(state(&req), (false, Spot::Line(1), 0, 0));
        assert!(req.notice.is_none() && !req.unsaved());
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
        let e = ready(&mut document, true, false, false).unwrap_err();
        assert_eq!(e.kind(), io::ErrorKind::InvalidData);
        // Nothing is on screen: the message would replace the pending page.
        assert!(ready(&mut document, true, false, req.unseen).unwrap());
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
        req.reject(io::ErrorKind::NotFound);
        assert_eq!(req.spot, Spot::Line(500));
        req.open("missing.log".into());
        req.scroll(19);
        req.reject(io::ErrorKind::NotFound);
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
        req.reject(open(&req).err().unwrap().kind());
        assert!(open(&req).is_ok());
        assert!(!req.failed, "a later page keeps the message");
        // Nobody chose this one just now: the file changed under it.
        req.encoding = Some("big5".into());
        req.settle();
        req.reject(io::ErrorKind::InvalidInput);
        assert!(req.failed, "the next page clears the message");
        // A busy file says nothing about the encoding.
        req.encoding = Some("big5".into());
        req.reject(io::ErrorKind::PermissionDenied);
        assert_eq!(req.encoding.as_deref(), Some("big5"));
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn an_error_is_told_once_until_something_else_happens() {
        let (gone, busy) = ("gone", "busy");
        let mut told = None;
        for (now, manual, silent) in [
            (Some(gone), false, false),
            (Some(gone), false, true),
            (Some(gone), true, false),
            (Some(gone), false, true),
            (Some(busy), false, false),
            (None, false, false),
            (Some(busy), false, false),
        ] {
            assert_eq!(repeated(&mut told, now, manual), silent);
        }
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
            req.reject(io::ErrorKind::InvalidData);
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
