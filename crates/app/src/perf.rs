//! Opt-in, bounded capture for tools/perf/windows-perf.ps1. No document text or paths.
use crate::ui::Pad;
use slint::{ComponentHandle, Model, winit_030::WinitWindowAccessor};
use std::{cell::RefCell, io::Write, time::Instant};

const LIMIT: usize = 4096;
type Frame = (u64, [u128; 8]);

type Prefetch = (u128, u128, &'static str);
static PREFETCH: std::sync::Mutex<Vec<Prefetch>> = std::sync::Mutex::new(Vec::new());

pub fn prefetch(start: Instant, sent: Instant, before: Instant, status: &'static str) {
    let elapsed = before.elapsed().as_nanos();
    let mut log = PREFETCH.lock().expect("prefetch diagnostics");
    if log.len() <= LIMIT {
        log.push(((sent - start).as_nanos(), elapsed, status));
    }
}

static PAINT: std::sync::Mutex<(bool, Vec<[u128; 6]>)> = std::sync::Mutex::new((false, Vec::new()));

pub fn paint(start: Instant, shown: Option<&crate::platform::text::Shown>) {
    let mut log = PAINT.lock().expect("paint diagnostics");
    let Some(s) = shown else {
        log.0 = true;
        return;
    };
    let Some(sent) = s.sent else { return };
    if log.1.len() <= LIMIT {
        let at = |t: Instant| t.saturating_duration_since(start).as_nanos();
        log.1.push([
            at(sent),
            at(s.queued),
            at(s.begin),
            at(s.end),
            s.drawn as u128,
            s.present.into(),
        ]);
    }
}

/// A page seen on a display refresh. The clock was read `later` refreshes after
/// that one, `age` nanoseconds before `at`.
#[allow(dead_code, reason = "only the Windows text surface reports it")]
pub struct Displayed {
    pub present: u32,
    pub refresh: u32,
    pub later: u32,
    pub at: Instant,
    pub age: i64,
}
static DISPLAYED: std::sync::Mutex<Vec<Displayed>> = std::sync::Mutex::new(Vec::new());

#[allow(dead_code, reason = "only the Windows text surface reports it")]
pub fn displayed(page: Displayed) {
    let mut log = DISPLAYED.lock().expect("display diagnostics");
    if log.len() <= LIMIT && log.last().is_none_or(|last| last.present != page.present) {
        log.push(page);
    }
}

#[derive(Default)]
struct Trace {
    first_draw: Option<u128>,
    monitor: Option<(u32, u32, u32, f32)>,
    frames: Vec<Frame>,
    /// UI draws that did not carry a new page, including the first one.
    redraws: Vec<[u128; 2]>,
    invalid: bool,
}

thread_local! {
    static TRACE: RefCell<Trace> = RefCell::default();
}

pub fn observe(
    ui: &Pad,
    start: Instant,
    times: Option<[Instant; 6]>,
    before: Instant,
    now: Instant,
) {
    TRACE.with_borrow_mut(|trace| {
        let opened = trace.first_draw.is_some();
        trace.first_draw.get_or_insert((now - start).as_nanos());
        if times.is_none() {
            if trace.redraws.len() == LIMIT {
                trace.invalid = true;
            } else {
                trace
                    .redraws
                    .push([before, now].map(|t| (t - start).as_nanos()));
            }
            if opened {
                return;
            }
        }
        let monitor = ui
            .window()
            .with_winit_window(|w| {
                let size = w.inner_size();
                let hz = w.current_monitor()?.refresh_rate_millihertz()?;
                Some((size.width, size.height, hz, w.scale_factor() as f32))
            })
            .flatten();
        if !trace.frames.is_empty() && trace.monitor != monitor {
            trace.invalid = true;
        }
        trace.monitor = monitor;
        let Some([entered, sent, read, done, arrived, ready]) = times else {
            return;
        };
        if trace.frames.len() == LIMIT {
            trace.invalid = true;
            return;
        }
        let top = ui
            .get_numbers()
            .row_data(ui.get_first() as usize)
            .and_then(|s| s.parse().ok())
            .unwrap_or(0);
        let ticks = [entered, sent, read, done, arrived, ready, before, now]
            .map(|t| t.saturating_duration_since(start).as_nanos());
        trace.invalid |= top == 0 || !ticks.is_sorted();
        trace.frames.push((top, ticks));
    });
}

pub fn flush(start: Instant) -> std::io::Result<()> {
    let mut trace = TRACE.take();
    let mut out = std::io::BufWriter::new(std::io::stderr().lock());
    let mut log = PREFETCH.lock().expect("prefetch diagnostics");
    trace.invalid |= log.len() > LIMIT;
    let count = log.len();
    for (sent, elapsed, status) in log.drain(..) {
        writeln!(out, "prefetch {sent} {elapsed} {status}")?;
    }
    let mut paint = PAINT.lock().expect("paint diagnostics");
    trace.invalid |= paint.1.len() > LIMIT;
    let painted = paint.1.len();
    for entry in paint.1.drain(..) {
        write!(out, "paint")?;
        for value in entry {
            write!(out, " {value}")?;
        }
        writeln!(out)?;
    }
    for [before, now] in &trace.redraws {
        writeln!(out, "redraw {before} {now}")?;
    }
    let mut displayed = DISPLAYED.lock().expect("display diagnostics");
    trace.invalid |= displayed.len() > LIMIT;
    let seen = displayed.len();
    for page in displayed.drain(..) {
        let ns = page.at.saturating_duration_since(start).as_nanos() as i64 - page.age;
        let (present, refresh, later) = (page.present, page.refresh, page.later);
        writeln!(out, "displayed {present} {refresh} {} {later}", ns.max(0))?;
    }
    let (w, h, mhz, scale) = trace.monitor.unwrap_or_default();
    writeln!(
        out,
        "trace3 {} {w} {h} {mhz} {scale} {} {count} {painted} {} {} {seen}",
        trace.first_draw.unwrap_or(0),
        trace.invalid as u8,
        trace.redraws.len(),
        paint.0 as u8
    )?;
    for (top, ticks) in trace.frames {
        write!(out, "frame {top}")?;
        for tick in ticks {
            write!(out, " {tick}")?;
        }
        writeln!(out)?;
    }
    writeln!(out, "trace_end")?;
    out.flush()
}
