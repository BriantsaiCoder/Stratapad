#![cfg_attr(all(windows, not(test)), windows_subsystem = "windows")]

mod editor;
mod keys;
mod leave;
mod measure;
#[cfg(feature = "perf-trace")]
mod perf;
mod platform;
mod ui;
mod viewer;

use slint::{
    ComponentHandle, Model, ModelRc, SharedString, VecModel, winit_030::WinitWindowAccessor,
};
use std::sync::{Arc, Mutex, PoisonError, mpsc};
use std::time::Instant;
use ui::Pad;

use editor::{Command, Go, Save};
use keys::{Held, Press};
use leave::{After, Ended, Leave, Step};
use platform::text;
use std::{
    cell::RefCell,
    io,
    path::{Path, PathBuf},
    rc::Rc,
    sync::atomic::{AtomicBool, Ordering},
};
use stratapad_core::{RunKind, Viewport};
use viewer::{Document, Frame, Spot};

#[derive(Clone)]
struct Request {
    closed: bool,
    path: Option<PathBuf>,
    encoding: Option<String>,
    generation: u64,
    follow: bool,
    paused: bool,
    // `view.top` is unused here, because only a read can settle the line.
    spot: Spot,
    // The page on screen with its column and encoding, for reads that fail.
    shown: (Spot, usize, Option<String>),
    // No page of the current path has been shown yet.
    fresh: bool,
    // No page of the current open has reached the screen yet.
    unseen: bool,
    // The banner reports a failed read, not a mistake in the input.
    failed: bool,
    delta: i32,
    entered: Instant,
    sent: Instant,
    view: Viewport,
    total: Option<u64>,
    extent: usize,
    revision: u64,
    cancel: Arc<AtomicBool>,
    /// Typing and caret moves that no worker has taken yet, in order.
    commands: Vec<Command>,
    /// The page has to show the caret.
    reveal: bool,
    /// The last edit that no page has answered yet.
    edited: Option<u64>,
    /// Whether leaving the current document would lose text, as far as the
    /// worker knows. The window can lag behind, for example while a file dialog
    /// is open.
    dirty: bool,
    /// Something to tell the reader with the next page.
    notice: Option<String>,
}

/// More waiting commands than anyone can type mean that the worker is stuck.
const BACKLOG: usize = 10_000;

