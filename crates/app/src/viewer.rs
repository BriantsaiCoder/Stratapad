mod find;
use find::Finder;
pub use find::{
    AFTER, Find, Found, Goal, Line, List, Listed, ROUGH, agreed, ended, escape, exported, grouped,
    line_from, near, wrong,
};

use notify::{EventKind, RecommendedWatcher, RecursiveMode, Watcher, event::ModifyKind};
use std::{
    ops::Range,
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
    editor::{Caret, Command, Look, Rows, Save, Swap},
    leave::Ended,
    platform,
    shelf::Shelf,
};
use std::{
    collections::BTreeSet,
    fs, io,
    path::PathBuf,
    sync::atomic::AtomicU64,
    thread::JoinHandle,
    time::{Duration, Instant},
};
use stratapad_core::{
    Buffer, Eol, Expected, FileSource, Format, IndexJob, Page, SaveError, Saved, Snapshot, Stamp,
    Viewport,
};
use stratapad_session::{Kept, Near};

/// What stops being true when a save ends, or once it succeeded.
pub const BUSY: &str = "正在儲存，完成後再試一次。";
pub const CHANGED: &str = "檔案已在外部變更，這裡仍是先前的內容。可重新載入，或儲存後選擇覆寫。";
pub const CHANGED_UNSAVED: &str = "檔案已在外部變更。未存修改仍保留，儲存時會先詢問是否覆寫。";
pub const GONE: &str = "檔案已不在原處，內容只剩這裡。請儲存後依提示處理，或另存新檔。";

const REPLACING: &str = "全部取代中";

const LOST: &str = "最後的輸入沒有套用。";

/// What to tell about commands that never ran.
pub fn unrun(commands: &[Command]) -> Option<&'static str> {
    if commands.iter().any(Command::edits) {
        Some(LOST)
    } else if commands.iter().any(|c| matches!(c, Command::Restore(_))) {
        Some("沒有還原。")
    } else if commands.iter().any(|c| matches!(c, Command::ClearMarks)) {
        Some("沒有清除書籤。")
    } else {
        None
    }
}

/// Lines with more lines behind them, without telling any of them twice.
pub fn append(text: &str, more: &str) -> String {
    let new: Vec<&str> = more.lines().collect();
    let old = text.lines().filter(|line| !new.contains(line));
    old.chain(new.iter().copied())
        .collect::<Vec<_>>()
        .join("\n")
}

const LARGE: &str = "已儲存。檔案超過 10 MB，所以沒有保留舊版。";

/// More bookmarks than this are not listed.
pub const LISTED: usize = 1000;

/// A save on its own thread, so that editing goes on.
struct Saving {
    /// The result and what to tell the reader along with it.
    thread: JoinHandle<(Result<Saved, SaveError>, Option<String>)>,
    /// What was written, or None for a former version.
    snapshot: Option<Arc<Snapshot>>,
    cancel: Arc<AtomicBool>,
    progress: Arc<AtomicU64>,
    size: u64,
    path: PathBuf,
    /// The format to return to if the save fails.
    before: Option<Format>,
    /// The places in the text that is written.
    places: Places,
}

/// The caret and the bookmarks.
type Places = ((u64, usize), BTreeSet<u64>);

/// What a document takes over from the last time it was open.
#[derive(Clone, Default)]
pub struct Before {
    pub caret: (u64, usize),
    pub marks: BTreeSet<u64>,
    pub near: Option<Near>,
    /// This is a former version of another file.
    pub version: bool,
    pub shelf: Shelf,
}

