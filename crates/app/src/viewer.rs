use notify::{RecommendedWatcher, RecursiveMode, Watcher};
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

struct Watch {
    watcher: Option<RecommendedWatcher>,
    dirty: Arc<AtomicBool>,
}

impl Watch {
    // Watch the parent so a rename followed by recreation stays observable.
    fn new(path: &Path, wake: SyncSender<()>) -> Self {
        let dirty = Arc::new(AtomicBool::new(false));
        let flag = dirty.clone();
        let name = path.file_name().map(ToOwned::to_owned);
        let watcher = notify::recommended_watcher(move |event: notify::Result<notify::Event>| {
            if let Ok(e) = event
                && !e.need_rescan()
                && (e.kind.is_access()
                    || !e.paths.is_empty()
                        && !e.paths.iter().any(|p| p.file_name() == name.as_deref()))
            {
                return;
            }
            flag.store(true, Ordering::Release);
            let _ = wake.try_send(());
        })
        .ok()
        .and_then(|mut w| {
            w.watch(path.parent()?, RecursiveMode::NonRecursive).ok()?;
            Some(w)
        });
        Self { watcher, dirty }
    }
    fn changed(&self) -> bool {
        self.dirty.swap(false, Ordering::AcqRel)
    }
}

use std::{io, time::Duration};
use stratapad_core::{Eol, FileSource, IndexJob, LineIndex, Page, Viewport};

pub struct Document {
    source: Arc<FileSource>,
    watch: Watch,
    job: Option<IndexJob>,
    index: Option<LineIndex>,
    progress: u64,
    modified: Option<std::time::SystemTime>,
    stale: bool,
}

pub struct Frame {
    pub page: Page,
    pub size: String,
    pub mode: &'static str,
    pub encoding: &'static str,
    pub eol: &'static str,
    pub total: Option<u64>,
    pub progress: String,
    pub top: u64,
    pub tail_preview: bool,
    pub left: usize,
    pub fraction: f32,
    pub indexing: bool,
    pub log: bool,
    pub following: bool,
}

impl Frame {
    pub fn position(&self, view: Viewport) -> String {
        if self.tail_preview {
            return "檔尾".into();
        }
        if self.page.columns > view.width && self.page.rows.len() <= 1 {
            let progress = 100. * self.left as f64 / (self.page.columns - view.width) as f64;
            return format!(
                "行 {}   欄 {}   水平 {progress:.1}%",
                self.top,
                self.left + 1
            );
        }
        if self.total.is_none() {
            return format!("行 {}   欄 {}", self.top, self.left + 1);
        }
        format!(
            "行 {}   欄 {}    {:.1}%",
            self.top,
            self.left + 1,
            self.fraction * 100.
        )
    }
}

impl Document {
    pub fn open(path: &Path, label: Option<&str>, wake: SyncSender<()>) -> io::Result<Self> {
        let watch = Watch::new(path, wake);
        let source = match label {
            Some(label) => FileSource::open_as(path, label)?,
            None => FileSource::open(path)?,
        };
        let modified = path.metadata()?.modified().ok();
        Ok(Self {
            source,
            watch,
            modified,
            job: None,
            index: None,
            progress: 0,
            stale: false,
        })
    }

    pub fn interval(&self, follow: bool) -> Duration {
        if self.job.is_some() {
            Duration::from_millis(50)
        } else if follow {
            Duration::from_millis(350)
        } else if self.watch.watcher.is_none() {
            Duration::from_secs(2)
        } else {
            Duration::from_secs(30)
        }
    }

    pub fn changed(&mut self, path: &Path, check: bool) -> bool {
        if self.watch.changed()
            || check
                && !path.metadata().is_ok_and(|m| {
                    m.len() == self.source.bytes() && m.modified().ok() == self.modified
                })
        {
            self.stale = true;
            self.job = None;
        }
        self.stale
    }

