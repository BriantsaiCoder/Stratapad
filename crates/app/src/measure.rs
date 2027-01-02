use crate::editor::Command;
use crate::platform::text::Shown;
use crate::ui::Pad;
use slint::{
    ComponentHandle, Model,
    winit_030::{
        CustomApplicationHandler, EventResult, WinitWindowAccessor,
        winit::{
            event::WindowEvent, event_loop::ActiveEventLoop, window::Window, window::WindowId,
        },
    },
};
use std::{
    cell::{Cell, RefCell},
    task::{Poll, Waker},
    time::{Duration, Instant},
};

const COUNT: usize = 300;
const STEP: i32 = 3;

// The M0 executable runs at most one benchmark. A closed output pipe is a
// failed measurement, even if the last frame has already finished drawing.
static OUTPUT_FAILED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

static OPENED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Whether an ordinary run has reported its first page.
pub fn opened() -> bool {
    OPENED.load(std::sync::atomic::Ordering::Relaxed)
}

pub fn benchmark_line(line: std::fmt::Arguments<'_>) {
    use std::{io::Write, sync::atomic::Ordering};
    if !OUTPUT_FAILED.load(Ordering::Acquire) && writeln!(std::io::stderr(), "{line}").is_err() {
        OUTPUT_FAILED.store(true, Ordering::Release);
        let _ = slint::quit_event_loop();
    }
}

/// Hands every line to the thread that writes, or drops it.
struct Lines(std::sync::mpsc::SyncSender<Vec<u8>>);

