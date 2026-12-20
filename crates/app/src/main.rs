mod measure;
mod platform;
mod ui;

use slint::{
    ComponentHandle, Model, ModelRc, SharedString, VecModel, winit_030::WinitWindowAccessor,
};
use std::sync::{Arc, Mutex, mpsc};
use std::time::Instant;
use stratapad_core::{Fixture, FixtureSource, columns};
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

#[derive(Clone, Copy)]
struct Request {
    closed: bool,
    fixture: Fixture,
    reset: bool,
    seek: Option<f32>,
    delta: i32,
    entered: Instant,
    sent: Instant,
    rows: usize,
    width: usize,
    revision: i32,
}

impl Request {
    fn initial(start: Instant) -> Self {
        Request {
            closed: false,
            fixture: Fixture::Big,
            reset: true,
            seek: None,
            delta: 0,
            entered: start,
            sent: start,
            rows: 1,
            width: 1,
            revision: 0,
        }
    }
    fn take_pending(&mut self) -> Option<Self> {
        if self.closed {
            return None;
        }
        let r = *self;
        self.delta = 0;
        self.reset = false;
        self.seek = None;
        Some(r)
    }
}

fn stop_reads(requests: &Mutex<Request>, wake: &mpsc::SyncSender<()>) {
    requests.lock().expect("request mutex").closed = true;
    let _ = wake.try_send(());
}

fn request_close(requests: &Mutex<Request>, wake: &mpsc::SyncSender<()>, quit: impl FnOnce()) {
    stop_reads(requests, wake);
    quit();
}

fn header_changed(reset: bool, current: &str, next: Fixture) -> bool {
    // A newer scroll can supersede the first result of a file switch.
    reset || !current.starts_with(next.name())
}

type FrameResult = Result<(usize, Vec<String>, f32), stratapad_core::FixtureError>;

fn worker<T>(
    window: slint::Weak<Pad>,
    requests: Arc<Mutex<Request>>,
    rx: mpsc::Receiver<()>,
    open: impl Fn(Fixture) -> Result<T, stratapad_core::FixtureError>,
    read: impl Fn(&mut T, &mut usize, Request) -> FrameResult,
) {
    let mut file = None;
    let mut position = 0;
    let mut revision = 0;
    let mailbox = Arc::new(Mutex::new(None));
    while rx.recv().is_ok() {
        let received = Instant::now();
        let Some(req) = requests.lock().expect("request mutex").take_pending() else {
            break;
        };
        if req.revision == revision {
            continue;
        }
        revision = req.revision;
        if req.reset {
            file = None;
            position = 0;
        }
        // A coalesced wake may precede the actual request it consumes.
        let started = received.max(req.sent);
        let opened = match file.as_mut() {
            Some(src) => Ok(src),
            None => open(req.fixture).map(|src| file.insert(src)),
        };
        // The window may have closed while open was blocked.
        if requests.lock().expect("request mutex").closed {
            break;
        }
        let result = opened.and_then(|src| read(src, &mut position, req));
        let finished = Instant::now();
        // A single pending callback takes the newest completed viewport.
        let frame = (req, started, finished, result, position);
        if mailbox
            .lock()
            .expect("frame mutex")
            .replace(frame)
            .is_some()
        {
            continue;
        }
        let queued = mailbox.clone();
        let latest = requests.clone();
        let deliver = move |ui: Pad| {
            let arrived = Instant::now();
            let (req, started, finished, result, position) = queued
                .lock()
                .expect("frame mutex")
                .take()
                .expect("queued viewport");
            let pending = latest.lock().expect("request mutex");
            if pending.closed || pending.revision != req.revision {
                return;
            }
            drop(pending);
            let long = req.fixture == Fixture::Long;
            ui.set_horizontal(long);
            match result {
                Ok((bytes, lines, fraction)) => {
                    if !ui.get_read_error().is_empty() {
                        ui.set_read_error(SharedString::default());
                    }
                    ui.set_fraction(fraction);
                    let mode = if long {
                        "長行  ·  水平捲動"
                    } else {
                        "唯讀  ·  滾輪或 Page Up / Down 捲動"
                    };
                    if header_changed(req.reset, &ui.get_label(), req.fixture) {
                        let size = if bytes < 1048576 {
                            format!("{:.1} KiB", bytes as f64 / 1024.)
                        } else {
                            format!("{:.1} MiB", bytes as f64 / 1048576.)
                        };
                        ui.set_label(format!("{}    {size}", req.fixture.name()).into());
                    }
                    ui.set_status(format!("{mode}      |      UTF-8      |      位移 {position} bytes      |      受控測試檔").into());
                    let mut model = ui.get_lines();
                    let mut first = ui.get_first() as usize;
                    let replace = model.row_count() != lines.len();
                    refresh(&mut model, &mut first, &lines, req.delta);
                    if replace {
                        ui.set_lines(model);
                    }
                    ui.set_first(first as i32);
                    // The worker has finished. Queue a native redraw now instead
                    // of waiting another display tick to start drawing.
                    if !req.reset {
                        ui.window().with_winit_window(|win| win.request_redraw());
                    }

                    measure::update([
                        req.entered,
                        req.sent,
                        started,
                        finished,
                        arrived,
                        Instant::now(),
                    ]);
                }
                Err(e) => {
                    if ui.get_measuring() {
                        measure::benchmark_line(format_args!("fixture read failed: {e}"));
                        ui.invoke_close_window();
                        return;
                    }
                    ui.set_fraction(0.);
                    ui.set_lines(ModelRc::default());
                    ui.set_label("無法讀取測試檔".into());
                    ui.set_read_error(e.to_string().into());
                }
            }
        };
        if window.upgrade_in_event_loop(deliver).is_err() {
            break;
        }
    }
}

