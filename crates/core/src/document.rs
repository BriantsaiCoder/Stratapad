use chardetng::{EncodingDetector, Iso2022JpDetection, Utf8Detection};
use encoding_rs::{Encoding, UTF_8};
use std::{
    fs::File,
    io::{self, Read},
    path::Path,
};

const SAMPLE: usize = 64 * 1024;

pub struct FileSource {
    pub preview: String,
    pub encoding: &'static Encoding,
    pub bom: usize,
    pub bytes: u64,
    binary: bool,
    log: bool,
    long: bool,
    protected: bool,
}

fn detect(bytes: &[u8], eof: bool) -> &'static Encoding {
    if std::str::from_utf8(bytes)
        .err()
        .is_none_or(|err| !eof && err.error_len().is_none())
    {
        return UTF_8;
    }
    let mut detector = EncodingDetector::new(Iso2022JpDetection::Deny);
    detector.feed(bytes, eof);
    detector.guess(Some(b"tw"), Utf8Detection::Deny)
}

impl FileSource {
    pub fn is_large(&self) -> bool {
        self.bytes >= 100 * 1024 * 1024
    }
    pub fn read_only(&self) -> bool {
        self.protected || self.binary || self.bytes > 200 * 1024 * 1024
    }
    pub fn is_log(&self) -> bool {
        self.log
    }
    pub fn binary(&self) -> bool {
        self.binary
    }
    pub fn long_line(&self) -> bool {
        self.long
    }
    pub fn open(path: &Path) -> io::Result<Self> {
        if !path.metadata()?.is_file() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "expected a regular file",
            ));
        }
        let mut file = File::open(path)?;
        let metadata = file.metadata()?;
        if !metadata.is_file() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "expected a regular file",
            ));
        }
        let mut bytes = vec![0; metadata.len().min(SAMPLE as u64) as usize];
        file.read_exact(&mut bytes)?;
        let eof = metadata.len() == bytes.len() as u64;
        let (encoding, bom) = Encoding::for_bom(&bytes).unwrap_or_else(|| (detect(&bytes, eof), 0));
        let mut decoder = encoding.new_decoder_without_bom_handling();
        let mut preview =
            String::with_capacity(decoder.max_utf8_buffer_length(bytes.len()).unwrap());
        let (status, _, _) = decoder.decode_to_string(&bytes[bom..], &mut preview, eof);
        debug_assert_eq!(status, encoding_rs::CoderResult::InputEmpty);
        let binary = preview.contains('\0');
        let log = path
            .extension()
            .is_some_and(|s| s.eq_ignore_ascii_case("log"))
            || matches!(
                path.file_name().and_then(|s| s.to_str()),
                Some("syslog" | "messages")
            )
            || preview
                .lines()
                .take(8)
                .filter(|s| {
                    s.split_ascii_whitespace()
                        .any(|w| matches!(w, "INFO" | "WARN" | "ERROR" | "DEBUG"))
                })
                .count()
                >= 2;
        let long = bytes.len() == SAMPLE && !preview.contains(['\n', '\r']);
        if binary {
            preview = preview.replace('\0', "␀");
        }
        Ok(Self {
            preview,
            encoding,
            bom,
            bytes: metadata.len(),
            binary,
            log,
            long,
            protected: metadata.permissions().readonly(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        fs,
        io::Write,
        sync::atomic::{AtomicUsize, Ordering},
    };

    fn sample(data: &[u8], check: impl FnOnce(&Path)) {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let path = std::env::temp_dir().join(format!(
            "stratapad-{}-{}.LOG",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::File::create_new(&path)
            .unwrap()
            .write_all(data)
            .unwrap();
        check(&path);
        fs::remove_file(path).unwrap();
    }

    #[test]
    fn preview_respects_bom_and_incomplete_characters() {
        for data in [
            b"\xef\xbb\xbf\xe4\xb8\xad".as_slice(),
            b"\xff\xfe\x2d\x4e",
            b"\xfe\xff\x4e\x2d",
        ] {
            sample(data, |p| {
                assert_eq!(FileSource::open(p).unwrap().preview, "中")
            });
        }
        let mut text = "a".repeat(65535);
        text.push('中');
        sample(text.as_bytes(), |p| {
            assert_eq!(FileSource::open(p).unwrap().preview.len(), 65535)
        });
    }

    #[test]
    fn traditional_chinese_without_bom() {
        let text = "這是一份繁體中文測試文件，編輯器可以正確閱讀資料。";
        let (bytes, _, errors) = encoding_rs::BIG5.encode(text);
        assert!(!errors);
        sample(&bytes, |p| {
            assert_eq!(FileSource::open(p).unwrap().preview, text)
        });
    }

    #[test]
    fn conservative_modes_use_independent_size_and_content_hints() {
        sample(b"x\0y", |p| {
            let doc = FileSource::open(p).unwrap();
            assert!(doc.binary() && doc.read_only() && !doc.is_large());
            assert_eq!(doc.preview, "x␀y");
        });
        sample(&[b'a'; 65536], |p| {
            let doc = FileSource::open(p).unwrap();
            assert!(doc.long_line() && doc.is_log());
            assert!(!doc.binary() && !doc.read_only());
        });
        sample(b"", |p| {
            let mut f = fs::File::options().write(true).open(p).unwrap();
            f.write_all(&[b'b'; 65536]).unwrap();
            for mb in [100, 200] {
                for step in [-1i64, 0, 1] {
                    let size = (mb * 1024 * 1024 + step) as u64;
                    f.set_len(size).unwrap();
                    let doc = FileSource::open(p).unwrap();
                    assert_eq!(doc.is_large(), mb == 200 || step >= 0);
                    assert_eq!(doc.read_only(), mb == 200 && step > 0);
                }
            }
        });
    }
}
