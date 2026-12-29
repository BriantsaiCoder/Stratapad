use notify::{EventKind, RecommendedWatcher, RecursiveMode, Watcher, event::ModifyKind};
use std::{
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc::SyncSender,
    },
};

pub fn seek(fraction: f32, lines: u64, rows: usize) -> u64 {
    let travel = lines.saturating_sub(rows as u64);
    1 + (f64::from(fraction.clamp(0., 1.)) * travel as f64).round() as u64
}

/// Where a page starts. The request, the frame and the page on screen all use
/// it, so a position has one meaning wherever it is kept.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Spot {
    Line(u64),
    /// This many lines above the last full screen.
    End(u64),
    /// A scrollbar position. It becomes a line once the total is known.
    Part(f32),
}

impl Spot {
    /// The first line on screen, if the line total is not needed or known.
    pub fn line(self, lines: Option<u64>, rows: usize) -> Option<u64> {
        let at = |p| lines.map(|n| seek(p, n, rows));
        match self {
            Self::Line(n) => Some(n),
            Self::End(back) => at(1.).map(|last| last.saturating_sub(back).max(1)),
            Self::Part(p) => at(p),
        }
    }
}

struct Watch {
    watcher: Option<RecommendedWatcher>,
    dirty: Arc<AtomicBool>,
    // Events were lost or may concern attributes, so only the file can tell.
    unsure: Arc<AtomicBool>,
}

impl Watch {
    // Watch the parent so a rename followed by recreation stays observable.
    fn new(path: &Path, wake: SyncSender<()>) -> Self {
        let dirty = Arc::new(AtomicBool::new(false));
        let unsure = Arc::new(AtomicBool::new(false));
        let flags = (dirty.clone(), unsure.clone());
        // Another program may report a different letter case for the same file.
        let fold = |p: &Path| p.file_name().map(|n| n.to_string_lossy().to_lowercase());
        let name = fold(path);
        let watcher = notify::recommended_watcher(move |event: notify::Result<notify::Event>| {
            match event {
                Ok(e) if !e.need_rescan() => {
                    if e.kind.is_access()
                        || !e.paths.is_empty() && !e.paths.iter().any(|p| fold(p) == name)
                    {
                        return;
                    }
                    let renamed = matches!(e.kind, EventKind::Modify(ModifyKind::Name(_)));
                    let unsure = e.kind.is_modify() && !renamed;
                    let flag = if unsure { &flags.1 } else { &flags.0 };
                    flag.store(true, Ordering::Release);
                }
                _ => flags.1.store(true, Ordering::Release),
            }
            let _ = wake.try_send(());
        })
        .ok()
        .and_then(|mut w| {
            w.watch(path.parent()?, RecursiveMode::NonRecursive).ok()?;
            Some(w)
        });
        Self {
            watcher,
            dirty,
            unsure,
        }
    }
    fn changed(&self) -> bool {
        self.dirty.swap(false, Ordering::AcqRel)
    }
}

use crate::{
    editor::{Caret, Command, Look, Save},
    leave::Ended,
    platform,
};
use std::{
    io,
    path::PathBuf,
    sync::atomic::AtomicU64,
    thread::JoinHandle,
    time::{Duration, Instant},
};
use stratapad_core::{
    Buffer, Eol, Expected, FileSource, Format, IndexJob, Page, SaveError, Saved, Snapshot, Stamp,
    Viewport,
};

/// A save on its own thread, so that editing goes on.
struct Saving {
    thread: JoinHandle<Result<Saved, SaveError>>,
    snapshot: Arc<Snapshot>,
    cancel: Arc<AtomicBool>,
    progress: Arc<AtomicU64>,
    size: u64,
    path: PathBuf,
    /// The format to return to if the save fails.
    before: Format,
}

pub struct Document {
    path: PathBuf,
    source: Arc<FileSource>,
    watch: Watch,
    wake: SyncSender<()>,
    job: Option<IndexJob>,
    index: Option<Buffer>,
    caret: Caret,
    // Where the caret goes once the text can be edited.
    home: (u64, usize),
    /// A command moved the caret since a page was asked to stay.
    moved: bool,
    // What the reader chose, instead of the default for this file.
    allow: Option<bool>,
    // Lines of a file without an index, counted only when scrolling needs them.
    count: Option<u64>,
    // Every index slot was busy. Try again shortly.
    waiting: bool,
    // The first page stopped at a huge row. Read the rest without being asked.
    partial: bool,
    progress: u64,
    /// The file on disk that the document belongs to.
    stamp: Stamp,
    stale: bool,
    // The document was saved, so the source is no longer the file on disk.
    detached: bool,
    // The file changed while there are unsaved changes.
    conflict: bool,
    /// There is no file under this name any more.
    gone: bool,
    saving: Option<Saving>,
    ended: Option<(Ended, String)>,
    notice: Option<String>,
}

pub struct Frame {
    pub page: Page,
    pub size: String,
    pub mode: &'static str,
    pub encoding: &'static str,
    pub eol: &'static str,
    pub total: Option<u64>,
    pub progress: String,
    pub spot: Spot,
    pub left: usize,
    pub fraction: f32,
    pub indexing: bool,
    pub log: bool,
    pub following: bool,
    pub looks: Vec<Look>,
    /// The line and column of the caret while the text can be edited.
    pub caret: Option<(u64, usize)>,
    pub selected: Option<String>,
    /// Why the text cannot be edited.
    pub locked: Option<&'static str>,
    /// Text can be selected.
    pub ready: bool,
    /// Another program changed the file, but the edits stay open.
    pub conflict: bool,
    pub notice: Option<String>,
}

impl Frame {
    pub fn position(&self, view: Viewport) -> String {
        if let Some((line, column)) = self.caret {
            let selected = self.selected.as_ref().map(|s| format!("{s}   "));
            let selected = selected.unwrap_or_default();
            return format!("{selected}行 {line}   欄 {}", column + 1);
        }
        let top = match self.spot {
            Spot::End(0) => return "檔尾".into(),
            Spot::End(n) => return format!("檔尾前 {n} 行"),
            Spot::Line(n) => n,
            Spot::Part(_) => 1,
        };
        if self.page.columns > view.width && self.page.rows.len() <= 1 {
            let progress = 100. * self.left as f64 / (self.page.columns - view.width) as f64;
            return format!("行 {top}   欄 {}   水平 {progress:.1}%", self.left + 1);
        }
        if self.total.is_none() {
            return format!("行 {top}   欄 {}", self.left + 1);
        }
        format!(
            "行 {top}   欄 {}    {:.1}%",
            self.left + 1,
            self.fraction * 100.
        )
    }
}

impl Document {
    pub fn open(path: &Path, label: Option<&str>, wake: SyncSender<()>) -> io::Result<Self> {
        let watch = Watch::new(path, wake.clone());
        let modified = path.metadata()?.modified().ok();
        let source = match label {
            Some(label) => FileSource::open_as(path, label)?,
            None => FileSource::open(path)?,
        };
        // A busy log grows before its first page is read.
        source.allow_growth(true);
        Ok(Self {
            path: path.into(),
            stamp: Stamp {
                bytes: source.bytes(),
                modified,
            },
            source,
            watch,
            wake,
            caret: Caret::default(),
            home: (1, 0),
            moved: false,
            allow: None,
            detached: false,
            conflict: false,
            gone: false,
            saving: None,
            ended: None,
            notice: None,
            job: None,
            index: None,
            count: None,
            waiting: false,
            partial: false,
            progress: 0,
            stale: false,
        })
    }

    pub fn interval(&self, follow: bool) -> Duration {
        if self.job.is_some() || self.waiting || self.partial || self.saving.is_some() {
            Duration::from_millis(50)
        } else if follow {
            Duration::from_millis(350)
        } else if self.watch.watcher.is_none() {
            Duration::from_secs(2)
        } else {
            Duration::from_secs(30)
        }
    }