fn arm_exit_deadline(limit: std::time::Duration) {
    // A stalled device can outlive the event loop and block the worker join.
    // The M0 process owns only read-only fixtures, never unsaved documents.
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
    // The benchmark already has a deadline covering the whole process.
    if !probe && !thread.is_finished() {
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
    for arg in std::env::args_os().skip(1) {
        if arg == "--ci" {
            ci = true;
        } else if arg == "--bench" {
            probe = true;
        } else {
            return Err("Usage: stratapad [--ci] [--bench]".into());
        }
    }
    if probe {
        arm_exit_deadline(std::time::Duration::from_secs(30));
    }
    let ui = Pad::new()?;
    ui.set_measuring(probe);
    ui.set_mono(platform::mono().into());
    ui.on_count_cells(|s| columns(s.as_str()) as i32);
    ui.on_input_preview(input_preview);
    let report = measure::reporter(probe);
    measure::attach(&ui, start, probe, report.clone())?;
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
    let open = move |fixture: Fixture| {
        let before = Instant::now();
        let file = if probe {
            FixtureSource::open_benchmark(fixture, ci)?
        } else {
            FixtureSource::open(fixture, ci)?
        };
        report(
            "open",
            format!(
                "{} open_sample_us={}",
                fixture.name(),
                before.elapsed().as_micros()
            ),
        );
        Ok(file)
    };
    let thread = std::thread::spawn(move || {
        worker(handle, inbox, rx, open, |src, position, req| {
            let (lines, fraction) =
                src.viewport(position, req.seek, req.delta, req.rows, req.width)?;
            Ok((src.bytes(), lines, fraction))
        })
    });
    let handle = ui.as_weak();
    let submit = move |fixture: Option<Fixture>, seek: Option<f32>, delta: i32| {
        let entered = Instant::now();
        let Some(ui) = handle.upgrade() else { return };
        let mut req = pending.lock().expect("request mutex");
        if req.closed {
            return;
        }
        if let Some(f) = fixture {
            req.reset = true;
            req.fixture = f;
        }
        if seek.is_some() {
            req.seek = seek;
            req.delta = 0;
        }
        if req.revision == 0 && fixture.is_none() {
            return;
        }
        req.entered = entered;
        req.delta = req.delta.saturating_add(delta);
        req.rows = ui.get_rows().max(1) as usize;
        req.width = ui.get_cols().max(1) as usize;
        req.revision = req.revision.wrapping_add(1);
        // A queued wake-up will also pick up a newer pending request.
        let wake = tx.try_send(());
        req.sent = Instant::now();
        drop(req);
        if let Err(mpsc::TrySendError::Disconnected(_)) = wake {
            ui.set_read_error("讀取程序已結束".into());
        }
    };
    let scroll = submit.clone();
    ui.on_scroll(move |delta| {
        if !probe {
            scroll(None, None, delta);
        }
    });
    let step = submit.clone();
    ui.on_benchmark_step(move |delta| step(None, None, delta));
    let seek = submit.clone();
    ui.on_seek(move |p| {
        if !probe {
            seek(None, Some(p), 0)
        }
    });
    let reset = submit.clone();
    ui.on_reset_view(move || {
        if !probe {
            reset(None, Some(0.), 0)
        }
    });
    let initial = submit.clone();
    ui.on_picked(move |index| {
        if probe {
            return;
        }
        submit(
            Some(match index {
                1 => Fixture::Mixed,
                2 => Fixture::Long,
                _ => Fixture::Big,
            }),
            Some(0.),
            0,
        )
    });
    ui.show()?;
    platform::protect_ime_shortcuts(&ui);
    let weak = ui.as_weak();
    slint::invoke_from_event_loop(move || {
        let Some(ui) = weak.upgrade() else {
            return;
        };
        if probe {
            measure::select_monitor(&ui);
        }
        platform::fit_window(ui.window());
        initial(Some(Fixture::Big), Some(0.), 0);
    })?;
    let result = slint::run_event_loop();
    // Also handle an event loop error or benchmark-initiated exit.
    stop_reads(&shutdown.0, &shutdown.1);
    let hidden = ui.hide();
    drop(ui);
    join_worker(thread, probe, std::time::Duration::from_secs(2))?;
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
        let requests = Arc::new(Mutex::new(Request::initial(Instant::now())));
        requests.lock().unwrap().revision = 1;
        let (tx, rx) = mpsc::sync_channel(1);
        tx.send(()).unwrap();
        let opened = std::cell::Cell::new(false);
        worker(
            slint::Weak::default(),
            requests.clone(),
            rx,
            |_| {
                opened.set(true);
                request_close(&requests, &tx, || {});
                Ok(())
            },
            |_, _, _| panic!("unexpected viewport read after close"),
        );
        assert!(opened.get());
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
            join_worker(worker, probe, limit).unwrap();
            std::process::exit(99);
        }
        for mode in ["ordinary", "bench"] {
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
    fn scroll_after_discarded_switch_updates_the_file_header() {
        assert!(header_changed(
            false,
            "big.log    1024.0 MiB",
            Fixture::Mixed
        ));
        assert!(!header_changed(
            false,
            "mixed.log    6.7 KiB",
            Fixture::Mixed
        ));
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
