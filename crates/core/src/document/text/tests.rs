use super::*;
use crate::document::{
    buffer::{Buffer, Edit},
    tests::sample,
};
use proptest::{collection::vec, prelude::*, sample::Index};

fn open(path: &Path, encoding: &str) -> Buffer {
    let source = FileSource::open_as(path, encoding).unwrap();
    let index = source.start_index().unwrap().finish(&source).unwrap();
    Buffer::new(index).unwrap()
}

fn all(buffer: &Buffer) -> String {
    let never = AtomicBool::new(false);
    buffer.text(0..buffer.len(), &never).unwrap()
}

/// The text again from its chunks, and the position of every character.
fn joined(snapshot: &Snapshot) -> (String, Vec<u64>) {
    let (mut text, mut offsets) = (String::new(), Vec::new());
    let never = AtomicBool::new(false);
    let read = snapshot.read(&never, false, |chunk| {
        let end = chunk.range.end.min(chunk.text.len());
        let part = std::str::from_utf8(&chunk.text[chunk.range.start..end]).unwrap();
        assert_eq!(
            chunk.inside,
            !text.is_empty() && !text.ends_with(['\r', '\n'])
        );
        let offset = |(i, _)| chunk.offset(chunk.range.start + i);
        offsets.extend(part.char_indices().map(offset));
        text.push_str(part);
        ControlFlow::Continue(chunk.range.end)
    });
    read.unwrap();
    (text, offsets)
}

#[test]
fn long_lines_are_cut_between_characters_and_keep_their_context() {
    let line = "中文x".repeat(BLOCK / 2);
    let text = format!("a\r\n{line}\r{line}\nend");
    sample(text.as_bytes(), |path| {
        let buffer = open(path, "utf-8");
        let (read, offsets) = joined(&buffer.now());
        assert!(read == text);
        assert!(
            offsets
                .iter()
                .copied()
                .eq(text.char_indices().map(|c| c.0 as u64))
        );
        let mut cuts = 0;
        let never = AtomicBool::new(false);
        let read = buffer.now().read(&never, false, |chunk| {
            if chunk.inside {
                cuts += 1;
                assert!(chunk.range.start >= 4, "text before the cut");
            }
            if chunk.range.end < chunk.text.len() {
                assert!(chunk.text.len() - chunk.range.end >= OVERLAP);
            }
            ControlFlow::Continue(chunk.range.end)
        });
        read.unwrap();
        assert!(cuts > 2);
    });
}

#[test]
fn blocks_that_are_read_ahead_fit_together() {
    let line = format!("x{}\n", "中文".repeat(20));
    for encoding in ["utf-8", "big5", "utf-16le"] {
        let mut text = line.repeat(6 * BLOCK / 160);
        let raw = match encoding {
            "utf-16le" => text.encode_utf16().flat_map(u16::to_le_bytes).collect(),
            _ => Encoding::for_label(encoding.as_bytes())
                .unwrap()
                .encode(&text)
                .0
                .into_owned(),
        };
        sample(&raw, |path| {
            let mut buffer = open(path, encoding);
            let source = buffer.now().source.clone();
            let before = source.reads.load(Ordering::Relaxed);
            assert!(joined(&buffer.now()).0 == text);
            let reads = source.reads.load(Ordering::Relaxed) - before;
            assert_eq!(reads, raw.len().div_ceil(BLOCK), "each block once");
            // Behind an edit the text goes on elsewhere: far away, in the block
            // that was read ahead, and within the first one.
            let lines = text.len() / line.len();
            let unit = raw.len() / lines;
            let near = BLOCK / unit;
            for gone in [lines / 2..lines - 1, near - 1..near + 4, 0..1] {
                let at = |i: usize| (i * unit) as u64;
                buffer
                    .edit(at(gone.start)..at(gone.end), "new\n", Edit::Other, 0..0)
                    .unwrap();
                text.replace_range(gone.start * line.len()..gone.end * line.len(), "new\n");
            }
            assert!(joined(&buffer.now()).0 == text);
            // Nobody waits for a block that is not read any more.
            let (now, stop) = (buffer.now(), AtomicBool::new(false));
            let read = now.read(&stop, false, |chunk| {
                stop.store(true, Ordering::Relaxed);
                ControlFlow::Continue(chunk.range.end)
            });
            assert!(read.is_err());
        });
    }
}