impl Request {
    fn initial(start: Instant) -> Self {
        Self {
            closed: false,
            path: None,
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
            cancel: Arc::default(),
            commands: Vec::new(),
            reveal: false,
            edited: None,
            dirty: false,
            notice: None,
        }
    }
    fn open(&mut self, path: PathBuf) {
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
    /// The current position and encoding are on screen now.
    fn settle(&mut self) {
        self.shown = (self.spot, self.view.left, self.encoding.clone());
    }
    /// Forget movement that never reached the screen. Forget an encoding the
    /// file can never have too, or every later read would fail. Keep it after
    /// other errors, because it works once the file is available again.
    fn reject(&mut self, kind: io::ErrorKind) {
        (self.spot, self.view.left) = (self.shown.0, self.shown.1);
        let refused = kind == io::ErrorKind::InvalidInput && self.encoding != self.shown.2;
        if refused {
            self.encoding = self.shown.2.clone();
        }
        // The next page while following does not answer a refused input.
        self.failed = !refused;
    }
    /// Read the same path again and stay where the reader was.
    fn reopen(&mut self) {
        self.generation += 1;
        self.unseen = true;
        self.paused = false;
        self.total = None;
        // They belong to the document that is given up.
        self.commands.clear();
        self.edited = None;
        self.dirty = false;
        self.reveal = false;
    }
    /// An edit counts as soon as it is typed.
    fn unsaved(&self) -> bool {
        self.dirty || self.edited.is_some()
    }
    /// Saving can give the document another name or encoding.
    fn saved(&mut self, path: &Path, encoding: &str) {
        self.path = Some(path.into());
        let same = |label: &String| label.eq_ignore_ascii_case(encoding);
        self.encoding = self.encoding.take().filter(same);
        self.shown.2 = self.encoding.clone();
    }
    fn scroll(&mut self, delta: i32) {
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
    fn seek(&mut self, fraction: f32) {
        self.spot = if fraction >= 1. {
            Spot::End(0)
        } else {
            Spot::Part(fraction)
        };
    }
    fn take_pending(&mut self) -> Option<Self> {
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

fn stop_reads(requests: &Mutex<Request>, wake: &mpsc::SyncSender<()>) {
    let mut req = requests.lock().expect("request mutex");
    req.closed = true;
    req.cancel.store(true, Ordering::Relaxed);
    let _ = wake.try_send(());
}

fn request_close(requests: &Mutex<Request>, wake: &mpsc::SyncSender<()>, quit: impl FnOnce()) {
    stop_reads(requests, wake);
    quit();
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
fn repeated(told: &mut Option<&'static str>, now: Option<&'static str>, manual: bool) -> bool {
    let before = std::mem::replace(told, now);
    !manual && now.is_some() && now == before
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

fn worker(
    window: slint::Weak<Pad>,
    requests: Arc<Mutex<Request>>,
    rx: mpsc::Receiver<()>,
    wake: mpsc::SyncSender<()>,
    painter: Option<Arc<text::Painter>>,
    probe: bool,
    #[cfg(feature = "perf-trace")] start: Instant,
) {
    let mut document: Option<Document> = None;
    let mut generation = 0;
    let mut revision = 0;
    let mut follow = false;
    let mut told = None;
    let mut home = None;
    let mut saving = false;
    let mailbox = Arc::new(Mutex::new(None));
    loop {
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
        let Some(path) = &req.path else { continue };
        let commands = std::mem::take(&mut req.commands);
        let to_save = commands.iter().any(|c| matches!(c, Command::Save(_)));
        let manual = revision != req.revision;
        revision = req.revision;
        follow = req.follow;
        if generation != req.generation {
            generation = req.generation;
            // The caret stays where it was if the same file is read again.
            home = document
                .take()
                .filter(|d| d.path() == path)
                .map(|d| d.home());
        }
        if follow && document.as_ref().is_some_and(Document::detached) {
            document = None; // Follow the file that was saved, not the one before.
        }
        let started = received.max(req.sent);
        let read = || -> io::Result<Option<Frame>> {
            if !ready(&mut document, timed, manual, follow || req.unseen)?
                || probe && document.is_some() && !manual
            {
                return Ok(None);
            }
            if document.is_none() {
                let mut doc = Document::open(path, req.encoding.as_deref(), wake.clone())?;
                if let Some(home) = home.take() {
                    doc.set_home(home);
                }
                document = Some(doc);
            }
            let doc = document.as_mut().unwrap();
            doc.run(commands, follow)?;
            let (view, spot, paused) = (req.view, req.spot, req.paused);
            doc.frame(view, spot, follow, paused, req.reveal, &req.cancel)
                .map(Some)
        };
        let mut result = read();
        let mut ended = document.as_mut().and_then(Document::take_ended);
        let busy = document.as_ref().is_some_and(Document::saving);
        if (saving || to_save) && !busy && ended.is_none() {
            // Whoever waits for this save has to hear that it did not happen.
            let changed = "儲存途中原檔已在外部變更。";
            let why = result.as_ref().err().map_or(changed, platform::read_error);
            ended = Some((Ended::Failed, why.into()));
        }
        saving = busy;
        req.dirty = document.as_ref().is_some_and(Document::dirty);
        // This page may never be shown, but the message has to be.
        let mut notice = match &mut result {
            Ok(Some(frame)) => frame.notice.take(),
            _ => None,
        };
        let mut latest = requests.lock().expect("request mutex");
        // Otherwise the reader has left this document in the meantime.
        if latest.generation == generation {
            latest.dirty = req.dirty;
            if ended.is_none() && notice.is_some() {
                latest.notice = notice.take();
            }
            if let (Some((Ended::Saved, _)), Some(doc)) = (&ended, &document) {
                // Whatever comes next reads the file that was written.
                latest.saved(doc.path(), doc.encoding());
            }
        }
        drop(latest);
        if let Some((ended, why)) = ended {
            let (latest, revision) = (requests.clone(), req.revision);
            let tell = move |ui: Pad| {
                let dirty = {
                    let req = latest.lock().expect("request mutex");
                    req.dirty || req.edited.is_some_and(|r| r > revision)
                };
                ui.invoke_save_done(ended as i32, why.into(), dirty);
                // The end of a save clears the message line, even if the page
                // that came with it is already there.
                if let Some(notice) = notice {
                    ui.set_read_error(notice.as_str().into());
                    latest.lock().expect("request mutex").notice = Some(notice);
                }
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
            Err(_) if req.cancel.load(Ordering::Relaxed) => continue,
            // The log shrank or was replaced between opening and reading. Keep
            // the page and open it again shortly.
            Err(e) if follow && outdated(&e) => {
                document = None;
                if manual {
                    revision = 0; // The input is still unanswered.
                }
                continue;
            }
            Err(e) => Err(e),
        };
        let error = result.as_ref().err().map(platform::read_error);
        if repeated(&mut told, error, manual) {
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
            let (mut req, started, finished, result, manual) = queued
                .lock()
                .expect("frame mutex")
                .take()
                .expect("queued viewport");
            let mut pending = latest.lock().expect("request mutex");
            if pending.closed || pending.revision != req.revision {
                return;
            }
            pending.edited = None;
            // Only the message about its end ends a save. Leaving before that
            // would take the next document for the one that was saved.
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
                    req.path = pending.path.clone();
                    pending.settle();
                    show_mode(&ui, &pending);
                    // Index progress must not wipe a message about the input.
                    if std::mem::take(&mut pending.failed) || manual {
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
                        clear(&ui, &req);
                        show_page(&ui, painter.as_deref(), 0, None);
                    }
                    ui.set_read_error(platform::read_error(&e).into());
                    ui.set_progress(if req.fresh { "" } else { "畫面未更新" }.into());
                    ui.set_indexing(false);
                }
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
                perf::prefetch(start, _sent, before, _status);
            }
        }
    }
}

fn text_job(ui: &Pad) -> text::Job {
    let s = ui.get_surface();
    let px = |v: f32| (v * s.scale).round().max(0.) as u32;
    let argb = |brush: slint::Brush| brush.color().as_argb_encoded();
    text::Job {
        window: platform::window_id(ui.window()),
        style: text::Style {
            width: px(s.width),
            height: s.rows.max(0) as u32 * px(24.),
            top: px(s.top),
            cover: px(s.cover),
            scale: s.scale,
            cell: s.cell,
            control: s.control,
            ink: argb(s.ink),
            paper: argb(s.paper),
            gutter: argb(s.gutter),
            select: argb(s.select),
            mark: argb(s.mark),
            visible: s.visible,
        },
        rows: None,
        sent: None,
    }
}

/// The rows on screen and the text that an input method is still composing.
#[derive(Default)]
struct Shown {
    rows: Vec<text::Row>,
    width: usize,
    preedit: String,
    cursor: usize,
    /// The input method is done. Its text stays until the document has it too,
    /// so that nothing flickers.
    ending: bool,
}

thread_local! {
    static SHOWN: RefCell<Shown> = RefCell::default();
}

impl Shown {
    fn compose(&self) -> Vec<text::Row> {
        let mut rows = self.rows.clone();
        if !self.preedit.is_empty()
            && let Some(row) = rows.iter_mut().find(|r| r.look.caret.is_some())
        {
            let (preedit, cursor) = (&self.preedit, self.cursor);
            (row.text, row.look) =
                editor::compose(&row.text, &row.look, preedit, cursor, self.width);
        }
        rows
    }
}

/// Show what an input method is composing. The text is empty at the end.
fn show_preedit(ui: &Pad, painter: Option<&text::Painter>, preedit: &str, cursor: usize) {
    let ending = preedit.is_empty();
    SHOWN.with_borrow_mut(|shown| {
        shown.ending = ending;
        if !ending {
            (shown.preedit, shown.cursor) = (preedit.into(), cursor);
        }
    });
    if !ending {
        show_page(ui, painter, 0, None);
    }
}

/// The input method committed nothing, so no page will replace its text.
fn drop_preedit(ui: &Pad, painter: Option<&text::Painter>) {
    let left = SHOWN.with_borrow_mut(|shown| {
        let left = shown.ending && !shown.preedit.is_empty();
        if left {
            shown.preedit.clear();
        }
        left
    });
    if left {
        show_page(ui, painter, 0, None);
    }
}

fn show_page(ui: &Pad, painter: Option<&text::Painter>, delta: i32, sent: Option<Instant>) {
    let rows = SHOWN.with_borrow(Shown::compose);
    show_rows(ui, &rows, delta);
    if let Some(painter) = painter {
        painter.submit(text::Job {
            rows: Some(rows),
            sent,
            ..text_job(ui)
        });
    }
}

fn display(ui: &Pad, req: &Request, frame: Frame) {
    show_name(ui, req);
    ui.set_indexing(frame.indexing);
    ui.set_log(frame.log);
    ui.set_fraction(frame.fraction);
    ui.set_ready(frame.ready);
    ui.set_editable(frame.locked.is_none());
    ui.set_conflict(frame.conflict);
    let extent = frame.page.columns.saturating_sub(req.view.width);
    ui.set_horizontal(extent > 0);
    ui.set_across(frame.left as f32 / extent.max(1) as f32);
    let state = match frame.locked {
        Some(why) => format!("唯讀（{why}）"),
        None if frame.conflict => "可編輯（檔案已在外部變更）".into(),
        None => "可編輯".into(),
    };
    ui.set_status(
        format!(
            "{state}   ·   {}     {}     {}     {}",
            frame.mode, frame.size, frame.encoding, frame.eol
        )
        .into(),
    );
    ui.set_position(frame.position(req.view).into());
    ui.set_progress(frame.progress.into());
    let top = match frame.spot {
        Spot::End(_) => None,
        spot => Some(spot.line(None, 0).unwrap_or(1)),
    };
    let caret = frame.looks.iter().zip(0..);
    if let Some((column, row)) = caret.filter_map(|(l, i)| Some((l.caret?, i))).next() {
        ui.set_caret_row(row);
        ui.set_caret_column(column as i32);
    }
    let rows = frame.page.rows.into_iter().zip(frame.looks).zip(0..);
    let rows = rows.map(|((text, look), i)| text::Row {
        number: top.map_or_else(String::new, |top| (top + i).to_string()),
        text,
        look,
    });
    SHOWN.with_borrow_mut(|shown| {
        shown.rows = rows.collect();
        shown.width = req.view.width;
        if shown.ending {
            shown.preedit.clear();
        }
    });
}

/// The buttons follow the request even when a read fails.
fn show_mode(ui: &Pad, req: &Request) {
    ui.set_paused(req.paused && req.total.is_none() && !req.follow);
    ui.set_following(req.follow);
}

fn show_name(ui: &Pad, req: &Request) {
    let path = req.path.as_ref().unwrap();
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    ui.set_label(name.as_ref().into());
}

fn clear(ui: &Pad, req: &Request) {
    show_name(ui, req);
    ui.set_conflict(false);
    ui.set_log(false);
    ui.set_fraction(0.);
    ui.set_horizontal(false);
    ui.set_status(SharedString::default());
    ui.set_position(SharedString::default());
    SHOWN.with_borrow_mut(|shown| shown.rows.clear());
}

fn show_rows(ui: &Pad, rows: &[text::Row], delta: i32) {
    let mut first = ui.get_first() as usize;
    for (mut model, number) in [(ui.get_numbers(), true), (ui.get_lines(), false)] {
        let text = |r| {
            let text::Row {
                number: n, text, ..
            }: &text::Row = r;
            if number { n.as_str() } else { text.as_str() }
        };
        let rows: Vec<&str> = rows.iter().map(text).collect();
        let replace = model.row_count() != rows.len();
        let mut start = first;
        refresh(&mut model, &mut start, &rows, delta);
        if replace {
            if number {
                ui.set_numbers(model);
            } else {
                ui.set_lines(model);
            }
        }
        if !number {
            first = start;
        }
    }
    ui.set_first(first as i32);
    let mut decor = Vec::new();
    for (row, i) in rows.iter().zip(0..) {
        let look = &row.look;
        if *look != editor::Look::default() {
            let span = |span: Option<(usize, usize)>| {
                let (from, to) = span.unwrap_or_default();
                (from as i32, to as i32)
            };
            let ((from, to), (line, line_end)) = (span(look.select), span(look.underline));
            decor.push(ui::Decor {
                row: i,
                changed: look.changed,
                from,
                to,
                caret: look.caret.map_or(-1, |c| c as i32),
                line,
                line_end,
            });
        }
    }
    if !decor.is_empty() || ui.get_decor().row_count() > 0 {
        ui.set_decor(ModelRc::new(VecModel::from(decor)));
    }
    ui.window().with_winit_window(|win| win.request_redraw());
}

fn arm_exit_deadline(limit: std::time::Duration) {
    // A stalled device can outlive the event loop and block the worker join.
    // Unsaved changes were saved or given up before the event loop ended.
    std::thread::spawn(move || {
        std::thread::sleep(limit);
        // Even stderr may be blocked. The exit code is the timeout signal.
        platform::exit_on_timeout();
    });
}

fn join_worker(
    thread: std::thread::JoinHandle<()>,
    probe: bool,
    grace: std::time::Duration,
) -> Result<(), &'static str> {
    // The benchmark already has a deadline covering the whole process. Here it
    // also covers the text surface, which is released after this returns.
    if !probe {
        arm_exit_deadline(grace);
    }
    thread.join().map_err(|_| "file worker panicked")
}

fn main() -> std::process::ExitCode {
    match run() {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(error) => report_failure(error.to_string()),
    }
}

fn report_failure(message: String) -> std::process::ExitCode {
    // Give startup errors a chance to reach the terminal, but never let a
    // stalled stderr consumer keep the process alive after the window closes.
    let (done, finished) = mpsc::channel();
    std::thread::spawn(move || {
        // The final failure is part of the CLI result even when logging is off.
        use std::io::Write;
        let _ = writeln!(std::io::stderr(), "Stratapad: {message}");
        let _ = done.send(());
    });
    let _ = finished.recv_timeout(std::time::Duration::from_millis(100));
    std::process::ExitCode::FAILURE
}

fn run() -> Result<(), Box<dyn std::error::Error>> {
    let start = Instant::now();
    let mut ci = false;
    let mut probe = false;
    let mut typing = false;
    let mut path = None;
    for arg in std::env::args_os().skip(1) {
        if arg == "--ci" {
            ci = true;
        } else if arg == "--bench" {
            probe = true;
        } else if arg == "--bench-typing" {
            (probe, typing) = (true, true);
        } else if path.is_none() && !arg.to_string_lossy().starts_with("--") {
            path = Some(PathBuf::from(arg));
        } else {
            return Err("Usage: stratapad [file | --ci] [--bench | --bench-typing]".into());
        }
    }
    if path.is_none() && (ci || probe) {
        let dir = PathBuf::from(if ci { "testdata/ci" } else { "testdata/local" });
        path = Some(
            if dir.join("fixtures").is_dir() {
                dir.join("fixtures")
            } else {
                dir
            }
            .join("big.log"),
        );
    }
    if probe {
        arm_exit_deadline(std::time::Duration::from_secs(30));
    }
    // Loading the text surface takes longer than creating the window.
    let window = Arc::new(std::sync::OnceLock::<slint::Weak<Pad>>::new());
    let owner = window.clone();
    let report = measure::reporter(probe);
    let (notes, rebuilt) = (report.clone(), report.clone());
    let page = move |shown: Result<text::Shown, String>| {
        #[cfg(feature = "perf-trace")]
        perf::paint(start, shown.as_ref().ok());
        let shown = shown.map_err(|e| notes("error", e)).ok();
        if shown.is_none() {
            // Slint already holds the current rows, so it can take over.
            if let Some(ui) = owner.get() {
                let _ = ui.upgrade_in_event_loop(|ui| {
                    ui.set_painted(false);
                    measure::painted(None);
                });
            }
        } else if shown.is_some_and(|s| s.sent.is_some()) && (probe || !measure::opened()) {
            let _ = slint::invoke_from_event_loop(move || measure::painted(shown));
        }
    };
    let painter = text::Painter::start(page, move |e| rebuilt("error", e)).map(Arc::new);
    #[cfg(feature = "perf-trace")]
    if painter.is_none() {
        perf::paint(start, None);
    }
    measure::select_backend()?;
    let ui = Pad::new()?;
    let _ = window.set(ui.as_weak());
    ui.set_painted(painter.is_some());
    if let Some(painter) = painter.clone() {
        let handle = ui.as_weak();
        ui.on_restyle(move || {
            if let Some(ui) = handle.upgrade() {
                painter.submit(text_job(&ui));
            }
        });
    }
    ui.set_measuring(probe);
    ui.set_mac(platform::is_mac());
    ui.set_cjk(platform::cjk().into());
    ui.set_mono(platform::mono().into());
    ui.on_runs(|s| {
        ModelRc::new(VecModel::from(
            stratapad_core::display_runs(&s)
                .into_iter()
                .map(|(column, kind, content)| ui::Run {
                    column: column as i32,
                    wide: kind == RunKind::Wide,
                    control: kind == RunKind::Control,
                    content: content.into(),
                })
                .collect::<Vec<_>>(),
        ))
    });
    measure::attach(&ui, start, probe, typing, report.clone());
    let (tx, rx) = mpsc::sync_channel(1);
    let pending = Arc::new(Mutex::new(Request::initial(start)));
    let inbox = pending.clone();
    let shutdown = (pending.clone(), tx.clone());
    let close = {
        let (requests, wake) = shutdown.clone();
        let report = report.clone();
        move || {
            request_close(&requests, &wake, || {
                if let Err(e) = slint::quit_event_loop() {
                    report("error", e.to_string());
                }
            })
        }
    };
    let handle = ui.as_weak();
    enum Action {
        Open(PathBuf),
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
    }
    let send = tx.clone();
    let text = painter.clone();
    let thread = std::thread::spawn(move || {
        worker(
            handle,
            inbox,
            rx,
            send,
            text,
            probe,
            #[cfg(feature = "perf-trace")]
            start,
        )
    });
    let weak = ui.as_weak();
    let (files, edits) = (pending.clone(), pending.clone());
    let submit = move |action: Action| {
        let entered = Instant::now();
        let Some(ui) = weak.upgrade() else {
            return false;
        };
        let mut req = pending.lock().expect("request mutex");
        if req.closed || (req.path.is_none() && !matches!(action, Action::Open(_))) {
            return false;
        }
        req.view.rows = ui.get_rows().clamp(1, 512) as usize;
        req.view.width = ui.get_cols().clamp(1, 2048) as usize;
        let mut command = None;
        match action {
            Action::Open(path) => {
                req.open(std::path::absolute(&path).unwrap_or(path));
            }
            Action::Reload(label) => {
                if !label.is_empty() {
                    req.encoding = (label != "auto").then_some(label);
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
                    drop(req);
                    ui.set_read_error("請輸入檔案範圍內的正整數行號。".into());
                    return false;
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
                drop(req);
                ui.set_read_error("有未儲存的修改，無法跟隨檔尾。請先儲存。".into());
                return false;
            }
            Action::Follow if !req.follow && ui.get_saving() => {
                drop(req);
                ui.set_read_error("正在儲存。完成後再跟隨檔尾。".into());
                return false;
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
                if !req.paused && !req.unsaved() && !ui.get_saving() {
                    req.generation += 1;
                }
            }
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
            Action::Point {
                row,
                column,
                select,
                word,
            } => {
                // The reader points at the page on screen, not at one on its way.
                let Some(top) = req.shown.0.line(req.total, req.view.rows) else {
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
                drop(req);
                ui.set_read_error("檔案沒有回應，最後的輸入沒有套用。請確認磁碟和連線。".into());
                return false;
            }
            if command.edits() {
                req.edited = Some(req.revision.wrapping_add(1));
            }
            if matches!(command, Command::Save(_)) {
                ui.set_saving(true);
            }
            req.commands.push(command);
        }
        req.cancel.store(true, Ordering::Relaxed);
        req.cancel = Arc::default();
        req.revision = req.revision.wrapping_add(1);
        req.entered = entered;
        let wake = tx.try_send(());
        req.sent = Instant::now();
        drop(req);
        if let Err(mpsc::TrySendError::Disconnected(_)) = wake {
            ui.set_saving(false);
            ui.set_read_error("讀取程序已結束，請重新開啟程式。".into());
            return false;
        }
        true
    };
    // Every way out of a document goes through here, so that nothing unsaved is
    // lost without a question.
    let leave = Rc::new(RefCell::new(Leave::default()));
    let proceed: Rc<dyn Fn(Step)> = {
        let (submit, leave, weak) = (submit.clone(), leave.clone(), ui.as_weak());
        Rc::new(move |step| {
            let Some(ui) = weak.upgrade() else { return };
            if matches!(step, Step::Save(_) | Step::SaveAs { .. }) && ui.get_saving() {
                // The answers after a failure belong to the save that is running.
                ui.set_read_error("正在儲存，完成後再試一次。".into());
                return;
            }
            let send = |save: Save| {
                leave.borrow_mut().sending(&save);
                if !submit(Action::Do(Command::Save(save))) {
                    // No answer will come, so nothing may wait for one.
                    leave.borrow_mut().abandon();
                }
            };
            let state = leave.borrow();
            if state.asking() {
                ui.set_question(state.question.as_str().into());
                ui.set_choice(state.first as i32);
            }
            let labels: Vec<SharedString> = state.labels().map(Into::into).collect();
            if !labels.is_empty() || ui.get_choices().row_count() > 0 {
                ui.set_choices(ModelRc::new(VecModel::from(labels)));
            }
            drop(state);
            match step {
                Step::Ask | Step::Done => {}
                Step::Go(After::Close) => close(),
                Step::Go(After::Open(path)) => {
                    submit(Action::Open(path));
                    ui.invoke_focus_document();
                }
                Step::Go(After::Reload(label)) => {
                    submit(Action::Reload(label));
                }
                Step::Save(save) => send(save),
                Step::StopSaving => {
                    submit(Action::Do(Command::StopSaving));
                }
                Step::SaveAs { utf8 } => {
                    let current = || {
                        let req = files.lock().expect("request mutex");
                        (req.path.clone(), req.generation)
                    };
                    let (path, generation) = current();
                    // The dialog runs its own event loop, so hold nothing here.
                    match platform::pick(ui.window(), Some(&path.unwrap_or_default())) {
                        // The name was picked for the document of that time.
                        Ok(Some(_)) if current().1 != generation => {
                            leave.borrow_mut().abandon();
                            ui.set_read_error("文件已經更換，沒有另存。請再試一次。".into());
                        }
                        // The dialog asked before it returned a name in use.
                        Ok(Some(path)) => send(Save {
                            overwrite: path.exists(),
                            path: Some(std::path::absolute(&path).unwrap_or(path)),
                            utf8,
                        }),
                        Ok(None) => leave.borrow_mut().abandon(),
                        Err(()) => {
                            leave.borrow_mut().abandon();
                            ui.set_read_error("無法開啟另存新檔視窗，檔案尚未儲存。".into());
                        }
                    }
                    ui.invoke_focus_document();
                }
            }
        })
    };
    // Windows asks this at sign-out, where a panic would end the program.
    let unsaved = move || {
        let request = edits.lock().unwrap_or_else(PoisonError::into_inner);
        request.unsaved()
    };
    // Return whether the document is out of the way already.
    let request: Rc<dyn Fn(After) -> bool> = {
        let (leave, proceed, weak) = (leave.clone(), proceed.clone(), ui.as_weak());
        let unsaved = unsaved.clone();
        Rc::new(move |after| {
            let Some(ui) = weak.upgrade() else {
                return true;
            };
            let (name, saving) = (ui.get_label(), ui.get_saving());
            let step = leave.borrow_mut().request(after, &name, unsaved(), saving);
            let done = matches!(step, Step::Go(_));
            proceed(step);
            done
        })
    };
    let ask = request.clone();
    ui.on_close_window(move || {
        ask(After::Close);
    });
    let ask = request.clone();
    ui.window().on_close_requested(move || {
        if ask(After::Close) {
            slint::CloseRequestResponse::HideWindow
        } else {
            slint::CloseRequestResponse::KeepWindowShown
        }
    });
    let (next, state) = (proceed.clone(), leave.clone());
    ui.on_answer(move |choice| {
        let step = state.borrow_mut().answer(choice.max(0) as usize);
        next(step);
    });
    let (next, state, weak) = (proceed.clone(), leave, ui.as_weak());
    ui.on_save_done(move |code, why, dirty| {
        let Some(ui) = weak.upgrade() else { return };
        let ended = Ended::from_code(code);
        ui.set_saving(false);
        // It may still speak of a save that runs or a conflict that is settled.
        ui.set_read_error(SharedString::default());
        let step = state
            .borrow_mut()
            .saved(ended, &why, &ui.get_label(), dirty);
        next(step);
    });
    let next = proceed.clone();
    ui.on_save(move || {
        if !probe {
            next(Step::Save(Save::default()));
        }
    });
    ui.on_save_as(move || {
        if !probe {
            proceed(Step::SaveAs { utf8: false });
        }
    });
    let (choose, ask) = (ui.as_weak(), request.clone());
    ui.on_open_file(move || {
        let Some(ui) = choose.upgrade() else {
            return;
        };
        if probe || ui.get_composing() {
            return;
        }
        match platform::pick(ui.window(), None) {
            Ok(Some(path)) => {
                ask(After::Open(path));
            }
            Ok(None) => {}
            Err(()) => ui.set_read_error("無法開啟選檔視窗，請將檔案拖到閱讀區。".into()),
        }
    });
    let ask = request.clone();
    ui.on_reload(move |s| {
        if !probe {
            ask(After::Reload(s.to_string()));
        }
    });
    let stop = submit.clone();
    ui.on_stop_saving(move || {
        stop(Action::Do(Command::StopSaving));
    });
    let edit = submit.clone();
    ui.on_allow(move |on| {
        edit(Action::Do(Command::Allow(on)));
    });
    let (edit, weak) = (submit.clone(), ui.as_weak());
    ui.on_run(move |name| {
        let Some(ui) = weak.upgrade() else { return };
        let owner = platform::window_id(ui.window());
        edit(Action::Do(match name.as_str() {
            "undo" => Command::Undo,
            "redo" => Command::Redo,
            "cut" => Command::Cut(owner),
            "copy" => Command::Copy(owner),
            "paste" => Command::Paste(owner),
            _ => Command::SelectAll,
        }));
    });
    let (edit, weak) = (submit.clone(), ui.as_weak());
    ui.on_edge(move |end| {
        if probe {
            return;
        }
        edit(if weak.upgrade().is_some_and(|ui| ui.get_editable()) {
            let to = if end { Go::Bottom } else { Go::Top };
            Action::Do(Command::Go { to, select: false })
        } else {
            Action::Seek(if end { 1. } else { 0. })
        });
    });
    let edit = submit.clone();
    ui.on_typed(move |text| {
        if !probe && !text.is_empty() {
            edit(Action::Do(Command::Insert(text.into())));
        }
    });
    let edit = submit.clone();
    let point = move |row, column, select, word| {
        if !probe {
            edit(Action::Point {
                row,
                column,
                select,
                word,
            });
        }
    };
    let click = point.clone();
    ui.on_point(move |row, column, select| click(row, column, select, false));
    ui.on_word(move |row, column| point(row, column, false, true));
    let (edit, weak) = (submit.clone(), ui.as_weak());
    ui.on_key(move |text, held| {
        let Some(ui) = weak.upgrade() else {
            return false;
        };
        if probe || ui.get_label().is_empty() || ui.get_composing() {
            return false;
        }
        let held = Held {
            control: held.control,
            shift: held.shift,
            alt: held.alt,
        };
        let owner = platform::window_id(ui.window());
        let (editable, rows) = (ui.get_editable(), ui.get_rows());
        edit(
            match keys::press(&text, held, ui.get_mac(), editable, rows) {
                Press::Pass => return false,
                Press::Swallow => return true,
                Press::Run(command) => Action::Do(command),
                Press::Page(rows, select) => Action::Page(rows, select),
                Press::Scroll(rows) => Action::Move(rows),
                Press::Pan(columns) => Action::Pan(columns),
                Press::Seek(to) => Action::Seek(to),
                Press::Across(to) => Action::Across(to),
                Press::Copy => Action::Do(Command::Copy(owner)),
                Press::Cut => Action::Do(Command::Cut(owner)),
                Press::Paste => Action::Do(Command::Paste(owner)),
            },
        );
        true
    });
    let jump = submit.clone();
    ui.on_jump(move |s| !probe && jump(Action::Jump(s.trim().parse().unwrap_or(0))));
    let scroll = submit.clone();
    ui.on_scroll(move |d| {
        if !probe {
            scroll(Action::Move(d));
        }
    });
    let scroll = submit.clone();
    ui.on_benchmark_step(move |d| {
        scroll(if typing {
            Action::Do(measure::keystroke(d))
        } else {
            Action::Move(d)
        });
    });
    let pan = submit.clone();
    ui.on_pan(move |d| {
        if !probe {
            pan(Action::Pan(d));
        }
    });
    let seek = submit.clone();
    ui.on_seek(move |p| {
        if !probe {
            seek(Action::Seek(p));
        }
    });
    let across = submit.clone();
    ui.on_seek_across(move |p| {
        if !probe {
            across(Action::Across(p));
        }
    });
    let follow = submit.clone();
    ui.on_follow(move || {
        if !probe {
            follow(Action::Follow);
        }
    });
    let pause = submit.clone();
    ui.on_pause(move || {
        if !probe {
            pause(Action::Pause);
        }
    });
    ui.show()?;
    let dropped = move |path| {
        if !probe {
            request(After::Open(path));
        }
    };
    let (weak, compose) = (ui.as_weak(), painter.clone());
    platform::protect_ime_shortcuts(&ui, dropped, move |text, cursor| {
        let Some(ui) = weak.upgrade() else { return };
        // The end of a composition counts even after the focus has moved on.
        if !text.is_empty() && !ui.get_writing() {
            return;
        }
        show_preedit(&ui, compose.as_deref(), text, cursor);
        if text.is_empty() {
            let (weak, compose) = (weak.clone(), compose.clone());
            // The committed text needs a moment to arrive with a new page.
            slint::Timer::single_shot(std::time::Duration::from_millis(20), move || {
                if let Some(ui) = weak.upgrade() {
                    drop_preedit(&ui, compose.as_deref());
                }
            });
        }
    });
    let weak = ui.as_weak();
    slint::invoke_from_event_loop(move || {
        let Some(ui) = weak.upgrade() else {
            return;
        };
        if probe {
            measure::select_monitor(&ui);
        }
        platform::fit_window(ui.window());
        let saving = move || weak.upgrade().is_some_and(|ui| ui.get_saving());
        platform::hold_sign_out(ui.window(), move || unsaved() || saving());
        if let Some(path) = path {
            submit(Action::Open(path));
        }
    })?;
    let result = slint::run_event_loop();
    // Also handle an event loop error or benchmark-initiated exit.
    stop_reads(&shutdown.0, &shutdown.1);
    let hidden = ui.hide();
    drop(ui);
    join_worker(thread, probe, std::time::Duration::from_secs(2))?;
    drop(painter);
    #[cfg(feature = "perf-trace")]
    perf::flush(start)?;
    hidden?;
    result?;
    if probe {
        measure::result()?;
    }
    Ok(())
}

// Keep the existing Text items for overlapping rows. Delta is only a hint:
// seeks, EOF clamping and coalesced requests may change the actual shift.
fn refresh(
    model: &mut ModelRc<SharedString>,
    first: &mut usize,
    lines: &[impl AsRef<str>],
    delta: i32,
) -> usize {
    let n = lines.len();
    if n == 0 || model.row_count() != n {
        *first = 0;
        *model = ModelRc::new(VecModel::from(
            lines
                .iter()
                .map(|s| SharedString::from(s.as_ref()))
                .collect::<Vec<_>>(),
        ));
        return n;
    }
    *first = (*first + delta.rem_euclid(n as i32) as usize) % n;
    let mut writes = 0;
    for (i, line) in lines.iter().enumerate() {
        let slot = (*first + i) % n;
        if model.row_data(slot).as_deref() != Some(line.as_ref()) {
            model.set_row_data(slot, line.as_ref().into());
            writes += 1;
        }
    }
    writes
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
    fn closing_cancels_pending_reads_before_quit() {
        for queued in [true, false] {
            let requests = Mutex::new(Request::initial(Instant::now()));
            let (tx, rx) = mpsc::sync_channel(1);
            if queued {
                requests.lock().unwrap().revision = 1;
                tx.send(()).unwrap();
            }
            request_close(&requests, &tx, || {
                rx.try_recv().expect("queued or idle worker must wake");
                assert!(requests.lock().unwrap().take_pending().is_none());
            });
        }
    }

    #[test]
    fn fatal_message_survives_disabled_diagnostics() {
        const CHILD: &str = "STRATAPAD_FATAL_TEST_CHILD";
        if std::env::var_os(CHILD).is_some() {
            assert_eq!(
                report_failure("incomplete scroll run".into()),
                std::process::ExitCode::FAILURE
            );
            return;
        }
        let out = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "tests::fatal_message_survives_disabled_diagnostics",
                "--nocapture",
            ])
            .env(CHILD, "1")
            .env("STRATAPAD_LOG", "off")
            .output()
            .unwrap();
        assert!(out.status.success());
        assert_eq!(
            String::from_utf8_lossy(&out.stderr).trim(),
            "Stratapad: incomplete scroll run"
        );
    }

    #[test]
    fn ordinary_error_exit_does_not_wait_for_stderr() {
        let lock = std::io::stderr().lock();
        let (tx, rx) = mpsc::channel();
        let task = std::thread::spawn(move || {
            let _ = tx.send(report_failure("simulated failure".into()));
        });
        let exit = rx.recv_timeout(std::time::Duration::from_secs(2));
        drop(lock);
        task.join().unwrap();
        assert_eq!(exit.unwrap(), std::process::ExitCode::FAILURE);
    }

    #[test]
    fn closed_benchmark_pipe_reports_failure_without_panic() {
        use std::{io, process::Command};
        const CHILD: &str = "STRATAPAD_PIPE_TEST_CHILD";
        if std::env::var_os(CHILD).is_some() {
            measure::reporter(true)("open", "sample".into());
            assert!(measure::result().unwrap_err().contains("output"));
            return;
        }
        let (reader, writer) = io::pipe().unwrap();
        drop(reader);
        let out = Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "tests::closed_benchmark_pipe_reports_failure_without_panic",
                "--nocapture",
            ])
            .env(CHILD, "1")
            .stderr(writer)
            .output()
            .unwrap();
        assert!(out.status.success(), "{:?}", out.status);
    }

    #[test]
    fn exit_deadline_covers_worker_join() {
        use std::{process::Command, thread, time::Duration};
        const CHILD: &str = "STRATAPAD_TIMEOUT_TEST_CHILD";
        if let Ok(mode) = std::env::var(CHILD) {
            // A blocked reporter may hold stderr for the entire shutdown.
            let _blocked = std::io::stderr().lock();
            let probe = mode == "bench";
            let limit = Duration::from_millis(100);
            if probe {
                arm_exit_deadline(limit);
            }
            // Model blocking I/O after the event loop has stopped.
            let worker = thread::spawn(|| thread::sleep(Duration::from_secs(2)));
            if mode == "surface" {
                // The file worker is done, but the text surface is stuck.
                let done = thread::spawn(|| ());
                while !done.is_finished() {
                    thread::yield_now();
                }
                join_worker(done, probe, limit).unwrap();
                thread::sleep(Duration::from_secs(2));
            }
            join_worker(worker, probe, limit).unwrap();
            std::process::exit(99);
        }
        for mode in ["ordinary", "bench", "surface"] {
            let output = Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "tests::exit_deadline_covers_worker_join",
                    "--nocapture",
                ])
                .env(CHILD, mode)
                .output()
                .unwrap();
            assert_eq!(output.status.code(), Some(124), "{mode}");
            assert!(output.stderr.is_empty());
        }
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

    fn rows(start: usize, len: usize) -> Vec<String> {
        (start..start + len).map(|i| format!("第{i}行")).collect()
    }

    #[test]
    fn scrolling_keeps_visible_rows_and_corrects_stale_deltas() {
        let mut model = ModelRc::new(VecModel::from(
            rows(0, 25)
                .into_iter()
                .map(SharedString::from)
                .collect::<Vec<_>>(),
        ));
        let mut first = 0;
        for (start, len, delta, expected) in [
            (3, 25, 3, 3),
            (2, 25, -1, 1),
            (999, 25, 0, 25),
            (1005, 25, 3, 25),
            (1005, 25, 0, 0),
            (1005, 12, 0, 12),
            (0, 0, 0, 0),
        ] {
            let incoming = rows(start, len);
            let writes = refresh(&mut model, &mut first, &incoming, delta);
            assert_eq!(model.row_count(), len);
            for (i, s) in incoming.iter().enumerate() {
                assert_eq!(model.row_data((first + i) % len).unwrap().as_str(), s);
            }
            assert_eq!(writes, expected);
        }
    }
}
