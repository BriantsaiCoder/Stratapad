//! Background text surface. A WARP composition swap chain above the Slint
//! window lets document rows be drawn and presented off the UI thread.
use std::{
    sync::{Arc, Mutex, mpsc},
    time::Instant,
};

/// Physical placement in the client area. Font metrics stay logical.
#[derive(Clone, Copy, Default, PartialEq, Debug)]
pub struct Style {
    pub width: u32,
    pub height: u32,
    pub left: u32,
    pub top: u32,
    pub scale: f32,
    pub cell: f32,
    pub control: f32,
    /// Colors are ARGB. The light theme uses translucent ink.
    pub ink: u32,
    pub paper: u32,
    pub gutter: u32,
    pub select: u32,
    pub mark: u32,
    pub found: u32,
    /// Bookmarks.
    pub teal: u32,
    pub visible: bool,
}

#[derive(Clone, Default, PartialEq, Debug)]
pub struct Row {
    pub number: String,
    pub text: String,
    pub look: crate::editor::Look,
}

#[derive(Default)]
pub struct Job {
    pub window: isize,
    #[cfg_attr(not(windows), allow(dead_code, reason = "no text surface"))]
    pub style: Style,
    /// None keeps the rows of the previous page after a style change.
    pub rows: Option<Vec<Row>>,
    pub sent: Option<Instant>,
}

/// One presented page. `drawn` counts rows that were not already rasterized.
#[derive(Clone, Copy)]
pub struct Shown {
    pub sent: Option<Instant>,
    pub queued: Instant,
    pub begin: Instant,
    pub end: Instant,
    #[cfg_attr(not(feature = "perf-trace"), allow(dead_code, reason = "traced"))]
    pub drawn: usize,
    #[cfg_attr(not(feature = "perf-trace"), allow(dead_code, reason = "traced"))]
    pub present: u32,
}

pub struct Painter {
    mailbox: Arc<Mutex<Option<(Job, Instant)>>>,
    thread: Mutex<Option<(mpsc::SyncSender<()>, std::thread::JoinHandle<()>)>>,
}

impl Drop for Painter {
    fn drop(&mut self) {
        self.close();
    }
}

impl Painter {
    /// `shown` reports each presented page, or why the surface gave up for good.
    /// `note` reports a surface that was lost and has to be rebuilt.
    pub fn start(
        shown: impl Fn(Result<Shown, String>) + Send + 'static,
        note: impl Fn(String) + Send + 'static,
    ) -> Option<Self> {
        if !cfg!(windows) || std::env::var_os("STRATAPAD_SLINT_TEXT").is_some() {
            return None;
        }
        let (wake, rx) = mpsc::sync_channel(1);
        let mailbox = Arc::new(Mutex::new(None));
        let inbox = mailbox.clone();
        let thread = std::thread::Builder::new()
            .name("text".into())
            .spawn(move || surface::run(&rx, &inbox, &shown, &note))
            .ok()?;
        Some(Self {
            mailbox,
            thread: Mutex::new(Some((wake, thread))),
        })
    }

    /// Wait for the thread to end. A timer can outlive the window and keep the
    /// painter. At the end of the program it would wait for a thread that
    /// Windows has already ended, and that ends the program with an error.
    pub fn close(&self) {
        let thread = self.thread.lock().ok().and_then(|mut held| held.take());
        if let Some((wake, thread)) = thread {
            drop(wake);
            let _ = thread.join();
        }
    }

    pub fn submit(&self, mut job: Job) {
        // Styles settle before the window exists. The first page carries one.
        if job.window == 0 {
            return;
        }
        let mut queued = Instant::now();
        let mut slot = self.mailbox.lock().expect("text mailbox");
        if let Some((pending, since)) = slot.take() {
            if job.sent.is_none() && pending.sent.is_some() {
                queued = since;
            }
            // A progress update must not hide which request it completes.
            job.rows = job.rows.or(pending.rows);
            job.sent = job.sent.or(pending.sent);
        }
        *slot = Some((job, queued));
        drop(slot);
        if let Some((wake, _)) = &*self.thread.lock().expect("text thread") {
            let _ = wake.try_send(());
        }
    }
}

/// Decide which retained slot shows each wanted row. New rows take slots that
/// the page no longer needs, so scrolling only rasterizes exposed lines.
#[cfg_attr(not(windows), allow(dead_code, reason = "no text surface"))]
fn assign(slots: &mut [Option<Row>], rows: &[Row]) -> Vec<(usize, bool)> {
    let mut used = vec![false; slots.len()];
    let mut plan: Vec<_> = rows
        .iter()
        .map(|row| {
            let at = (0..slots.len()).find(|&i| !used[i] && slots[i].as_ref() == Some(row))?;
            used[at] = true;
            Some((at, false))
        })
        .collect();
    for (row, entry) in rows.iter().zip(&mut plan) {
        if entry.is_none() {
            let at = used.iter().position(|u| !u).expect("one slot per row");
            used[at] = true;
            slots[at] = Some(row.clone());
            *entry = Some((at, true));
        }
    }
    plan.into_iter().flatten().collect()
}