#[test]
fn a_block_that_cannot_be_read_ahead_ends_the_text() {
    let line = "0123456\n";
    sample(line.repeat(4 * BLOCK / line.len()).as_bytes(), |path| {
        let buffer = open(path, "utf-8");
        let never = AtomicBool::new(false);
        let mut chunks = 0;
        let read = buffer.now().read(&never, false, |chunk| {
            chunks += 1;
            std::fs::write(path, "short").unwrap();
            ControlFlow::Continue(chunk.range.end)
        });
        assert_eq!(read.unwrap_err().kind(), io::ErrorKind::InvalidData);
        assert!(chunks < 4);
    });
}

#[test]
fn replaced_ranges_are_one_step_and_an_empty_line_can_close() {
    sample(b"x1\rx\nx2 x\r\nx", |path| {
        let mut buffer = open(path, "utf-8");
        buffer.marks.extend([2, 3, 4]);
        let spot = |start, len, text| Spot { start, len, text };
        let spots = [spot(0, 1, 2), spot(3, 1, 0), spot(8, 1, 1), spot(11, 1, 2)];
        let never = AtomicBool::new(false);
        let text = "中".repeat(5).replace('中', "y");
        let plan = |buffer: &Buffer| {
            let now = buffer.now();
            now.replace(&spots, text.clone(), &never, &AtomicU64::new(0))
        };
        let late = plan(&buffer).unwrap();
        let new = plan(&buffer).unwrap();
        assert_eq!(buffer.replace(new, 1..2, (2, 1)).unwrap(), 6);
        assert_eq!(all(&buffer), "yy1\r\nx2 y\r\nyy");
        assert_eq!((buffer.lines(), buffer.dirty()), (3, true));
        assert!(buffer.marks.iter().eq(&[2, 3]));
        assert!(
            buffer.replace(late, 0..0, (1, 0)).is_err(),
            "made for other text"
        );
        let (caret, change) = buffer.undo().unwrap();
        assert_eq!((caret, all(&buffer).as_str()), (1..2, "x1\rx\nx2 x\r\nx"));
        assert_eq!((change.added, buffer.dirty()), (12, false));
        assert!(buffer.marks.iter().eq(&[2, 3, 4]));
        assert_eq!(buffer.redo().unwrap().0, 6);
        assert_eq!(all(&buffer), "yy1\r\nx2 y\r\nyy");
    });
}

#[test]
fn a_new_text_that_ends_within_a_character_is_refused() {
    sample(b"axb", |path| {
        let (never, done) = (AtomicBool::new(false), AtomicU64::new(0));
        for text in [1, 4] {
            let (start, len) = (1, 1);
            let spot = Spot { start, len, text };
            let now = open(path, "utf-8").now();
            let new = now.replace(&[spot], "中".into(), &never, &done);
            assert_eq!(new.err().unwrap().kind(), io::ErrorKind::InvalidInput);
        }
    });
}

#[test]
fn a_file_that_was_never_counted_is_not_replaced_in() {
    sample(b"a\nb", |path| {
        let (never, done) = (AtomicBool::new(false), AtomicU64::new(0));
        let text = Snapshot::of(&FileSource::open(path).unwrap());
        let (start, len) = (2, 1);
        let spot = Spot {
            start,
            len,
            text: 1,
        };
        let new = text.replace(&[spot], "x".into(), &never, &done);
        assert_eq!(new.err().unwrap().kind(), io::ErrorKind::InvalidInput);
    });
}

