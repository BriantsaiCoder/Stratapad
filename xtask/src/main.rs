mod bench;
use std::fs::{self, File};
use std::io::{self, BufWriter, Write};
use std::path::{Path, PathBuf};
use stratapad_search::Options;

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

fn file_error(operation: &str, path: &Path, source: io::Error) -> io::Error {
    io::Error::new(
        source.kind(),
        stratapad_core::FixtureError::Access {
            operation: operation.to_owned(),
            path: path.to_owned(),
            source: Box::new(source.into()),
        },
    )
}

struct Output<W> {
    path: PathBuf,
    writer: W,
}

impl<W: Write> Write for Output<W> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.writer
            .write(bytes)
            .map_err(|e| file_error("write", &self.path, e))
    }
    fn write_all(&mut self, bytes: &[u8]) -> io::Result<()> {
        self.writer
            .write_all(bytes)
            .map_err(|e| file_error("write", &self.path, e))
    }
    fn flush(&mut self) -> io::Result<()> {
        self.writer
            .flush()
            .map_err(|e| file_error("flush", &self.path, e))
    }
}

fn output(dir: &Path, name: &str) -> io::Result<Output<BufWriter<File>>> {
    let path = dir.join(name);
    let file = File::create_new(&path).map_err(|e| file_error("create", &path, e))?;
    Ok(Output {
        path,
        writer: BufWriter::new(file),
    })
}

fn main() -> io::Result<()> {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    if let [cmd, path] = args.as_slice()
        && (cmd == "bench-open" || cmd == "bench-save")
    {
        let path = Path::new(path);
        return if cmd == "bench-open" {
            bench::run(path, io::stdout().lock())
        } else {
            bench::save(path, io::stdout().lock())
        };
    }
    if let [cmd, path, rest @ ..] = args.as_slice()
        && (cmd == "bench-search" || cmd == "bench-replace")
        && let Some(rest) = rest.iter().map(|s| s.to_str()).collect::<Option<Vec<_>>>()
        && let Some((texts, flags)) = rest.split_at_checked(1 + usize::from(cmd == "bench-replace"))
        && flags
            .iter()
            .all(|s| ["--case", "--word", "--regex"].contains(s))
    {
        let on = |name: &str| flags.contains(&name);
        let options = Options {
            case: on("--case"),
            word: on("--word"),
            regex: on("--regex"),
        };
        let (path, out) = (Path::new(path), io::stdout().lock());
        return match texts {
            [text, new] => bench::replace(path, (text, new), options, out),
            _ => bench::search(path, texts[0], options, out),
        };
    }
    if let [cmd, folder, text, rest @ ..] = args.as_slice()
        && cmd == "bench-files"
        && let Some(text) = text.to_str()
        && let Some(names) = match rest {
            [] => Some(""),
            [flag, names] if flag == "--names" => names.to_str(),
            _ => None,
        }
    {
        return bench::files(Path::new(folder), text, names, io::stdout().lock());
    }
    if args.len() == 1 && args[0] == "gen-files" {
        let dir = Path::new("testdata/files");
        let bytes = publish(dir, write_many)?;
        // As with the other fixtures, a closed pipe changes nothing.
        let _ = writeln!(io::stdout(), "{}  bytes={bytes}", dir.display());
        return Ok(());
    }
    if args.first().is_none_or(|s| s != "gen-testdata")
        || args.iter().skip(1).any(|s| s != "--ci" && s != "--crlf")
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "cargo xtask gen-testdata [--ci] [--crlf] | cargo xtask gen-files | cargo xtask bench-open <path> | cargo xtask bench-save <path> | cargo xtask bench-search <path> <text> [--case] [--word] [--regex] | cargo xtask bench-replace <path> <text> <new> [--case] [--word] [--regex] | cargo xtask bench-files <folder> <text> [--names <patterns>]",
        ));
    }
    let ci = args.iter().any(|s| s == "--ci");
    let eol = if args.iter().any(|s| s == "--crlf") {
        "\r\n"
    } else {
        "\n"
    };
    let dir = Path::new(if ci { "testdata/ci" } else { "testdata/local" });
    let stats = publish(dir, |staging| write_fixtures(staging, ci, eol))?;
    report_published(dir, &stats, io::stdout().lock());
    Ok(())
}

fn report_published(dir: &Path, stats: &Stats, mut out: impl Write) {
    // Publication is complete. A closed pipe must not prompt an unsafe retry.
    let _ = writeln!(
        out,
        "{}  {stats:?}  changed_rows={}",
        dir.display(),
        stats.rows - stats.removed + stats.inserted
    );
}