    pub fn changed(&mut self, check: bool) -> bool {
        if self.saving.is_some() {
            // The save compares the file itself and is about to replace it.
            return false;
        }
        let replaced = self.watch.changed();
        let check = self.watch.unsure.swap(false, Ordering::AcqRel) || check;
        let (mut differs, mut gone) = (false, false);
        if check || replaced {
            let meta = self.path.metadata();
            gone = matches!(&meta, Err(e) if e.kind() == io::ErrorKind::NotFound);
            differs = !meta.is_ok_and(|meta| Stamp::new(&meta) == self.stamp);
        }
        // The lock of an edited document keeps its text readable, whatever
        // happens to the file. It may be the only copy, or have a redo.
        if self.index.as_ref().is_some_and(Buffer::locks) {
            if gone && !self.gone {
                let kept = "檔案已不在原處，內容只剩這裡。請儲存後依提示處理，或另存新檔。";
                self.notice = Some(kept.into());
            } else if differs && !gone && (self.gone || !self.conflict) {
                let kept = if self.index.as_ref().is_some_and(Buffer::dirty) {
                    "檔案已在外部變更。未存修改仍保留，儲存時會先詢問是否覆寫。"
                } else {
                    "檔案已在外部變更，這裡仍是先前的內容。可重新載入，或儲存後選擇覆寫。"
                };
                self.notice = Some(kept.into());
            } else if (check || replaced) && self.conflict && !differs {
                self.notice = Some("檔案已回到原處。".into());
            }
            if check || replaced {
                (self.conflict, self.gone) = (differs, gone);
            }
            return false;
        }
        // Replacing the file is also how a save ends.
        if differs || replaced && !self.detached {
            self.stale = true;
            self.job = None;
            self.waiting = false;
            self.partial = false;
        }
        self.stale
    }

    /// Leaving would lose text: it was edited, or its file is gone.
    pub fn dirty(&self) -> bool {
        self.gone || self.index.as_ref().is_some_and(Buffer::dirty)
    }

    /// The text is not simply that of the file any more, or the file is locked
    /// against the program that writes it, even after everything was undone.
    pub fn detached(&self) -> bool {
        self.detached || self.index.as_ref().is_some_and(Buffer::locks)
    }

    pub fn saving(&self) -> bool {
        self.saving.is_some()
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn encoding(&self) -> &'static str {
        let index = self.index.as_ref().map(|b| b.format.encoding);
        index.unwrap_or(self.source.encoding()).name()
    }

    /// The caret position, for the next time this file is opened.
    pub fn home(&self) -> (u64, usize) {
        if self.index.is_some() {
            self.caret.at
        } else {
            self.home
        }
    }

    pub fn set_home(&mut self, home: (u64, usize)) {
        self.home = home;
    }