#[test]
fn a_long_text_for_one_range_comes_in_pieces() {
    sample(b"axb", |path| {
        let mut buffer = open(path, "utf-8");
        let long = "中".repeat(TYPED);
        let spot = Spot {
            start: 1,
            len: 1,
            text: long.len() as u32,
        };
        let (never, done) = (AtomicBool::new(false), AtomicU64::new(0));
        let new = buffer
            .now()
            .replace(&[spot], long.clone(), &never, &done)
            .unwrap();
        // An edit scans the pieces it touches.
        assert!(new.pieces.iter().all(|p| p.len <= TYPED as u64));
        buffer.replace(new, 0..0, (1, 0)).unwrap();
        assert!(all(&buffer) == format!("a{long}b"));
    });
}

#[test]
fn wanted_lines_come_whole_and_with_their_number() {
    let long = "y".repeat(3 * BLOCK);
    let text = format!("one\r\ntwo\rthree\n{long}\n\nlast");
    sample(text.as_bytes(), |path| {
        let snapshot = open(path, "utf-8").now();
        let at = |line: &str| text.find(line).unwrap() as u64;
        let spots = [
            at("two") + 1,
            at("two") + 3,
            at(&long) + 5,
            text.len() as u64,
        ];
        let mut found: Vec<(u64, String)> = Vec::new();
        let never = AtomicBool::new(false);
        let read = snapshot.lines(spots, &never, |line, part| {
            let part = std::str::from_utf8(part).unwrap();
            match line {
                0 => found.last_mut().unwrap().1.push_str(part),
                line => found.push((line, part.into())),
            }
            Ok(())
        });
        read.unwrap();
        assert!(found == [(2, "two".into()), (4, long.clone()), (6, "last".into())]);
        // The same as a file, which is there as a whole or not at all.
        let out = path.with_extension("found");
        std::fs::write(&out, "before").unwrap();
        let stop = AtomicBool::new(true);
        assert!(
            snapshot
                .export(
                    &out,
                    &Expected::Same(Stamp::of(&out).unwrap()),
                    "\n",
                    spots,
                    &stop
                )
                .is_err()
        );
        assert_eq!(std::fs::read_to_string(&out).unwrap(), "before");
        let kept = snapshot.export(&out, &Expected::Free, "\n", spots, &never);
        assert!(matches!(kept, Err(SaveError::Changed)));
        assert_eq!(std::fs::read_to_string(&out).unwrap(), "before");
        assert_eq!(
            snapshot
                .export(
                    &out,
                    &Expected::Same(Stamp::of(&out).unwrap()),
                    "\r\n",
                    spots,
                    &never
                )
                .unwrap()
                .0,
            3
        );
        let expected = format!("2\ttwo\r\n4\t{long}\r\n6\tlast\r\n");
        assert!(std::fs::read_to_string(&out).unwrap() == expected);
        std::fs::remove_file(out).unwrap();
    });
}

