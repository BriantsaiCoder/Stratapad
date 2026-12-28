#![cfg_attr(all(windows, not(test)), windows_subsystem = "windows")]

mod measure;
#[cfg(feature = "perf-trace")]
mod perf;
mod platform;
mod ui;
mod viewer;

use slint::{
    ComponentHandle, Model, ModelRc, SharedString, VecModel, winit_030::WinitWindowAccessor,
};
use std::sync::{Arc, Mutex, mpsc};
use std::time::Instant;
use stratapad_core::columns;
use ui::Pad;

fn input_preview(
    text: SharedString,
    cursor: i32,
    preedit: SharedString,
) -> (SharedString, SharedString) {
    let at = text.floor_char_boundary(cursor.max(0) as usize);
    let (left, right) = text.split_at(at);
    (SharedString::from(left) + preedit.as_str(), right.into())
}

use platform::text;
use std::{
    io,
    path::{Path, PathBuf},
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
}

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
        }
    }
    fn open(&mut self, path: PathBuf) {
        self.path = Some(path);
        self.fresh = true;
        self.follow = false;
        self.encoding = None;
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
    }
    fn scroll(&mut self, delta: i32) {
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
        let req = self.clone();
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
    path: &Path,
    timed: bool,
    manual: bool,
    renew: bool,
) -> io::Result<bool> {
    let Some(doc) = document else {
        return Ok(true);
    };
    let changed = doc.changed(path, timed);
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
        let Some(req) = requests.lock().expect("request mutex").take_pending() else {
            break;
        };
        let Some(path) = &req.path else { continue };
        let manual = revision != req.revision;
        revision = req.revision;
        follow = req.follow;
        if generation != req.generation {
            generation = req.generation;
            document = None;
        }
        let started = received.max(req.sent);
        let mut read = || -> io::Result<Option<Frame>> {
            if !ready(&mut document, path, timed, manual, follow || req.unseen)?
                || probe && document.is_some() && !manual
            {
                return Ok(None);
            }
            if document.is_none() {
                document = Some(Document::open(path, req.encoding.as_deref(), wake.clone())?);
            }
            let doc = document.as_mut().unwrap();
            doc.frame(req.view, req.spot, follow, req.paused, &req.cancel)
                .map(Some)
        };
        let result = match read() {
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
            let (req, started, finished, result, manual) = queued
                .lock()
                .expect("frame mutex")
                .take()
                .expect("queued viewport");
            let mut pending = latest.lock().expect("request mutex");
            if pending.closed || pending.revision != req.revision {
                return;
            }
            match result {
                Ok(frame) => {
                    pending.fresh = false;
                    pending.unseen = false;
                    pending.follow = frame.following;
                    pending.spot = frame.spot;
                    pending.view.left = frame.left;
                    pending.extent = frame.page.columns.saturating_sub(req.view.width);
                    pending.total = frame.total;
                    pending.settle();
                    show_mode(&ui, &pending);
                    // Index progress must not wipe a message about the input.
                    if std::mem::take(&mut pending.failed) || manual {
                        ui.set_read_error(SharedString::default());
                    }
                    drop(pending);
                    let rows = display(&ui, &req, frame);
                    if let Some(painter) = &painter {
                        painter.submit(text::Job {
                            rows: Some(rows),
                            sent: manual.then_some(req.sent),
                            ..text_job(&ui)
                        });
                    }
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
                    if probe {
                        measure::benchmark_line(format_args!("viewer failed: {e}"));
                        ui.invoke_close_window();
                        return;
                    }
                    if req.fresh {
                        // Never leave another file's text under the new error.
                        let rows = clear(&ui, &req);
                        if let Some(painter) = &painter {
                            painter.submit(text::Job {
                                rows: Some(rows),
                                ..text_job(&ui)
                            });
                        }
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
            visible: s.visible,
        },
        rows: None,
        sent: None,
    }
}

fn display(ui: &Pad, req: &Request, frame: Frame) -> Vec<text::Row> {
    show_name(ui, req);
    ui.set_indexing(frame.indexing);
    ui.set_log(frame.log);
    ui.set_fraction(frame.fraction);
    let extent = frame.page.columns.saturating_sub(req.view.width);
    ui.set_horizontal(extent > 0);
    ui.set_across(frame.left as f32 / extent.max(1) as f32);
    ui.set_status(
        format!(
            "唯讀   ·   {}     {}     {}     {}",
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
    let numbers: Vec<_> = (0..frame.page.rows.len())
        .map(|i| top.map_or_else(String::new, |top| (top + i as u64).to_string()))
        .collect();
    show_rows(ui, &numbers, &frame.page.rows, req.delta);
    numbers.into_iter().zip(frame.page.rows).collect()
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

fn clear(ui: &Pad, req: &Request) -> Vec<text::Row> {
    show_name(ui, req);
    ui.set_log(false);
    ui.set_fraction(0.);
    ui.set_horizontal(false);
    ui.set_status(SharedString::default());
    ui.set_position(SharedString::default());
    show_rows(ui, &[], &[], 0);
    Vec::new()
}

fn show_rows(ui: &Pad, numbers: &[String], lines: &[String], delta: i32) {
    let mut first = ui.get_first() as usize;
    for (mut model, rows, number) in [
        (ui.get_numbers(), numbers, true),
        (ui.get_lines(), lines, false),
    ] {
        let replace = model.row_count() != rows.len();
        let mut start = first;
        refresh(&mut model, &mut start, rows, delta);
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
    ui.window().with_winit_window(|win| win.request_redraw());
}

fn arm_exit_deadline(limit: std::time::Duration) {
    // A stalled device can outlive the event loop and block the worker join.
    // The read-only viewer never owns unsaved changes.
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
    let mut path = None;
    for arg in std::env::args_os().skip(1) {
        if arg == "--ci" {
            ci = true;
        } else if arg == "--bench" {
            probe = true;
        } else if path.is_none() && !arg.to_string_lossy().starts_with("--") {
            path = Some(PathBuf::from(arg));
        } else {
            return Err("Usage: stratapad [file | --ci] [--bench]".into());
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
    ui.on_count_cells(|s| columns(s.as_str()) as i32);
    ui.on_input_preview(input_preview);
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
    measure::attach(&ui, start, probe, report.clone());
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
    ui.on_close_window(close.clone());
    ui.window().on_close_requested(move || {
        close();
        slint::CloseRequestResponse::HideWindow
    });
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
                req.view.left = req
                    .view
                    .left
                    .saturating_add_signed(delta as isize)
                    .min(req.extent)
            }
            Action::Seek(p) => {
                req.follow = false;
                req.paused = false;
                req.seek(p);
            }
            Action::Across(p) => {
                req.view.left = (req.extent as f64 * f64::from(p.clamp(0., 1.))).round() as usize
            }
            Action::Jump(line) => {
                if line == 0 || req.total.is_some_and(|max| line > max) {
                    drop(req);
                    ui.set_read_error("請輸入檔案範圍內的正整數行號。".into());
                    return false;
                }
                req.follow = false;
                req.spot = Spot::Line(line);
            }
            Action::Follow => {
                req.follow = !req.follow;
                req.paused = false;
                req.seek(1.);
                req.view.left = 0;
            }
            Action::Pause => {
                req.paused = !req.paused;
                if !req.paused {
                    req.generation += 1;
                }
            }
        }
        req.cancel.store(true, Ordering::Relaxed);
        req.cancel = Arc::default();
        req.revision = req.revision.wrapping_add(1);
        req.entered = entered;
        let wake = tx.try_send(());
        req.sent = Instant::now();
        drop(req);
        if let Err(mpsc::TrySendError::Disconnected(_)) = wake {
            ui.set_read_error("讀取程序已結束，請重新開啟程式。".into());
            return false;
        }
        true
    };
    let open = submit.clone();
    let choose = ui.as_weak();
    ui.on_open_file(move || {
        let Some(ui) = choose.upgrade() else {
            return;
        };
        if probe || ui.get_composing() {
            return;
        }
        match platform::pick(ui.window()) {
            Ok(Some(path)) => {
                open(Action::Open(path));
                ui.invoke_focus_document();
            }
            Ok(None) => {}
            Err(()) => ui.set_read_error("無法開啟選檔視窗，請將檔案拖到閱讀區。".into()),
        }
    });
    let reload = submit.clone();
    ui.on_reload(move |s| {
        if !probe {
            reload(Action::Reload(s.to_string()));
        }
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
        scroll(Action::Move(d));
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
    let dropped = submit.clone();
    platform::protect_ime_shortcuts(&ui, move |path| {
        if !probe {
            dropped(Action::Open(path));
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
    lines: &[String],
    delta: i32,
) -> usize {
    let n = lines.len();
    if n == 0 || model.row_count() != n {
        *first = 0;
        *model = ModelRc::new(VecModel::from(
            lines
                .iter()
                .map(|s| SharedString::from(s.as_str()))
                .collect::<Vec<_>>(),
        ));
        return n;
    }
    *first = (*first + delta.rem_euclid(n as i32) as usize) % n;
    let mut writes = 0;
    for (i, line) in lines.iter().enumerate() {
        let slot = (*first + i) % n;
        if model.row_data(slot).as_deref() != Some(line.as_str()) {
            model.set_row_data(slot, line.as_str().into());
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
        req.open("next.log".into());
        assert_eq!(state(&req), (false, Spot::Line(1), 0, 0));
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
        let e = ready(&mut document, &path, true, false, false).unwrap_err();
        assert_eq!(e.kind(), io::ErrorKind::InvalidData);
        // Nothing is on screen: the message would replace the pending page.
        assert!(ready(&mut document, &path, true, false, req.unseen).unwrap());
        assert!(document.is_none());
        std::fs::remove_file(path).unwrap();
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
                .frame(req.view, req.spot, req.follow, true, &req.cancel)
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

    #[test]
    fn preedit_follows_the_utf8_caret_and_cancels_without_changing_text() {
        let text = SharedString::from("A中B");
        let (left, right) = input_preview(text.clone(), 4, "ㄨ".into());
        assert_eq!((left.as_str(), right.as_str()), ("A中ㄨ", "B"));
        let (left, right) = input_preview(text, 4, "".into());
        assert_eq!((left.as_str(), right.as_str()), ("A中", "B"));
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