impl std::io::Write for Lines {
    fn write(&mut self, line: &[u8]) -> std::io::Result<usize> {
        let _ = self.0.try_send(line.into());
        Ok(line.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// Lines that wait for stderr. More than that are dropped.
const QUEUED: usize = 64;

/// Write the events of all threads to stderr. Diagnostics are best effort:
/// neither drawing nor file work may wait for a terminal or a pipe consumer,
/// even during shutdown.
fn diagnostics() {
    let level = std::env::var("STRATAPAD_LOG")
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(tracing::level_filters::LevelFilter::INFO);
    let (tx, rx) = std::sync::mpsc::sync_channel::<Vec<u8>>(QUEUED);
    let sink = tracing_subscriber::fmt()
        .without_time()
        .with_target(false)
        .with_writer(move || Lines(tx.clone()))
        .with_max_level(level)
        .finish();
    // Only tests get here twice, and the first one serves all of them.
    if tracing::subscriber::set_global_default(sink).is_ok() {
        std::thread::spawn(move || {
            use std::io::Write;
            for line in rx {
                let _ = std::io::stderr().write_all(&line);
            }
        });
    }
}

pub fn reporter(probe: bool) -> impl Fn(&'static str, String) + Clone {
    if !probe {
        diagnostics();
    }
    move |stage, line| match stage {
        _ if probe => benchmark_line(format_args!("{line}")),
        "error" => tracing::error!(stage, message = %line),
        _ => tracing::info!(stage, message = %line),
    }
}

#[test]
fn diagnostics_respect_the_configured_level() {
    const CHILD: &str = "STRATAPAD_DIAGNOSTIC_TEST_CHILD";
    if std::env::var_os(CHILD).is_some() {
        let report = reporter(false);
        report("open", "sample-open".into());
        report("error", "sample-failure".into());
        // Saving, reading and drawing happen on other threads.
        let other = std::thread::spawn(|| tracing::warn!("sample-warning"));
        other.join().unwrap();
        std::thread::sleep(Duration::from_millis(500));
        return;
    }
    for (level, visible) in [("info", true), ("warn", false)] {
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "measure::diagnostics_respect_the_configured_level",
                "--nocapture",
            ])
            .env(CHILD, "1")
            .env("STRATAPAD_LOG", level)
            .output()
            .unwrap();
        assert!(output.status.success());
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(stderr.contains("sample-open"), visible, "{stderr}");
        assert!(stderr.contains("sample-failure"), "{stderr}");
        assert!(stderr.contains("sample-warning"), "{stderr}");
    }
}

#[test]
fn ordinary_diagnostics_never_wait_for_stderr() {
    let report = reporter(false);
    let lock = std::io::stderr().lock();
    let (done, finished) = std::sync::mpsc::channel();
    let writer = std::thread::spawn(move || {
        for _ in 0..4 * QUEUED {
            report("open", "sample".into());
        }
        let _ = done.send(());
    });
    let result = finished.recv_timeout(Duration::from_secs(2));
    drop(lock);
    writer.join().unwrap();
    result.expect("diagnostics blocked the caller");
}

// Background text time counts even while it overlaps UI drawing.
fn processing(stages: &[Duration; 11]) -> Duration {
    let [_, prepare, _, read, _, apply, _, draw, _, paint, _] = *stages;
    prepare + read + apply + draw + paint
}

type Observer = Box<dyn FnMut(Event)>;
#[derive(Clone, Copy)]
enum Event {
    Drawn(Instant, Instant),
    Painted(Option<Shown>),
}

struct Frames;

// The software renderer has no rendering notifier. Dispatching the redraw here
// brackets all UI drawing, including its synchronous copy to the window.
impl CustomApplicationHandler for Frames {
    fn window_event(
        &mut self,
        event_loop: &ActiveEventLoop,
        _: WindowId,
        _: Option<&Window>,
        window: Option<&slint::Window>,
        event: &WindowEvent,
    ) -> EventResult {
        let (WindowEvent::RedrawRequested, Some(window)) = (event, window) else {
            return EventResult::Propagate;
        };
        let before = Instant::now();
        // Whoever waits for this goes on after the event.
        started();
        if window
            .dispatch_winit_window_event(event_loop, event)
            .is_err()
        {
            // Let Slint retry and report the persistent error itself.
            return EventResult::Propagate;
        }
        observe(Event::Drawn(before, Instant::now()));
        EventResult::PreventDefault
    }
}

pub fn select_backend() -> Result<(), slint::PlatformError> {
    slint::BackendSelector::new()
        .with_winit_custom_application_handler(Frames)
        .select()
}

fn observe(event: Event) {
    // The observer may post events but never draws, so it cannot reenter.
    OBSERVER.with_borrow_mut(|slot| {
        if let Some(observer) = slot {
            observer(event);
        }
    });
}

/// UI-thread notice of a presented page. None means Slint draws the rows now.
pub fn painted(shown: Option<Shown>) {
    observe(Event::Painted(shown));
}

/// The window has been drawn once, or there is nothing to wait for.
pub fn started() {
    if !STARTED.replace(true)
        && let Some(waiting) = WAITING.take()
    {
        waiting.wake();
    }
}

/// The first drawing of the window costs the most by far, because every letter
/// of its controls is new. What comes after this is never a part of it.
pub async fn first_drawing() {
    std::future::poll_fn(|context| {
        if STARTED.get() {
            return Poll::Ready(());
        }
        WAITING.set(Some(context.waker().clone()));
        Poll::Pending
    })
    .await;
}

#[test]
fn nothing_is_opened_before_the_window_was_drawn() {
    let mut context = std::task::Context::from_waker(Waker::noop());
    let mut waiting = std::pin::pin!(first_drawing());
    assert!(waiting.as_mut().poll(&mut context).is_pending());
    started();
    assert!(waiting.as_mut().poll(&mut context).is_ready());
}

thread_local! {
    static STARTED: Cell<bool> = const {Cell::new(false)};
    static WAITING: Cell<Option<Waker>> = const {Cell::new(None)};
    static OBSERVER: RefCell<Option<Observer>> = const {RefCell::new(None)};
    static TIMING: Cell<Option<[Instant;6]>> = const {Cell::new(None)};
    static RESULT: Cell<Result<(), &'static str>> = const {Cell::new(Err("incomplete scroll run"))};
}

// Only UI-thread callbacks access this slot. Coalesced requests never reach it.
pub fn update(times: [Instant; 6]) {
    TIMING.set(Some(times));
}
pub fn result() -> Result<(), &'static str> {
    if OUTPUT_FAILED.load(std::sync::atomic::Ordering::Acquire) {
        return Err("benchmark output failed");
    }
    RESULT.get()
}

fn refresh_rate(win: &Window) -> Option<u32> {
    win.current_monitor()?
        .refresh_rate_millihertz()
        .filter(|hz| *hz != 0)
}

pub fn select_monitor(ui: &Pad) {
    // The first display query takes tens of milliseconds on Windows. Only the
    // benchmark needs it, so pay for it before the first page, not after.
    ui.window().with_winit_window(refresh_rate);
    let Some(hz) = std::env::var("STRATAPAD_BENCH_HZ")
        .ok()
        .and_then(|s| s.parse::<u32>().ok())
    else {
        return;
    };
    ui.window().with_winit_window(|w| {
        if let Some(m) = w.available_monitors().find(|m| {
            m.refresh_rate_millihertz()
                .is_some_and(|rate| rate.abs_diff(hz.saturating_mul(1000)) < 1000)
        }) {
            let p = m.position();
            w.set_outer_position(slint::winit_030::winit::dpi::PhysicalPosition::new(
                p.x + 96,
                p.y + 96,
            ));
        } else {
            benchmark_line(format_args!("requested display unavailable: {hz} Hz"));
        }
    });
}