fn publish<T>(dir: &Path, write: impl FnOnce(&Path) -> io::Result<T>) -> io::Result<T> {
    if dir.try_exists().map_err(|e| file_error("check", dir, e))? {
        return Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            dir.display().to_string(),
        ));
    }
    let parent = dir.parent().expect("fixture directory has a parent");
    fs::create_dir_all(parent).map_err(|e| file_error("create", parent, e))?;
    // Never reuse or remove a staging directory left by a previous process.
    let mut staging = dir.with_extension(format!("staging-{}", std::process::id()));
    for attempt in 1.. {
        match fs::create_dir(&staging) {
            Ok(()) => break,
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists && attempt < 100 => {
                staging = dir.with_extension(format!("staging-{}-{attempt}", std::process::id()));
            }
            Err(e) => {
                return Err(file_error("create staging", &staging, e));
            }
        }
    }
    let result = write(&staging).and_then(|stats| {
        stratapad_core::publish_fixture_dir(&staging, dir)
            .map_err(|e| file_error(&format!("publish {} to", staging.display()), dir, e))?;
        Ok(stats)
    });
    if result.is_err()
        && let Err(e) = fs::remove_dir_all(&staging)
    {
        let _ = writeln!(io::stderr(), "cleanup {}: {e}", staging.display());
    }
    result
}

/// Texts in `gen-files`. The needle is in every 100th of them.
const FILES: usize = 10_000;
const NEEDLE: &str = "needle-42";

/// Write many small files in 100 folders, some more that Git ignores, and some
/// that are no text. Return the bytes of the texts.
fn write_many(dir: &Path) -> io::Result<u64> {
    let mut data = Sequence(42);
    let mut bytes = 0;
    let put = |path: PathBuf, content: &[u8]| {
        fs::write(&path, content).map_err(|e| file_error("write", &path, e))
    };
    put(dir.join(".gitignore"), b"*.tmp\n")?;
    for folder in 0..100 {
        let at = dir.join(format!("part-{folder:02}"));
        fs::create_dir(&at).map_err(|e| file_error("create", &at, e))?;
        for n in 0..FILES / 100 {
            let id = folder * 100 + n;
            let mut text = String::new();
            // About 1 to 32 KiB, 16 on average.
            let size = 1024 * (1 + data.next(32));
            let needle = (id % 100 == 99).then_some(size / 2);
            let mut told = false;
            while text.len() < size {
                if needle.is_some_and(|at| !told && text.len() >= at) {
                    text.push_str(NEEDLE);
                    told = true;
                }
                text.push_str(data.word());
                text.push(if data.next(8) == 0 { '\n' } else { ' ' });
            }
            let kind = ["cs", "log", "txt", "json"][id % 4];
            put(at.join(format!("{id:05}.{kind}")), text.as_bytes())?;
            bytes += text.len() as u64;
        }
        for n in 0..5 {
            put(at.join(format!("{n}.tmp")), NEEDLE.as_bytes())?;
        }
        put(at.join("0.bin"), b"\0\x01needle-42\0")?;
    }
    Ok(bytes)
}

