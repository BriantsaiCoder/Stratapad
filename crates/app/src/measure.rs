use crate::ui::Pad;
use slint::{ComponentHandle, Model, RenderingState, winit_030::WinitWindowAccessor};
use std::{
    cell::Cell,
    time::{Duration, Instant},
};

const COUNT: usize = 300;
const STEP: i32 = 3;

// The M0 executable runs at most one benchmark. A closed output pipe is a
// failed measurement, even if the last frame has already finished drawing.
static OUTPUT_FAILED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

pub fn benchmark_line(line: std::fmt::Arguments<'_>) {
    use std::{io::Write, sync::atomic::Ordering};
    if !OUTPUT_FAILED.load(Ordering::Acquire) && writeln!(std::io::stderr(), "{line}").is_err() {
        OUTPUT_FAILED.store(true, Ordering::Release);
        let _ = slint::quit_event_loop();
    }
}

// Install only on diagnostic threads. The UI and reader must not inherit a
// synchronous stderr writer for third-party events.
fn diagnostics() -> tracing::subscriber::DefaultGuard {
    let level = std::env::var("STRATAPAD_LOG")
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(tracing::level_filters::LevelFilter::INFO);
    let sink = tracing_subscriber::fmt()
        .without_time()
        .with_target(false)
        .with_writer(std::io::stderr)
        .with_max_level(level)
        .finish();
    tracing::subscriber::set_default(sink)
}

fn diagnostic(stage: &'static str, line: &str) {
    if stage == "error" {
        tracing::error!(stage, message = %line);
    } else {
        tracing::info!(stage, message = %line);
    }
}

pub fn reporter(probe: bool) -> impl Fn(&'static str, String) + Clone {
    // Ordinary diagnostics are best effort. Neither rendering nor file reads
    // may wait for a terminal or a pipe consumer, even during shutdown.
    let queue = (!probe).then(|| {
        let (tx, rx) = std::sync::mpsc::sync_channel::<(&'static str, String)>(4);
        std::thread::spawn(move || {
            let _guard = diagnostics();
            for (stage, line) in rx {
                diagnostic(stage, &line);
            }
        });
        tx
    });
    move |stage, line| {
        if let Some(tx) = &queue {
            let _ = tx.try_send((stage, line));
        } else {
            benchmark_line(format_args!("{line}"));
        }
    }
}

#[test]
fn diagnostics_respect_the_configured_level() {
    const CHILD: &str = "STRATAPAD_DIAGNOSTIC_TEST_CHILD";
    if std::env::var_os(CHILD).is_some() {
        let _guard = diagnostics();
        diagnostic("open", "sample-open");
        diagnostic("error", "sample-failure");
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
    }
}

#[test]
fn ordinary_diagnostics_never_wait_for_stderr() {
    let report = reporter(false);
    let lock = std::io::stderr().lock();
    let (done, finished) = std::sync::mpsc::channel();
    let writer = std::thread::spawn(move || {
        for _ in 0..8 {
            report("open", "sample".into());
        }
        let _ = done.send(());
    });
    let result = finished.recv_timeout(Duration::from_secs(2));
    drop(lock);
    writer.join().unwrap();
    result.expect("diagnostics blocked the caller");
}

fn processing(stages: &[Duration; 9]) -> Duration {
    let [_, prepare, _, read, _, apply, _, draw, _] = *stages;
    prepare + read + apply + draw
}

thread_local! {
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

pub fn select_monitor(ui: &Pad) {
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

fn finish(result: Result<(), &'static str>) {
    RESULT.set(result);
    if let Err(e) = slint::quit_event_loop() {
        benchmark_line(format_args!("{e}"));
    }
}

// Keep complete intervals alongside the work budget. Rendering notifications
// precede presentation and cannot tell us which frames reached the display.
pub fn attach(
    ui: &Pad,
    start: Instant,
    probe: bool,
    report: impl Fn(&'static str, String) + 'static,
) -> Result<(), String> {
    let handle = ui.as_weak();
    let mut before = start;
    let mut last = None;
    let mut samples = Vec::new();
    let mut rate = None;
    let mut extra_draws = 0;
    ui.window()
        .set_rendering_notifier(move |state, _| {
            let now = Instant::now();
            if matches!(state, RenderingState::BeforeRendering) {
                before = now;
                return;
            }
            if !matches!(state, RenderingState::AfterRendering) {
                return;
            }
            let Some(w) = handle.upgrade() else {
                return;
            };
            let times = TIMING.take();
            #[cfg(feature = "perf-trace")]
            crate::perf::observe(&w, start, times, before, now);
            if probe && (last.is_some() || times.is_some()) {
                let current = w
                    .window()
                    .with_winit_window(|win| {
                        if last.is_none() {
                            let size = win.inner_size();
                            benchmark_line(format_args!(
                                "native_scale={} viewport_px={}x{}",
                                win.scale_factor(),
                                size.width,
                                size.height
                            ));
                        }
                        win.current_monitor()
                            .and_then(|m| m.refresh_rate_millihertz())
                    })
                    .flatten()
                    .filter(|hz| *hz != 0);
                if last.is_none() {
                    rate = current;
                    benchmark_line(format_args!("current_mHz={rate:?}"));
                } else {
                    rate = stable_rate(rate, current);
                }
            }
            let Some(times) = times else {
                if probe && last.is_some() {
                    extra_draws += 1;
                }
                return;
            };
            if last.is_none() {
                report(
                    "first_content",
                    format!(
                        "first_content_ms={:.3} scale={} rows={} cols={}",
                        now.duration_since(start).as_secs_f64() * 1000.,
                        w.window().scale_factor(),
                        w.get_rows(),
                        w.get_cols()
                    ),
                );
            }
            if !probe {
                last = Some(now);
                return;
            }
            let [entered, sent, started, finished, arrived, ready] = times;
            if let Some(prev) = last {
                samples.push([
                    entered - prev,
                    sent - entered,
                    started - sent,
                    finished - started,
                    arrived - finished,
                    ready - arrived,
                    before - ready,
                    now - before,
                    now - prev,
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
            } else if let Err(e) = handle.upgrade_in_event_loop(|ui| ui.invoke_benchmark_step(STEP))
            {
                benchmark_line(format_args!("{e}"));
                finish(Err("scroll dispatch failed"));
            }
        })
        .map_err(|e| format!("render notifier: {e:?}"))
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
    let stages = [4, 1, 2, 3, 2, 1, 10, 2, 25].map(Duration::from_millis);
    assert_eq!(processing(&stages), Duration::from_millis(7));
    let slow = [0, 1, 0, 3, 0, 1, 0, 11, 16].map(Duration::from_millis);
    assert_eq!(processing(&slow), Duration::from_millis(16));
}