/// Typing at places spread over the document, with the pauses of a fast typist.
/// Every place gets some characters and loses half of them again.
struct Typing {
    place: usize,
    key: usize,
    /// The steps that a page has answered.
    samples: Vec<[Duration; 11]>,
}

const PLACES: usize = 10;
const TYPED: usize = 20;
const KEYS: usize = 30;
// Steps for the window. Others are the line to go to.
const ALLOW: i32 = 0;
const INSERT: i32 = -1;
const ERASE: i32 = -2;

pub fn keystroke(step: i32) -> Command {
    match step {
        ALLOW => Command::Allow(true),
        INSERT => Command::Insert("~".into()),
        ERASE => Command::Erase {
            forward: false,
            word: false,
        },
        line => Command::Point {
            line: line as u64,
            column: 0,
            select: false,
        },
    }
}

impl Typing {
    /// Check the page that answers the last step and give the next one.
    fn next(&mut self, w: &Pad, sample: [Duration; 11]) -> Result<Option<i32>, &'static str> {
        if !w.get_editable() {
            return Ok(Some(ALLOW));
        }
        if self.key > 0 {
            self.samples.push(sample);
            let (lines, row) = (w.get_lines(), w.get_caret_row() + w.get_first());
            let text = lines.row_data(row as usize % lines.row_count().max(1));
            let shown = text.map_or(0, |s| s.chars().take_while(|c| *c == '~').count());
            if shown != self.key.min(2 * TYPED - self.key) {
                return Err("the page does not show what was typed");
            }
        }
        if self.key == KEYS || self.place == 0 {
            if self.place == PLACES {
                return Ok(None);
            }
            // The total is in the status bar, because the window needs no more.
            let mut digits = w.get_progress().to_string();
            digits.retain(|c| c.is_ascii_digit());
            let total: usize = digits.parse().map_err(|_| "no line total")?;
            self.place += 1;
            self.key = 0;
            let line = (total * self.place / (PLACES + 1)).max(1);
            return i32::try_from(line).map(Some).map_err(|_| "too many lines");
        }
        self.key += 1;
        Ok(Some(if self.key > TYPED { ERASE } else { INSERT }))
    }

    fn report(&self) -> Result<(), &'static str> {
        let limit = Duration::from_millis(16);
        // From the key to the finished drawing, with every wait in between.
        let delay = |s: &[Duration; 11]| s[8];
        let count = self.samples.len();
        let over: Vec<_> = self.samples.iter().map(delay).enumerate().collect();
        let over: Vec<_> = over.iter().filter(|(_, d)| *d >= limit).collect();
        benchmark_line(format_args!("keys={count} delay_ge16ms={}", over.len()));
        for (i, d) in &over {
            let (place, key) = (i / KEYS + 1, i % KEYS + 1);
            benchmark_line(format_args!(
                "slow place={place} key={key} delay_ms={:.3} stages_ms={:?}",
                d.as_secs_f64() * 1000.,
                self.samples[*i].map(|d| (d.as_secs_f64() * 1e6).round() / 1e3)
            ));
        }
        for (i, name) in [
            (8, "delay"),
            (3, "read"),
            (5, "ui"),
            (7, "draw"),
            (9, "paint"),
        ] {
            let mut v: Vec<_> = self.samples.iter().map(|s| s[i]).collect();
            v.sort_unstable();
            let ms = |p: usize| v[(count * p).div_ceil(100) - 1].as_secs_f64() * 1000.;
            benchmark_line(format_args!(
                "{name} p50/p95/p99/max_ms={:.3}/{:.3}/{:.3}/{:.3}",
                ms(50),
                ms(95),
                ms(99),
                ms(100)
            ));
        }
        if over.is_empty() {
            Ok(())
        } else {
            Err("typing delay >= 16 ms")
        }
    }
}

fn finish(result: Result<(), &'static str>) {
    RESULT.set(result);
    if let Err(e) = slint::quit_event_loop() {
        benchmark_line(format_args!("{e}"));
    }
}