    /// Why the text cannot be edited, or None if it can.
    pub fn locked(&self, follow: bool) -> Option<&'static str> {
        if self.source.binary() {
            Some("二進位檔")
        } else if follow {
            Some("跟隨檔尾中")
        } else if self.index.is_none() {
            Some("索引未完成")
        } else if self.allow == Some(true) {
            None
        } else if self.allow == Some(false) {
            Some("已設為唯讀")
        } else if self.source.protected() {
            Some("唯讀屬性")
        } else if self.source.guarded() {
            Some("大檔保護")
        } else {
            None
        }
    }

    /// Editing a small file must not have to wait for a second try, so give
    /// its index the moment that it needs.
    fn await_index(&mut self) -> io::Result<()> {
        if self.index.is_some() || self.source.binary() || self.source.bytes() >= 4 << 20 {
            return Ok(());
        }
        if self.job.is_none() {
            self.start_index()?;
        }
        // `advance` does nothing while a message waits for its page.
        let told = self.notice.take();
        let mut done = Ok(true);
        let start = Instant::now();
        while done.is_ok()
            && (self.job.is_some() || self.waiting)
            && start.elapsed() < Duration::from_secs(2)
        {
            if self.job.as_ref().is_none_or(IndexJob::is_finished) {
                done = self.advance();
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        self.notice = told;
        done.map(drop)
    }

    pub fn run(&mut self, commands: Vec<Command>, follow: bool) -> io::Result<()> {
        if commands.is_empty() {
            return Ok(());
        }
        if !follow {
            self.await_index()?;
        }
        for command in commands {
            match command {
                Command::Allow(_) if self.source.binary() => {
                    self.notice = Some("二進位檔只能閱讀，無法編輯。".into());
                }
                Command::Allow(on) => self.allow = Some(on),
                Command::Save(save) => self.save(save),
                Command::StopSaving => self.stop_saving(),
                command => {
                    let locked = self.locked(follow);
                    if command.edits()
                        && let Some(why) = locked
                    {
                        self.notice = Some(refusal(why));
                        continue;
                    }
                    let Some(buffer) = self.index.as_mut() else {
                        if let Command::Point { line, column, .. }
                        | Command::Word { line, column } = command
                        {
                            self.home = (line, column);
                        }
                        continue;
                    };
                    self.moved |= command.reveals();
                    match self.caret.run(buffer, command) {
                        Ok(note) => {
                            if let Some(note) = note {
                                self.notice = Some(note.into());
                            }
                        }
                        Err(e) => self.notice = Some(platform::edit_error(&e).into()),
                    }
                }
            }
        }
        if let Some(buffer) = self.index.as_mut() {
            self.caret.settle(buffer)?;
        }
        Ok(())
    }

    fn save(&mut self, save: Save) {
        if self.saving.is_some() {
            self.notice = Some("正在儲存，完成後再試一次。".into());
            return;
        }
        if save == Save::default() && !self.dirty() && !self.conflict {
            self.ended = Some((Ended::Saved, String::new()));
            return;
        }
        let Some(buffer) = self.index.as_mut() else {
            let why = self.locked(false).unwrap_or_default();
            self.ended = Some((Ended::Failed, format!("{why}，目前無法儲存。")));
            return;
        };
        let path = save.path.clone().unwrap_or_else(|| self.path.clone());
        let before = buffer.format;
        if save.utf8 {
            buffer.format = before.to_utf8();
        }
        let size = buffer.len();
        let snapshot = Arc::new(buffer.snapshot());
        let expected = match (save.overwrite, &save.path) {
            (true, _) => Expected::Any,
            // A name that was free when it was picked may be taken by now.
            (false, Some(_)) => Expected::Free,
            (false, None) => Expected::Same(self.stamp.clone()),
        };
        let (cancel, progress) = <(Arc<AtomicBool>, Arc<AtomicU64>)>::default();
        let thread = std::thread::spawn({
            let (snapshot, path) = (snapshot.clone(), path.clone());
            let (cancel, progress) = (cancel.clone(), progress.clone());
            let wake = self.wake.clone();
            move || {
                let result = snapshot.save(&path, &expected, &cancel, &progress);
                let _ = wake.try_send(());
                result
            }
        });
        self.saving = Some(Saving {
            thread,
            snapshot,
            cancel,
            progress,
            size,
            path,
            before,
        });
    }

    pub fn stop_saving(&self) {
        if let Some(saving) = &self.saving {
            saving.cancel.store(true, Ordering::Relaxed);
        }
    }

    /// How the last save ended, once.
    pub fn take_ended(&mut self) -> Option<(Ended, String)> {
        self.ended.take()
    }

    fn finish_saving(&mut self, saving: Saving) {
        let result = saving.thread.join().unwrap_or_else(|_| {
            Err(SaveError::Io(io::Error::other(
                "the save stopped unexpectedly",
            )))
        });
        let Some(buffer) = self.index.as_mut() else {
            return;
        };
        self.ended = Some(match result {
            Ok(saved) => {
                if let Some(left) = &saved.left {
                    self.notice = Some(leftover(left, saved.foreign));
                }
                buffer.saved(&saving.snapshot);
                self.stamp = saved.stamp;
                self.detached = true;
                (self.conflict, self.gone) = (false, false);
                if saving.path != self.path {
                    self.watch = Watch::new(&saving.path, self.wake.clone());
                    self.path = saving.path;
                }
                self.turn_over();
                (Ended::Saved, String::new())
            }
            Err(e) => {
                buffer.format = saving.before;
                trouble(&e, saving.cancel.load(Ordering::Relaxed))
            }
        });
    }

    /// Nothing protects the first file from other programs without an edit, so
    /// go on with its copy. If that cannot be read, the first one has to do.
    fn turn_over(&mut self) {
        if self.index.as_ref().is_some_and(Buffer::locks) {
            return;
        }
        let copy = Self::open(&self.path, Some(self.encoding()), self.wake.clone());
        if let Ok(mut copy) = copy {
            copy.home = self.caret.at;
            copy.allow = self.allow;
            copy.notice = self.notice.take();
            *self = copy;
        }
    }

    fn start_index(&mut self) -> io::Result<()> {
        match self.source.start_index() {
            Ok(job) => self.job = Some(job),
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => {}
            Err(e) => return Err(e),
        }
        self.waiting = self.job.is_none();
        Ok(())
    }

    pub fn advance(&mut self) -> io::Result<bool> {
        if let Some(saving) = self.saving.take_if(|s| s.thread.is_finished()) {
            self.finish_saving(saving);
            return Ok(true);
        }
        // A message needs a page that brings it.
        if self.saving.is_some() || self.notice.is_some() {
            return Ok(true);
        }
        if self.waiting {
            self.start_index()?;
        }
        if self.partial {
            return Ok(true);
        }
        let Some(job) = self.job.as_ref() else {
            return Ok(false);
        };
        if job.is_finished() {
            match self.job.take().unwrap().finish(&self.source) {
                Ok(index) => {
                    let mut buffer = Buffer::new(index)?;
                    self.caret.place(&mut buffer, self.home)?;
                    self.index = Some(buffer);
                }
                Err(_) if self.source.binary() => {}
                Err(e) => return Err(e),
            }
            return Ok(true);
        }
        if let Ok(n) = job.progress.try_recv() {
            self.progress = n;
            return Ok(true);
        }
        Ok(false)
    }

    pub fn prefetch(&mut self, cancel: &AtomicBool) -> Option<&'static str> {
        let told = [&self.watch.dirty, &self.watch.unsure];
        if self.stale
            || told.iter().any(|flag| flag.load(Ordering::Acquire))
            || cancel.load(Ordering::Relaxed)
        {
            return None;
        }
        self.index.as_mut()?.prefetch(cancel)
    }

    /// Settle where the page starts and read it. Nothing else moves the view.
    /// Returns the page and the line count if known.
    fn locate(
        &mut self,
        view: &mut Viewport,
        spot: &mut Spot,
        follow: bool,
        paused: bool,
        cancel: &AtomicBool,
    ) -> io::Result<(Page, Option<u64>)> {
        let src = &self.source;
        let mut lines = self.index.as_ref().map(Buffer::lines).or(self.count);
        // On rotation the previous line may not exist in the new file. Keep
        // reading from EOF until the new index can number the final screen.
        let tail = follow || lines.is_none() && matches!(spot, Spot::End(_));
        if !tail && src.binary() && lines.is_none() && matches!(spot, Spot::Part(p) if *p > 0.) {
            // No index will ever resolve a scrollbar position in a binary file.
            lines = Some(src.count_lines(cancel)?);
        }
        // No index is coming that would complete a page cut by a huge row.
        let settled = self.index.is_none() && (paused || src.binary());
        let partial = std::mem::take(&mut self.partial);
        // Each pass learns the line count or lowers `left`, so this ends.
        loop {
            if !tail && let Some(n) = lines {
                let last = seek(1., n, view.rows);
                *spot = Spot::Line(spot.line(lines, view.rows).map_or(1, |top| top.min(last)));
            }
            view.top = spot.line(None, view.rows).unwrap_or(1);
            if paused && matches!(spot, Spot::Part(_)) {
                // No index will come to resolve it, so tell what is shown.
                *spot = Spot::Line(view.top);
            }
            let page = if tail {
                let back = match *spot {
                    Spot::End(back) => back,
                    _ => 0,
                };
                src.tail(self.index.as_ref().map(|b| &b.index), *view, back, cancel)
                    .map(|(page, distance)| {
                        *spot = Spot::End(distance);
                        page
                    })
            } else if settled && (view.top > 1 || lines.is_some() || partial) {
                src.full_page(*view, lines, cancel)
            } else if !src.binary()
                && let Some(buffer) = self.index.as_mut()
            {
                buffer.visible(*view, cancel)
            } else {
                // Show the first page at once and complete it right after.
                src.page(self.index.as_ref().map(|b| &b.index), *view, cancel)
            };
            let ended = match &page {
                Ok(page) => settled && page.rows.len() < view.rows,
                Err(e) => e.kind() == io::ErrorKind::InvalidInput,
            };
            // Only the line count tells where the last full screen starts.
            if ended && lines.is_none() && !tail && view.top > 1 {
                lines = Some(src.count_lines(cancel)?);
                continue;
            }
            let page = page?;
            let left = view.left.min(page.columns.saturating_sub(view.width));
            if left == view.left {
                self.partial = settled && page.cut;
                return Ok((page, lines));
            }
            view.left = left;
        }
    }

    pub fn frame(
        &mut self,
        mut view: Viewport,
        mut spot: Spot,
        follow: bool,
        paused: bool,
        reveal: bool,
        cancel: &AtomicBool,
    ) -> io::Result<Frame> {
        let src = &self.source;
        if follow {
            src.allow_growth(true);
        }
        // A replacement can be binary even when its predecessor was a text log.
        let stop_follow = follow && src.binary();
        if stop_follow {
            spot = Spot::Line(1);
            view.left = 0;
        }
        let follow = follow && !stop_follow;
        if follow {
            spot = Spot::End(0);
        }
        if paused || follow {
            self.job = None;
            self.waiting = false;
        }
        self.moved &= reveal;
        if self.moved
            && !follow
            && let Some(buffer) = &self.index
            && let Some(top) = spot.line(Some(buffer.lines()), view.rows)
        {
            view.top = top;
            self.caret.reveal(&mut view);
            spot = Spot::Line(view.top);
        }
        let (page, lines) = self.locate(&mut view, &mut spot, follow, paused, cancel)?;
        let src = &self.source;
        // From here on the reader is told when the file changes.
        src.allow_growth(follow);
        if self.index.is_none() {
            self.count = lines;
        }
        if !follow
            && !paused
            && !src.binary()
            && self.index.is_none()
            && self.job.is_none()
            && !cancel.load(Ordering::Relaxed)
        {
            self.start_index()?;
        }
        let src = &self.source;
        let index = self.index.as_ref();
        // A cancelled text index stays absent, so the reader can rebuild it.
        let total = lines.filter(|_| index.is_some() || src.binary());
        let progress = if let Some(saving) = &self.saving {
            let done = saving.progress.load(Ordering::Relaxed).min(saving.size);
            format!("儲存中 {}%", done * 100 / saving.size.max(1))
        } else if stop_follow {
            "已停止跟隨 · 二進位檔".into()
        } else if follow {
            "跟隨中".into()
        } else if src.binary() {
            "未建文字索引".into()
        } else if let Some(lines) = total {
            format!("共 {lines} 行")
        } else if paused {
            "索引已取消".into()
        } else {
            format!(
                "建立索引 {}%",
                self.progress.saturating_mul(100) / src.bytes().max(1)
            )
        };
        let fraction = match spot {
            Spot::End(_) => 1.,
            Spot::Part(p) => p,
            // The scrollbar stays put while only the count is known.
            Spot::Line(top) => lines.map_or(0., |n| {
                (top - 1) as f32 / n.saturating_sub(view.rows as u64).max(1) as f32
            }),
        };
        let bytes = if self.detached {
            self.stamp.bytes
        } else {
            src.bytes()
        };
        let size = if bytes < 1024 {
            format!("{bytes} B")
        } else if bytes < 1024 * 1024 {
            format!("{:.1} KiB", bytes as f64 / 1024.)
        } else {
            format!("{:.1} MiB", bytes as f64 / 1048576.)
        };
        let eol = match index.and_then(|b| b.index.eol).or(src.first_eol) {
            Some(Eol::Lf) => "LF",
            Some(Eol::CrLf) => "CRLF",
            Some(Eol::Cr) => "CR",
            None => "無換行",
        };
        let encoding = index
            .map(|b| b.format.encoding)
            .or(page.encoding)
            .unwrap_or(src.encoding());
        let locked = self.locked(follow);
        let top = spot.line(None, 0).filter(|_| index.is_some());
        let looks = page.rows.iter().zip(0..).map(|(text, i)| match top {
            Some(top) => Look {
                changed: page.changed.get(i as usize) == Some(&true),
                ..self.caret.look(top + i, text, view, locked.is_none())
            },
            None => Look::default(),
        });
        let looks = looks.collect();
        let selected = index.and_then(|_| self.caret.selected());
        Ok(Frame {
            looks,
            caret: (locked.is_none() || selected.is_some()).then_some(self.caret.at),
            selected,
            conflict: self.conflict,
            locked,
            ready: index.is_some() && !follow,
            notice: self.notice.take(),
            page,
            spot,
            left: view.left,
            total,
            progress,
            size,
            fraction,
            eol,
            mode: if src.binary() {
                "二進位"
            } else if src.is_large() {
                "大檔"
            } else {
                "文字"
            },
            encoding: encoding.name(),
            log: follow || (src.is_log() && !src.binary()),
            following: follow,
            indexing: self.job.is_some() || self.waiting,
        })
    }
}

