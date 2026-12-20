use memmap2::Mmap;
use std::{fs::File, io, path::Path};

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
    map: Mmap,
    file: File,
    long: bool,
}

impl FileSource {
    /// M0 only. Run in a trusted local test workspace with no external writers.
    pub fn open(fixture: Fixture, ci: bool) -> io::Result<Self> {
        let dir = if ci { "testdata/ci" } else { "testdata/local" };
        // Run standalone cross-compiled tests from crates/core, just like Cargo.
        let path = if cfg!(test) {
            Path::new("../..").join(dir)
        } else {
            Path::new(dir).to_owned()
        }
        .join(fixture.name());
        if !path.symlink_metadata()?.is_file() {
            return Err(io::Error::other("expected a regular fixture"));
        }
        let file = File::open(path)?;
        file.try_lock_shared().map_err(io::Error::other)?;
        // SAFETY: Only immutable, locally generated M0 fixtures are mapped.
        // xtask uses create_new, never rewrites the file, and we retain its lock.
        // External mutation is excluded by the controlled test setup, not by
        // the advisory lock or length check. Never use this for arbitrary paths.
        let map = unsafe { Mmap::map(&file)? };
        let sample = &map[..map.len().min(SAMPLE)];
        let long = !sample.contains(&b'\n');
        if long != (fixture == Fixture::Long) || sample.contains(&0) {
            return Err(io::Error::other("unexpected M0 fixture format"));
        }
        Ok(Self { map, file, long })
    }

    pub fn bytes(&self) -> usize {
        self.map.len()
    }

    pub fn viewport(
        &self,
        offset: &mut usize,
        seek: Option<f32>,
        delta: i32,
        rows: usize,
        width: usize,
    ) -> io::Result<(Vec<String>, f32)> {
        if self.file.metadata()?.len() != self.map.len() as u64 {
            return Err(io::Error::other("fixture resized; close and reopen"));
        }
        let rows = rows.clamp(1, 120);
        let width = width.clamp(1, 512);
        if let Some(fraction) = seek {
            let byte = (self.bytes() as f64 * fraction.clamp(0., 1.) as f64) as usize;
            *offset = if self.long {
                byte
            } else {
                row_start(&self.map, byte)?
            };
        }
        let mut lines = view(&self.map, self.long, offset, delta, rows, width)?;
        let mut limit = self.bytes();
        if self.long {
            limit = limit.saturating_sub(width);
        } else if limit.saturating_sub(*offset) <= rows * ROW_BYTES {
            // Only consult the last page when the viewport is near EOF.
            for _ in 0..rows {
                limit = row_start(&self.map, limit.saturating_sub(1))?;
            }
            if *offset > limit {
                *offset = limit;
                lines = view(&self.map, false, offset, 0, rows, width)?;
            }
        }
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
        let source = FileSource::open(Fixture::Big, true).unwrap();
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
        }
        let long = FileSource::open(Fixture::Long, true).unwrap();
        let (lines, end) = long.viewport(&mut offset, Some(1.), 0, 20, 100).unwrap();
        assert_eq!(end, 1.);
        assert_eq!(lines[0].len(), 100);
        assert_eq!(offset, 100 * 1024 * 1024 - 100);
    }
}
