use std::fs::{self, File};
use std::io::{self, BufWriter, Write};
use std::path::Path;

const WORDS: [&str; 11] = [
    "INFO",
    "WARN",
    "ERROR",
    "DCT",
    "SWT",
    "測試站",
    "晶圓",
    "handler",
    "prober",
    "timeout",
    "重試",
];
const MIB: usize = 1024 * 1024;

// A fixed local sequence keeps fixtures reproducible across Rust versions.
struct Sequence(u64);
impl Sequence {
    fn next(&mut self, limit: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 % limit as u64) as usize
    }
    fn word(&mut self) -> &'static str {
        WORDS[self.next(WORDS.len())]
    }
}

#[derive(Default, Debug, PartialEq)]
struct Stats {
    bytes: usize,
    rows: usize,
    removed: usize,
    inserted: usize,
    replaced: usize,
}

fn generate(
    mut original: impl Write,
    mut changed: impl Write,
    target: usize,
    eol: &str,
) -> io::Result<Stats> {
    use std::fmt::Write as _;
    let (mut data, mut edits) = (Sequence(42), Sequence(7));
    let mut stats = Stats::default();
    let mut line = String::with_capacity(160);
    while stats.bytes < target {
        stats.rows += 1;
        line.clear();
        write!(line, "{:09} {}", stats.rows, data.word()).expect("writing to String");
        for _ in 0..3 + data.next(10) {
            line.push(' ');
            line.push_str(data.word());
        }
        line.push_str(eol);
        stats.bytes += line.len();
        original.write_all(line.as_bytes())?;
        if stats.rows.is_multiple_of(5000) {
            match edits.next(3) {
                0 => {
                    stats.removed += 1;
                    continue;
                }
                1 => {
                    if let Some(pos) = line.find("INFO") {
                        line.replace_range(pos..pos + 4, "INF0");
                        stats.replaced += 1;
                    }
                }
                _ => {
                    write!(changed, "inserted line{eol}")?;
                    stats.inserted += 1;
                }
            }
        }
        changed.write_all(line.as_bytes())?;
    }
    original.flush()?;
    changed.flush()?;
    Ok(stats)
}

fn output(dir: &Path, name: &str) -> io::Result<BufWriter<File>> {
    let path = dir.join(name);
    File::create_new(&path)
        .map(BufWriter::new)
        .map_err(|e| io::Error::new(e.kind(), format!("{}: {e}", path.display())))
}

fn main() -> io::Result<()> {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    if args.first().is_none_or(|s| s != "gen-testdata")
        || args.iter().skip(1).any(|s| s != "--ci" && s != "--crlf")
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "cargo xtask gen-testdata [--ci] [--crlf]",
        ));
    }
    let ci = args.iter().any(|s| s == "--ci");
    let eol = if args.iter().any(|s| s == "--crlf") {
        "\r\n"
    } else {
        "\n"
    };
    let dir = Path::new(if ci { "testdata/ci" } else { "testdata/local" });
    fs::create_dir_all(dir)?;
    let size = if ci { 64 } else { 1024 };
    let stats = generate(
        output(dir, "big.log")?,
        output(dir, "changed.log")?,
        size * MIB,
        eol,
    )?;
    let mut long = output(dir, "long.log")?;
    let chunk = [b'X'; 8192];
    for _ in 0..100 * MIB / chunk.len() {
        long.write_all(&chunk)?;
    }
    long.flush()?;
    let mut mixed = output(dir, "mixed.log")?;
    for n in 1..=100 {
        write!(
            mixed,
            "{n:09} INFO\t晶圓 測試站\tA中B e\u{301} 👩‍💻 ① !@# [] <> {eol}"
        )?;
    }
    mixed.flush()?;
    writeln!(
        io::stdout().lock(),
        "{}  {stats:?}  changed_rows={}",
        dir.display(),
        stats.rows - stats.removed + stats.inserted
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn deterministic_crlf_and_real_edits() {
        let mut a = Vec::new();
        let mut b = Vec::new();
        let s = generate(&mut a, &mut b, 4 * MIB, "\r\n").unwrap();
        assert!((4 * MIB..4 * MIB + 160).contains(&s.bytes));
        assert_eq!(a.len(), s.bytes);
        assert_eq!(
            s,
            generate(io::sink(), io::sink(), 4 * MIB, "\r\n").unwrap()
        );
        let a = String::from_utf8(a).unwrap();
        let b = String::from_utf8(b).unwrap();
        assert_eq!(s.rows, a.matches("\r\n").count());
        assert_eq!(b.lines().count(), s.rows - s.removed + s.inserted);
        assert_eq!(b.matches("INF0").count(), s.replaced);
        assert_eq!(b.matches("inserted line\r\n").count(), s.inserted);
        assert_ne!(a, b);
    }
}