fn write_fixtures(dir: &Path, ci: bool, eol: &str) -> io::Result<Stats> {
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
    for (name, expected) in [
        ("big.log", Some(stats.bytes as u64)),
        ("changed.log", None),
        ("long.log", Some((100 * MIB) as u64)),
        ("mixed.log", None),
    ] {
        let path = dir.join(name);
        let len = path
            .metadata()
            .map_err(|e| file_error("verify", &path, e))?
            .len();
        if len == 0 || expected.is_some_and(|size| len != size) {
            return Err(io::Error::other(format!(
                "verify {}: incomplete fixture ({len} bytes)",
                path.display()
            )));
        }
    }
    Ok(stats)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn long_destination_is_published_without_overwriting() {
        let base = std::env::temp_dir().join(format!("stratapad-long-{}", std::process::id()));
        fs::create_dir(&base).unwrap();
        let dir = base.join("a".repeat(140)).join("b".repeat(140)).join("ci");
        let result = publish(&dir, |_| Ok(Stats::default()));
        let published = dir.is_dir();
        let other = dir.with_file_name("race");
        let conflict = publish(&other, |_| {
            fs::create_dir(&other)?;
            Ok(Stats::default())
        });
        let preserved = other.is_dir();
        fs::remove_dir_all(base).unwrap();
        result.unwrap();
        assert!(published);
        assert_eq!(conflict.unwrap_err().kind(), io::ErrorKind::AlreadyExists);
        assert!(preserved);
    }
    #[test]
    fn interrupted_staging_does_not_block_retry() {
        let dir = std::env::temp_dir().join(format!("stratapad-retry-{}", std::process::id()));
        let stale = dir.with_extension(format!("staging-{}", std::process::id()));
        fs::create_dir(&stale).unwrap();
        let result = publish(&dir, |stage| {
            assert!(!dir.exists());
            output(stage, "big.log")?.write_all(b"complete")?;
            Ok(Stats::default())
        });
        fs::remove_dir(&stale).unwrap();
        result.unwrap();
        assert_eq!(dir.join("big.log").metadata().unwrap().len(), 8);
        fs::remove_file(dir.join("big.log")).unwrap();
        fs::remove_dir(dir).unwrap();
    }
    #[test]
    fn publish_fails_if_another_creator_claims_the_destination() {
        let dir = std::env::temp_dir().join(format!("stratapad-race-{}", std::process::id()));
        let result = publish(&dir, |_| {
            fs::create_dir(&dir)?;
            Ok(Stats::default())
        });
        fs::remove_dir(&dir).unwrap();
        let error = result.unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::AlreadyExists);
        assert!(error.to_string().contains(&dir.display().to_string()));
    }
    #[test]
    fn failed_generation_never_publishes_partial_files() {
        let dir = std::env::temp_dir().join(format!("stratapad-fixtures-{}", std::process::id()));
        struct Full;
        impl Write for Full {
            fn write(&mut self, _: &[u8]) -> io::Result<usize> {
                Err(io::Error::from_raw_os_error(112))
            }
            fn flush(&mut self) -> io::Result<()> {
                Err(io::Error::from_raw_os_error(112))
            }
        }
        for op in ["write", "flush"] {
            let failure = publish(&dir, |tmp| {
                output(tmp, "big.log")?.write_all(b"incomplete")?;
                let mut changed = Output {
                    path: tmp.join("changed.log"),
                    writer: Full,
                };
                if op == "flush" {
                    changed.flush()?;
                } else {
                    changed.write_all(b"edit")?;
                }
                Ok(Stats::default())
            })
            .unwrap_err();
            let message = failure.to_string();
            assert!(
                message.contains(op) && message.contains("changed.log"),
                "{message}"
            );
            let mut cause = failure.get_ref().unwrap() as &dyn std::error::Error;
            while let Some(source) = cause.source() {
                cause = source;
            }
            assert_eq!(
                cause.downcast_ref::<io::Error>().unwrap().raw_os_error(),
                Some(112)
            );
            assert!(!dir.exists());
        }
        publish(&dir, |_| Ok(Stats::default())).unwrap();
        assert_eq!(
            publish::<()>(&dir, |_| unreachable!()).unwrap_err().kind(),
            io::ErrorKind::AlreadyExists
        );
        fs::remove_dir(&dir).unwrap();
    }
    #[test]
    fn a_closed_summary_pipe_does_not_undo_publication() {
        let dir = std::env::temp_dir().join(format!("stratapad-summary-{}", std::process::id()));
        let stats = publish(&dir, |_| Ok(Stats::default())).unwrap();
        let (reader, writer) = io::pipe().unwrap();
        drop(reader);
        report_published(&dir, &stats, writer);
        assert!(dir.is_dir());
        fs::remove_dir(dir).unwrap();
    }

    #[test]
    fn a_search_in_many_files_tells_when_the_first_was_found() {
        let dir = std::env::temp_dir().join(format!("stratapad-many-{}", std::process::id()));
        let bytes = publish(&dir, write_many).unwrap();
        assert!((140 << 20..190 << 20).contains(&bytes), "{bytes}");
        let run = |names: &str| {
            let mut out = Vec::new();
            bench::files(&dir, NEEDLE, names, &mut out).unwrap();
            String::from_utf8(out).unwrap()
        };
        let (all, some) = (run(""), run("*.json;*.tmp"));
        fs::remove_dir_all(&dir).unwrap();
        let counts = "files=10001 binary=100 matches=100 found_files=100 failed=0 first_ms=";
        assert!(all.starts_with(counts), "{all}");
        assert!(
            some.starts_with("files=2500 binary=0 matches=100 "),
            "{some}"
        );
    }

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
