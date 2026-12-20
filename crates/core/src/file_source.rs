use memmap2::Mmap;
use std::{
    fs::File,
    io::{self, Read, Seek, SeekFrom},
    path::{Path, PathBuf},
};

const SAMPLE: usize = 64 * 1024;
const ROW_BYTES: usize = 1024;

#[derive(Debug, thiserror::Error)]
pub enum FixtureError {
    #[error(transparent)]
    Io(#[from] io::Error),
    #[error("benchmark requires a fixed local volume")]
    UnsupportedVolume,
    #[error("invalid M0 fixture: {0}")]
    Format(&'static str),
    #[error("fixture resized; close and reopen")]
    Resized,
}

#[cfg(windows)]
fn require_fixed_volume(file: &File) -> Result<(), FixtureError> {
    use std::os::windows::io::AsRawHandle;
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetFinalPathNameByHandleW(
            handle: *mut std::ffi::c_void,
            path: *mut u16,
            len: u32,
            flags: u32,
        ) -> u32;
        fn GetDriveTypeW(root: *const u16) -> u32;
    }
    const VOLUME_NAME_GUID: u32 = 1;
    const DRIVE_FIXED: u32 = 3;
    let mut path = vec![0u16; 32768];
    // SAFETY: File owns a live handle. The writable length is in UTF-16 units.
    let n = unsafe {
        GetFinalPathNameByHandleW(
            file.as_raw_handle(),
            path.as_mut_ptr(),
            path.len() as u32,
            VOLUME_NAME_GUID,
        )
    } as usize;
    if n == 0 {
        return Err(io::Error::last_os_error().into());
    }
    if n >= path.len() {
        return Err(FixtureError::UnsupportedVolume);
    }
    let end = path[..n]
        .windows(2)
        .position(|pair| pair == [b'}' as u16, b'\\' as u16])
        .ok_or(FixtureError::UnsupportedVolume)?
        + 2;
    path[end] = 0;
    // SAFETY: The volume GUID root ends with a backslash and a NUL in this buffer.
    if unsafe { GetDriveTypeW(path.as_ptr()) } != DRIVE_FIXED {
        return Err(FixtureError::UnsupportedVolume);
    }
    Ok(())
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

pub struct FileSource {
    map: Option<Mmap>,
    file: File,
    len: usize,
    long: bool,
}

impl FileSource {
    pub fn open(fixture: Fixture, ci: bool) -> Result<Self, FixtureError> {
        Self::load(&Self::fixture_path(fixture, ci)?, fixture, false)
    }

    /// Explicit M0 benchmark only, on isolated local fixtures created by xtask.
    pub fn open_benchmark(fixture: Fixture, ci: bool) -> Result<Self, FixtureError> {
        Self::load(&Self::fixture_path(fixture, ci)?, fixture, true)
    }

    fn fixture_path(fixture: Fixture, ci: bool) -> io::Result<PathBuf> {
        let dir = if ci { "testdata/ci" } else { "testdata/local" };
        // Run standalone cross-compiled tests from crates/core, just like Cargo.
        let path = if cfg!(test) {
            Path::new("../..").join(dir)
        } else {
            Path::new(dir).to_owned()
        };
        // Keep the original M0 trial data readable without regenerating 1 GiB.
        let batch = path.join("fixtures");
        Ok(if batch.try_exists()? { batch } else { path }.join(fixture.name()))
    }

    fn load(path: &Path, fixture: Fixture, benchmark: bool) -> Result<Self, FixtureError> {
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
                require_fixed_volume(&file)?;
                file
            }
            #[cfg(not(windows))]
            options.open(path)?
        } else {
            options.open(path)?
        };
        let len = usize::try_from(file.metadata()?.len()).map_err(io::Error::other)?;
        let map = if benchmark && cfg!(windows) {
            file.try_lock_shared()
                .map_err(|e| io::Error::other(format!("lock: {e}")))?;
            // SAFETY: Only the isolated Windows benchmark maps generated fixtures.
            // The retained read-only handle denies write/delete sharing, including
            // conflicting existing writers. Drop the mapping before the handle.
            Some(
                unsafe { Mmap::map(&file) }
                    .map_err(|e| io::Error::new(e.kind(), format!("map: {e}")))?,
            )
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
        let mut lines = view(data, self.long, &mut pos, step, rows, width)?;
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
                lines = view(data, false, &mut pos, 0, rows, width)?;
            }
        }
        *offset = start + pos;
        Ok((lines, *offset as f32 / limit.max(1) as f32))
    }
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
            .map_err(|_| FixtureError::Format("invalid UTF-8"))?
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
    fn forward_backward_and_edges() {
        let mut pos = 0;
        let data = "a\r\n晶圓\r\nc".as_bytes();
        assert_eq!(view(data, false, &mut pos, 1, 1, 10).unwrap(), ["晶圓"]);
        assert_eq!(view(data, false, &mut pos, 99, 2, 10).unwrap(), ["c"]);
        assert_eq!(
            view(data, false, &mut pos, -1, 2, 10).unwrap(),
            ["晶圓", "c"]
        );
        assert_eq!(view(data, false, &mut pos, -20, 1, 10).unwrap(), ["a"]);
        assert!(view(&[b'x'; 2048], false, &mut pos, 0, 2, 10).is_err());
    }

    #[test]
    fn long_row_is_sliced_before_decoding() {
        let mut pos = 0;
        assert_eq!(
            view(b"0123456789", true, &mut pos, 5000, 1, 4).unwrap(),
            ["6789"]
        );
        assert_eq!(
            view(b"0123456789", true, &mut pos, -1, 1, 4).unwrap(),
            ["5678"]
        );
    }

    #[test]
    #[ignore = "requires cargo xtask gen-testdata --ci"]
    fn controlled_mapping() {
        let mut source = FileSource::open_benchmark(Fixture::Big, true).unwrap();
        #[cfg(windows)]
        assert!(source.map.is_some());
        #[cfg(windows)]
        assert!(
            File::options()
                .write(true)
                .open(FileSource::fixture_path(Fixture::Big, true).unwrap())
                .is_err()
        );
        let mut ordinary = FileSource::open(Fixture::Big, true).unwrap();
        assert!(ordinary.map.is_none());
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
        let mut long = FileSource::open(Fixture::Long, true).unwrap();
        let (lines, end) = long.viewport(&mut offset, Some(1.), 0, 20, 100).unwrap();
        assert_eq!(end, 1.);
        assert_eq!(lines[0].len(), 100);
        assert_eq!(offset, 100 * 1024 * 1024 - 100);
    }
}