/// Earliest start for a page, in the units of the other clock values. The page
/// takes about a millisecond, so the margin is wider before the blank.
#[cfg_attr(not(windows), allow(dead_code, reason = "no text surface"))]
fn clear_of_blank(now: i64, blank: i64, period: i64, taken: i64) -> i64 {
    let after = period / 8;
    if now < taken + after && taken - now <= period {
        return taken + after;
    }
    let phase = (now - blank).rem_euclid(period);
    if phase < after {
        now + after - phase
    } else if phase > period - period / 3 {
        now + period - phase + after
    } else {
        now
    }
}

#[cfg(not(windows))]
mod surface {
    use super::*;
    pub fn run(
        _: &mpsc::Receiver<()>,
        _: &Mutex<Option<(Job, Instant)>>,
        shown: &impl Fn(std::result::Result<Shown, String>),
        _: &impl Fn(String),
    ) {
        shown(Err("unsupported platform".into()));
    }
}

#[cfg(windows)]
#[allow(
    unsafe_code,
    reason = "Direct2D and DirectComposition have no safe binding"
)]
mod surface {
    use super::*;
    use std::time::Duration;
    use stratapad_core::RunKind;
    use windows::{
        Win32::{
            Foundation::{CloseHandle, HANDLE, HMODULE, HWND, WAIT_OBJECT_0, WAIT_TIMEOUT},
            Graphics::{
                Direct2D::{Common::*, *},
                Direct3D::D3D_DRIVER_TYPE_WARP,
                Direct3D11::*,
                DirectComposition::*,
                DirectWrite::*,
                Dwm::{DWM_TIMING_INFO, DwmGetCompositionTimingInfo},
                Dxgi::{Common::*, *},
            },
            System::{
                Performance::QueryPerformanceCounter,
                Threading::{CreateEventW, WaitForSingleObject},
            },
        },
        core::{HSTRING, Interface, Result, w},
    };

    const ROW: f32 = 24.;
    const TEXT_LEFT: f32 = 96.;
    const GUTTER: f32 = 84.;
    const NUMBER_RIGHT: f32 = 74.;
    const DOT: f32 = 4.;

    /// Wait for a job, or return false once the painter is dropped. A parked
    /// core takes milliseconds to wake while scrolling, so stay awake for two
    /// 60 Hz frames after a page before sleeping.
    fn next(rx: &mpsc::Receiver<()>, page: Option<Instant>, idle: impl Fn()) -> bool {
        while page.is_some_and(|at| at.elapsed() < Duration::from_millis(33)) {
            match rx.try_recv() {
                Err(mpsc::TryRecvError::Empty) => idle(),
                result => return result.is_ok(),
            }
        }
        rx.recv().is_ok()
    }

    fn clock() -> i64 {
        let mut now = 0;
        // SAFETY: The pointer is a live stack slot. The call cannot fail.
        let _ = unsafe { QueryPerformanceCounter(&mut now) };
        now
    }

    /// Performance counter now, at some vertical blank, and per refresh.
    fn refresh() -> Option<(i64, i64, i64)> {
        let mut timing = DWM_TIMING_INFO {
            cbSize: size_of::<DWM_TIMING_INFO>() as u32,
            ..Default::default()
        };
        // SAFETY: The pointer is a live, initialized stack value.
        unsafe { DwmGetCompositionTimingInfo(HWND::default(), &mut timing) }.ok()?;
        let (blank, period) = (timing.qpcVBlank as i64, timing.qpcRefreshPeriod as i64);
        (period > 0).then_some((clock(), blank, period))
    }

    /// The compositor picks up the newest page around each vertical blank. Keep
    /// clear of that moment and let it take the last page first, or an evenly
    /// paced scroll loses pages whenever both happen to coincide.
    fn hold(taken: i64, idle: impl Fn()) {
        let Some((start, blank, period)) = refresh() else {
            return;
        };
        let until = clear_of_blank(start, blank, period, taken);
        while clock() < until {
            idle();
        }
    }

    /// One turn of a short wait. Traced builds use it to watch the display.
    /// It must yield. Windows can leave the UI thread queued behind this one on
    /// a single processor for the whole wait, while the others are parked.
    fn idle(canvas: &Option<Canvas>) {
        std::thread::yield_now();
        let _swap = canvas.as_ref().and_then(|canvas| canvas.swap.as_ref());
        #[cfg(feature = "perf-trace")]
        if let Some(swap) = _swap {
            displayed(swap);
        }
    }

