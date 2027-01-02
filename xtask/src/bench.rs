use super::file_error;
use std::{
    io,
    path::Path,
    sync::{
        Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::Instant,
};
use stratapad_core::{Buffer, Edit, Expected, FileSource, Snapshot};
use stratapad_search::{Found, Matches, Names, Options, Query, Scope, Tally};

#[cfg(windows)]
#[allow(unsafe_code)]
fn private_bytes() -> io::Result<usize> {
    // PROCESS_MEMORY_COUNTERS_EX in psapi.h. The eight SIZE_T counters
    // before PrivateUsage include both working set and pagefile statistics.
    #[repr(C)]
    #[derive(Default)]
    struct Counters {
        size: u32,
        faults: u32,
        counters: [usize; 8],
        private_usage: usize,
    }
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetCurrentProcess() -> *mut std::ffi::c_void;
        fn K32GetProcessMemoryInfo(
            process: *mut std::ffi::c_void,
            out: *mut Counters,
            size: u32,
        ) -> i32;
    }
    let size = size_of::<Counters>() as u32;
    let mut counters = Counters {
        size,
        ..Default::default()
    };
    // SAFETY: The pseudo-handle is valid for this process, and the writable
    // repr(C) buffer of the supplied size outlives the synchronous call.
    if unsafe { K32GetProcessMemoryInfo(GetCurrentProcess(), &mut counters, size) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(counters.private_usage)
}

pub fn run(path: &Path, mut out: impl io::Write) -> io::Result<()> {
    let start = Instant::now();
    let doc = FileSource::open(path).map_err(|e| file_error("preview", path, e))?;
    let first = start.elapsed().as_secs_f64() * 1000.;
    let index = doc
        .start_index()
        .and_then(|job| job.finish(&doc))
        .map_err(|e| file_error("index", path, e))?;
    let elapsed = start.elapsed().as_secs_f64() * 1000.;
    #[cfg(windows)]
    let private =
        private_bytes().map_err(|e| file_error("GetProcessMemoryInfo after indexing", path, e))?;
    #[cfg(not(windows))]
    let private = "unavailable";
    let mut worst = 0.0_f64;
    let mut last = 0;
    // Include checkpoint neighbours and evenly distributed arbitrary lines.
    let lines = index.lines();
    for line in [999, 1000, 1001]
        .into_iter()
        .filter(|&n| n <= lines)
        .chain((0..=32).map(|i| 1 + ((lines - 1) as u128 * i / 32) as u64))
    {
        let jump = Instant::now();
        last = index
            .offset(line)
            .map_err(|e| file_error(&format!("jump to line {line} in"), path, e))?;
        worst = worst.max(jump.elapsed().as_secs_f64() * 1000.);
    }
    writeln!(
        out,
        "bytes={} lines={lines} encoding={} eol={:?} large={} readonly={} log={} drive={:?} long={} first_ms={first:.3} index_ms={elapsed:.3} jump_max_ms={worst:.3} last_offset={last} private_bytes={private}",
        doc.bytes(),
        index.encoding.name(),
        index.eol,
        doc.is_large(),
        doc.guarded(),
        doc.is_log(),
        doc.drive,
        index.long_line
    ).map_err(|e|file_error("write benchmark report for",path,e))
}

/// Find every match and tell how much memory they keep.
pub fn search(
    path: &Path,
    text: &str,
    options: Options,
    mut out: impl io::Write,
) -> io::Result<()> {
    #[cfg(not(windows))]
    let private_bytes = || io::Result::Ok(0_usize);
    let doc = FileSource::open(path).map_err(|e| file_error("open", path, e))?;
    let bad = |e| io::Error::new(io::ErrorKind::InvalidInput, e);
    let query = Query::new(text, options).map_err(bad)?;
    let before = private_bytes()?;
    let (found, mut first, mut peak) = (Mutex::new(Matches::default()), None, Ok(before));
    let start = Instant::now();
    query
        .search(&Snapshot::of(&doc), &AtomicBool::new(false), &found, |_| {
            if first.is_none() && found.lock().expect("matches").total() > 0 {
                first = Some(start.elapsed().as_secs_f64() * 1000.);
            }
            if let Ok(most) = &mut peak {
                match private_bytes() {
                    Ok(now) => *most = now.max(*most),
                    Err(e) => peak = Err(e),
                }
            }
        })
        .map_err(|e| file_error("search", path, e))?;
    let elapsed = start.elapsed().as_secs_f64() * 1000.;
    let (kept, peak) = (private_bytes()?, peak?);
    let found = found.into_inner().expect("matches");
    let memory = if cfg!(windows) {
        let more = |bytes: usize| bytes.saturating_sub(before);
        format!("kept_bytes={} peak_bytes={}", more(kept), more(peak))
    } else {
        "kept_bytes=unavailable peak_bytes=unavailable".into()
    };
    let first = first.map_or("none".into(), |ms| format!("{ms:.3}"));
    if found.rough() {
        let why = "a line is too long to find all of its matches";
        return Err(io::Error::new(io::ErrorKind::InvalidData, why));
    }
    // The app knows the encoding from the whole file. To find it out before the
    // search would warm the cache, so look only now whether this was the same.
    let index = doc.start_index().and_then(|job| job.finish(&doc));
    if index.map_err(|e| file_error("index", path, e))?.encoding != doc.encoding() {
        let why = "the start of the file does not show its encoding";
        return Err(io::Error::new(io::ErrorKind::InvalidData, why));
    }
    writeln!(
        out,
        "bytes={} matches={} rows={} first_ms={first} search_ms={elapsed:.3} {memory}",
        doc.bytes(),
        found.total(),
        found.rows(),
    )
}

/// Search the files below a folder like the app does, and tell when the first
/// one with a match was there.
pub fn files(folder: &Path, text: &str, names: &str, mut out: impl io::Write) -> io::Result<()> {
    #[cfg(not(windows))]
    let private_bytes = || io::Result::Ok(0_usize);
    let bad = |e: String| io::Error::new(io::ErrorKind::InvalidInput, e);
    let query = Query::new(text, Options::default()).map_err(|e| bad(e.to_string()))?;
    let scope = Scope {
        folder: folder.into(),
        names: Names::new(folder, names, |_| None).map_err(bad)?,
        deep: true,
        tracked: true,
        most: Some(100 * 1024 * 1024),
    };
    let tally = Tally::default();
    // The files stay in memory, as in the list of the app.
    let found = Mutex::new((Vec::new(), None, 0));
    let before = private_bytes()?;
    let start = Instant::now();
    let each = |next| {
        let mut found = found.lock().expect("files");
        match next {
            Found::File(file) => {
                let now = || start.elapsed().as_secs_f64() * 1000.;
                found.1.get_or_insert_with(now);
                found.0.push(file);
            }
            Found::Failed(_) => found.2 += 1,
        }
    };
    query
        .files(&scope, &AtomicBool::new(false), &tally, each)
        .map_err(|e| file_error("search", folder, e))?;
    let elapsed = start.elapsed().as_secs_f64() * 1000.;
    let kept = if cfg!(windows) {
        private_bytes()?.saturating_sub(before).to_string()
    } else {
        "unavailable".into()
    };
    let (files, first, failed) = found.into_inner().expect("files");
    let first = first.map_or("none".into(), |ms| format!("{ms:.3}"));
    writeln!(
        out,
        "files={} binary={} matches={} found_files={} failed={failed} first_ms={first} search_ms={elapsed:.3} kept_bytes={kept}",
        tally.files.load(Ordering::Relaxed),
        tally.binary.load(Ordering::Relaxed),
        tally.matches.load(Ordering::Relaxed),
        files.len(),
    )
}

/// Work with an open document and a copy next to it that does not stay.
fn copied(
    path: &Path,
    work: impl FnOnce(&FileSource, Buffer, &Path) -> io::Result<()>,
) -> io::Result<()> {
    // Nobody else can have made this folder, so what is in it can go.
    let dir = path.with_extension("bench-save");
    std::fs::create_dir(&dir).map_err(|e| file_error("create", &dir, e))?;
    let result = copied_to(path, &dir.join("copy"), work);
    match (result, std::fs::remove_dir_all(&dir)) {
        (Ok(()), removed) => removed,
        (Err(e), _) => Err(e),
    }
}

fn copied_to(
    path: &Path,
    copy: &Path,
    work: impl FnOnce(&FileSource, Buffer, &Path) -> io::Result<()>,
) -> io::Result<()> {
    let doc = FileSource::open(path).map_err(|e| file_error("open", path, e))?;
    let index = doc
        .start_index()
        .and_then(|job| job.finish(&doc))
        .map_err(|e| file_error("index", path, e))?;
    work(&doc, Buffer::new(index)?, copy)
}

/// Tell the size of the copy and how long it took.
fn write_copy(buffer: &mut Buffer, copy: &Path) -> io::Result<(u64, f64)> {
    let start = Instant::now();
    let (cancel, progress) = Default::default();
    let saved = buffer
        .snapshot()
        .save(copy, &Expected::Any, &cancel, &progress)
        .map_err(|e| file_error("save", copy, io::Error::other(e)))?;
    Ok((saved.stamp.bytes, start.elapsed().as_secs_f64() * 1000.))
}

/// Save a copy with a few edits next to the file, then replace that copy.
pub fn save(path: &Path, mut out: impl io::Write) -> io::Result<()> {
    copied(path, |doc, mut buffer, copy| {
        for (round, name) in ["create", "replace"].into_iter().enumerate() {
            for part in 1..=3 {
                let line = (buffer.lines() * part / 4).max(1);
                let at = buffer.at(line, 0)?;
                buffer.edit(at..at, "edited\n", Edit::Other, at..at)?;
            }
            let (bytes, elapsed) = write_copy(&mut buffer, copy)?;
            if bytes != doc.bytes() + 21 * (round as u64 + 1) {
                return Err(io::Error::other("the copy has a wrong size"));
            }
            writeln!(out, "{name} bytes={bytes} save_ms={elapsed:.1}")?;
        }
        Ok(())
    })
}

/// Replace every match, save a copy of the result, and take it all back.
pub fn replace(
    path: &Path,
    (text, new): (&str, &str),
    options: Options,
    mut out: impl io::Write,
) -> io::Result<()> {
    #[cfg(not(windows))]
    let private_bytes = || io::Result::Ok(0_usize);
    let bad = |e| io::Error::new(io::ErrorKind::InvalidInput, e);
    let query = Query::new(text, options).map_err(bad)?;
    let new = query.template(new).map_err(bad)?;
    copied(path, |_, mut buffer, copy| {
        let clock = |start: Instant| start.elapsed().as_secs_f64() * 1000.;
        let (cancel, progress) = Default::default();
        let size = buffer.len();
        let before = private_bytes()?;
        let start = Instant::now();
        let (pieces, count) = query
            .replace(&buffer.snapshot(), &new, &cancel, &progress)
            .map_err(|e| file_error("replace in", path, io::Error::other(e)))?;
        let ready = clock(start);
        let start = Instant::now();
        buffer.replace(pieces, 0..0, (1, 0))?;
        let apply = clock(start);
        let kept = private_bytes()?.saturating_sub(before);
        let (bytes, save) = write_copy(&mut buffer, copy)?;
        let start = Instant::now();
        let undone = buffer.undo().is_some();
        let undo = clock(start);
        if count > 0 && (!undone || buffer.len() != size) {
            return Err(io::Error::other("the text did not come back"));
        }
        writeln!(
            out,
            "matches={count} replace_ms={ready:.1} apply_ms={apply:.3} kept_bytes={kept} bytes={bytes} save_ms={save:.1} undo_ms={undo:.3}"
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn a_save_is_timed_on_a_copy_that_does_not_stay() {
        let dir = std::env::temp_dir().join(format!("stratapad-save-{}", std::process::id()));
        std::fs::create_dir(&dir).unwrap();
        let path = dir.join("sample.txt");
        std::fs::write(&path, "one\ntwo\nthree\nfour\n").unwrap();
        let mut result = Vec::new();
        save(&path, &mut result).unwrap();
        let report = String::from_utf8(result).unwrap();
        assert!(report.contains("create bytes=40 ") && report.contains("replace bytes=61 "));
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1);
        // What is there already is not touched.
        let other = path.with_extension("bench-save");
        std::fs::write(&other, "mine").unwrap();
        assert!(save(&path, io::sink()).is_err());
        assert_eq!(std::fs::read(&other).unwrap(), b"mine");
        std::fs::remove_dir_all(dir).unwrap();
    }
    #[test]
    fn replacing_everything_is_timed_and_taken_back() {
        let dir = std::env::temp_dir().join(format!("stratapad-swap-{}", std::process::id()));
        std::fs::create_dir(&dir).unwrap();
        let path = dir.join("sample.txt");
        std::fs::write(&path, "\u{feff}one\ntwo one\n").unwrap();
        let mut result = Vec::new();
        replace(&path, ("one", "three"), Options::default(), &mut result).unwrap();
        let report = String::from_utf8(result).unwrap();
        assert!(
            report.starts_with("matches=2 ") && report.contains(" bytes=19 "),
            "{report}"
        );
        assert_eq!(
            std::fs::read(&path).unwrap(),
            "\u{feff}one\ntwo one\n".as_bytes()
        );
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1);
        std::fs::remove_dir_all(dir).unwrap();
    }
    #[test]
    fn a_search_reports_costs_but_no_contents() {
        let path = std::env::temp_dir().join(format!("stratapad-find-{}.txt", std::process::id()));
        std::fs::write(&path, "secret one\nSecret secret\n").unwrap();
        let mut result = Vec::new();
        search(&path, "secret", Options::default(), &mut result).unwrap();
        let report = String::from_utf8(result).unwrap();
        assert!(report.contains("matches=3 rows=2 first_ms="), "{report}");
        assert!(!report.to_lowercase().contains("secret"));
        assert!(search(&path, "a\nb", Options::default(), io::sink()).is_err());
        std::fs::remove_file(path).unwrap();
    }
    #[test]
    fn missing_document_identifies_preview_failure() {
        let missing = std::env::temp_dir()
            .join(format!("stratapad-missing-{}", std::process::id()))
            .join("missing.txt");
        let err = run(&missing, io::sink()).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::NotFound);
        assert!(err.to_string().contains("preview"));
    }
    #[test]
    fn report_contains_costs_and_offsets_but_no_contents() {
        use std::{fs, io::Write};
        let path = std::env::temp_dir().join(format!("stratapad-bench-{}.txt", std::process::id()));
        fs::File::create_new(&path)
            .unwrap()
            .write_all(b"private\r\nx\nlast")
            .unwrap();
        let mut result = Vec::new();
        run(&path, &mut result).unwrap();
        fs::remove_file(path).unwrap();
        let report = String::from_utf8(result).unwrap();
        for field in [
            "bytes=15 ",
            "lines=3 ",
            "first_ms=",
            "index_ms=",
            "jump_max_ms=",
            "last_offset=11 ",
            "private_bytes=",
        ] {
            assert!(report.contains(field), "{field} missing in {report}");
        }
        assert!(!report.contains("private\r") && !report.contains("private\\r"));
        if cfg!(windows) {
            assert!(
                report
                    .split_once("private_bytes=")
                    .unwrap()
                    .1
                    .trim()
                    .parse::<usize>()
                    .unwrap()
                    > 0
            );
        }
    }
}
