use super::file_error;
use std::{io, path::Path, time::Instant};
use stratapad_core::FileSource;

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
        doc.read_only(),
        doc.is_log(),
        doc.drive,
        index.long_line
    ).map_err(|e|file_error("write benchmark report for",path,e))
}

#[cfg(test)]
mod tests {
    use super::*;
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