    /// Report the page that the compositor last put on a display refresh.
    #[cfg(feature = "perf-trace")]
    fn displayed(swap: &IDXGISwapChain1) {
        use windows::Win32::System::Performance::QueryPerformanceFrequency;
        let mut stats = DXGI_FRAME_STATISTICS::default();
        let mut hz = 1;
        // SAFETY: Every pointer is a live stack slot and the swap chain is owned.
        unsafe {
            if swap.GetFrameStatistics(&mut stats).is_err() || stats.PresentCount == 0 {
                return;
            }
            let _ = QueryPerformanceFrequency(&mut hz);
        }
        let at = Instant::now();
        crate::perf::displayed(crate::perf::Displayed {
            present: stats.PresentCount,
            refresh: stats.PresentRefreshCount,
            later: stats
                .SyncRefreshCount
                .wrapping_sub(stats.PresentRefreshCount),
            at,
            age: ((clock() - stats.SyncQPCTime) as f64 * 1e9 / hz as f64) as i64,
        });
        while at.elapsed() < Duration::from_micros(200) {
            std::thread::yield_now();
        }
    }

    pub fn run(
        rx: &mpsc::Receiver<()>,
        mailbox: &Mutex<Option<(Job, Instant)>>,
        shown: &impl Fn(std::result::Result<Shown, String>),
        note: &impl Fn(String),
    ) {
        // Loading WARP is independent of the window, so do it while Slint starts.
        let mut device = Device::new();
        let mut rows = Vec::new();
        let mut page = None;
        let mut canvas: Option<Canvas> = None;
        // When the compositor takes the last page, or 0 before the opening one.
        let mut taken = 0;
        while next(rx, page, || idle(&canvas)) {
            // Only pages that answer an input are worth waiting awake for.
            let answers = |(job, _): &(Job, Instant)| job.sent.is_some();
            let paced = mailbox
                .lock()
                .expect("text mailbox")
                .as_ref()
                .is_some_and(answers);
            if taken != 0 && paced {
                hold(taken, || idle(&canvas));
            }
            let Some((job, queued)) = mailbox.lock().expect("text mailbox").take() else {
                continue;
            };
            let begin = Instant::now();
            if let Some(next) = job.rows {
                rows = next;
            }
            let mut attempt = || -> Result<(usize, u32)> {
                let device = device.as_ref().map_err(Clone::clone)?;
                let canvas = match &mut canvas {
                    Some(canvas) => canvas,
                    empty => empty.insert(Canvas::new(device, job.window)?),
                };
                canvas.show(device, &job.style, &rows)
            };
            let result = attempt().or_else(|e| {
                note(format!("text surface lost, rebuilding: {e}"));
                // A removed device invalidates everything. Rebuild it once.
                canvas = None;
                device = Device::new();
                let fresh = device.as_ref().map_err(Clone::clone)?;
                canvas
                    .insert(Canvas::new(fresh, job.window)?)
                    .show(fresh, &job.style, &rows)
            });
            match result {
                Ok((drawn, present)) => {
                    let end = Instant::now();
                    page = job.sent.map(|_| end);
                    // Style and progress updates must not delay the opening page.
                    if (page.is_some() || taken != 0)
                        && let Some((now, blank, period)) = refresh()
                    {
                        taken = now + period - (now - blank).rem_euclid(period);
                    }
                    shown(Ok(Shown {
                        sent: job.sent,
                        queued,
                        begin,
                        end,
                        drawn,
                        present,
                    }));
                }
                Err(e) => {
                    drop(canvas);
                    return shown(Err(format!("text surface: {e}")));
                }
            }
        }
        // The last page can reach the screen after the polling above ended.
        idle(&canvas);
    }

    struct Device {
        d3d: ID3D11Device,
        context: ID3D11DeviceContext,
        dxgi: IDXGIDevice2,
        d2d: ID2D1DeviceContext,
        write: IDWriteFactory,
        done: Done,
    }

    struct Done(HANDLE);
    impl Drop for Done {
        fn drop(&mut self) {
            // SAFETY: This type owns the event handle and closes it once.
            let _ = unsafe { CloseHandle(self.0) };
        }
    }

