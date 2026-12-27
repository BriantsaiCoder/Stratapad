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

#[derive(Default)]
struct Trace {
    first_draw: Option<u128>,
    monitor: Option<(u32, u32, u32, f32)>,
    frames: Vec<Frame>,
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
        if times.is_none() && trace.first_draw.is_some() {
            return;
        }
        trace.first_draw.get_or_insert((now - start).as_nanos());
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

pub fn flush() -> std::io::Result<()> {
    let mut trace = TRACE.take();
    let mut out = std::io::BufWriter::new(std::io::stderr().lock());
    let mut log = PREFETCH.lock().expect("prefetch diagnostics");
    trace.invalid |= log.len() > LIMIT;
    let count = log.len();
    for (sent, elapsed, status) in log.drain(..) {
        writeln!(out, "prefetch {sent} {elapsed} {status}")?;
    }
    let (w, h, mhz, scale) = trace.monitor.unwrap_or_default();
    writeln!(
        out,
        "trace2 {} {w} {h} {mhz} {scale} {} {count}",
        trace.first_draw.unwrap_or(0),
        trace.invalid as u8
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