    pub fn advance(&mut self) -> io::Result<bool> {
        let Some(job) = self.job.as_ref() else {
            return Ok(false);
        };
        if job.is_finished() {
            match self.job.take().unwrap().finish(&self.source) {
                Ok(i) => self.index = Some(i),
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

    pub fn prefetch(&mut self, cancel: &AtomicBool) -> bool {
        if self.stale || self.watch.dirty.load(Ordering::Acquire) || cancel.load(Ordering::Relaxed)
        {
            return false;
        }
        // A speculative read must never replace the visible frame with an error.
        self.index.as_mut().is_some_and(|i| i.prefetch(cancel))
    }

    pub fn frame(
        &mut self,
        mut view: Viewport,
        seek_to: Option<f32>,
        follow: bool,
        paused: bool,
        cancel: &AtomicBool,
    ) -> io::Result<Frame> {
        let src = &self.source;
        // A replacement can be binary even when its predecessor was a text log.
        let stop_follow = follow && src.binary();
        if stop_follow {
            view.top = 1;
            view.left = 0;
        }
        let follow = follow && !stop_follow;
        if paused || follow {
            self.job = None;
        }
        let total = self.index.as_ref().map(LineIndex::lines);
        // On rotation the previous line may not exist in the new file. Keep
        // reading from EOF until the new index can number the final screen.
        let tail_preview = follow || (total.is_none() && seek_to == Some(1.));
        if tail_preview {
            view.top = 1;
        } else if let Some(lines) = total {
            view.top = seek_to
                .map_or(view.top, |p| seek(p, lines, view.rows))
                .min(seek(1., lines, view.rows));
        }
        let mut read = |view| {
            if tail_preview {
                src.tail(view, cancel)
            } else if !paused
                && !src.binary()
                && let Some(index) = self.index.as_mut()
            {
                index.visible(view, cancel)
            } else {
                src.page(self.index.as_ref(), view, cancel)
            }
        };
        let mut page = read(view)?;
        let left = view.left.min(page.columns.saturating_sub(view.width));
        if left != view.left {
            view.left = left;
            page = read(view)?;
        }
        let index = self.index.as_ref();
        if !follow
            && !paused
            && !src.binary()
            && index.is_none()
            && self.job.is_none()
            && !cancel.load(Ordering::Relaxed)
        {
            self.job = Some(src.start_index()?);
        }
        let progress = if stop_follow {
            "已停止跟隨 · 二進位檔".into()
        } else if follow {
            "跟隨中".into()
        } else if let Some(lines) = total {
            format!("共 {lines} 行")
        } else if src.binary() {
            "未建文字索引".into()
        } else if paused {
            "索引已取消".into()
        } else {
            format!(
                "建立索引 {}%",
                self.progress.saturating_mul(100) / src.bytes().max(1)
            )
        };
        let fraction = if follow {
            1.
        } else if let Some(n) = total {
            (view.top - 1) as f32 / n.saturating_sub(view.rows as u64).max(1) as f32
        } else {
            seek_to.unwrap_or(0.)
        };
        let size = if src.bytes() < 1024 {
            format!("{} B", src.bytes())
        } else if src.bytes() < 1024 * 1024 {
            format!("{:.1} KiB", src.bytes() as f64 / 1024.)
        } else {
            format!("{:.1} MiB", src.bytes() as f64 / 1048576.)
        };
        let eol = match index.and_then(|i| i.eol).or(src.first_eol) {
            Some(Eol::Lf) => "LF",
            Some(Eol::CrLf) => "CRLF",
            Some(Eol::Cr) => "CR",
            None => "無換行",
        };
        Ok(Frame {
            page,
            top: view.top,
            tail_preview,
            left,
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
            encoding: index.map_or(src.encoding(), |i| i.encoding).name(),
            log: follow || (src.is_log() && !src.binary()),
            following: follow,
            indexing: self.job.is_some(),
        })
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
        let end = doc.frame(view, None, false, false, &flag).unwrap();
        assert_eq!(end.position(view), "行 1   欄 91   水平 100.0%");
        assert_eq!(end.fraction, 0.);
        let paused = doc.frame(view, None, false, true, &flag).unwrap();
        assert!(!paused.indexing);
        assert_eq!(paused.page.rows, ["AAAAAAAAAA"]);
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
        let watch = Watch::new(&path, tx);
        assert!(watch.watcher.is_some());
        let mut f = fs::OpenOptions::new().append(true).open(&path).unwrap();
        f.write_all(b"\nfirst").unwrap();
        drop(f);
        rx.recv_timeout(Duration::from_secs(3)).unwrap();
        assert!(watch.changed());
        let old = dir.join("old");
        fs::rename(&path, &old).unwrap();
        fs::write(&path, b"after rotation").unwrap();
        rx.recv_timeout(Duration::from_secs(3)).unwrap();
        assert!(watch.changed());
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
            top: 800_000,
            rows: 2,
            width: 20,
            left: 0,
        };
        let cancel = AtomicBool::new(false);
        let frame = doc.frame(view, None, true, false, &cancel).unwrap();
        assert_eq!(frame.mode, "二進位");
        assert!(!frame.log && !frame.following && !frame.indexing && !frame.tail_preview);
        assert_eq!(frame.top, 1);
        assert_eq!(frame.page.rows, ["a␀b", "second"]);
        assert!(frame.progress.contains("停止跟隨"));
        drop(doc);
        fs::remove_file(path).unwrap();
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
        let old_position = Viewport {
            top: 800_000,
            rows: 2,
            width: 20,
            left: 0,
        };
        let cancel = AtomicBool::new(false);
        let tail = doc.frame(old_position, None, true, false, &cancel).unwrap();
        assert_eq!(tail.page.rows, ["second", "third"]);
        let preview = doc
            .frame(old_position, Some(1.), false, false, &cancel)
            .unwrap();
        assert_eq!(preview.page.rows, tail.page.rows);
        assert!(preview.indexing);
        assert_eq!(preview.position(old_position), "檔尾");
        assert!(preview.tail_preview);
        assert_eq!(preview.fraction, 1.);
        while !doc.job.as_ref().unwrap().is_finished() {
            std::thread::yield_now();
        }
        doc.advance().unwrap();
        let indexed = doc
            .frame(old_position, Some(1.), false, false, &cancel)
            .unwrap();
        assert_eq!(indexed.page.rows, tail.page.rows);
        assert_eq!(indexed.top, 2);
        assert!(!indexed.tail_preview);
        assert_eq!(indexed.total, Some(3));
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
        let first = doc.frame(view, None, false, false, &flag).unwrap();
        assert!(first.indexing);
        assert_eq!(first.page.rows, ["one", "two"]);
        while !doc.job.as_ref().unwrap().is_finished() {
            std::thread::yield_now();
        }
        doc.advance().unwrap();
        let last = doc.frame(view, Some(1.), false, false, &flag).unwrap();
        assert_eq!(last.top, 2);
        assert_eq!(last.total, Some(3));
        assert_eq!(last.page.rows, ["two", "three"]);
        fs::write(&path, b"one\ntwo\nthree\nfour").unwrap();
        assert!(doc.changed(&path, true));
        doc = Document::open(&path, None, tx).unwrap();
        let tail = doc.frame(view, None, true, false, &flag).unwrap();
        assert!(!tail.indexing);
        assert_eq!(tail.page.rows, ["three", "four"]);
        drop(doc);
        fs::remove_file(path).unwrap();
    }
}