    impl Device {
        fn new() -> Result<Self> {
            let (mut d3d, mut context) = (None, None);
            // SAFETY: Output slots outlive each call and every returned COM
            // pointer is checked and owned. All use stays on this thread.
            unsafe {
                D3D11CreateDevice(
                    None,
                    D3D_DRIVER_TYPE_WARP,
                    HMODULE::default(),
                    D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                    None,
                    D3D11_SDK_VERSION,
                    Some(&mut d3d),
                    None,
                    Some(&mut context),
                )?;
                let d3d: ID3D11Device = d3d.expect("created D3D11 device");
                let dxgi: IDXGIDevice2 = d3d.cast()?;
                dxgi.SetMaximumFrameLatency(1)?;
                let factory: ID2D1Factory1 =
                    D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)?;
                let d2d = factory
                    .CreateDevice(&dxgi)?
                    .CreateDeviceContext(D2D1_DEVICE_CONTEXT_OPTIONS_NONE)?;
                d2d.SetTextAntialiasMode(D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE);
                Ok(Self {
                    context: context.expect("created D3D11 context"),
                    write: DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)?,
                    done: Done(CreateEventW(None, false, false, None)?),
                    d3d,
                    dxgi,
                    d2d,
                })
            }
        }
    }

    struct Fonts {
        number: IDWriteTextFormat,
        mono: IDWriteTextFormat,
        wide: IDWriteTextFormat,
        control: IDWriteTextFormat,
    }

    struct Canvas {
        composition: IDCompositionDevice,
        _target: IDCompositionTarget,
        root: IDCompositionVisual,
        swap: Option<IDXGISwapChain1>,
        /// Vertical atlas with one strip per visible row.
        atlas: Option<(ID3D11Texture2D, ID2D1Bitmap1)>,
        fonts: Option<Fonts>,
        slots: Vec<Option<Row>>,
        style: Style,
    }

    impl Canvas {
        fn new(device: &Device, window: isize) -> Result<Self> {
            // SAFETY: The handle is only passed here, by value. The window can
            // already be gone, and DirectComposition then returns an error.
            unsafe {
                let composition: IDCompositionDevice = DCompositionCreateDevice(&device.dxgi)?;
                let target = composition.CreateTargetForHwnd(HWND(window as _), true)?;
                let root = composition.CreateVisual()?;
                target.SetRoot(&root)?;
                Ok(Self {
                    composition,
                    _target: target,
                    root,
                    swap: None,
                    atlas: None,
                    fonts: None,
                    slots: Vec::new(),
                    style: Style::default(),
                })
            }
        }

        fn show(&mut self, device: &Device, style: &Style, rows: &[Row]) -> Result<(usize, u32)> {
            let visible = style.visible && style.width > 0 && style.height > 0 && !rows.is_empty();
            if !visible {
                // SAFETY: Clearing content only releases this visual's reference.
                unsafe {
                    self.root.SetContent(None)?;
                    self.composition.Commit()?;
                }
                self.style.visible = false;
                return Ok((0, 0));
            }
            let place = self.style != *style;
            self.prepare(device, style)?;
            let strip = (ROW * style.scale).round() as u32;
            let count = (style.height / strip).max(1) as usize;
            let rows = &rows[..rows.len().min(count)];
            if self.slots.len() < count {
                self.slots.resize(count, None);
            }
            let plan = assign(&mut self.slots, rows);
            let drawn = plan.iter().filter(|(_, new)| *new).count();
            let swap = self.swap.as_ref().expect("prepared swap chain");
            let (atlas, bitmap) = self.atlas.as_ref().expect("prepared atlas");
            // SAFETY: Resources belong to this device and live through the calls.
            // Copy boxes stay inside the atlas and back buffer sizes set above.
            unsafe {
                if drawn > 0 {
                    device.d2d.SetTarget(bitmap);
                    device.d2d.SetDpi(96. * style.scale, 96. * style.scale);
                    device.d2d.BeginDraw();
                    self.draw(device, style, strip, rows, &plan)?;
                    device.d2d.EndDraw(None, None)?;
                    device.d2d.SetTarget(None);
                }
                let back: ID3D11Texture2D = swap.GetBuffer(0)?;
                let mut i = 0;
                while i < count {
                    // Neighbouring strips move as one block.
                    let mut n = 1;
                    let from = plan.get(i).map(|p| p.0);
                    while let Some(at) = from
                        && plan.get(i + n).is_some_and(|p| p.0 == at + n)
                    {
                        n += 1;
                    }
                    // Strip `count` is always blank, below the last text row.
                    let at = from.unwrap_or(count) as u32 * strip;
                    let height = n as u32 * strip;
                    device.context.CopySubresourceRegion(
                        &back,
                        0,
                        0,
                        i as u32 * strip,
                        0,
                        atlas,
                        0,
                        Some(&D3D11_BOX {
                            left: 0,
                            top: at,
                            front: 0,
                            right: style.width,
                            bottom: at + height,
                            back: 1,
                        }),
                    );
                    i += n;
                }
                swap.Present(0, DXGI_PRESENT(0)).ok()?;
                if place {
                    self.root.SetOffsetX2(style.left as f32)?;
                    self.root.SetOffsetY2(style.top as f32)?;
                    self.root.SetClip2(&D2D_RECT_F {
                        left: 0.,
                        top: 0.,
                        right: style.width as f32,
                        bottom: style.height as f32,
                    })?;
                    self.root.SetContent(swap)?;
                    self.composition.Commit()?;
                }
                // WARP executes on its own workers. Wait, so the reported time
                // covers the pixels and not only the submission.
                device.dxgi.EnqueueSetEvent(device.done.0)?;
                match WaitForSingleObject(device.done.0, 2000) {
                    WAIT_OBJECT_0 => {}
                    WAIT_TIMEOUT => return Err(DXGI_ERROR_DEVICE_HUNG.into()),
                    _ => return Err(windows::core::Error::from_thread()),
                }
                Ok((drawn, swap.GetLastPresentCount()?))
            }
        }

        fn prepare(&mut self, device: &Device, style: &Style) -> Result<()> {
            let old = std::mem::replace(&mut self.style, *style);
            if old == *style {
                return Ok(());
            }
            let resized =
                (old.width, old.height, old.scale) != (style.width, style.height, style.scale);
            let look = |s: &Style| {
                (
                    s.ink, s.paper, s.gutter, s.cell, s.control, s.select, s.mark, s.found, s.teal,
                )
            };
            if resized || look(&old) != look(style) {
                self.slots.clear();
            }
            // SAFETY: Descriptors are fully initialized stack values, and the old
            // back buffer references were released at the end of each frame.
            unsafe {
                if self.fonts.is_none() || (old.cell, old.control) != (style.cell, style.control) {
                    let font = |family: &str, size, align| -> Result<IDWriteTextFormat> {
                        let format = device.write.CreateTextFormat(
                            &HSTRING::from(family),
                            None,
                            DWRITE_FONT_WEIGHT_NORMAL,
                            DWRITE_FONT_STYLE_NORMAL,
                            DWRITE_FONT_STRETCH_NORMAL,
                            size,
                            w!("zh-TW"),
                        )?;
                        format.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP)?;
                        format.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER)?;
                        format.SetTextAlignment(align)?;
                        Ok(format)
                    };
                    let left = DWRITE_TEXT_ALIGNMENT_LEADING;
                    self.fonts = Some(Fonts {
                        number: font(super::super::mono(), 14., DWRITE_TEXT_ALIGNMENT_TRAILING)?,
                        mono: font(super::super::mono(), 16., left)?,
                        wide: font(super::super::cjk(), 2. * style.cell, left)?,
                        control: font("Segoe UI Symbol", style.control, left)?,
                    });
                }
                if !resized && self.swap.is_some() {
                    return Ok(());
                }
                let sample = DXGI_SAMPLE_DESC {
                    Count: 1,
                    Quality: 0,
                };
                if let Some(swap) = &self.swap {
                    swap.ResizeBuffers(
                        0,
                        style.width,
                        style.height,
                        DXGI_FORMAT_UNKNOWN,
                        DXGI_SWAP_CHAIN_FLAG(0),
                    )?;
                } else {
                    let factory: IDXGIFactory2 = device.dxgi.GetAdapter()?.GetParent()?;
                    self.swap = Some(factory.CreateSwapChainForComposition(
                        &device.d3d,
                        &DXGI_SWAP_CHAIN_DESC1 {
                            Width: style.width,
                            Height: style.height,
                            Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                            SampleDesc: sample,
                            BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
                            BufferCount: 2,
                            Scaling: DXGI_SCALING_STRETCH,
                            SwapEffect: DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL,
                            AlphaMode: DXGI_ALPHA_MODE_IGNORE,
                            ..Default::default()
                        },
                        None,
                    )?);
                }
                self.atlas = None;
                let strip = (ROW * style.scale).round() as u32;
                let mut texture = None;
                device.d3d.CreateTexture2D(
                    &D3D11_TEXTURE2D_DESC {
                        Width: style.width,
                        Height: (style.height / strip).max(1) * strip + strip,
                        MipLevels: 1,
                        ArraySize: 1,
                        Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                        SampleDesc: sample,
                        Usage: D3D11_USAGE_DEFAULT,
                        BindFlags: D3D11_BIND_RENDER_TARGET.0 as u32,
                        ..Default::default()
                    },
                    None,
                    Some(&mut texture),
                )?;
                let texture: ID3D11Texture2D = texture.expect("created text atlas");
                let bitmap = device.d2d.CreateBitmapFromDxgiSurface(
                    &texture.cast::<IDXGISurface>()?,
                    Some(&D2D1_BITMAP_PROPERTIES1 {
                        pixelFormat: D2D1_PIXEL_FORMAT {
                            format: DXGI_FORMAT_B8G8R8A8_UNORM,
                            alphaMode: D2D1_ALPHA_MODE_IGNORE,
                        },
                        dpiX: 96. * style.scale,
                        dpiY: 96. * style.scale,
                        bitmapOptions: D2D1_BITMAP_OPTIONS_TARGET | D2D1_BITMAP_OPTIONS_CANNOT_DRAW,
                        ..Default::default()
                    }),
                )?;
                self.atlas = Some((texture, bitmap));
            }
            Ok(())
        }

        /// Rasterize new rows into their strips, inside BeginDraw and EndDraw.
        unsafe fn draw(
            &self,
            device: &Device,
            style: &Style,
            strip: u32,
            rows: &[Row],
            plan: &[(usize, bool)],
        ) -> Result<()> {
            let fonts = self.fonts.as_ref().expect("prepared fonts");
            let d2d = &device.d2d;
            let width = style.width as f32 / style.scale;
            let row = strip as f32 / style.scale;
            // SAFETY: Called between BeginDraw and EndDraw on the owning thread.
            // Every slice and rectangle lives until its call returns.
            unsafe {
                let brush = |argb: u32, alpha| d2d.CreateSolidColorBrush(&color(argb, alpha), None);
                let (ink, faint) = (brush(style.ink, 1.)?, brush(style.ink, 0.7)?);
                let (paper, gutter) = (brush(style.paper, 1.)?, brush(style.gutter, 1.)?);
                let (select, mark) = (brush(style.select, 1.)?, brush(style.mark, 1.)?);
                let (found, teal) = (brush(style.found, 1.)?, brush(style.teal, 1.)?);
                let area = |left, right, slot: usize| D2D_RECT_F {
                    left,
                    right,
                    top: slot as f32 * row,
                    bottom: (slot + 1) as f32 * row,
                };
                let blank = |slot| {
                    d2d.FillRectangle(&area(0., width, slot), &paper);
                    d2d.FillRectangle(&area(0., GUTTER, slot), &gutter);
                };
                let count = (style.height / strip).max(1) as usize;
                blank(count);
                for (entry, &(slot, _)) in rows.iter().zip(plan).filter(|(_, (_, new))| *new) {
                    let Row { number, text, look } = entry;
                    d2d.PushAxisAlignedClip(&area(0., width, slot), D2D1_ANTIALIAS_MODE_ALIASED);
                    blank(slot);
                    let column = |at: usize| TEXT_LEFT + style.cell * at as f32;
                    let bar = |left, right, top, bottom, brush| {
                        let mut bar = area(left, right, slot);
                        bar.bottom = bar.top + bottom;
                        bar.top += top;
                        d2d.FillRectangle(&bar, brush);
                    };
                    if look.marked {
                        let mut dot = D2D1_ELLIPSE {
                            radiusX: DOT,
                            radiusY: DOT,
                            ..Default::default()
                        };
                        (dot.point.X, dot.point.Y) = (2. + DOT, (slot as f32 + 0.5) * row);
                        d2d.FillEllipse(&dot, &teal);
                    }
                    if look.changed {
                        bar(GUTTER - 5., GUTTER - 1., 0., row, &mark);
                    }
                    for &(from, to) in &look.found {
                        // A match without any text still has a place.
                        let end = column(to).max(column(from) + 2.);
                        bar(column(from), end, 0., row, &found);
                    }
                    if let Some((from, to)) = look.select {
                        bar(column(from), column(to), 0., row, &select);
                    }
                    let write = |s: &str, format: &IDWriteTextFormat, left, right, brush| {
                        d2d.DrawText(
                            &s.encode_utf16().collect::<Vec<_>>(),
                            format,
                            &area(left, right, slot),
                            brush,
                            D2D1_DRAW_TEXT_OPTIONS_ENABLE_COLOR_FONT,
                            DWRITE_MEASURING_MODE_NATURAL,
                        );
                    };
                    write(number, &fonts.number, 0., NUMBER_RIGHT, &faint);
                    let runs = stratapad_core::display_runs(text);
                    // Neighbors of one kind mean another font steps in.
                    for group in runs.chunk_by(|a, b| a.1 == b.1) {
                        let (origin, kind, run) = group[0];
                        let format = match kind {
                            RunKind::Mono => &fonts.mono,
                            RunKind::Wide => &fonts.wide,
                            RunKind::Control => &fonts.control,
                        };
                        let left = TEXT_LEFT + style.cell * origin as f32;
                        if group.len() == 1 {
                            write(run, format, left, width.max(left), &ink);
                            continue;
                        }
                        let size = ((width - left).max(0.), row);
                        let layout = align(&device.write, format, group, style.cell, size)?;
                        let mut origin = D2D1_ELLIPSE::default().point;
                        (origin.X, origin.Y) = (left, slot as f32 * row);
                        let options = D2D1_DRAW_TEXT_OPTIONS_ENABLE_COLOR_FONT;
                        d2d.DrawTextLayout(origin, &layout, &ink, options);
                    }
                    if let Some((from, to)) = look.underline {
                        bar(column(from), column(to), row - 3., row - 1.5, &ink);
                    }
                    if let Some(at) = look.caret {
                        bar(column(at), column(at) + 2., 2., row - 2., &ink);
                    }
                    d2d.PopAxisAlignedClip();
                }
            }
            Ok(())
        }
    }

    /// Lay out neighboring runs at once and start each at its own column. One
    /// call per glyph would cost several times more.
    fn align(
        write: &IDWriteFactory,
        format: &IDWriteTextFormat,
        runs: &[(usize, RunKind, &str)],
        cell: f32,
        (width, height): (f32, f32),
    ) -> Result<IDWriteTextLayout1> {
        let text: Vec<u16> = runs.iter().flat_map(|r| r.2.encode_utf16()).collect();
        let mut clusters = vec![DWRITE_CLUSTER_METRICS::default(); text.len()];
        let mut count = 0;
        // SAFETY: The text and the metrics buffer outlive the calls that use
        // them, and a layout never has more clusters than UTF-16 units.
        unsafe {
            let layout: IDWriteTextLayout1 = write
                .CreateTextLayout(&text, format, width, height)?
                .cast()?;
            layout.GetClusterMetrics(Some(&mut clusters), &mut count)?;
            let mut starts = runs
                .windows(2)
                .scan(0, |at, pair| {
                    *at += pair[0].2.encode_utf16().count() as u32;
                    Some((*at, pair[1].0))
                })
                .peekable();
            let (mut at, mut origin, mut used) = (0, runs[0].0, 0.);
            let mut same = (0., DWRITE_TEXT_RANGE::default());
            for cluster in &clusters[..count as usize] {
                let range = DWRITE_TEXT_RANGE {
                    startPosition: at,
                    length: cluster.length.into(),
                };
                at += range.length;
                used += cluster.width;
                let mut column = origin;
                while let Some((_, start)) = starts.next_if(|s| s.0 <= at) {
                    column = start;
                }
                if column == origin {
                    continue;
                }
                let gap = cell * (column - origin) as f32 - used;
                (origin, used) = (column, 0.);
                // Equal gaps share a range, so that shaping is not split.
                if gap == same.0 && range.startPosition == same.1.startPosition + same.1.length {
                    same.1.length += range.length;
                } else {
                    layout.SetCharacterSpacing(0., same.0, 0., same.1)?;
                    same = (gap, range);
                }
            }
            layout.SetCharacterSpacing(0., same.0, 0., same.1)?;
            Ok(layout)
        }
    }

    fn color(argb: u32, opacity: f32) -> D2D1_COLOR_F {
        let part = |shift: u32| (argb >> shift & 255) as f32 / 255.;
        D2D1_COLOR_F {
            r: part(16),
            g: part(8),
            b: part(0),
            a: part(24) * opacity,
        }
    }

    #[test]
    fn a_wait_after_a_page_lets_the_ui_thread_run() {
        use windows::Win32::{
            Foundation::FILETIME,
            System::Threading::{GetCurrentThread, GetThreadTimes, SetThreadAffinityMask},
        };
        // Both threads share a processor, as they can while the others are parked.
        fn share() {
            // SAFETY: The pseudo handle always means the calling thread.
            assert_ne!(unsafe { SetThreadAffinityMask(GetCurrentThread(), 1) }, 0);
        }
        // What this thread itself used, whatever other programs do meanwhile.
        fn used() -> u64 {
            let mut t = [FILETIME::default(); 4];
            let [born, gone, kernel, user] = &mut t;
            // SAFETY: Every pointer is a live stack slot.
            unsafe { GetThreadTimes(GetCurrentThread(), born, gone, kernel, user) }.unwrap();
            let [_, _, kernel, user] =
                t.map(|t: FILETIME| u64::from(t.dwHighDateTime) << 32 | u64::from(t.dwLowDateTime));
            kernel + user
        }
        let (page, pages) = mpsc::channel();
        let (wake, rx) = mpsc::channel();
        let text = std::thread::spawn(move || {
            share();
            assert!(!next(&rx, pages.recv().ok(), || idle(&None)));
            used()
        });
        let ui = std::thread::spawn(move || {
            share();
            std::thread::sleep(Duration::from_millis(5));
            // Overlap for many time slices, so that both threads get a turn. They
            // last up to 0.2 s on a server, which also runs these tests.
            let (end, before) = (Instant::now() + Duration::from_millis(1800), used());
            page.send(end).unwrap();
            while Instant::now() < end {}
            drop(wake);
            used() - before
        });
        let (ui, text) = (ui.join().unwrap(), text.join().unwrap());
        // Without a yield, the wait takes a third of the time or more.
        assert!(text * 4 < ui, "wait {text}, ui {ui}");
    }

    #[test]
    fn substituted_glyphs_leave_every_run_at_its_column() {
        // SAFETY: DirectWrite objects are used on this thread only.
        unsafe {
            let write: IDWriteFactory = DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED).unwrap();
            for (text, font, size) in [
                ("🎉🎉中文✅🎉", super::super::cjk(), 17.6),
                ("ab✓✓ｱcदेx→", super::super::mono(), 16.),
            ] {
                let (family, locale) = (HSTRING::from(font), w!("zh-TW"));
                let (weight, slope) = (DWRITE_FONT_WEIGHT_NORMAL, DWRITE_FONT_STYLE_NORMAL);
                let stretch = DWRITE_FONT_STRETCH_NORMAL;
                let format = write
                    .CreateTextFormat(&family, None, weight, slope, stretch, size, locale)
                    .unwrap();
                format
                    .SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP)
                    .unwrap();
                let runs = stratapad_core::display_runs(text);
                assert!(runs.len() > 3 && runs.iter().all(|r| r.1 == runs[0].1));
                let layout = align(&write, &format, &runs, 8.8, (500., 24.)).unwrap();
                let mut at = 0;
                for (column, _, run) in runs {
                    let (mut x, mut y, mut hit) = Default::default();
                    layout
                        .HitTestTextPosition(at, false, &mut x, &mut y, &mut hit)
                        .unwrap();
                    assert!((x - 8.8 * column as f32).abs() < 0.1, "{run} {column} {x}");
                    at += run.encode_utf16().count() as u32;
                }
            }
        }
    }
}