#[test]
fn an_export_can_be_stopped_until_the_end_and_holds_only_text() {
    sample(b"ab\xffc\nb\n", |path| {
        let snapshot = open(path, "utf-8").now();
        let dir = tempfile::tempdir().unwrap();
        let out = dir.path().join("out.txt");
        std::fs::write(&out, "old").unwrap();
        let stop = AtomicBool::new(false);
        let last = [0]
            .into_iter()
            .inspect(|_| stop.store(true, Ordering::Relaxed));
        assert!(
            snapshot
                .export(
                    &out,
                    &Expected::Same(Stamp::of(&out).unwrap()),
                    "\n",
                    last,
                    &stop
                )
                .is_err()
        );
        assert_eq!(std::fs::read(&out).unwrap(), b"old");
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
        let never = AtomicBool::new(false);
        // Nobody agreed to replace what somebody else has just written.
        let last = [0]
            .into_iter()
            .inspect(|_| std::fs::write(&out, "newer").unwrap());
        let failed = snapshot
            .export(
                &out,
                &Expected::Same(Stamp::of(&out).unwrap()),
                "\n",
                last,
                &never,
            )
            .err();
        assert!(matches!(failed, Some(SaveError::Changed)));
        assert_eq!(std::fs::read(&out).unwrap(), b"newer");
        // Nor what came before the export began.
        let agreed = Stamp::of(&out).unwrap();
        std::fs::write(&out, "newest").unwrap();
        let failed = snapshot.export(&out, &Expected::Same(agreed), "\n", [0], &never);
        assert!(failed.is_err());
        assert_eq!(std::fs::read(&out).unwrap(), b"newest");
        // Not even if the size and the time of the last write stay the same.
        let pause = || std::thread::sleep(std::time::Duration::from_millis(50));
        pause();
        let asked = std::time::Instant::now();
        let agreed = Stamp::of(&out).unwrap();
        let untouched = Expected::Untouched(agreed.clone(), asked);
        let last = [0].into_iter().inspect(|_| {
            pause();
            std::fs::write(&out, "secret").unwrap();
            let file = std::fs::File::options().write(true).open(&out).unwrap();
            file.set_modified(agreed.modified.unwrap()).unwrap();
        });
        let failed = snapshot.export(&out, &untouched, "\n", last, &never);
        assert_eq!(Stamp::of(&out).unwrap(), agreed);
        assert!(matches!(failed, Err(SaveError::Changed)), "{failed:?}");
        assert_eq!(std::fs::read(&out).unwrap(), b"secret");
        snapshot
            .export(
                &out,
                &Expected::Same(Stamp::of(&out).unwrap()),
                "\n",
                [0],
                &never,
            )
            .unwrap();
        assert_eq!(std::fs::read_to_string(&out).unwrap(), "1\tab\u{fffd}c\n");
    });
}

#[cfg(unix)]
#[test]
fn an_export_leaves_rights_and_links_as_they_are() {
    use std::os::unix::fs::{PermissionsExt, symlink};
    sample(b"one\n", |path| {
        let snapshot = open(path, "utf-8").now();
        let dir = tempfile::tempdir().unwrap();
        let (out, link) = (dir.path().join("out.txt"), dir.path().join("link"));
        std::fs::write(&out, "old").unwrap();
        symlink(&out, &link).unwrap();
        let never = AtomicBool::new(false);
        for mode in [0o640, 0o600] {
            let rights = std::fs::Permissions::from_mode(mode);
            std::fs::set_permissions(&out, rights).unwrap();
            snapshot
                .export(
                    &out,
                    &Expected::Same(Stamp::of(&out).unwrap()),
                    "\n",
                    [0],
                    &never,
                )
                .unwrap();
            assert_eq!(std::fs::read(&out).unwrap(), b"1\tone\n");
            assert_eq!(out.metadata().unwrap().permissions().mode() & 0o777, mode);
        }
        // Nobody else reads what the owner closed off while it was written.
        let mode = |mode| std::fs::set_permissions(&out, PermissionsExt::from_mode(mode)).unwrap();
        mode(0o644);
        let old = Stamp::of(&out).unwrap();
        let last = [0].into_iter().inspect(|_| mode(0o600));
        snapshot
            .export(&out, &Expected::Same(old), "\n", last, &never)
            .unwrap();
        assert_eq!(out.metadata().unwrap().permissions().mode() & 0o777, 0o600);
        // A link still leads to the same file, which has the new content.
        std::fs::write(&out, "old").unwrap();
        let old = Expected::Same(Stamp::of(&link).unwrap());
        snapshot.export(&link, &old, "\n", [0], &never).unwrap();
        assert!(link.is_symlink());
        assert_eq!(std::fs::read(&out).unwrap(), b"1\tone\n");
    });
}

#[cfg(windows)]
#[test]
fn a_protected_file_is_not_exported_over() {
    sample(b"one\n", |path| {
        let dir = tempfile::tempdir().unwrap();
        let out = dir.path().join("out.txt");
        std::fs::write(&out, "old").unwrap();
        let protect = |on| {
            let mut rights = out.metadata().unwrap().permissions();
            rights.set_readonly(on);
            std::fs::set_permissions(&out, rights).unwrap();
        };
        protect(true);
        let old = Expected::Same(Stamp::of(&out).unwrap());
        let never = AtomicBool::new(false);
        let failed = open(path, "utf-8")
            .now()
            .export(&out, &old, "\n", [0], &never);
        assert!(matches!(failed, Err(SaveError::Io(_))), "{failed:?}");
        assert_eq!(std::fs::read(&out).unwrap(), b"old");
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
        protect(false);
    });
}

