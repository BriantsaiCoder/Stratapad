use memmap2::Mmap;
mod publish;
mod replace;
pub use publish::publish_fixture_dir;
pub(crate) use replace::{DENIES_WRITING, NOTHING, draft, examine, hold, replace, settle, touched};
use std::{
    fs::File,
    io::{self, Read, Seek, SeekFrom},
    path::{Path, PathBuf},
};

/// One name for each file as far as the system tells names apart. It ignores
/// the letter case and has two ways to write an absolute path.
pub fn fold(path: &Path) -> String {
    let text = path.to_string_lossy();
    if !cfg!(windows) {
        return text.into_owned();
    }
    let text = match (text.strip_prefix(r"\\?\UNC\"), text.strip_prefix(r"\\?\")) {
        (Some(share), _) => format!(r"\\{share}"),
        (_, Some(local)) => local.into(),
        _ => text.into_owned(),
    };
    text.to_lowercase()
}

const SAMPLE: usize = 64 * 1024;
const ROW_BYTES: usize = 1024;

#[derive(Debug, thiserror::Error)]
pub enum FixtureError {
    #[error("cannot identify disk {number}, last interface error: {source}")]
    DiskLookup {
        number: u32,
        #[source]
        source: Box<FixtureError>,
    },
    #[error("{operation} {path}: {source}")]
    Access {
        operation: String,
        path: PathBuf,
        #[source]
        source: Box<FixtureError>,
    },
    #[error("invalid UTF-8 at byte {offset}: {source}")]
    Utf8 {
        offset: usize,
        #[source]
        source: std::str::Utf8Error,
    },
    #[error("{operation} PnP node {node} at depth {depth}: {source}")]
    DeviceNode {
        operation: &'static str,
        node: u32,
        depth: u32,
        #[source]
        source: Box<FixtureError>,
    },
    #[error("{0}")]
    Io(#[from] io::Error),
    #[error("cannot verify benchmark volume: {0}")]
    VolumeQuery(String),
    #[error("{0}")]
    VolumePolicy(String),
    #[error("invalid M0 fixture: {0}")]
    Format(&'static str),
    #[error("fixture resized; close and reopen")]
    Resized,
}

impl FixtureError {
    fn at(self, operation: impl Into<String>, path: &Path) -> Self {
        Self::Access {
            operation: operation.into(),
            path: path.to_owned(),
            source: Box::new(self),
        }
    }
}

#[cfg(windows)]
mod volume;
#[cfg(windows)]
pub(crate) use volume::drive_hint;
#[cfg(not(windows))]
pub(crate) fn drive_hint(_: &Path) -> crate::Drive {
    crate::Drive::Unknown
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Fixture {
    Big,
    Mixed,
    Long,
}

impl Fixture {
    pub fn name(self) -> &'static str {
        match self {
            Self::Big => "big.log",
            Self::Mixed => "mixed.log",
            Self::Long => "long.log",
        }
    }
}

pub struct FixtureSource {
    path: PathBuf,
    map: Option<Mmap>,
    file: File,
    len: usize,
    long: bool,
}

impl FixtureSource {
    pub fn open(fixture: Fixture, ci: bool) -> Result<Self, FixtureError> {
        Self::load(&Self::fixture_path(fixture, ci)?, fixture, false)
    }

    /// Explicit M0 benchmark only, on isolated local fixtures created by xtask.
    pub fn open_benchmark(fixture: Fixture, ci: bool) -> Result<Self, FixtureError> {
        Self::load(&Self::fixture_path(fixture, ci)?, fixture, true)
    }

    fn fixture_path(fixture: Fixture, ci: bool) -> Result<PathBuf, FixtureError> {
        let dir = if ci { "testdata/ci" } else { "testdata/local" };
        // Run standalone cross-compiled tests from crates/core, just like Cargo.
        let path = if cfg!(test) {
            Path::new("../..").join(dir)
        } else {
            Path::new(dir).to_owned()
        };
        // Keep the original M0 trial data readable without regenerating 1 GiB.
        let batch = path.join("fixtures");
        let nested = batch
            .try_exists()
            .map_err(|e| FixtureError::Io(e).at("locate", &batch))?;
        Ok(if nested { batch } else { path }.join(fixture.name()))
    }

    fn load(path: &Path, fixture: Fixture, benchmark: bool) -> Result<Self, FixtureError> {
        Self::open_file(path, fixture, benchmark).map_err(|e| e.at("open", path))
    }

    fn open_file(path: &Path, fixture: Fixture, benchmark: bool) -> Result<Self, FixtureError> {
        if !path.symlink_metadata()?.is_file() {
            return Err(FixtureError::Format("expected a regular file"));
        }
        let mut options = File::options();
        options.read(true);
        let mut file = if benchmark {
            #[cfg(windows)]
            {
                use std::os::windows::fs::OpenOptionsExt;
                let file = options.share_mode(1).open(path)?; // FILE_SHARE_READ only
                volume::require_fixed_volume(&file, path)?;
                file
            }
            #[cfg(not(windows))]
            options.open(path)?
        } else {
            options.open(path)?
        };
        let metadata = file.metadata()?;
        if !metadata.is_file() {
            return Err(FixtureError::Format("opened handle is not a regular file"));
        }
        let len = usize::try_from(metadata.len()).map_err(io::Error::other)?;
        let map = if benchmark && cfg!(windows) {
            lock_fixture(&file, path)?;
            // SAFETY: Only the isolated Windows benchmark maps generated fixtures.
            // The retained read-only handle denies write/delete sharing, including
            // conflicting existing writers. Drop the mapping before the handle.
            Some(unsafe { Mmap::map(&file) }.map_err(|e| FixtureError::Io(e).at("map", path))?)
        } else {
            None
        };
        let mut sample = vec![0; len.min(SAMPLE)];
        file.read_exact(&mut sample)?;
        let long = !sample.contains(&b'\n');
        if sample.is_empty() || long != (fixture == Fixture::Long) || sample.contains(&0) {
            return Err(FixtureError::Format("unexpected sample"));
        }
        Ok(Self {
            path: path.to_owned(),
            map,
            file,
            len,
            long,
        })
    }

    pub fn bytes(&self) -> usize {
        self.len
    }

    pub fn viewport(
        &mut self,
        offset: &mut usize,
        seek: Option<f32>,
        delta: i32,
        rows: usize,
        width: usize,
    ) -> Result<(Vec<String>, f32), FixtureError> {
        self.read_viewport(offset, seek, delta, rows, width)
            .map_err(|e| e.at("read", &self.path))
    }

    fn read_viewport(
        &mut self,
        offset: &mut usize,
        seek: Option<f32>,
        delta: i32,
        rows: usize,
        width: usize,
    ) -> Result<(Vec<String>, f32), FixtureError> {
        if self.file.metadata()?.len() != self.len as u64 {
            return Err(FixtureError::Resized);
        }
        let rows = rows.clamp(1, 120);
        let width = width.clamp(1, 512);
        let byte = seek
            .map_or(*offset, |p| {
                (self.len as f64 * p.clamp(0., 1.) as f64) as usize
            })
            .min(self.len);
        let mut buf;
        // Include enough context for reverse scroll, seek alignment and EOF clamping.
        let step = delta.clamp(-256, 256);
        let (start, data) = if let Some(map) = &self.map {
            (0, &map[..])
        } else {
            let (back, ahead) = if self.long {
                (
                    width + step.unsigned_abs() as usize,
                    width + step.unsigned_abs() as usize,
                )
            } else {
                (
                    (rows + 2 + (-step).max(0) as usize) * ROW_BYTES,
                    (rows + 2 + step.max(0) as usize) * ROW_BYTES,
                )
            };
            let start = byte.saturating_sub(back);
            let end = byte.saturating_add(ahead).min(self.len);
            buf = vec![0; end - start];
            self.file.seek(SeekFrom::Start(start as u64))?;
            self.file.read_exact(&mut buf)?;
            (start, &buf[..])
        };
        let mut pos = byte - start;
        if seek.is_some() && !self.long {
            pos = row_start(data, pos)?;
        }
        let mut lines = view(data, self.long, &mut pos, step, rows, width, start)?;
        let mut limit = self.len;
        if self.long {
            limit = limit.saturating_sub(width);
        } else if start + data.len() == self.len
            && limit.saturating_sub(start + pos) <= rows * ROW_BYTES
        {
            // Only consult the last page when the viewport is near EOF.
            let mut last = data.len();
            for _ in 0..rows {
                last = row_start(data, last.saturating_sub(1))?;
            }
            limit = start + last;
            if pos > last {
                pos = last;
                lines = view(data, false, &mut pos, 0, rows, width, start)?;
            }
        }
        *offset = start + pos;
        Ok((lines, *offset as f32 / limit.max(1) as f32))
    }
}

fn lock_fixture(file: &File, path: &Path) -> Result<(), FixtureError> {
    file.try_lock_shared().map_err(|error| {
        // Rust normalizes a conflicting lock to WouldBlock without an OS code.
        let source = match error {
            std::fs::TryLockError::WouldBlock => {
                io::Error::new(io::ErrorKind::WouldBlock, "conflicting file lock")
            }
            std::fs::TryLockError::Error(source) => source,
        };
        FixtureError::Io(source).at("lock", path)
    })
}

// Seeking can land inside a multi-byte character. Find LF before decoding.
fn row_start(data: &[u8], byte: usize) -> Result<usize, FixtureError> {
    let start = byte.saturating_sub(ROW_BYTES);
    match data[start..byte].iter().rposition(|&b| b == b'\n') {
        Some(i) => Ok(start + i + 1),
        None if start == 0 => Ok(0),
        None => Err(FixtureError::Format("unbounded row")),
    }
}

// Rows in big.log and mixed.log are bounded by the generator. long.log is
// ASCII so its horizontal position is also a byte offset.
fn view(
    data: &[u8],
    long: bool,
    offset: &mut usize,
    delta: i32,
    rows: usize,
    width: usize,
    base: usize,
) -> Result<Vec<String>, FixtureError> {
    if long {
        *offset = offset
            .saturating_add_signed(delta as isize)
            .min(data.len().saturating_sub(width));
        let end = (*offset + width).min(data.len());
        return Ok(vec![
            String::from_utf8_lossy(&data[*offset..end]).into_owned(),
        ]);
    }
    let next = |start: usize| -> Result<usize, FixtureError> {
        let end = (start + ROW_BYTES).min(data.len());
        match data[start..end].iter().position(|&b| b == b'\n') {
            Some(i) => Ok(start + i + 1),
            None if end == data.len() => Ok(end),
            None => Err(FixtureError::Format("overlong row")),
        }
    };
    let mut pos = (*offset).min(data.len());
    for _ in 0..delta.clamp(-256, 256).unsigned_abs() {
        if delta < 0 {
            if pos == 0 {
                break;
            }
            pos = row_start(data, pos - 1)?;
        } else {
            let end = next(pos)?;
            if end == data.len() {
                break;
            }
            pos = end;
        }
    }
    *offset = pos;
    let mut result = Vec::with_capacity(rows);
    while pos < data.len() && result.len() < rows {
        let end = next(pos)?;
        let line = std::str::from_utf8(&data[pos..end])
            .map_err(|source| FixtureError::Utf8 {
                offset: base + pos + source.valid_up_to(),
                source,
            })?
            .trim_end_matches(['\r', '\n']);
        result.push(if line.contains('\t') {
            super::expand_tabs(line)
        } else {
            line.to_owned()
        });
        pos = end;
    }
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn both_ways_to_write_an_absolute_path_are_one_name() {
        if cfg!(windows) {
            for path in [r"\\?\UNC\Srv\A", r"\\SRV\a"] {
                assert_eq!(fold(Path::new(path)), r"\\srv\a");
            }
            assert_eq!(fold(Path::new(r"\\?\C:\A")), r"c:\a");
        } else {
            assert_eq!(fold(Path::new("/A/b")), "/A/b");
        }
    }

    #[test]
    fn conflicting_lock_reports_would_block_and_allows_retry() {
        let path = std::env::temp_dir().join(format!("stratapad-lock-{}.log", std::process::id()));
        let owner = File::create_new(&path).unwrap();
        let reader = File::open(&path).unwrap();
        owner.try_lock().unwrap();
        let error = lock_fixture(&reader, &path).unwrap_err();
        owner.unlock().unwrap();
        lock_fixture(&reader, &path).unwrap();
        reader.unlock().unwrap();
        drop(reader);
        drop(owner);
        std::fs::remove_file(&path).unwrap();
        assert!(
            error.to_string().contains("conflicting file lock"),
            "{error}"
        );
        let FixtureError::Access {
            source,
            path: actual,
            ..
        } = error
        else {
            panic!("{error}")
        };
        assert_eq!(actual, path);
        assert!(matches!(*source, FixtureError::Io(e) if e.kind() == io::ErrorKind::WouldBlock));
    }

    #[test]
    fn errors_identify_the_file_and_bad_utf8_offset() {
        let path = std::env::temp_dir().join(format!("stratapad-input-{}.log", std::process::id()));
        let missing = FixtureSource::load(&path, Fixture::Big, false)
            .err()
            .unwrap();
        assert!(
            missing.to_string().contains(&path.display().to_string()),
            "{missing}"
        );
        let mut f = File::create_new(&path).unwrap();
        std::io::Write::write_all(&mut f, b"ok\nx\xff\n").unwrap();
        drop(f);
        let mut src = FixtureSource::load(&path, Fixture::Big, false).unwrap();
        let error = src.viewport(&mut 0, None, 0, 5, 80).unwrap_err();
        drop(src);
        std::fs::remove_file(&path).unwrap();
        assert!(error.to_string().contains(&path.display().to_string()));
        assert!(error.to_string().contains("byte 4"), "{error}");
        assert!(matches!(
            view(b"x\xff\n", false, &mut 0, 0, 1, 10, 8192),
            Err(FixtureError::Utf8 { offset: 8193, .. })
        ));
    }

    #[test]
    fn forward_backward_and_edges() {
        let mut pos = 0;
        let data = "a\r\n晶圓\r\nc".as_bytes();
        assert_eq!(view(data, false, &mut pos, 1, 1, 10, 0).unwrap(), ["晶圓"]);
        assert_eq!(view(data, false, &mut pos, 99, 2, 10, 0).unwrap(), ["c"]);
        assert_eq!(
            view(data, false, &mut pos, -1, 2, 10, 0).unwrap(),
            ["晶圓", "c"]
        );
        assert_eq!(view(data, false, &mut pos, -20, 1, 10, 0).unwrap(), ["a"]);
        assert!(view(&[b'x'; 2048], false, &mut pos, 0, 2, 10, 0).is_err());
    }

    #[test]
    fn long_row_is_sliced_before_decoding() {
        let mut pos = 0;
        assert_eq!(
            view(b"0123456789", true, &mut pos, 5000, 1, 4, 0).unwrap(),
            ["6789"]
        );
        assert_eq!(
            view(b"0123456789", true, &mut pos, -1, 1, 4, 0).unwrap(),
            ["5678"]
        );
    }

    #[test]
    #[ignore = "requires cargo xtask gen-testdata --ci"]
    fn controlled_mapping() {
        let mut ordinary = FixtureSource::open(Fixture::Big, true).unwrap();
        assert!(ordinary.map.is_none());
        #[cfg(not(windows))]
        let mut source = FixtureSource::open_benchmark(Fixture::Big, true).unwrap();
        #[cfg(windows)]
        let mut source = match volume::require_fixed_volume(&ordinary.file, &ordinary.path) {
            Ok(()) => {
                let mapped = FixtureSource::open_benchmark(Fixture::Big, true).unwrap();
                assert!(mapped.map.is_some());
                assert!(File::options().write(true).open(&ordinary.path).is_err());
                mapped
            }
            // Hosted Windows runners can expose removable NVMe storage. D06
            // requires rejection there, even for a generated benchmark file.
            Err(policy) => {
                assert!(policy.is_policy_refusal(), "{policy}");
                let rejected = FixtureSource::open_benchmark(Fixture::Big, true)
                    .err()
                    .expect("a removable volume must not be mapped");
                assert!(rejected.is_policy_refusal(), "{rejected}");
                assert_eq!(
                    rejected.to_string(),
                    format!("open {}: {policy}", ordinary.path.display())
                );
                let bounded = FixtureSource::open(Fixture::Big, true).unwrap();
                assert!(bounded.map.is_none());
                bounded
            }
        };
        assert!(source.bytes() >= 64 * 1024 * 1024);
        let mut offset = 0;
        let (rows, _) = source.viewport(&mut offset, None, 2, 20, 100).unwrap();
        assert_eq!(rows.len(), 20);
        assert!(rows[0].starts_with("000000003 "));
        for requested in [0.5, 1.0, 0.0] {
            let (lines, actual) = source
                .viewport(&mut offset, Some(requested), 0, 20, 100)
                .unwrap();
            assert_eq!(lines.len(), 20);
            assert!((actual - requested).abs() < 0.0001);
            assert!(lines[0][..9].parse::<usize>().is_ok());
            let mut other = 0;
            assert_eq!(
                ordinary
                    .viewport(&mut other, Some(requested), 0, 20, 100)
                    .unwrap(),
                (lines, actual)
            );
            assert_eq!(offset, other);
        }
        let mut long = FixtureSource::open(Fixture::Long, true).unwrap();
        let (lines, end) = long.viewport(&mut offset, Some(1.), 0, 20, 100).unwrap();
        assert_eq!(end, 1.);
        assert_eq!(lines[0].len(), 100);
        assert_eq!(offset, 100 * 1024 * 1024 - 100);
    }
}