#[test]
fn scrolling_reuses_drawn_rows_and_never_shows_a_stale_slot() {
    let page = |start: usize, len: usize| -> Vec<Row> {
        let row = |i: usize| Row {
            number: i.to_string(),
            text: format!("第{i}行"),
            ..Row::default()
        };
        (start..start + len).map(row).collect()
    };
    let mut slots = vec![None; 25];
    for (start, len, fresh) in [
        (1, 25, 25),
        (4, 25, 3),
        (3, 25, 1),
        (900, 25, 25),
        (900, 12, 0),
    ] {
        let rows = page(start, len);
        let plan = assign(&mut slots, &rows);
        assert_eq!(plan.iter().filter(|(_, new)| *new).count(), fresh);
        let mut seen = std::collections::HashSet::new();
        for (row, (slot, _)) in rows.iter().zip(&plan) {
            assert_eq!(slots[*slot].as_ref(), Some(row));
            assert!(seen.insert(*slot));
        }
    }
    // Identical rows still need one slot each.
    let row = |text: &str| Row {
        text: text.into(),
        ..Row::default()
    };
    let same = vec![row("x"); 3];
    let plan = assign(&mut slots, &same);
    assert_eq!(
        plan.iter()
            .map(|p| p.0)
            .collect::<std::collections::HashSet<_>>()
            .len(),
        3
    );
}