// Keep complete intervals alongside the work budget. A returned present call
// still cannot tell us which frames reached the display.
pub fn attach(
    ui: &Pad,
    start: Instant,
    probe: bool,
    typing: bool,
    report: impl Fn(&'static str, String) + 'static,
) {
    let handle = ui.as_weak();
    let mut last = None;
    let mut samples = Vec::new();
    let mut rate = None;
    let mut extra_draws = 0;
    let mut held = None;
    let mut paint: Option<Shown> = None;
    // A synchronous write between the first two pages would stall the scroll.
    let mut notes = Vec::new();
    let mut typing = typing.then(|| Typing {
        place: 0,
        key: 0,
        samples: Vec::new(),
    });
    OBSERVER.set(Some(Box::new(move |event| {
        let Some(w) = handle.upgrade() else {
            return;
        };
        match event {
            Event::Drawn(before, now) => {
                let times = TIMING.take();
                #[cfg(feature = "perf-trace")]
                crate::perf::observe(&w, start, times, before, now);
                match times {
                    Some(times) => held = Some((times, before, now)),
                    None if probe && last.is_some() => extra_draws += 1,
                    None => {}
                }
            }
            Event::Painted(shown) => paint = shown,
        }
        // A page is complete once both the controls and its rows are out.
        let Some((times, before, drawn)) = held else {
            return;
        };
        let ink = paint.filter(|p| p.sent == Some(times[1]));
        if w.get_painted() && ink.is_none() && (probe || last.is_none()) {
            return;
        }
        held = None;
        let now = ink.map_or(drawn, |p| p.end.max(drawn));
        if probe {
            let current = w
                .window()
                .with_winit_window(|win| {
                    if last.is_none() {
                        let size = win.inner_size();
                        notes.push(format!(
                            "native_scale={} viewport_px={}x{}",
                            win.scale_factor(),
                            size.width,
                            size.height
                        ));
                    }
                    refresh_rate(win)
                })
                .flatten();
            if last.is_none() {
                rate = current;
                notes.push(format!("current_mHz={rate:?}"));
            } else {
                rate = stable_rate(rate, current);
            }
        }
        if last.is_none() {
            let line = format!(
                "first_content_ms={:.3} scale={} rows={} cols={}",
                now.duration_since(start).as_secs_f64() * 1000.,
                w.window().scale_factor(),
                w.get_rows(),
                w.get_cols()
            );
            if probe {
                notes.push(line);
            } else {
                report("first_content", line);
                OPENED.store(true, std::sync::atomic::Ordering::Relaxed);
            }
        }
        if !probe {
            last = Some(now);
            return;
        }
        let [entered, sent, started, finished, arrived, ready] = times;
        if let Some(typing) = &mut typing {
            last = Some(now);
            let sample = [
                Duration::ZERO,
                sent - entered,
                started - sent,
                finished - started,
                arrived - finished,
                ready - arrived,
                before - ready,
                drawn - before,
                now - entered,
                ink.map_or(Duration::ZERO, |p| p.end - p.begin),
                ink.map_or(Duration::ZERO, |p| p.begin - p.queued),
            ];
            for line in notes.drain(..) {
                benchmark_line(format_args!("{line}"));
            }
            match typing.next(&w, sample) {
                Ok(Some(step)) => {
                    // Uneven pauses, so that keys do not follow the display's rhythm.
                    let pause = 40 + (typing.samples.len() as u64 * 7) % 17;
                    let handle = handle.clone();
                    slint::Timer::single_shot(Duration::from_millis(pause), move || {
                        if let Some(w) = handle.upgrade() {
                            w.invoke_benchmark_step(step);
                        }
                    });
                }
                Ok(None) => finish(typing.report()),
                Err(e) => {
                    benchmark_line(format_args!("{e}"));
                    finish(Err(e));
                }
            }
            return;
        }
        if let Some(prev) = last {
            samples.push([
                entered - prev,
                sent - entered,
                started - sent,
                finished - started,
                arrived - finished,
                ready - arrived,
                before - ready,
                drawn - before,
                now - prev,
                ink.map_or(Duration::ZERO, |p| p.end - p.begin),
                ink.map_or(Duration::ZERO, |p| p.begin - p.queued),
            ]);
        } else {
            samples.reserve(COUNT);
        }
        last = Some(now);
        let expected = 1 + samples.len() * STEP as usize;
        let actual = w
            .get_lines()
            .row_data(w.get_first() as usize)
            .and_then(|s| s.get(..9)?.parse::<usize>().ok());
        if actual != Some(expected) || samples.len() == COUNT {
            for line in notes.drain(..) {
                benchmark_line(format_args!("{line}"));
            }
        }
        if actual != Some(expected) {
            benchmark_line(format_args!(
                "invalid scroll sample: expected={expected} actual={actual:?}"
            ));
            return finish(Err("unexpected viewport during measurement"));
        }
        if samples.len() == COUNT {
            let limit = Duration::from_millis(16);
            let over = samples
                .iter()
                .filter(|row| processing(row) >= limit)
                .count();
            let old = samples.iter().filter(|row| row[8] >= limit).count();
            benchmark_line(format_args!(
                "frames={COUNT} first_row={expected} ge16ms={old} work_ge16ms={over}"
            ));
            benchmark_line(format_args!("extra_redraws={extra_draws}"));
            if let Some(mhz) = rate {
                let gaps = samples.iter().map(|row| missed_cycles(row[8], mhz));
                let long = gaps.clone().filter(|n| *n > 0).count();
                let missed = gaps.sum::<u64>();
                benchmark_line(format_args!(
                    "long_intervals={long} estimated_missed_cycles={missed}"
                ));
            } else {
                benchmark_line(format_args!(
                    "cycle_estimate=unavailable reason=unknown_or_changed_refresh_rate"
                ));
            }
            for (i, name) in [
                "dispatch",
                "prepare",
                "wake",
                "read",
                "delivery",
                "ui",
                "wait",
                "draw",
                "total",
                "paint",
                "paint_queue",
                "work",
                "request_to_draw",
            ]
            .iter()
            .enumerate()
            {
                let mut v = samples
                    .iter()
                    .map(|s| match *name {
                        "work" => processing(s),
                        "request_to_draw" => s[8] - s[0],
                        _ => s[i],
                    })
                    .collect::<Vec<_>>();
                v.sort_unstable();
                if matches!(*name, "prepare" | "ui" | "draw") {
                    let count = v.iter().filter(|&&d| d > Duration::from_millis(2)).count();
                    benchmark_line(format_args!("{name}_gt2ms={count}"));
                }
                let ms = |i: usize| v[i].as_secs_f64() * 1000.;
                benchmark_line(format_args!(
                    "{name} p50/p95/p99/max_ms={:.3}/{:.3}/{:.3}/{:.3}",
                    ms(149),
                    ms(284),
                    ms(296),
                    ms(299)
                ));
            }
            finish(if over == 0 {
                Ok(())
            } else {
                Err("M0 frame processing >= 16 ms")
            });
        } else if let Err(e) = handle.upgrade_in_event_loop(|ui| ui.invoke_benchmark_step(STEP)) {
            benchmark_line(format_args!("{e}"));
            finish(Err("scroll dispatch failed"));
        }
    })));
}

fn stable_rate(previous: Option<u32>, current: Option<u32>) -> Option<u32> {
    previous.filter(|&rate| current == Some(rate))
}

#[test]
fn a_rate_change_or_unknown_sample_invalidates_the_whole_run() {
    let rate = Some(60_000);
    assert_eq!(stable_rate(rate, rate), rate);
    for other in [None, Some(120_000)] {
        let invalid = stable_rate(rate, other);
        assert_eq!(invalid, None);
        assert_eq!(stable_rate(invalid, rate), None);
    }
}

// Nearest refresh cycle, with half-cycle tolerance for callback jitter.
fn missed_cycles(interval: Duration, mhz: u32) -> u64 {
    let cycles = (interval.as_secs_f64() * f64::from(mhz) / 1000.).round() as u64;
    cycles.saturating_sub(1)
}

#[test]
fn gaps_follow_the_display_rate() {
    let interval = Duration::from_micros(16667);
    assert_eq!(missed_cycles(interval, 60000), 0);
    assert_eq!(missed_cycles(interval, 120000), 1);
    assert_eq!(missed_cycles(Duration::from_millis(50), 60000), 2);
}

#[test]
fn processing_excludes_scheduling_but_counts_all_work() {
    let stages = [4, 1, 2, 3, 2, 1, 10, 2, 25, 4, 1].map(Duration::from_millis);
    assert_eq!(processing(&stages), Duration::from_millis(11));
    let slow = [0, 1, 0, 3, 0, 1, 0, 2, 16, 9, 0].map(Duration::from_millis);
    assert_eq!(processing(&slow), Duration::from_millis(16));
}