#[test]
fn a_line_is_whole_even_if_only_its_end_is_wanted() {
    let long = "中y".repeat(BLOCK);
    let text = format!("one\n{long}x\nend");
    let wide: Vec<u8> = text.encode_utf16().flat_map(u16::to_le_bytes).collect();
    for (data, encoding, at) in [
        (text.as_bytes(), "utf-8", 4 + long.len()),
        (&wide, "utf-16le", 2 * (4 + 2 * BLOCK)),
    ] {
        sample(data, |path| {
            let snapshot = open(path, encoding).now();
            let mut found = Vec::new();
            let never = AtomicBool::new(false);
            let read = snapshot.lines([at as u64], &never, |line, part| {
                assert_eq!(line, if found.is_empty() { 2 } else { 0 });
                found.extend_from_slice(part);
                Ok(())
            });
            read.unwrap();
            assert!(found == format!("{long}x").as_bytes(), "{encoding}");
        });
    }
}

#[test]
fn text_around_a_position_starts_with_a_character() {
    let wide: Vec<u8> = "中😀文".encode_utf16().flat_map(u16::to_le_bytes).collect();
    sample(&wide, |path| {
        let mut buffer = open(path, "utf-16le");
        buffer.edit(2..2, "a中é", crate::Edit::Other, 0..0).unwrap();
        let whole = "中a中é😀文";
        assert_eq!(all(&buffer), whole);
        let row = buffer.row(1).unwrap();
        for before in 0..=buffer.len() {
            let part = buffer.around(row, buffer.len(), before, 0).unwrap();
            assert!(whole.ends_with(part.text()), "{before}: {}", part.text());
            assert!(buffer.len() - part.offset(0) <= before);
        }
    });
}

fn word() -> impl Strategy<Value = String> {
    "[ab中é😀\r\n ]{0,12}"
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(if cfg!(windows) { 64 } else { 256 }))]

    #[test]
    fn replacing_all_equals_plain_text(
        text in "[ab中é\r\n ]{0,60}",
        encoding in prop::sample::select(vec!["utf-8", "utf-16le", "utf-16be", "gb18030"]),
        edits in vec((any::<Index>(), any::<Index>(), word()), 0..5),
        new in prop::sample::select(vec!["", "z", "zz中"]),
    ) {
        let label = Encoding::for_label(encoding.as_bytes()).unwrap();
        let data = match encoding {
            "utf-16le" => text.encode_utf16().flat_map(u16::to_le_bytes).collect(),
            "utf-16be" => text.encode_utf16().flat_map(u16::to_be_bytes).collect(),
            _ => label.encode(&text).0.into_owned(),
        };
        sample(&data, |path| {
            let mut buffer = open(path, encoding);
            for (from, to, typed) in &edits {
                let (_, mut stops) = joined(&buffer.now());
                stops.push(buffer.len());
                let ends = [from, to].map(|i| stops[i.index(stops.len())]);
                let range = ends[0].min(ends[1])..ends[0].max(ends[1]);
                buffer.edit(range, typed, crate::Edit::Other, 0..0).unwrap();
            }
            let (before, stops) = joined(&buffer.now());
            assert_eq!(before, all(&buffer));
            let stop = |i: usize| stops.get(i).copied().unwrap_or(buffer.len());
            let hits = before.chars().enumerate().filter(|(_, c)| "a中".contains(*c));
            let spots: Vec<_> = hits
                .map(|(i, _)| Spot {
                    start: stop(i),
                    len: (stop(i + 1) - stop(i)) as u32,
                    text: new.len() as u32,
                })
                .collect();
            let never = AtomicBool::new(false);
            let plan = buffer.now().replace(
                &spots,
                new.repeat(spots.len()),
                &never,
                &AtomicU64::new(0),
            );
            buffer.replace(plan.unwrap(), 0..0, (1, 0)).unwrap();
            let after = before.replace(['a', '中'], new);
            assert_eq!(all(&buffer), after);
            // A buffer that reads the text anew has to agree.
            let rows = (1..=buffer.lines()).map(|line| {
                let row = buffer.row(line).unwrap();
                buffer.text(row.start..row.end, &never).unwrap()
            });
            let ends = after.replace("\r\n", "\n").replace('\r', "\n");
            assert!(rows.eq(ends.split('\n')), "{after:?}");
            buffer.undo();
            assert_eq!(all(&buffer), before);
        });
    }
}