pub struct Document {
    /// Empty for a document that has no file yet.
    path: PathBuf,
    source: Arc<FileSource>,
    watch: Watch,
    wake: SyncSender<()>,
    job: Option<IndexJob>,
    index: Option<Buffer>,
    caret: Caret,
    // Where the caret goes once the text can be edited.
    home: (u64, usize),
    /// Bookmarks until the index is there, and always in a binary file.
    marks: BTreeSet<u64>,
    /// A line to show without an index, which knows no caret.
    leap: Option<u64>,
    /// A match to select once the index is there.
    goal: Option<Goal>,
    /// Where the page with its line was asked for and where it is, as long as
    /// the reader leaves it there. The page itself may never have been shown.
    rest: Option<[(Spot, usize); 2]>,
    /// The places in the text on disk, while there are unsaved edits.
    places: Places,
    /// Edits so far, to notice that the text of a bookmark may have changed.
    edits: u64,
    version: bool,
    shelf: Shelf,
    /// The reader knows that this file is too large for former versions.
    warned: bool,
    /// A command moved the caret since a page was asked to stay.
    moved: bool,
    // What the reader chose, instead of the default for this file.
    allow: Option<bool>,
    /// The reader chose the encoding, so it stays after a restore.
    chosen: bool,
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
    finder: Finder,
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
    /// The line and column of the caret while the page shows it.
    pub caret: Option<(u64, usize)>,
    pub selected: Option<String>,
    /// Why the text cannot be edited.
    pub locked: Option<&'static str>,
    /// Text can be selected.
    pub ready: bool,
    /// Another program changed the file, but the edits stay open.
    pub conflict: bool,
    pub notice: Option<String>,
    pub found: Found,
    /// A short selection within a line, to look for.
    pub picked: Option<String>,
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
        let stamp = Stamp::of(path)?;
        let source = match label {
            Some(label) => FileSource::open_as(path, label)?,
            None => FileSource::open(path)?,
        };
        // A busy log grows before its first page is read.
        source.allow_growth(true);
        let stamp = Stamp {
            bytes: source.bytes(),
            ..stamp
        };
        let mut doc = Self::new(path, source, stamp, watch, wake);
        doc.chosen = label.is_some();
        Ok(doc)
    }

    /// Open a former version in the encoding that the reader chose for the file,
    /// unless it says itself that it is written in another one.
    pub fn open_as(path: &Path, encoding: &str, wake: SyncSender<()>) -> io::Result<Self> {
        match Self::open(path, Some(encoding), wake.clone()) {
            Err(e) if e.kind() == io::ErrorKind::InvalidInput => Self::open(path, None, wake),
            opened => opened,
        }
    }

    /// Open a file that only looks binary until its encoding is known, like
    /// UTF-16 without a mark.
    fn open_like(path: &Path, encoding: &str, wake: SyncSender<()>) -> io::Result<Self> {
        let doc = Self::open(path, None, wake.clone())?;
        if doc.source.binary()
            && let Ok(mut text) = Self::open(path, Some(encoding), wake)
            && !text.source.binary()
        {
            text.chosen = false;
            return Ok(text);
        }
        Ok(doc)
    }

    /// A new document without a file.
    pub fn blank(wake: SyncSender<()>) -> io::Result<Self> {
        let nowhere = Path::new("");
        let stamp = Stamp {
            bytes: 0,
            modified: None,
            id: None,
        };
        let watch = Watch::new(nowhere, wake.clone());
        Ok(Self::new(nowhere, FileSource::blank()?, stamp, watch, wake))
    }

    fn new(
        path: &Path,
        source: Arc<FileSource>,
        stamp: Stamp,
        watch: Watch,
        wake: SyncSender<()>,
    ) -> Self {
        Self {
            path: path.into(),
            stamp,
            source,
            watch,
            wake,
            caret: Caret::default(),
            home: (1, 0),
            marks: BTreeSet::new(),
            leap: None,
            goal: None,
            rest: None,
            places: ((1, 0), BTreeSet::new()),
            edits: 0,
            version: false,
            shelf: Shelf::default(),
            warned: false,
            moved: false,
            allow: None,
            chosen: false,
            detached: false,
            conflict: false,
            gone: false,
            saving: None,
            ended: None,
            notice: None,
            finder: Finder::default(),
            job: None,
            index: None,
            count: None,
            waiting: false,
            partial: false,
            progress: 0,
            stale: false,
        }
    }

    pub fn resume(&mut self, before: Before) {
        self.home = before.caret;
        self.marks = before.marks;
        let same =
            |near: &Near| (near.bytes, near.modified) == (self.stamp.bytes, self.stamp.modified);
        if let Some(near) = before.near.filter(same) {
            self.source.starts_near(near.line, near.at);
        }
        self.version = before.version;
        self.shelf = before.shelf;
    }

    /// How to find this page again without an index.
    pub fn near(&self, spot: Spot) -> Option<Near> {
        let buffer = self.index.as_ref()?;
        if self.dirty() || self.conflict || self.untitled() {
            return None;
        }
        let (line, at) = buffer.landmark(spot.line(None, 0)?)?;
        Some(Near {
            line,
            at,
            bytes: self.stamp.bytes,
            modified: self.stamp.modified,
        })
    }

    fn untitled(&self) -> bool {
        self.path.as_os_str().is_empty()
    }

    pub fn marks(&self) -> &BTreeSet<u64> {
        self.index.as_ref().map_or(&self.marks, |b| &b.marks)
    }

    /// The caret and the bookmarks for whoever reads the file from disk again.
    pub fn places(&self) -> (&(u64, usize), &BTreeSet<u64>) {
        if self.index.as_ref().is_some_and(Buffer::dirty) {
            (&self.places.0, &self.places.1)
        } else if self.index.is_some() {
            (&self.caret.at, self.marks())
        } else {
            (&self.home, &self.marks)
        }
    }

    /// Changes whenever the text next to the bookmarks may have changed.
    pub fn version_of_text(&self) -> (u64, bool) {
        (self.edits, self.index.is_some())
    }

    /// The bookmarks with the start of their lines, or None if cancelled.
    pub fn list_marks(&mut self, cancel: &AtomicBool) -> io::Result<Option<Vec<(u64, String)>>> {
        let lines: Vec<u64> = self.marks().iter().take(LISTED).copied().collect();
        let mut listed = Vec::with_capacity(lines.len());
        for top in lines {
            if cancel.load(Ordering::Relaxed) {
                return Ok(None);
            }
            let view = Viewport {
                top,
                left: 0,
                rows: 1,
                width: 200,
            };
            let text = match self.index.as_mut() {
                Some(buffer) => buffer.visible(view, cancel)?.rows.pop(),
                None if self.source.binary() => Some("（二進位檔不顯示行內容）".into()),
                // Finding a line without an index can take long.
                None => Some("（行索引完成後顯示內容）".into()),
            };
            listed.push((top, text.unwrap_or_default()));
        }
        Ok(Some(listed))
    }

    /// Nobody waits for the rest of the page any more.
    pub fn put_away(&mut self) {
        self.partial = false;
    }

    pub fn interval(&self, follow: bool) -> Duration {
        // A file that is to be read again is not searched before.
        let ready = self.index.is_some() && !self.stale;
        let search = self.finder.interval(ready);
        let rest = self.rest(follow);
        search.map_or(rest, |search| search.min(rest))
    }

    fn rest(&self, follow: bool) -> Duration {
        if self.job.is_some() || self.waiting || self.partial || self.saving.is_some() {
            Duration::from_millis(50)
        } else if follow {
            Duration::from_millis(350)
        } else if self.watch.watcher.is_none() && !self.untitled() {
            Duration::from_secs(2)
        } else {
            Duration::from_secs(30)
        }
    }

    pub fn changed(&mut self, check: bool) -> bool {
        // The save compares the file itself and is about to replace it.
        if self.saving.is_some() || self.untitled() {
            return false;
        }
        let replaced = self.watch.changed();
        let check = self.watch.unsure.swap(false, Ordering::AcqRel) || check;
        let (mut differs, mut gone) = (false, false);
        if check || replaced {
            let found = Stamp::of(&self.path);
            gone = matches!(&found, Err(e) if e.kind() == io::ErrorKind::NotFound);
            differs = !found.is_ok_and(|found| found == self.stamp);
        }
        // The lock of an edited document keeps its text readable, whatever
        // happens to the file. It may be the only copy, or have a redo.
        if self.index.as_ref().is_some_and(Buffer::locks) {
            if gone && !self.gone {
                self.tell(GONE);
            } else if differs && !gone && (self.gone || !self.conflict) {
                let kept = if self.index.as_ref().is_some_and(Buffer::dirty) {
                    CHANGED_UNSAVED
                } else {
                    CHANGED
                };
                self.tell(kept);
            } else if (check || replaced) && self.conflict && !differs {
                self.tell("檔案已回到原處。");
            }
            if check || replaced {
                (self.conflict, self.gone) = (differs, gone);
            }
            return false;
        }
        // Replacing the file is also how a save ends.
        if differs || replaced && !self.detached {
            self.stale = true;
            self.halt();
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

    /// Whether there is something to lose, now or once everything is replaced.
    pub fn unsaved(&self) -> bool {
        self.dirty() || self.finder.replacing()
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

    /// Why the text cannot be edited, or None if it can.
    pub fn locked(&self, follow: bool) -> Option<&'static str> {
        if self.source.binary() {
            Some("二進位檔")
        } else if self.saving.as_ref().is_some_and(|s| s.snapshot.is_none()) {
            // The version replaces whatever is typed now.
            Some("還原中")
        } else if self.finder.replacing() {
            Some(REPLACING)
        } else if self.version {
            Some("歷史版本")
        } else if follow {
            Some("跟隨檔尾中")
        } else if self.index.is_none() {
            Some("索引未完成")
        } else {
            self.guarded()
        }
    }

    /// Why the reader has to allow changes first.
    fn guarded(&self) -> Option<&'static str> {
        if self.allow == Some(true) {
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
        done.map(drop)
    }

    pub fn run(&mut self, commands: Vec<Command>, follow: bool) -> io::Result<()> {
        if commands.is_empty() {
            return Ok(());
        }
        if !follow && let Err(e) = self.await_index() {
            if let Some(lost) = unrun(&commands) {
                self.tell(lost);
                // A hidden tab shows no page that would tell the reason.
                self.tell(platform::read_error(&e));
            }
            return Err(e);
        }
        for command in commands {
            match command {
                Command::Allow(_) if self.source.binary() => {
                    self.tell("二進位檔只能閱讀，無法編輯。");
                }
                Command::Allow(_) if self.version => self.tell(&refusal("歷史版本")),
                Command::Allow(on) => self.allow = Some(on),
                Command::Save(save) => self.save(save),
                Command::StopSaving => self.stop_saving(),
                Command::Restore(version) => self.restore(version, follow),
                Command::ClearMarks => {
                    self.places.1.clear();
                    if let Some(saving) = &mut self.saving {
                        saving.places.1.clear();
                    }
                    match self.index.as_mut() {
                        Some(buffer) => buffer.clear_marks(),
                        None => self.marks.clear(),
                    }
                }
                Command::Marks(lines) => {
                    if let Some(buffer) = &mut self.index {
                        let [saved, written] = buffer.late_marks(BTreeSet::from_iter(lines));
                        self.places.1.extend(saved);
                        if let Some(saving) = &mut self.saving {
                            saving.places.1.extend(written);
                        }
                    } else {
                        let last = self.last_line();
                        let known = lines.into_iter().filter(|line| *line <= last);
                        self.marks.extend(known);
                    }
                }
                Command::Mark(line, rows) => self.mark(line, rows, follow),
                Command::NextMark { forward, rows } => self.next_mark(forward, rows, follow),
                Command::FindNext { forward, rows } => self.find_next(forward, rows, follow),
                Command::ReplaceNext(new, rows) => self.replace_next(&new, rows, follow),
                Command::ReplaceAll(new) => self.replace_all(&new, follow),
                Command::GoMatch(row, list) => self.go_match(row, list),
                Command::Show(goal) => self.show(goal),
                Command::StopSearch => self.stop_search(),
                Command::Export { path, asked, open } => self.export(path, asked, open),
                command => {
                    let whole = command.edits();
                    self.apply(command, whole, follow);
                }
            }
        }
        if let Some(buffer) = self.index.as_mut() {
            self.caret.settle(buffer)?;
        }
        Ok(())
    }

    /// Run a command of the caret, first with all of each character that is
    /// selected in part if it asks for the `whole`. Return whether it was done.
    fn apply(&mut self, command: Command, whole: bool, follow: bool) -> bool {
        if command.edits()
            && let Some(why) = self.locked(follow)
        {
            self.tell(&refusal(why));
            return false;
        }
        if !matches!(command, Command::Copy(_) | Command::Reveal) {
            self.finder.stay();
        }
        let Some(buffer) = self.index.as_mut() else {
            if let Command::Point { line, column, .. } | Command::Word { line, column } = command {
                (self.home, self.goal) = ((line, column), None);
            }
            return false;
        };
        if command.edits() && !buffer.dirty() {
            self.places = (self.caret.at, buffer.marks.clone());
        }
        self.moved |= command.reveals();
        self.edits += u64::from(command.edits());
        let lost = command.edits().then_some(LOST);
        let whole = if whole {
            self.caret.take_whole(buffer)
        } else {
            Ok(())
        };
        let result = whole.and_then(|()| self.caret.run(buffer, command));
        if let Some(change) = self.caret.change.take() {
            self.finder.edited(&change);
        }
        let done = result.is_ok();
        match result {
            Ok(note) => note.into_iter().for_each(|note| self.tell(note)),
            Err(e) => {
                lost.into_iter().for_each(|lost| self.tell(lost));
                self.tell(platform::edit_error(&e));
            }
        }
        done
    }

    fn marks_mut(&mut self) -> &mut BTreeSet<u64> {
        let marks = &mut self.marks;
        self.index
            .as_mut()
            .map_or(marks, |buffer| &mut buffer.marks)
    }

    /// The last line, as far as it is known.
    fn last_line(&self) -> u64 {
        let lines = self.index.as_ref().map(Buffer::lines).or(self.count);
        lines.unwrap_or(u64::MAX)
    }

    /// The line that a bookmark command starts from.
    fn here(&self, rows: Rows) -> Option<u64> {
        let (top, count) = rows?;
        let line = self.home().0;
        let shown = (top..top + count as u64).contains(&line);
        // Without a caret only the page tells where the reader is.
        Some(if shown || self.locked(false).is_none() {
            line
        } else {
            top
        })
    }

    fn mark(&mut self, line: Option<u64>, rows: Rows, follow: bool) {
        let Some(line) = line.or_else(|| self.here(rows)).filter(|_| !follow) else {
            self.tell("這裡還沒有行號，無法加入書籤。請先停止跟隨或等候行索引。");
            return;
        };
        if line <= self.last_line() {
            let marks = self.marks_mut();
            if !marks.remove(&line) {
                marks.insert(line);
            }
        }
    }

    fn next_mark(&mut self, forward: bool, rows: Rows, follow: bool) {
        let Some(line) = self.here(rows).filter(|_| !follow) else {
            self.tell("這裡還沒有行號，無法前往書籤。請先停止跟隨或等候行索引。");
            return;
        };
        let marks = self.marks();
        // Start over at the other end.
        let next = if forward {
            marks.range(line + 1..).next().or_else(|| marks.first())
        } else {
            marks.range(..line).next_back().or_else(|| marks.last())
        };
        let Some(&line) = next else {
            self.tell("這個檔案沒有書籤。按 Ctrl+F2 或點行號可加入。");
            return;
        };
        self.finder.stay();
        match self.index.as_mut() {
            Some(buffer) => match self.caret.place(buffer, (line, 0)) {
                Ok(()) => self.moved = true,
                Err(e) => self.tell(platform::edit_error(&e)),
            },
            None => (self.home, self.leap, self.goal) = ((line, 0), Some(line), None),
        }
    }

    fn save(&mut self, save: Save) {
        if self.saving.is_some() {
            self.tell(BUSY);
            return;
        }
        if self.finder.replacing() {
            self.tell("全部取代還在進行，所以沒有儲存。請等它完成或先停止。");
            self.ended = Some((Ended::Cancelled, String::new()));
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
        let shelf = self.shelf.clone();
        if save.utf8 {
            buffer.format = before.to_utf8();
        }
        let (size, encoding) = (buffer.len(), before.encoding.name());
        let snapshot = Arc::new(buffer.snapshot());
        let places = (self.caret.at, buffer.marks.clone());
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
                let kept = match path.try_exists() {
                    _ if cancel.load(Ordering::Relaxed) => Ok(None),
                    Ok(false) => Ok(None),
                    _ => shelf.keep(&path, encoding),
                };
                let result = snapshot.save(&path, &expected, &cancel, &progress);
                let told = match (&result, kept) {
                    (Ok(_), Ok(Some(Kept::Yes(_)))) => {
                        shelf.tidy();
                        None
                    }
                    (Ok(_), Ok(Some(Kept::TooLarge))) => Some(LARGE.into()),
                    (Ok(_), Ok(Some(Kept::Binary))) => {
                        Some("已儲存。原檔含有二進位資料，所以沒有保留舊版。".into())
                    }
                    (Ok(_), Err(e)) => {
                        tracing::warn!("cannot keep the former version: {e}");
                        let why = platform::save_error(&e);
                        Some(format!("已儲存，但舊版無法保留到本機歷史。{why}"))
                    }
                    // The file still is what this version was copied from.
                    (Err(e), Ok(Some(Kept::Yes(version)))) if !lost(e) => {
                        discard(&version);
                        None
                    }
                    _ => None,
                };
                let _ = wake.try_send(());
                (result, told)
            }
        });
        self.saving = Some(Saving {
            thread,
            snapshot: Some(snapshot),
            cancel,
            progress,
            size,
            path,
            before: Some(before),
            places,
        });
    }

    /// Replace the file with a former version. What it holds now, on disk and
    /// unsaved, becomes a version first. Otherwise nothing changes.
    fn restore(&mut self, version: PathBuf, follow: bool) {
        let refused = if self.saving.is_some() {
            Some(BUSY.into())
        } else if follow {
            Some("跟隨檔尾時無法還原。請先停止跟隨。".into())
        } else if self.finder.replacing() {
            Some("全部取代還在進行，所以沒有還原。請等它完成或先停止。".into())
        } else {
            let locked = self.guarded();
            locked.map(|why| format!("沒有還原。{}", refusal(why)))
        };
        if let Some(why) = refused {
            self.tell(&why);
            self.ended = Some((Ended::Cancelled, String::new()));
            return;
        }
        let same = (!self.dirty() && !self.conflict).then(|| self.stamp.clone());
        let encoding = self.encoding();
        let mine = self.index.as_mut().map(|buffer| Mine {
            text: buffer.snapshot(),
            encoding,
            same,
        });
        let (cancel, progress) = <(Arc<AtomicBool>, Arc<AtomicU64>)>::default();
        let thread = std::thread::spawn({
            let (path, shelf) = (self.path.clone(), self.shelf.clone());
            let (cancel, progress) = (cancel.clone(), progress.clone());
            let wake = self.wake.clone();
            move || {
                let mut kept = Vec::new();
                let result = replace(&version, &path, mine, &shelf, &mut kept, &cancel, &progress);
                match &result {
                    Ok(_) => shelf.tidy(),
                    Err((e, _)) if lost(e) => {}
                    Err(_) => kept.iter().for_each(|version| discard(version)),
                }
                let _ = wake.try_send(());
                match result {
                    Ok(saved) => {
                        let told = "已還原。先前的內容保留在本機歷史。";
                        (Ok(saved), Some(told.into()))
                    }
                    Err((e, why)) => {
                        let same = if lost(&e) {
                            ""
                        } else {
                            "檔案和未存修改都沒有變更。"
                        };
                        (Err(e), Some(format!("沒有還原。{why}{same}")))
                    }
                }
            }
        });
        self.saving = Some(Saving {
            thread,
            snapshot: None,
            cancel,
            progress,
            size: 1,
            path: self.path.clone(),
            before: None,
            places: Places::default(),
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

    fn tell(&mut self, message: &str) {
        self.notice = Some(append(self.notice.as_deref().unwrap_or_default(), message));
    }

    /// What no page has told yet.
    pub fn take_notice(&mut self) -> Option<String> {
        self.notice.take()
    }

    fn finish_saving(&mut self, saving: Saving) {
        let (result, told) = saving.thread.join().unwrap_or_else(|_| {
            let stopped = io::Error::other("the save stopped unexpectedly");
            (Err(SaveError::Io(stopped)), None)
        });
        if let Err(e) = &result
            && !saving.cancel.load(Ordering::Relaxed)
        {
            let path = saving.path.display();
            match &told {
                // Another file can be to blame, and only the text says which step it was.
                Some(told) if saving.snapshot.is_none() => {
                    tracing::warn!("cannot restore {path}: {e} ({told})");
                }
                _ => tracing::warn!("cannot write {path}: {e}"),
            }
        }
        let Some(snapshot) = &saving.snapshot else {
            return self.finish_restoring(result, told);
        };
        let large = told.as_deref() == Some(LARGE);
        let mut told = Vec::from_iter(told);
        if let Ok(saved) = &result {
            told.retain(|_| !(large && self.warned));
            self.warned = large;
            let left = saved.left.as_ref();
            told.extend(left.map(|left| leftover(left, saved.foreign)));
        }
        told.iter().for_each(|told| self.tell(told));
        let Some(buffer) = self.index.as_mut() else {
            return;
        };
        self.ended = Some(match result {
            Ok(saved) => {
                buffer.saved(snapshot);
                // The reader chose the other encoding, if any.
                self.chosen &= saving.before == Some(buffer.format);
                self.places = saving.places;
                self.stamp = saved.stamp;
                self.detached = true;
                (self.conflict, self.gone) = (false, false);
                if saving.path != self.path {
                    self.watch = Watch::new(&saving.path, self.wake.clone());
                    self.path = saving.path;
                    self.version = false;
                }
                self.turn_over();
                (Ended::Saved, String::new())
            }
            Err(e) => {
                buffer.format = saving.before.unwrap_or(buffer.format);
                trouble(&e, saving.cancel.load(Ordering::Relaxed))
            }
        });
    }

    fn finish_restoring(&mut self, result: Result<Saved, SaveError>, told: Option<String>) {
        told.iter().for_each(|told| self.tell(told));
        self.ended = Some((Ended::Cancelled, String::new()));
        let Ok(saved) = result else { return };
        self.ended = Some((Ended::Saved, String::new()));
        if let Some(left) = &saved.left {
            self.tell(&leftover(left, saved.foreign));
        }
        let again = if self.chosen {
            Self::open_as(&self.path, self.encoding(), self.wake.clone())
        } else {
            Self::open_like(&self.path, self.encoding(), self.wake.clone())
        };
        if let Ok(copy) = &again {
            self.chosen &= copy.chosen;
        }
        if let Err(e) = again.map(|copy| self.start_over(copy)) {
            // The text here is the former one, so saving it has to ask.
            self.conflict = true;
            let why = platform::read_error(&e);
            self.tell(&format!("檔案已還原，但這裡無法重新讀取。{why}"));
        }
    }

    /// Go on with a copy that was just read and keep everything else.
    fn start_over(&mut self, mut copy: Self) {
        copy.resume(Before {
            caret: self.home(),
            marks: self.marks().clone(),
            near: None,
            version: self.version,
            shelf: self.shelf.clone(),
        });
        copy.allow = self.allow;
        copy.chosen = self.chosen;
        copy.edits = self.edits + 1;
        copy.warned = self.warned;
        copy.notice = self.notice.take();
        copy.ended = self.ended.take();
        copy.finder.take_over(&mut self.finder);
        *self = copy;
    }

    /// Nothing protects the first file from other programs without an edit, so
    /// go on with its copy. If that cannot be read, the first one has to do.
    fn turn_over(&mut self) {
        if self.index.as_ref().is_some_and(Buffer::locks) {
            return;
        }
        let again = Self::open(&self.path, Some(self.encoding()), self.wake.clone());
        if let Err(e) = again.map(|copy| self.start_over(copy)) {
            tracing::warn!("cannot read the saved file again: {e}");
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
        let found = self.step_search();
        // A message needs a page that brings it.
        let new = found || self.saving.is_some() || self.notice.is_some();
        if self.waiting {
            self.start_index()?;
        }
        if self.partial {
            return Ok(true);
        }
        let Some(job) = self.job.as_ref() else {
            return Ok(new);
        };
        if job.is_finished() {
            match self.job.take().unwrap().finish(&self.source) {
                Ok(index) => {
                    let mut buffer = Buffer::new(index)?;
                    self.caret.place(&mut buffer, self.home)?;
                    buffer.marks = std::mem::take(&mut self.marks);
                    buffer.marks.split_off(&(buffer.lines() + 1));
                    self.index = Some(buffer);
                    if let Some(goal) = self.goal.take() {
                        // The reader may have gone on, see `rest`.
                        self.take_goal(&goal);
                    }
                }
                Err(_) if self.source.binary() => _ = self.no_text(),
                Err(e) => return Err(e),
            }
            return Ok(true);
        }
        if let Ok(n) = job.progress.try_recv() {
            self.progress = n;
            return Ok(true);
        }
        Ok(new)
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
                if ended && !page.cut && !tail && lines.is_none() {
                    // The page shows where the file ends.
                    lines = Some(view.top - 1 + page.rows.len() as u64);
                }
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
        let asked = (spot, view.left);
        let rest = self.rest.take().filter(|rest| rest.contains(&asked));
        let mut rests = rest.is_some();
        if let Some([_, there]) = rest {
            (spot, view.left) = there;
        }
        if let Some(line) = self.leap.take().filter(|_| !follow) {
            spot = Spot::Line(line.saturating_sub(view.rows as u64 / 2).max(1));
            rests = self.goal.is_some();
        }
        if rests && self.goal.is_none() && self.index.is_some() {
            // The match was selected in the meantime, maybe far to the right.
            (self.moved, self.finder.reached) = (true, true);
        }
        self.moved &= reveal || self.finder.reached;
        if self.moved
            && !follow
            && let Some(buffer) = &self.index
            && let Some(top) = spot.line(Some(buffer.lines()), view.rows)
        {
            view.top = top;
            self.caret.reveal(&mut view, self.on_match());
            spot = Spot::Line(view.top);
        }
        self.rest = (rests && self.goal.is_some()).then_some([asked, (spot, view.left)]);
        let (page, lines) = self.locate(&mut view, &mut spot, follow, paused, cancel)?;
        if let Some([_, there]) = &mut self.rest {
            *there = (spot, view.left);
        }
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
        // The worker tells an error, and the page before it stays.
        let mut found = self
            .marked(&page, view, total.is_some() && !follow, cancel)?
            .into_iter();
        let index = self.index.as_ref();
        let marks = self.marks();
        // Nothing else shows a match without text.
        let caret = locked.is_none() || self.caret.range().is_empty() && self.on_match();
        let looks = page.rows.iter().zip(0..).map(|(text, i)| {
            let found = found.next().unwrap_or_default();
            let Some(line) = spot.line(None, 0).map(|top| top + i) else {
                return Look {
                    found,
                    ..Look::default()
                };
            };
            let mut look = Look::default();
            if index.is_some() {
                look = self.caret.look(line, text, view, caret);
                look.changed = page.changed.get(i as usize) == Some(&true);
            }
            look.marked = marks.contains(&line);
            look.found = found;
            // The selection says it already.
            look.found.retain(|at| Some(*at) != look.select);
            look
        });
        let looks = looks.collect();
        let selected = index.and_then(|_| self.caret.selected());
        let picked = self.picked();
        let found = self.found()?;
        let (src, index) = (&self.source, self.index.as_ref());
        Ok(Frame {
            looks,
            caret: (caret || selected.is_some()).then_some(self.caret.at),
            selected,
            conflict: self.conflict,
            locked,
            ready: index.is_some() && !follow,
            notice: self.notice.take(),
            found,
            picked,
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

/// Whether the file is not in its place after a failed save.
fn lost(e: &SaveError) -> bool {
    matches!(e, SaveError::Moved { .. })
}

/// Remove a version that turned out to be of no use.
fn discard(version: &Path) {
    if let Err(e) = fs::remove_file(version) {
        // It is only a copy, and the limits remove it later.
        tracing::warn!("cannot remove an unused version: {e}");
    }
}

/// What a document shows while a former version replaces it.
struct Mine {
    text: Snapshot,
    encoding: &'static str,
    /// The file that has the same text, unless something changed.
    same: Option<Stamp>,
}

/// Copy a former version over the file once everything there is kept. Return
/// why nothing happened, in the words of the reader.
fn replace(
    version: &Path,
    path: &Path,
    mine: Option<Mine>,
    shelf: &Shelf,
    kept: &mut Vec<PathBuf>,
    cancel: &AtomicBool,
    progress: &AtomicU64,
) -> Result<Saved, (SaveError, String)> {
    let unread = |e: io::Error, why: &str| {
        let why = format!("{why}{}", platform::read_error(&e));
        (SaveError::Io(e), why)
    };
    let failed = |e: SaveError, why: &str| {
        let mut why = format!("{why}{}", trouble(&e, false).1);
        if matches!(e, SaveError::Unencodable { .. }) {
            why.push_str("請先以 UTF-8 儲存，或刪除這個字元後再還原。");
        }
        (e, why)
    };
    let source = FileSource::open(version).map_err(|e| unread(e, "無法讀取這個版本。"))?;
    let expected = match Stamp::of(path) {
        Ok(stamp) => Expected::Same(stamp),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Expected::Free,
        Err(e) => return Err(unread(e, "無法讀取目前的檔案。")),
    };
    let encoding = mine.as_ref().map_or("UTF-8", |mine| mine.encoding);
    let mut protect = |result: Result<Option<Kept>, SaveError>| {
        let why = match result {
            Ok(Some(Kept::Yes(version))) => {
                kept.push(version);
                return Ok(());
            }
            Ok(Some(Kept::Excluded)) => "這個檔案排除在本機歷史之外，無法先保留目前內容。",
            Ok(Some(Kept::Binary)) => "目前內容是二進位資料，無法先保留。",
            Ok(Some(Kept::TooLarge)) => "目前內容超過 10 MB，無法先保留。",
            Ok(None) => "本機歷史已關閉，無法先保留目前內容。",
            Err(e) => return Err(failed(e, "無法先保留目前內容。")),
        };
        let e = io::Error::other("the current content cannot be kept");
        Err((SaveError::Io(e), why.into()))
    };
    // The unsaved text is newer than the file, and the list goes by this order.
    if expected != Expected::Free {
        protect(shelf.keep(path, encoding).map_err(SaveError::Io))?;
    }
    let there = match &expected {
        Expected::Same(stamp) => Some(stamp),
        _ => None,
    };
    match &mine {
        Some(mine) if there.is_some() && mine.same.as_ref() == there => {}
        Some(mine) => protect(shelf.keep_text(path, &mine.text, encoding))?,
        None if there.is_some() => {}
        // Nothing has the content of the file that was here.
        None => {
            let e = io::Error::from(io::ErrorKind::NotFound);
            return Err((SaveError::Io(e), "原檔已不在原處。".into()));
        }
    }
    let result = Snapshot::of(&source).save(path, &expected, cancel, progress);
    result.map_err(|e| {
        let why = match trouble(&e, cancel.load(Ordering::Relaxed)) {
            (Ended::Changed, _) => "其他程式剛好改了檔案。請再試一次。".into(),
            (Ended::Cancelled, _) => "已停止。".into(),
            (_, why) => why,
        };
        (e, why)
    })
}

fn refusal(why: &str) -> String {
    match why {
        "歷史版本" => "這是歷史版本，只能閱讀。可以另存新檔，或還原成目前的檔案。".into(),
        "二進位檔" => "二進位檔只能閱讀，無法編輯。".into(),
        "跟隨檔尾中" => "跟隨檔尾時無法編輯。請先停止跟隨。".into(),
        "還原中" => "還原中無法編輯。完成後再試一次。".into(),
        REPLACING => "全部取代中無法編輯。請等它完成或先停止。".into(),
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
    use stratapad_session::{History, Settings, Store};

    fn view(rows: usize) -> Viewport {
        Viewport {
            top: 1,
            left: 0,
            rows,
            width: 40,
        }
    }

    fn show(doc: &mut Document, spot: Spot, reveal: bool) -> Frame {
        let cancel = AtomicBool::new(false);
        doc.frame(view(4), spot, false, false, reveal, &cancel)
            .unwrap()
    }

    fn wait(doc: &mut Document) -> (Ended, Option<String>) {
        let start = Instant::now();
        while doc.saving() {
            assert!(start.elapsed() < Duration::from_secs(10));
            doc.advance().unwrap();
            std::thread::sleep(Duration::from_millis(1));
        }
        (doc.take_ended().unwrap().0, doc.notice.take())
    }

    fn store(dir: &Path) -> Store {
        Store {
            config: dir.join("config"),
            data: dir.into(),
        }
    }

    fn shelf(dir: &Path, settings: Settings) -> (Shelf, History) {
        let (store, shelf) = (store(dir), Shelf::missing());
        shelf.set(store.clone(), settings);
        (shelf, store.history())
    }

    #[test]
    fn saving_keeps_the_former_version_or_says_why_not() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.txt");
        fs::write(&path, "one\n").unwrap();
        let (tx, _rx) = std::sync::mpsc::sync_channel(1);
        let mut doc = Document::open(&path, None, tx.clone()).unwrap();
        let (kept, history) = shelf(dir.path(), Default::default());
        let resume = |doc: &mut Document, shelf: Shelf| {
            doc.resume(Before {
                caret: (1, 0),
                shelf,
                ..Before::default()
            })
        };
        resume(&mut doc, kept);
        let edit = |doc: &mut Document| {
            doc.run(vec![Command::Insert("x".into())], false).unwrap();
            doc.run(vec![Command::Save(Save::default())], false)
                .unwrap();
            wait(doc)
        };
        let texts = || {
            let versions = history.versions(&path).unwrap();
            let text = |v: &stratapad_session::Version| fs::read_to_string(&v.file).unwrap();
            versions.iter().map(text).collect::<Vec<_>>()
        };
        assert_eq!(edit(&mut doc), (Ended::Saved, None));
        assert_eq!(edit(&mut doc), (Ended::Saved, None));
        assert_eq!(fs::read_to_string(&path).unwrap(), "xxone\n");
        assert_eq!(texts(), ["xone\n", "one\n"]);
        // A copy that has no name yet replaces nothing, so nothing is kept.
        let copy = dir.path().join("copy.txt");
        let save = Save {
            path: Some(copy.clone()),
            ..Save::default()
        };
        doc.run(vec![Command::Save(save.clone())], false).unwrap();
        assert_eq!(wait(&mut doc), (Ended::Saved, None));
        assert!(history.versions(&copy).unwrap().is_empty());
        // A save that fails leaves no version of what is still in place.
        fs::write(&copy, "foreign").unwrap();
        doc.run(vec![Command::Insert("y".into())], false).unwrap();
        doc.run(vec![Command::Save(Save::default())], false)
            .unwrap();
        assert_eq!(wait(&mut doc).0, Ended::Changed);
        assert!(history.versions(&copy).unwrap().is_empty());
        // The name was free when it was picked, so nobody agreed to this.
        doc.run(vec![Command::Save(save.clone())], false).unwrap();
        assert_eq!(wait(&mut doc).0, Ended::Changed);
        let agreed = Save {
            overwrite: true,
            ..save
        };
        doc.run(vec![Command::Save(agreed)], false).unwrap();
        assert_eq!(wait(&mut doc).0, Ended::Saved);
        let found = history.versions(&copy).unwrap();
        assert_eq!(fs::read_to_string(&found[0].file).unwrap(), "foreign");
        // Without a folder for them the text is saved anyway.
        let mut doc = Document::open(&path, None, tx).unwrap();
        resume(&mut doc, Shelf::missing());
        let (ended, told) = edit(&mut doc);
        let told = told.unwrap();
        assert!(ended == Ended::Saved && told.contains("舊版無法保留"));
        assert!(
            told.contains("還沒有準備好") && !told.contains("磁碟"),
            "{told}"
        );
        assert!(edit(&mut doc).1.unwrap().contains("舊版無法保留"));
        assert_eq!(fs::read_to_string(&path).unwrap(), "xxxxone\n");
    }

    #[test]
    fn restoring_keeps_what_is_there_or_changes_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.txt");
        let old = dir.path().join("old");
        fs::write(&path, "new\r\n").unwrap();
        fs::write(&old, "old\n").unwrap();
        let (tx, _rx) = std::sync::mpsc::sync_channel(1);
        let open = |shelf: Shelf| {
            let mut doc = Document::open(&path, None, tx.clone()).unwrap();
            doc.resume(Before {
                caret: (1, 0),
                shelf,
                ..Before::default()
            });
            doc.run(vec![Command::Insert("unsaved ".into())], false)
                .unwrap();
            doc
        };
        let settings = |history, exclude: &[&str]| Settings {
            history,
            exclude: exclude.iter().map(|rule| rule.to_string()).collect(),
            ..Default::default()
        };
        // Whatever stops the copy stops everything.
        let (off, history) = shelf(dir.path(), settings(false, &[]));
        let (excluded, _) = shelf(dir.path(), settings(true, &["a.*"]));
        for shelf in [Shelf::missing(), off, excluded] {
            let mut doc = open(shelf);
            doc.run(vec![Command::Restore(old.clone())], false).unwrap();
            let (ended, told) = wait(&mut doc);
            assert_eq!(ended, Ended::Cancelled);
            let told = told.unwrap();
            assert!(
                told.contains("沒有還原") && told.contains("沒有變更"),
                "{told}"
            );
            assert_eq!(fs::read_to_string(&path).unwrap(), "new\r\n");
            let page = show(&mut doc, Spot::Line(1), false).page.rows;
            assert_eq!(page[0], "unsaved new");
            assert!(doc.dirty() && history.versions(&path).unwrap().is_empty());
        }
        let (kept, _) = shelf(dir.path(), settings(true, &[]));
        // The version itself can be gone by now.
        let mut doc = open(kept);
        doc.run(vec![Command::Restore(dir.path().join("gone"))], false)
            .unwrap();
        assert_eq!(wait(&mut doc).0, Ended::Cancelled);
        assert!(doc.dirty() && history.versions(&path).unwrap().is_empty());
        doc.run(vec![Command::Restore(old)], false).unwrap();
        let (ended, told) = wait(&mut doc);
        assert!(ended == Ended::Saved && told.unwrap().contains("已還原"));
        assert_eq!(fs::read_to_string(&path).unwrap(), "old\n");
        assert_eq!(show(&mut doc, Spot::Line(1), false).page.rows[0], "old");
        assert!(!doc.dirty() && !doc.conflict);
        let versions = history.versions(&path).unwrap();
        let text = |v: &stratapad_session::Version| fs::read_to_string(&v.file).unwrap();
        let texts: Vec<_> = versions.iter().map(text).collect();
        assert_eq!(texts, ["unsaved new\r\n", "new\r\n"]);
        assert!(versions[0].written >= versions[1].written);
    }

    #[test]
    fn a_restore_names_the_character_that_cannot_be_kept() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.txt");
        let old = dir.path().join("old");
        let text = b"\xb3o\xacO\xb4\xfa\xb8\xd5\xc0\xc9\xae\xd7\xa1A\xa4\xba\xaee\xacO\xa4\xa4\xa4\xe5\xa1C\n";
        fs::write(&path, text).unwrap();
        fs::write(&old, text).unwrap();
        let (tx, _rx) = std::sync::mpsc::sync_channel(1);
        let mut doc = Document::open(&path, None, tx).unwrap();
        let (shelf, history) = shelf(dir.path(), Default::default());
        doc.resume(Before {
            caret: (1, 0),
            shelf,
            ..Before::default()
        });
        doc.run(vec![insert("😀")], false).unwrap();
        doc.run(vec![Command::Restore(old)], false).unwrap();
        let (ended, told) = wait(&mut doc);
        assert_eq!(ended, Ended::Cancelled);
        let told = told.unwrap();
        for part in ["第 1 行", "😀", "Big5", "UTF-8", "沒有變更"] {
            assert!(told.contains(part), "{told}");
        }
        assert!(!told.contains("磁碟"), "{told}");
        assert!(doc.dirty() && history.versions(&path).unwrap().is_empty());
        assert_eq!(fs::read(&path).unwrap(), text);
    }

    fn texts(history: &History, path: &Path) -> Vec<String> {
        let versions = history.versions(path).unwrap();
        let text = |v: &stratapad_session::Version| fs::read_to_string(&v.file).unwrap();
        versions.iter().map(text).collect()
    }

    #[test]
    fn restoring_a_file_that_is_gone_keeps_the_only_copy() {
        let dir = tempfile::tempdir().unwrap();
        let old = dir.path().join("old");
        fs::write(&old, "old\n").unwrap();
        let (tx, _rx) = std::sync::mpsc::sync_channel(1);
        // The document may not have noticed yet.
        for noticed in [true, false] {
            let path = dir.path().join(format!("{noticed}.txt"));
            fs::write(&path, "one\n").unwrap();
            let (kept, history) = shelf(dir.path(), Default::default());
            let mut doc = Document::open(&path, None, tx.clone()).unwrap();
            doc.resume(Before {
                shelf: kept,
                ..Before::default()
            });
            doc.run(vec![insert("only ")], false).unwrap();
            assert_eq!(save(&mut doc, None), Ended::Saved);
            assert_eq!(texts(&history, &path), ["one\n"]);
            fs::remove_file(&path).unwrap();
            if noticed {
                assert!(!doc.changed(true));
            }
            doc.run(vec![Command::Restore(old.clone())], false).unwrap();
            assert_eq!(wait(&mut doc).0, Ended::Saved);
            assert_eq!(fs::read_to_string(&path).unwrap(), "old\n");
            assert_eq!(texts(&history, &path), ["only one\n", "one\n"]);
        }
        // Text that another program replaced on disk is only here, too.
        let path = dir.path().join("replaced.txt");
        fs::write(&path, "one\n").unwrap();
        let (kept, history) = shelf(dir.path(), Default::default());
        let mut doc = Document::open(&path, None, tx).unwrap();
        doc.resume(Before {
            shelf: kept,
            ..Before::default()
        });
        doc.run(vec![insert("x"), Command::Undo], false).unwrap();
        let next = dir.path().join("next");
        fs::write(&next, "theirs\n").unwrap();
        fs::rename(&next, &path).unwrap();
        doc.run(vec![Command::Restore(old)], false).unwrap();
        assert_eq!(wait(&mut doc).0, Ended::Saved);
        assert_eq!(texts(&history, &path), ["one\n", "theirs\n"]);
    }

    #[test]
    fn typing_while_a_version_is_restored_is_refused_instead_of_lost() {
        let dir = tempfile::tempdir().unwrap();
        let (path, old) = (dir.path().join("a.txt"), dir.path().join("old"));
        fs::write(&path, "new\n").unwrap();
        fs::write(&old, "old\n").unwrap();
        let (tx, _rx) = std::sync::mpsc::sync_channel(1);
        let mut doc = Document::open(&path, None, tx).unwrap();
        doc.resume(Before {
            shelf: shelf(dir.path(), Default::default()).0,
            ..Before::default()
        });
        doc.run(vec![Command::Restore(old), insert("typed ")], false)
            .unwrap();
        let page = show(&mut doc, Spot::Line(1), false);
        assert_eq!(page.locked, Some("還原中"));
        assert!(page.notice.unwrap().contains("還原中") && !doc.dirty());
        assert_eq!(wait(&mut doc).0, Ended::Saved);
        doc.run(vec![insert("typed ")], false).unwrap();
        assert_eq!(page_text(&mut doc), "typed old");
    }

    #[test]
    fn a_read_only_document_is_not_replaced_by_a_version() {
        let dir = tempfile::tempdir().unwrap();
        let (path, old) = (dir.path().join("a.txt"), dir.path().join("old"));
        fs::write(&path, "new\n").unwrap();
        fs::write(&old, "old\n").unwrap();
        let (tx, _rx) = std::sync::mpsc::sync_channel(1);
        let mut doc = Document::open(&path, None, tx).unwrap();
        doc.resume(Before {
            shelf: shelf(dir.path(), Default::default()).0,
            ..Before::default()
        });
        let restore = Command::Restore(old);
        doc.run(vec![Command::Allow(false), restore.clone()], false)
            .unwrap();
        let (ended, told) = wait(&mut doc);
        let told = told.unwrap_or_default();
        assert_eq!(ended, Ended::Cancelled, "{told}");
        assert!(told.contains("沒有還原") && told.contains("允許編輯"));
        assert_eq!(fs::read_to_string(&path).unwrap(), "new\n");
        doc.run(vec![Command::Allow(true), restore], false).unwrap();
        assert_eq!(wait(&mut doc).0, Ended::Saved);
        assert_eq!(page_text(&mut doc), "old");
    }

    fn page_text(doc: &mut Document) -> String {
        show(doc, Spot::Line(1), false).page.rows.remove(0)
    }

    #[test]
    fn utf_16_without_a_mark_has_versions_that_can_be_read_and_restored() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.txt");
        let bytes: Vec<u8> = "one\n".encode_utf16().flat_map(u16::to_le_bytes).collect();
        fs::write(&path, &bytes).unwrap();
        let (tx, _rx) = std::sync::mpsc::sync_channel(1);
        let mut doc = Document::open(&path, Some("UTF-16LE"), tx.clone()).unwrap();
        let (kept, history) = shelf(dir.path(), Default::default());
        doc.resume(Before {
            caret: (1, 0),
            shelf: kept,
            ..Before::default()
        });
        doc.run(vec![insert("x")], false).unwrap();
        assert_eq!(save(&mut doc, None), Ended::Saved);
        let version = history.versions(&path).unwrap().remove(0).file;
        assert_eq!(fs::read(&version).unwrap(), bytes);
        let mut old = Document::open_like(&version, "UTF-16LE", tx).unwrap();
        assert_eq!(page_text(&mut old), "one");
        doc.run(vec![Command::Restore(version)], false).unwrap();
        assert_eq!(wait(&mut doc).0, Ended::Saved);
        assert_eq!(fs::read(&path).unwrap(), bytes);
        assert_eq!(
            (page_text(&mut doc).as_str(), doc.encoding()),
            ("one", "UTF-16LE")
        );
    }

    #[test]
    fn a_restore_keeps_the_encoding_that_the_reader_chose() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.txt");
        let text = b"\xb3o\xacO\xb4\xfa\xb8\xd5\xc0\xc9\xae\xd7\xa1A\xa4\xba\xaee\xacO\xa4\xa4\xa4\xe5\xa1C\n";
        fs::write(&path, text).unwrap();
        let (tx, _rx) = std::sync::mpsc::sync_channel(1);
        for chosen in [None, Some("windows-1252")] {
            let mut doc = Document::open(&path, chosen, tx.clone()).unwrap();
            doc.resume(Before {
                shelf: shelf(dir.path(), Default::default()).0,
                ..Before::default()
            });
            doc.run(vec![insert("x")], false).unwrap();
            assert_eq!(save(&mut doc, None), Ended::Saved);
            let old = dir.path().join("old");
            fs::write(&old, text).unwrap();
            doc.run(vec![Command::Restore(old)], false).unwrap();
            assert_eq!(wait(&mut doc).0, Ended::Saved);
            assert_eq!(doc.encoding(), chosen.unwrap_or("Big5"));
            // A version that says what it is written in is read that way.
            let marked = dir.path().join("marked");
            fs::write(&marked, "\u{feff}這是測試\n").unwrap();
            doc.run(vec![Command::Restore(marked)], false).unwrap();
            assert_eq!(wait(&mut doc).0, Ended::Saved);
            assert_eq!(doc.encoding(), "UTF-8");
            assert!(!doc.conflict && !doc.chosen);
            fs::write(&path, text).unwrap();
        }
    }

    #[test]
    fn a_message_pushes_out_no_other_and_the_newest_is_the_last() {
        assert_eq!(append("", "one"), "one");
        assert_eq!(append("one\ntwo", "three\none"), "two\nthree\none");
    }

    #[test]
    fn unsaved_text_that_grows_when_it_is_written_is_too_large() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.txt");
        fs::write(&path, b"\xff\xfea\0").unwrap();
        let (tx, _rx) = std::sync::mpsc::sync_channel(1);
        let mut doc = Document::open(&path, None, tx).unwrap();
        let (shelf, history) = shelf(dir.path(), Default::default());
        doc.resume(Before {
            caret: (1, 0),
            shelf,
            ..Before::default()
        });
        doc.run(vec![Command::Save(Save::default())], false)
            .unwrap();
        // Six million letters have twice as many bytes in this encoding.
        doc.run(vec![Command::Insert("b".repeat(6_000_000))], false)
            .unwrap();
        let version = dir.path().join("version.txt");
        fs::write(&version, "old").unwrap();
        doc.take_ended();
        doc.run(vec![Command::Restore(version)], false).unwrap();
        let (_, told) = wait(&mut doc);
        assert!(told.unwrap().contains("超過 10 MB"));
        assert!(doc.dirty() && history.versions(&path).unwrap().is_empty());
    }

    #[test]
    fn a_file_too_large_for_versions_says_so_once() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.txt");
        fs::write(&path, "0123456789abcde\n".repeat(700_000)).unwrap();
        let (tx, _rx) = std::sync::mpsc::sync_channel(1);
        let mut doc = Document::open(&path, None, tx).unwrap();
        doc.resume(Before {
            caret: (1, 0),
            shelf: shelf(dir.path(), Default::default()).0,
            ..Before::default()
        });
        for expected in [Some(LARGE), None, None] {
            // Only a page starts the index of a file of this size.
            show(&mut doc, Spot::Line(1), false);
            indexed(&mut doc);
            doc.run(vec![insert("x"), Command::Save(Save::default())], false)
                .unwrap();
            assert_eq!(wait(&mut doc), (Ended::Saved, expected.map(Into::into)));
        }
    }

    #[test]
    fn every_save_without_a_former_version_says_so() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.txt");
        fs::write(&path, "one\n").unwrap();
        let (tx, _rx) = std::sync::mpsc::sync_channel(1);
        let mut doc = Document::open(&path, None, tx).unwrap();
        let kept = shelf(dir.path(), Default::default()).0;
        doc.resume(Before {
            shelf: kept.clone(),
            ..Before::default()
        });
        let mut edit = || {
            doc.run(vec![insert("x"), Command::Save(Save::default())], false)
                .unwrap();
            wait(&mut doc).1
        };
        let blocked = || kept.set(store(&path), Default::default());
        assert_eq!(edit(), None);
        blocked();
        assert!(edit().unwrap().contains("舊版無法保留"));
        assert!(edit().unwrap().contains("舊版無法保留"));
        kept.set(store(dir.path()), Default::default());
        assert_eq!(edit(), None);
        blocked();
        assert!(edit().unwrap().contains("舊版無法保留"));
        // Damaged settings are not an error of the file or the disk.
        kept.set(store(dir.path()), Default::default());
        fs::create_dir_all(store(dir.path()).config).unwrap();
        fs::write(store(dir.path()).config.join("settings.json"), "{\"rest").unwrap();
        for _ in 0..2 {
            let told = edit().unwrap();
            assert!(told.contains("設定檔無法讀取"), "{told}");
        }
    }

    #[test]
    fn a_former_version_is_only_read_until_it_gets_a_file() {
        let dir = tempfile::tempdir().unwrap();
        let old = dir.path().join("1");
        fs::write(&old, "old\n").unwrap();
        let (tx, _rx) = std::sync::mpsc::sync_channel(1);
        let mut doc = Document::open(&old, None, tx).unwrap();
        doc.resume(Before {
            caret: (1, 0),
            version: true,
            ..Before::default()
        });
        doc.run(
            vec![Command::Allow(true), Command::Insert("x".into())],
            false,
        )
        .unwrap();
        let page = show(&mut doc, Spot::Line(1), false);
        assert_eq!(page.locked, Some("歷史版本"));
        assert!(page.notice.unwrap().contains("只能閱讀") && !doc.dirty());
        let copy = dir.path().join("copy.txt");
        doc.run(
            vec![Command::Save(Save {
                path: Some(copy.clone()),
                ..Save::default()
            })],
            false,
        )
        .unwrap();
        assert_eq!(wait(&mut doc).0, Ended::Saved);
        doc.run(vec![Command::Insert("x".into())], false).unwrap();
        assert!(doc.dirty() && doc.path() == copy);
        assert_eq!(fs::read_to_string(old).unwrap(), "old\n");
    }

    #[test]
    fn a_binary_file_has_no_bookmark_below_its_end() {
        let path = std::env::temp_dir().join(format!("stratapad-short-{}.bin", std::process::id()));
        fs::write(&path, "one\ntwo\0").unwrap();
        let (tx, _rx) = std::sync::mpsc::sync_channel(1);
        let mut doc = Document::open(&path, None, tx).unwrap();
        // The first page shows at once and the second one is complete.
        for _ in 0..2 {
            show(&mut doc, Spot::Line(1), false);
        }
        let marks = [2, 3, 21].map(|line| Command::Mark(Some(line), Some((1, 4))));
        doc.run(marks.into(), false).unwrap();
        assert_eq!(*doc.marks(), [2].into());
        // No index is coming, so the list must not promise one.
        let list = doc.list_marks(&AtomicBool::new(false)).unwrap().unwrap();
        assert!(list[0].1.contains("二進位檔"));
        drop(doc);
        fs::remove_file(path).unwrap();
    }

    #[test]
    fn bookmarks_work_with_and_without_an_index() {
        let path = std::env::temp_dir().join(format!("stratapad-marks-{}.txt", std::process::id()));
        let body: String = (1..=30).map(|n| format!("row {n}\n")).collect();
        for (body, indexed) in [(body.clone(), true), (format!("{body}\0"), false)] {
            fs::write(&path, body).unwrap();
            let (tx, _rx) = std::sync::mpsc::sync_channel(1);
            let mut doc = Document::open(&path, None, tx).unwrap();
            doc.resume(Before {
                caret: (1, 0),
                // The file was longer the last time.
                marks: [20, 500].into(),
                ..Before::default()
            });
            let rows = Some((1, 4));
            let first = show(&mut doc, Spot::Line(1), false);
            assert!(first.looks.iter().all(|look| !look.marked));
            doc.run(vec![Command::Mark(Some(3), rows)], false).unwrap();
            let page = show(&mut doc, Spot::Line(1), false);
            let marked: Vec<_> = page.looks.iter().map(|look| look.marked).collect();
            assert_eq!(marked, [false, false, true, false]);
            assert!(!doc.dirty(), "a bookmark is no change of the text");
            let mut next = |forward, rows| {
                let go = Command::NextMark { forward, rows };
                doc.run(vec![go], false).unwrap();
                let page = show(&mut doc, Spot::Line(rows.unwrap().0), true);
                (doc.home().0, page.spot.line(None, 0).unwrap())
            };
            assert_eq!(next(true, rows), (3, 1));
            let (line, top) = next(true, rows);
            assert!(line == 20 && (top..top + 4).contains(&20), "{top}");
            if indexed {
                assert_eq!(next(true, Some((top, 4))).0, 3, "around the end");
                assert_eq!(next(false, rows).0, 20, "and around the start");
                let list = doc.list_marks(&AtomicBool::new(false)).unwrap().unwrap();
                assert_eq!(list, [(3, "row 3".into()), (20, "row 20".into())]);
                let stop = AtomicBool::new(true);
                assert!(doc.list_marks(&stop).unwrap().is_none());
            }
            doc.run(
                vec![Command::Mark(Some(3), rows), Command::ClearMarks],
                false,
            )
            .unwrap();
            assert!(doc.marks().is_empty());
            // While following, the rows have no numbers.
            doc.run(vec![Command::Mark(None, None)], true).unwrap();
            assert!(doc.notice.take().unwrap().contains("停止跟隨"));
        }
        fs::remove_file(path).unwrap();
    }

    #[test]
    fn a_page_far_down_is_found_again_without_counting_lines() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.txt");
        fs::write(&path, rows(1..=5000).join("\r\n")).unwrap();
        let (tx, _rx) = std::sync::mpsc::sync_channel(1);
        let mut doc = Document::open(&path, None, tx.clone()).unwrap();
        doc.resume(Before::default());
        assert!(doc.near(Spot::Line(4321)).is_none(), "nothing is known yet");
        // The saved file has other positions than the one that was opened.
        doc.run(vec![insert("new\n中文 ")], false).unwrap();
        assert!(
            doc.near(Spot::Line(4321)).is_none(),
            "the file is another one"
        );
        assert_eq!(save(&mut doc, None), Ended::Saved);
        let expected = show(&mut doc, Spot::Line(4321), false).page.rows;
        let near = doc.near(Spot::Line(4321)).unwrap();
        assert!((3321..=4321).contains(&near.line));
        let first = |near: Near| {
            let mut doc = Document::open(&path, None, tx.clone()).unwrap();
            doc.resume(Before {
                near: Some(near),
                ..Before::default()
            });
            show(&mut doc, Spot::Line(4321), false).page.rows
        };
        assert_eq!(first(near.clone()), expected);
        // A wrong position proves that it is used, and only for the same file.
        let wrong = Near {
            line: near.line + 1,
            ..near
        };
        assert_ne!(first(wrong.clone()), expected);
        let other = Near {
            bytes: near.bytes + 1,
            ..wrong
        };
        assert_eq!(first(other), expected);
    }

    #[test]
    fn a_new_document_gets_its_file_with_the_first_save() {
        let dir = tempfile::tempdir().unwrap();
        let (tx, _rx) = std::sync::mpsc::sync_channel(1);
        let mut doc = Document::blank(tx).unwrap();
        doc.resume(Before::default());
        assert!(!doc.changed(true) && !doc.dirty());
        doc.run(vec![Command::Insert("第一行\n".into())], false)
            .unwrap();
        assert!(doc.dirty() && !doc.changed(true));
        let path = dir.path().join("a.txt");
        doc.run(
            vec![Command::Save(Save {
                path: Some(path.clone()),
                ..Save::default()
            })],
            false,
        )
        .unwrap();
        assert_eq!(wait(&mut doc).0, Ended::Saved);
        let text = format!("第一行{}", platform::newline());
        assert_eq!(fs::read_to_string(&path).unwrap(), text);
        assert!(!doc.dirty() && doc.path() == path && !doc.changed(true));
    }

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