impl Drop for Document {
    fn drop(&mut self) {
        // Nobody waits for the result any more.
        self.stop_saving();
    }
}

fn refusal(why: &str) -> String {
    match why {
        "二進位檔" => "二進位檔只能閱讀，無法編輯。".into(),
        "跟隨檔尾中" => "跟隨檔尾時無法編輯。請先停止跟隨。".into(),
        "索引未完成" => "行索引完成後才能編輯。".into(),
        why => format!("目前為唯讀（{why}）。若要修改，請選「編輯 → 允許編輯」。"),
    }
}

/// Tell where a version is that the save left next to the file.
fn leftover(path: &Path, foreign: bool) -> String {
    let path = path.display();
    if foreign {
        format!("已儲存。其他程式剛好也改了檔案，該版本保留在「{path}」。")
    } else {
        format!("已儲存，但舊版無法移除，仍留在「{path}」。")
    }
}

/// Tell why a save failed in the words of the reader.
fn trouble(error: &SaveError, cancelled: bool) -> (Ended, String) {
    match error {
        SaveError::Moved { kept, source } => (
            Ended::Failed,
            format!(
                "原檔內容完整，但目前改名為「{}」。{}",
                kept.display(),
                platform::save_error(source)
            ),
        ),
        _ if cancelled => (Ended::Cancelled, String::new()),
        SaveError::Changed => (Ended::Changed, String::new()),
        SaveError::Unlinked => (
            Ended::Failed,
            "這個檔名是符號連結，找不到它指向的檔案。請確認磁碟或資料夾仍在後重試，或另存新檔。"
                .into(),
        ),
        SaveError::Unencodable {
            line,
            character,
            encoding,
        } => (
            Ended::Unencodable,
            format!("第 {line} 行的「{character}」無法以 {encoding} 儲存。"),
        ),
        SaveError::Damaged { line, encoding } => (
            Ended::Damaged,
            format!("第 {line} 行有無法以 {encoding} 解讀的資料，轉換編碼會遺失內容。"),
        ),
        SaveError::Joined { line } => (
            Ended::Damaged,
            format!(
                "第 {line} 行有不完整的字元（顯示為 �），儲存後會和後面的文字合成別的字。請先刪除它再儲存。"
            ),
        ),
        SaveError::Io(e) => (Ended::Failed, platform::save_error(e).into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs, io::Write, time::Duration};

    #[test]
    fn scrollbar_tracks_last_full_screen_and_short_files() {
        for (lines, rows, travel) in [(100, 25, 75u64), (1, 25, 0), (16_554_721, 20, 16_554_701)] {
            assert_eq!(seek(0., lines, rows), 1);
            assert_eq!(seek(1., lines, rows), travel + 1);
            assert_eq!(seek(0.5, lines, rows), 1 + travel.div_ceil(2));
        }
    }

    #[test]
    fn final_horizontal_screen_reports_its_own_position() {
        let path = std::env::temp_dir().join(format!("stratapad-line-{}.log", std::process::id()));
        fs::File::create_new(&path)
            .unwrap()
            .write_all(&[b'A'; 100])
            .unwrap();
        let (tx, _) = std::sync::mpsc::sync_channel(1);
        let mut doc = Document::open(&path, None, tx).unwrap();
        let view = Viewport {
            top: 1,
            left: 90,
            rows: 10,
            width: 10,
        };
        let flag = AtomicBool::new(false);
        let end = doc
            .frame(view, Spot::Line(1), false, false, false, &flag)
            .unwrap();
        assert_eq!(end.position(view), "行 1   欄 91   水平 100.0%");
        assert_eq!(end.fraction, 0.);
        let paused = doc
            .frame(view, Spot::Line(1), false, true, false, &flag)
            .unwrap();
        assert!(!paused.indexing);
        assert_eq!(paused.page.rows, ["AAAAAAAAAA"]);
        // Without an index the scrollbar returns to the page that is shown.
        let stuck = doc
            .frame(view, Spot::Part(0.5), false, true, false, &flag)
            .unwrap();
        assert_eq!((stuck.spot, stuck.fraction), (Spot::Line(1), 0.));
        drop(doc);
        fs::remove_file(path).unwrap();
    }

    #[test]
    fn watcher_observes_append_and_replace_and_releases_file() {
        let dir = std::env::temp_dir().join(format!("stratapad-watch-{}", std::process::id()));
        fs::create_dir(&dir).unwrap();
        let path = dir.join("測試.log");
        fs::write(&path, b"header").unwrap();
        let (tx, rx) = std::sync::mpsc::sync_channel(1);
        // The same file under another letter case, as a shell may pass it.
        let watch = Watch::new(&dir.join("測試.LOG"), tx);
        assert!(watch.watcher.is_some());
        let seen = |flag: &AtomicBool| {
            (0..30).any(|_| {
                let _ = rx.recv_timeout(Duration::from_millis(100));
                flag.swap(false, Ordering::AcqRel)
            })
        };
        let mut f = fs::OpenOptions::new().append(true).open(&path).unwrap();
        f.write_all(b"\nfirst").unwrap();
        drop(f);
        assert!(seen(&watch.unsure) && !watch.changed());
        // Attributes change without the content.
        let normal = fs::metadata(&path).unwrap().permissions();
        let mut locked = normal.clone();
        locked.set_readonly(true);
        fs::set_permissions(&path, locked).unwrap();
        assert!(seen(&watch.unsure) && !watch.changed());
        fs::set_permissions(&path, normal).unwrap();
        let old = dir.join("old");
        fs::rename(&path, &old).unwrap();
        fs::write(&path, b"after rotation").unwrap();
        assert!(seen(&watch.dirty));
        drop(watch);
        fs::remove_file(path).unwrap();
        fs::remove_file(old).unwrap();
        fs::remove_dir(dir).unwrap();
    }

    #[test]
    fn binary_rotation_stops_follow_and_shows_the_first_page() {
        let path =
            std::env::temp_dir().join(format!("stratapad-binary-{}.log", std::process::id()));
        fs::File::create_new(&path)
            .unwrap()
            .write_all(b"a\0b\nsecond\nthird")
            .unwrap();
        let (tx, _) = std::sync::mpsc::sync_channel(1);
        let mut doc = Document::open(&path, None, tx).unwrap();
        let view = Viewport {
            top: 1,
            rows: 2,
            width: 20,
            left: 0,
        };
        let cancel = AtomicBool::new(false);
        let frame = doc
            .frame(view, Spot::Line(800_000), true, false, false, &cancel)
            .unwrap();
        assert_eq!(frame.mode, "二進位");
        assert!(!frame.log && !frame.following && !frame.indexing);
        assert_eq!(frame.spot, Spot::Line(1));
        assert_eq!(frame.page.rows, ["a␀b", "second"]);
        assert!(frame.progress.contains("停止跟隨"));
        drop(doc);
        fs::remove_file(path).unwrap();
    }

    #[test]
    fn a_busy_index_keeps_the_page_and_retries() {
        let path = std::env::temp_dir().join(format!("stratapad-busy-{}.log", std::process::id()));
        fs::write(&path, b"one\ntwo").unwrap();
        let (tx, _) = std::sync::mpsc::sync_channel(1);
        let mut doc = Document::open(&path, None, tx).unwrap();
        let view = Viewport {
            top: 1,
            rows: 2,
            width: 20,
            left: 0,
        };
        let busy = loop {
            if let Ok(job) = doc.source.start_index() {
                break job;
            }
            std::thread::yield_now();
        };
        let cancel = AtomicBool::new(false);
        let page = doc
            .frame(view, Spot::Line(1), false, false, false, &cancel)
            .unwrap();
        assert_eq!(page.page.rows, ["one", "two"]);
        assert!(page.indexing);
        drop(busy);
        indexed(&mut doc);
        drop(doc);
        fs::remove_file(path).unwrap();
    }

    #[test]
    fn unindexed_scrolling_stops_at_the_last_full_screen() {
        let path = std::env::temp_dir().join(format!("stratapad-end-{}.log", std::process::id()));
        let cancel = AtomicBool::new(false);
        let view = Viewport {
            top: 1,
            rows: 3,
            width: 20,
            left: 0,
        };
        for (first, paused) in [("a\0", false), ("a", true)] {
            let body = (2..=10).fold(first.to_owned(), |s, n| format!("{s}\n{n}"));
            fs::write(&path, body).unwrap();
            let (tx, _) = std::sync::mpsc::sync_channel(1);
            let mut doc = Document::open(&path, None, tx).unwrap();
            for top in [9, 11, 800_000] {
                let end = doc
                    .frame(view, Spot::Line(top), false, paused, false, &cancel)
                    .unwrap();
                assert_eq!((end.spot, end.page.rows), (Spot::Line(8), rows(8..=10)));
            }
            let near = doc
                .frame(view, Spot::Line(6), false, paused, false, &cancel)
                .unwrap();
            assert_eq!((near.spot, near.page.rows), (Spot::Line(6), rows(6..=8)));
        }
        let (tx, _) = std::sync::mpsc::sync_channel(1);
        fs::write(&path, "a\0\n2\n3\n4\n5\n6\n7\n8\n9\n10").unwrap();
        let mut doc = Document::open(&path, None, tx).unwrap();
        let mid = doc
            .frame(view, Spot::Part(0.5), false, false, false, &cancel)
            .unwrap();
        assert_eq!((mid.spot, mid.page.rows), (Spot::Line(5), rows(5..=7)));
        assert_eq!(mid.total, Some(10));
        assert_eq!(mid.progress, "未建文字索引");
        drop(doc);
        fs::remove_file(path).unwrap();
    }

    #[test]
    fn rows_below_a_huge_row_stay_reachable() {
        let path = std::env::temp_dir().join(format!("stratapad-huge-{}.log", std::process::id()));
        let cancel = AtomicBool::new(false);
        let view = Viewport {
            top: 1,
            rows: 20,
            width: 20,
            left: 0,
        };
        for (huge, paused) in [("\0".repeat(2 << 20), false), ("x".repeat(300_000), true)] {
            let body: Vec<_> = (1..=40)
                .map(|n| match n {
                    5 | 25 => huge.clone(),
                    n => n.to_string(),
                })
                .collect();
            fs::write(&path, body.join("\n")).unwrap();
            let (tx, _) = std::sync::mpsc::sync_channel(1);
            let mut doc = Document::open(&path, None, tx).unwrap();
            let show = |doc: &mut Document, top| {
                let f = doc
                    .frame(view, Spot::Line(top), false, paused, false, &cancel)
                    .unwrap();
                (f.spot, f.page.rows.len(), f.page.rows.last().cloned())
            };
            // The first page appears without reading past the huge row, and
            // the rest follows without any input.
            assert_eq!(show(&mut doc, 1).1, 5);
            assert!(doc.advance().unwrap());
            assert_eq!(show(&mut doc, 1), (Spot::Line(1), 20, Some("20".into())));
            assert!(!doc.advance().unwrap());
            for top in [21, 31, 800_000, 21] {
                assert_eq!(
                    show(&mut doc, top),
                    (Spot::Line(21), 20, Some("40".into())),
                    "{top}"
                );
            }
            // Nothing completes the page of a file that changed meanwhile.
            let (tx, _) = std::sync::mpsc::sync_channel(1);
            let mut doc = Document::open(&path, None, tx).unwrap();
            assert_eq!(show(&mut doc, 1).1, 5);
            assert!(doc.interval(false) < Duration::from_millis(100));
            fs::write(&path, "new").unwrap();
            assert!(doc.changed(true));
            assert!(doc.interval(false) > Duration::from_secs(1));
        }
        fs::remove_file(path).unwrap();
    }

    #[test]
    fn following_decodes_late_legacy_text_and_survives_appends() {
        let path = std::env::temp_dir().join(format!("stratapad-late-{}.log", std::process::id()));
        let cancel = AtomicBool::new(false);
        let view = Viewport {
            top: 1,
            rows: 2,
            width: 20,
            left: 0,
        };
        // The sampled start is plain ASCII. The text is 測試站 and 晶圓 in Big5.
        let mut data = b"INFO ok\n".repeat(20_000);
        data.extend(b"\xb4\xfa\xb8\xd5\xaf\xb8\n\xb4\xb9\xb6\xea");
        fs::write(&path, &data).unwrap();
        let (tx, _) = std::sync::mpsc::sync_channel(1);
        let mut doc = Document::open(&path, None, tx).unwrap();
        let expected = (vec!["測試站".to_owned(), "晶圓".to_owned()], "Big5");
        let tail = doc
            .frame(view, Spot::Line(1), true, false, false, &cancel)
            .unwrap();
        assert_eq!((tail.page.rows, tail.encoding), expected);
        // Cancelled indexing leaves the same guess to each page.
        let page = doc
            .frame(view, Spot::Line(20_001), false, true, false, &cancel)
            .unwrap();
        assert_eq!((page.page.rows, page.encoding), expected);
        // The writer never waits for the reader.
        fs::OpenOptions::new()
            .append(true)
            .open(&path)
            .unwrap()
            .write_all(b"\nmore")
            .unwrap();
        let tail = doc
            .frame(view, Spot::Line(1), true, false, false, &cancel)
            .unwrap();
        assert_eq!((tail.page.rows, tail.encoding), expected);
        doc.frame(view, Spot::Line(1), false, true, false, &cancel)
            .unwrap();
        let strict = doc.frame(view, Spot::Line(1), false, true, false, &cancel);
        assert_eq!(strict.err().unwrap().kind(), io::ErrorKind::InvalidData);
        fs::write(&path, b"short").unwrap();
        let short = doc.frame(view, Spot::Line(1), true, false, false, &cancel);
        assert_eq!(short.err().unwrap().kind(), io::ErrorKind::InvalidData);
        drop(doc);
        fs::remove_file(path).unwrap();
    }

    #[test]
    fn a_file_that_keeps_growing_still_opens() {
        let path = std::env::temp_dir().join(format!("stratapad-busy2-{}.log", std::process::id()));
        fs::write(&path, "one\ntwo").unwrap();
        let (tx, _) = std::sync::mpsc::sync_channel(1);
        let mut doc = Document::open(&path, None, tx).unwrap();
        fs::write(&path, "one\ntwo\nthree").unwrap();
        let view = Viewport {
            top: 1,
            rows: 3,
            width: 20,
            left: 0,
        };
        let cancel = AtomicBool::new(false);
        let first = doc
            .frame(view, Spot::Line(1), false, true, false, &cancel)
            .unwrap();
        assert_eq!(first.page.rows, ["one", "two"]);
        let next = doc.frame(view, Spot::Line(1), false, true, false, &cancel);
        assert_eq!(next.err().unwrap().kind(), io::ErrorKind::InvalidData);
        drop(doc);
        fs::remove_file(path).unwrap();
    }

    #[test]
    fn lost_events_check_the_file_before_calling_it_changed() {
        let path = std::env::temp_dir().join(format!("stratapad-lost-{}.log", std::process::id()));
        fs::write(&path, "one").unwrap();
        let (tx, _) = std::sync::mpsc::sync_channel(1);
        let mut doc = Document::open(&path, None, tx).unwrap();
        doc.watch.dirty.store(false, Ordering::Release);
        doc.watch.unsure.store(true, Ordering::Release);
        assert!(!doc.changed(false));
        fs::write(&path, "one more").unwrap();
        doc.watch.dirty.store(false, Ordering::Release);
        doc.watch.unsure.store(true, Ordering::Release);
        assert!(doc.changed(false));
        drop(doc);
        fs::remove_file(path).unwrap();
    }

    #[test]
    fn distance_from_the_end_stops_at_the_first_line() {
        let path = std::env::temp_dir().join(format!("stratapad-back-{}.log", std::process::id()));
        fs::write(&path, "1\n2\n3\n4\n5").unwrap();
        let (tx, _) = std::sync::mpsc::sync_channel(1);
        let mut doc = Document::open(&path, None, tx).unwrap();
        doc.count = Some(5);
        let view = Viewport {
            top: 1,
            rows: 3,
            width: 20,
            left: 0,
        };
        let cancel = AtomicBool::new(false);
        let first = doc
            .frame(view, Spot::End(500), false, true, false, &cancel)
            .unwrap();
        assert_eq!(first.spot, Spot::Line(1));
        drop(doc);
        fs::remove_file(path).unwrap();
    }

    fn rows(lines: std::ops::RangeInclusive<u32>) -> Vec<String> {
        lines.map(|n| n.to_string()).collect()
    }

    #[test]
    fn stopping_follow_after_rotation_keeps_the_new_tail_until_indexed() {
        let path = std::env::temp_dir().join(format!("stratapad-short-{}.log", std::process::id()));
        fs::File::create_new(&path)
            .unwrap()
            .write_all(b"first\nsecond\nthird")
            .unwrap();
        let (tx, _) = std::sync::mpsc::sync_channel(1);
        let mut doc = Document::open(&path, None, tx).unwrap();
        let view = Viewport {
            top: 1,
            rows: 2,
            width: 20,
            left: 0,
        };
        let cancel = AtomicBool::new(false);
        let tail = doc
            .frame(view, Spot::Line(800_000), true, false, false, &cancel)
            .unwrap();
        assert_eq!(tail.page.rows, ["second", "third"]);
        let preview = doc
            .frame(view, Spot::End(0), false, false, false, &cancel)
            .unwrap();
        assert_eq!(preview.page.rows, tail.page.rows);
        assert!(preview.indexing);
        assert_eq!(preview.position(view), "檔尾");
        assert_eq!(preview.spot, Spot::End(0));
        assert_eq!(preview.fraction, 1.);
        let up = doc
            .frame(view, Spot::End(9), false, false, false, &cancel)
            .unwrap();
        assert_eq!(up.page.rows, ["first", "second"]);
        let up_rows = up.page.rows.clone();
        assert_eq!(
            (up.spot, up.position(view)),
            (Spot::End(1), "檔尾前 1 行".into())
        );
        indexed(&mut doc);
        let indexed = doc
            .frame(view, Spot::End(0), false, false, false, &cancel)
            .unwrap();
        assert_eq!(indexed.page.rows, tail.page.rows);
        assert_eq!(indexed.spot, Spot::Line(2));
        assert_eq!(indexed.total, Some(3));
        let up = doc
            .frame(view, Spot::End(1), false, false, false, &cancel)
            .unwrap();
        assert_eq!((up.spot, up.page.rows), (Spot::Line(1), up_rows));
        drop(doc);
        fs::remove_file(path).unwrap();
    }

    #[test]
    fn reading_preserves_position_and_follow_opens_fresh_snapshot() {
        let path =
            std::env::temp_dir().join(format!("stratapad-reader-{}.log", std::process::id()));
        fs::File::create_new(&path)
            .unwrap()
            .write_all(b"one\ntwo\nthree")
            .unwrap();
        let (tx, _) = std::sync::mpsc::sync_channel(1);
        let mut doc = Document::open(&path, None, tx.clone()).unwrap();
        let flag = AtomicBool::new(false);
        let view = Viewport {
            top: 1,
            rows: 2,
            width: 20,
            left: 0,
        };
        let first = doc
            .frame(view, Spot::Line(1), false, false, false, &flag)
            .unwrap();
        assert!(first.indexing);
        assert_eq!(first.page.rows, ["one", "two"]);
        indexed(&mut doc);
        let last = doc
            .frame(view, Spot::End(0), false, false, false, &flag)
            .unwrap();
        assert_eq!(last.spot, Spot::Line(2));
        assert_eq!(last.total, Some(3));
        assert_eq!(last.page.rows, ["two", "three"]);
        fs::write(&path, b"one\ntwo\nthree\nfour").unwrap();
        assert!(doc.changed(true));
        doc = Document::open(&path, None, tx).unwrap();
        let tail = doc
            .frame(view, Spot::Line(1), true, false, false, &flag)
            .unwrap();
        assert!(!tail.indexing);
        assert_eq!(tail.page.rows, ["three", "four"]);
        drop(doc);
        fs::remove_file(path).unwrap();
    }
    #[test]
    fn edits_survive_outside_changes_until_the_reader_decides() {
        use crate::editor::Go;
        let dir = std::env::temp_dir().join(format!("stratapad-edit-{}", std::process::id()));
        std::fs::create_dir(&dir).unwrap();
        let path = dir.join("sample.txt");
        std::fs::write(&path, "one\ntwo").unwrap();
        let (tx, _rx) = std::sync::mpsc::sync_channel(1);
        let mut doc = Document::open(&path, None, tx).unwrap();
        let view = Viewport {
            top: 1,
            left: 0,
            rows: 5,
            width: 40,
        };
        let cancel = AtomicBool::new(false);
        let frame = |doc: &mut Document| {
            doc.frame(view, Spot::Line(1), false, false, false, &cancel)
                .unwrap()
        };
        let insert = |text: &str| Command::Insert(text.into());
        let save = |save| Command::Save(save);
        let finish = |doc: &mut Document| {
            while doc.saving() {
                doc.advance().unwrap();
                std::thread::yield_now();
            }
            doc.take_ended().unwrap().0
        };
        frame(&mut doc);
        // Commands wait for the index of a small file, and their order counts.
        let end = Command::Go {
            to: Go::Bottom,
            select: false,
        };
        doc.run(vec![insert("A"), end, insert("B")], false).unwrap();
        let page = frame(&mut doc);
        assert_eq!(page.page.rows, ["Aone", "twoB"]);
        assert_eq!((page.caret, page.locked), (Some((2, 4)), None));
        assert!(doc.dirty() && page.looks.iter().all(|look| look.changed));

        // Another program replaces the file, so the open one stays intact.
        let new = dir.join("new");
        std::fs::write(&new, "changed outside").unwrap();
        std::fs::rename(new, &path).unwrap();
        assert!(!doc.changed(true), "the edits stay open");
        assert!(doc.advance().unwrap(), "the message needs a page");
        assert!(frame(&mut doc).notice.unwrap().contains("外部"));
        assert!(!doc.changed(true) && !doc.advance().unwrap(), "told once");
        doc.run(vec![save(Save::default())], false).unwrap();
        assert_eq!(finish(&mut doc), Ended::Changed);
        assert!(doc.dirty());
        assert_eq!(std::fs::read(&path).unwrap(), b"changed outside");
        let overwrite = Save {
            overwrite: true,
            ..Save::default()
        };
        doc.run(vec![save(overwrite)], false).unwrap();
        assert_eq!(finish(&mut doc), Ended::Saved);
        assert_eq!(std::fs::read(&path).unwrap(), b"Aone\ntwoB");
        assert!(
            !doc.dirty() && !doc.changed(true),
            "its own save is no change"
        );
        assert!(frame(&mut doc).looks.iter().all(|look| !look.changed));

        let copy = dir.join("copy.txt");
        let other = Save {
            path: Some(copy.clone()),
            ..Save::default()
        };
        doc.run(vec![insert("C"), save(other)], false).unwrap();
        assert_eq!(finish(&mut doc), Ended::Saved);
        assert_eq!(doc.path(), copy);
        assert_eq!(std::fs::read(&copy).unwrap(), b"Aone\ntwoBC");
        assert_eq!(std::fs::read(&path).unwrap(), b"Aone\ntwoB");
        // From now on the copy is the file to watch.
        std::fs::write(&path, "ignored").unwrap();
        assert!(!doc.changed(true));
        std::fs::write(&copy, "again").unwrap();
        assert!(!doc.changed(true) && frame(&mut doc).conflict);

        doc.run(vec![Command::Allow(false), insert("D")], false)
            .unwrap();
        assert!(frame(&mut doc).notice.unwrap().contains("允許編輯"));
        drop(doc);
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// Other tests may hold every place for an index, so try until it is there.
    fn indexed(doc: &mut Document) {
        while doc.index.is_none() {
            doc.advance().unwrap();
            std::thread::yield_now();
        }
    }

    /// A document in its own folder, and what the tests do with it.
    fn scratch(name: &str, text: &str, check: impl FnOnce(&Path, &mut Document)) {
        let dir = std::env::temp_dir().join(format!("stratapad-{name}-{}", std::process::id()));
        std::fs::create_dir(&dir).unwrap();
        let path = dir.join("sample.txt");
        std::fs::write(&path, text).unwrap();
        let (tx, _rx) = std::sync::mpsc::sync_channel(1);
        let mut doc = Document::open(&path, None, tx).unwrap();
        check(&path, &mut doc);
        drop(doc);
        std::fs::remove_dir_all(dir).unwrap();
    }

    fn page(doc: &mut Document, top: u64, reveal: bool) -> Frame {
        let view = Viewport {
            top,
            left: 0,
            rows: 5,
            width: 40,
        };
        let cancel = AtomicBool::new(false);
        doc.frame(view, Spot::Line(top), false, false, reveal, &cancel)
            .unwrap()
    }

    fn insert(text: &str) -> Command {
        Command::Insert(text.into())
    }

    fn save(doc: &mut Document, path: Option<PathBuf>) -> Ended {
        let save = Save {
            path,
            ..Save::default()
        };
        save_as(doc, save)
    }

    fn save_as(doc: &mut Document, save: Save) -> Ended {
        doc.run(vec![Command::Save(save)], false).unwrap();
        while doc.saving() {
            doc.advance().unwrap();
            std::thread::yield_now();
        }
        doc.take_ended().unwrap().0
    }

    #[test]
    fn a_name_that_was_free_when_picked_is_not_replaced() {
        scratch("name-taken", "one", |path, doc| {
            let copy = path.with_file_name("copy.txt");
            doc.run(vec![insert("A")], false).unwrap();
            // Another program took it before the save was tried again.
            std::fs::write(&copy, "theirs").unwrap();
            assert_eq!(save(doc, Some(copy.clone())), Ended::Changed);
            assert_eq!(std::fs::read(&copy).unwrap(), b"theirs");
            assert!(doc.dirty() && doc.path() == path);
            let agreed = Save {
                path: Some(copy.clone()),
                overwrite: true,
                ..Save::default()
            };
            assert_eq!(save_as(doc, agreed), Ended::Saved);
            assert_eq!(std::fs::read(&copy).unwrap(), b"Aone");
        });
    }

    #[test]
    fn undoing_everything_after_an_outside_change_can_be_redone() {
        scratch("redo", "one", |path, doc| {
            doc.run(vec![insert("A")], false).unwrap();
            std::fs::write(path.with_file_name("new"), "outside").unwrap();
            std::fs::rename(path.with_file_name("new"), path).unwrap();
            assert!(!doc.changed(true));
            doc.run(vec![Command::Undo], false).unwrap();
            assert!(!doc.dirty() && !doc.changed(true));
            assert!(page(doc, 1, false).conflict);
            // Nothing is unsaved, but the file does not have this text either.
            assert_eq!(save(doc, None), Ended::Changed);
            doc.run(vec![Command::Redo], false).unwrap();
            assert!(doc.dirty() && !doc.changed(true));
            assert_eq!(page(doc, 1, false).page.rows, ["Aone"]);
        });
    }

    #[test]
    fn a_document_that_was_edited_outlives_its_file() {
        // Undone first, changed by another program afterwards.
        scratch("undone-first", "one", |path, doc| {
            doc.run(vec![insert("A"), Command::Undo], false).unwrap();
            std::fs::write(path.with_file_name("new"), "outside").unwrap();
            std::fs::rename(path.with_file_name("new"), path).unwrap();
            assert!(!doc.changed(true));
            let shown = page(doc, 1, false);
            assert!(shown.conflict && shown.notice.unwrap().contains("重新載入"));
            doc.run(vec![Command::Redo], false).unwrap();
            assert_eq!(page(doc, 1, false).page.rows, ["Aone"]);
        });
        // Saved, then removed by another program.
        scratch("removed", "one", |path, doc| {
            doc.run(vec![insert("A")], false).unwrap();
            assert_eq!(save(doc, None), Ended::Saved);
            std::fs::remove_file(path).unwrap();
            assert!(!doc.dirty() && !doc.changed(true));
            // This is the only copy now, so leaving has to ask.
            assert!(doc.dirty());
            assert!(page(doc, 1, false).notice.unwrap().contains("另存"));
            assert_eq!(save(doc, None), Ended::Changed);
            assert_eq!(save(doc, Some(path.into())), Ended::Saved);
            assert_eq!(std::fs::read(path).unwrap(), b"Aone");
            assert!(!doc.dirty());
            assert!(!doc.changed(true) && !page(doc, 1, false).conflict);
        });
    }

    #[test]
    fn a_file_that_comes_back_is_named_for_what_it_is() {
        scratch("back", "one", |path, doc| {
            let away = path.with_file_name("away");
            doc.run(vec![insert("A")], false).unwrap();
            assert_eq!(save(doc, None), Ended::Saved);
            std::fs::rename(path, &away).unwrap();
            assert!(!doc.changed(true) && doc.dirty());
            page(doc, 1, false);
            // The same file again.
            std::fs::rename(&away, path).unwrap();
            assert!(!doc.changed(true) && !doc.dirty());
            assert!(page(doc, 1, false).notice.unwrap().contains("回到原處"));
            std::fs::remove_file(path).unwrap();
            assert!(!doc.changed(true) && doc.dirty());
            page(doc, 1, false);
            // Another one. Leaving does not ask now, so do not promise that.
            std::fs::write(path, "other").unwrap();
            assert!(!doc.changed(true) && !doc.dirty());
            assert!(!page(doc, 1, false).notice.unwrap().contains("未存"));
        });
        // Replaced for a while. The page has to stop calling it changed.
        scratch("restored", "one", |path, doc| {
            let away = path.with_file_name("away");
            doc.run(vec![insert("A")], false).unwrap();
            std::fs::rename(path, &away).unwrap();
            std::fs::write(path, "other").unwrap();
            assert!(!doc.changed(true) && page(doc, 1, false).conflict);
            std::fs::rename(&away, path).unwrap();
            assert!(!doc.changed(true) && doc.advance().unwrap());
            let shown = page(doc, 1, false);
            assert!(!shown.conflict && shown.notice.unwrap().contains("回到原處"));
        });
    }

    #[test]
    fn a_new_row_next_to_a_lone_ending_stays_a_row() {
        // A progress line in an LF file, and an LF in a CR file.
        for (text, column, rows) in [("10%\r100%\ndone\n", 0, 5), ("a\rb\nc\rd\r", 1, 6)] {
            scratch("ending", text, |_, doc| {
                page(doc, 1, false);
                let end = Command::Point {
                    line: 2,
                    column,
                    select: false,
                };
                doc.run(vec![end, insert("\n")], false).unwrap();
                assert_eq!(page(doc, 1, false).total, Some(rows));
                doc.run(vec![Command::Undo], false).unwrap();
                assert_eq!(page(doc, 1, false).total, Some(rows - 1));
            });
        }
    }

    #[test]
    fn following_after_an_undone_edit_opens_the_file_again() {
        scratch("undone", "one", |_, doc| {
            assert!(!doc.detached());
            doc.run(vec![insert("A"), Command::Undo], false).unwrap();
            // The lock would stop the program that writes the log.
            assert!(!doc.dirty() && doc.detached());
        });
    }

    #[test]
    fn a_version_left_behind_is_named() {
        let kept = Path::new("dir/kept.old");
        for (foreign, told) in [(true, "其他程式"), (false, "舊版無法移除")] {
            let note = leftover(kept, foreign);
            assert!(note.contains("kept.old") && note.contains(told));
        }
    }

    #[test]
    fn a_failed_save_says_what_became_of_the_file() {
        let (kept, source) = (
            "dir/kept.old".into(),
            io::ErrorKind::PermissionDenied.into(),
        );
        let (ended, why) = trouble(&SaveError::Moved { kept, source }, true);
        assert_eq!(ended, Ended::Failed);
        assert!(why.contains("kept.old"));
        let stopped = trouble(&SaveError::Io(io::ErrorKind::Interrupted.into()), true);
        assert_eq!(stopped.0, Ended::Cancelled);
        let (ended, why) = trouble(&SaveError::Unlinked, false);
        assert!(ended == Ended::Failed && why.contains("連結"));
    }

    #[test]
    fn an_unedited_copy_no_longer_depends_on_the_first_file() {
        scratch("copy", "one\ntwo", |path, doc| {
            let down = Command::Point {
                line: 2,
                column: 1,
                select: false,
            };
            doc.run(vec![down, Command::Allow(true)], false).unwrap();
            let copy = path.with_file_name("copy.txt");
            assert_eq!(save(doc, Some(copy.clone())), Ended::Saved);
            assert_eq!((doc.path(), doc.encoding()), (&*copy, "UTF-8"));
            std::fs::write(path, "gone").unwrap();
            assert!(!doc.changed(true));
            // The caret and the switch stay as they were.
            doc.run(vec![insert("x")], false).unwrap();
            assert_eq!(page(doc, 1, false).page.rows, ["one", "txwo"]);
        });
    }

    #[test]
    fn saving_an_unedited_file_over_itself_goes_on_with_the_new_one() {
        scratch("itself", "one", |path, doc| {
            page(doc, 1, false);
            doc.run(vec![Command::Allow(true)], false).unwrap();
            let itself = Save {
                path: Some(path.into()),
                overwrite: true,
                ..Save::default()
            };
            assert_eq!(save_as(doc, itself), Ended::Saved);
            assert!(!doc.detached());
            doc.run(vec![insert("A")], false).unwrap();
            assert_eq!(page(doc, 1, false).page.rows, ["Aone"]);
            assert_eq!(save(doc, None), Ended::Saved);
            assert_eq!(std::fs::read(path).unwrap(), b"Aone");
        });
    }

    #[test]
    fn a_file_that_grew_before_its_first_page_is_not_edited() {
        scratch("grew", "one", |path, doc| {
            let mut log = std::fs::File::options().append(true).open(path).unwrap();
            log.write_all(b"\ntwo").unwrap();
            drop(log);
            // Nothing could read or save this edit afterwards.
            doc.run(vec![insert("A")], false).unwrap();
            assert!(!doc.dirty());
            let shown = page(doc, 1, false);
            assert_eq!(shown.page.rows, ["one"]);
            assert!(shown.notice.unwrap().contains("外部"));
        });
    }

    #[test]
    fn a_waiting_message_does_not_hold_up_the_first_key() {
        scratch("message", "one", |_, doc| {
            doc.notice = Some("message".into());
            doc.run(vec![insert("A")], false).unwrap();
            assert_eq!(doc.notice.as_deref(), Some("message"));
            assert_eq!(page(doc, 1, false).page.rows, ["Aone"]);
        });
    }

    #[test]
    fn only_a_moved_caret_moves_the_page() {
        let text: String = (1..=99).map(|n| format!("{n}\n")).collect();
        scratch("reveal", &text, |_, doc| {
            // The first key of a new document counts, before any page.
            doc.run(vec![insert("x")], false).unwrap();
            assert_eq!(page(doc, 50, true).spot, Spot::Line(1));
            page(doc, 50, false);
            doc.run(vec![Command::Allow(false), insert("y")], false)
                .unwrap();
            let shown = page(doc, 50, true);
            assert!(shown.spot == Spot::Line(50) && shown.notice.is_some());
        });
    }

    #[test]
    fn a_line_chosen_before_the_index_is_ready_gets_the_caret() {
        scratch("home", "one\ntwo\nthree", |_, doc| {
            let point = Command::Point {
                line: 3,
                column: 2,
                select: false,
            };
            // Following keeps the index away, as a large file does for a while.
            doc.run(vec![point], true).unwrap();
            assert_eq!(doc.home(), (3, 2));
            doc.run(vec![insert("x")], false).unwrap();
            assert_eq!(page(doc, 1, false).page.rows, ["one", "two", "thxree"]);
        });
    }
}