#[test]
fn an_excerpt_shows_a_place_like_a_page_does() {
    let text = "一\u{301}中文 abc\r\n\tde中f\n\n尾é";
    let wide = |order: fn(u16) -> [u8; 2]| text.encode_utf16().flat_map(order).collect();
    let files: [(&str, Vec<u8>); 3] = [
        ("utf-8", text.into()),
        ("utf-16le", wide(u16::to_le_bytes)),
        ("utf-16be", wide(u16::to_be_bytes)),
    ];
    let never = AtomicBool::new(false);
    for (label, data) in files {
        sample(&data, |path| {
            let buffer = open(path, label);
            let (_, places) = joined(&buffer.now());
            let last = [buffer.len()];
            let chars = text.chars().zip(places);
            // No match is within a line ending.
            let places = chars.filter(|c| c.0 != '\n').map(|c| c.1).chain(last);
            let spots: Vec<_> = places
                .map(|at| (buffer.offset(buffer.line(at).unwrap()).unwrap(), at))
                .collect();
            for before in [0, 1, 2, 5, 100] {
                let mut seen = 0;
                let snapshot = Snapshot::of(buffer.source());
                let visit = snapshot.visit(&spots, &never, |chunk, i| {
                    assert_eq!(i, seen);
                    seen += 1;
                    let (head, at) = spots[i];
                    let found = chunk.excerpt(head, at, before, 100);
                    let row = buffer.row(buffer.line(at).unwrap()).unwrap();
                    let page = buffer.around(row, at, before, 100).unwrap();
                    assert_eq!((found.text(), found.cut), (page.text(), page.cut));
                    assert_eq!(found.find(at), page.find(at));
                    assert_eq!(found.offset(0), page.offset(0));
                });
                visit.unwrap();
                assert_eq!(seen, spots.len());
            }
        });
    }
}

#[test]
fn an_excerpt_is_short_and_survives_a_file_that_is_another_one_now() {
    let text = "中x".repeat(SAMPLE);
    let never = AtomicBool::new(false);
    sample(format!("a\n{text}\n").as_bytes(), |path| {
        let source = FileSource::open(path).unwrap();
        let snapshot = Snapshot::of(&source);
        let places = [(2, 2), (2, 2 + 4 * 1000), (2, 2 + 4 * 60_000), (3, 1 << 30)];
        let mut found = Vec::new();
        let each = |chunk: &Chunk, i: usize| {
            let (head, at) = places[i];
            let part = chunk.excerpt(head, at, 8, 10);
            found.push((part.text().to_owned(), part.cut));
        };
        snapshot.visit(&places, &never, each).unwrap();
        let end = "中x中x中";
        let first = (end.to_owned(), (false, true));
        let later = (format!("中x中x{end}"), (true, true));
        assert_eq!(found, [first, later.clone(), later]);
    });
    // The place was the start of a character before.
    for (data, label) in [
        ("中中\n中".as_bytes(), "utf-8"),
        (b"\xa4\xa4\xa4\xa4\n", "big5"),
    ] {
        sample(data, |path| {
            let snapshot = Snapshot::of(&FileSource::open_as(path, label).unwrap());
            for at in 0..12 {
                let visit = snapshot.visit(&[(0, at)], &never, |chunk, _| {
                    for before in 0..4 {
                        chunk.excerpt(at.min(1), at, before, 1).shown(10);
                    }
                });
                visit.unwrap();
            }
        });
    }
}
