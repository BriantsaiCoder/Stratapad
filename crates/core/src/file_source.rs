use memmap2::Mmap;
use std::{
    fs::File,
    io::{self, Read, Seek, SeekFrom},
    path::Path,
};

const SAMPLE: usize = 64 * 1024;
const ROW_BYTES: usize = 1024;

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
    pub fn open(fixture: Fixture, ci: bool) -> io::Result<Self> {
        Self::open_fixture(fixture, ci, false)
    }

    /// Explicit M0 benchmark only, on isolated local fixtures created by xtask.
    pub fn open_benchmark(fixture: Fixture, ci: bool) -> io::Result<Self> {
        Self::open_fixture(fixture, ci, true)
    }

    fn open_fixture(fixture: Fixture, ci: bool, benchmark: bool) -> io::Result<Self> {
        let dir = if ci { "testdata/ci" } else { "testdata/local" };
        // Run standalone cross-compiled tests from crates/core, just like Cargo.
        let path = if cfg!(test) {
            Path::new("../..").join(dir)
        } else {
            Path::new(dir).to_owned()
        }
        .join(fixture.name());
        Self::load(&path, fixture, benchmark)
            .map_err(|e| io::Error::new(e.kind(), format!("open {}: {e}", path.display())))
    }

    fn load(path: &Path, fixture: Fixture, benchmark: bool) -> io::Result<Self> {
        if !path.symlink_metadata()?.is_file() {
            return Err(io::Error::other("expected a regular fixture"));
        }
        let mut options = File::options();
        options.read(true);
        let mut file = if benchmark {
            #[cfg(windows)]
            {
                use std::os::windows::fs::OpenOptionsExt;
                use std::path::{Component, Prefix};
                let local = path.canonicalize()?;
                if !matches!(local.components().next(), Some(Component::Prefix(p)) if matches!(p.kind(), Prefix::Disk(_) | Prefix::VerbatimDisk(_)))
                {
                    return Err(io::Error::other("benchmark requires a local drive"));
                }
                options.share_mode(1).open(local)? // FILE_SHARE_READ only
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
            return Err(io::Error::other("unexpected M0 fixture format"));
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
    ) -> io::Result<(Vec<String>, f32)> {
        if self.file.metadata()?.len() != self.len as u64 {
            return Err(io::Error::other("fixture resized; close and reopen"));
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
fn row_start(data: &[u8], byte: usize) -> io::Result<usize> {
    let start = byte.saturating_sub(ROW_BYTES);
    match data[start..byte].iter().rposition(|&b| b == b'\n') {
        Some(i) => Ok(start + i + 1),
        None if start == 0 => Ok(0),
        None => Err(io::Error::other("unbounded fixture row")),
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
) -> io::Result<Vec<String>> {
    if long {
        *offset = offset
            .saturating_add_signed(delta as isize)
            .min(data.len().saturating_sub(width));
        let end = (*offset + width).min(data.len());
        return Ok(vec![
            String::from_utf8_lossy(&data[*offset..end]).into_owned(),
        ]);
    }
    let next = |start: usize| -> io::Result<usize> {
        let end = (start + ROW_BYTES).min(data.len());
        match data[start..end].iter().position(|&b| b == b'\n') {
            Some(i) => Ok(start + i + 1),
            None if end == data.len() => Ok(end),
            None => Err(io::Error::other("unexpected overlong row")),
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
            .map_err(io::Error::other)?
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
        assert!(
            File::options()
                .write(true)
                .open("../../testdata/ci/big.log")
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