#[test]
fn the_thread_ends_although_something_still_holds_the_painter() {
    let (wake, asleep) = mpsc::sync_channel(1);
    let (done, ended) = mpsc::channel();
    let thread = std::thread::spawn(move || {
        while asleep.recv().is_ok() {}
        done.send(()).unwrap();
    });
    let painter = Arc::new(Painter {
        mailbox: Arc::default(),
        thread: Mutex::new(Some((wake, thread))),
    });
    let held = painter.clone();
    painter.close();
    assert!(ended.try_recv().is_ok());
    // A late page has nowhere to go, and the last one has nothing to wait for.
    held.submit(Job {
        window: 1,
        style: Style::default(),
        rows: None,
        sent: None,
    });
    assert!(held.thread.lock().unwrap().is_none());
}

#[test]
fn a_style_update_keeps_the_page_it_overtakes() {
    let painter = Painter {
        mailbox: Arc::default(),
        thread: Mutex::default(),
    };
    let job = |ink, rows: Option<&str>, sent| Job {
        window: 1,
        style: Style {
            ink,
            ..Style::default()
        },
        rows: rows.map(|s| {
            vec![Row {
                text: s.into(),
                ..Row::default()
            }]
        }),
        sent,
    };
    let sent = Some(Instant::now());
    painter.submit(job(1, Some("page"), sent));
    let queued = painter.mailbox.lock().unwrap().as_ref().unwrap().1;
    std::thread::sleep(std::time::Duration::from_millis(2));
    painter.submit(job(2, None, None));
    {
        let slot = painter.mailbox.lock().unwrap();
        let (kept, since) = slot.as_ref().unwrap();
        assert_eq!((kept.style.ink, kept.sent, *since), (2, sent, queued));
        assert_eq!(kept.rows.as_ref().unwrap()[0].text, "page");
    }
    // A newer page replaces both the rows and the waiting time.
    painter.submit(job(3, Some("next"), Some(Instant::now())));
    let slot = painter.mailbox.lock().unwrap();
    let (kept, since) = slot.as_ref().unwrap();
    assert!(kept.sent > sent && *since > queued);
    assert_eq!(kept.rows.as_ref().unwrap()[0].text, "next");
}

#[test]
fn pages_keep_clear_of_the_blank_and_take_one_refresh_each() {
    // Blanks fall on multiples of 160.
    let start = |now, taken| clear_of_blank(now, 1600, 160, taken);
    assert_eq!(start(1650, 0), 1650);
    assert_eq!(start(1605, 0), 1620);
    assert_eq!(start(1750, 0), 1780);
    // The previous page is still waiting for the blank at 1760.
    assert_eq!(start(1660, 1760), 1780);
    assert_eq!(start(1770, 1760), 1780);
    assert_eq!(start(1790, 1760), 1790);
    // A blank far ahead means that the clock changed. Never wait for it.
    assert_eq!(start(1650, 9000), 1650);
}
