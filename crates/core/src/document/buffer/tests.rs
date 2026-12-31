use super::*;
use crate::document::tests::sample;
use proptest::{collection::vec, prelude::*, sample::Index};

/// The document as plain characters with their size, and the undo history.
#[derive(Clone, Default)]
struct Model {
    chars: Vec<(char, u64)>,
}

impl Model {
    fn new(text: &str, encoding: &'static Encoding) -> Self {
        let size = |c: char| match encoding.name() {
            "UTF-8" => c.len_utf8(),
            "UTF-16LE" | "UTF-16BE" => 2 * c.len_utf16(),
            _ => encoding.encode(c.encode_utf8(&mut [0; 4])).0.len(),
        };
        let chars = text.chars().map(|c| (c, size(c) as u64)).collect();
        Self { chars }
    }
    fn text(&self) -> String {
        self.chars.iter().map(|c| c.0).collect()
    }
    fn offset(&self, at: usize) -> u64 {
        self.chars[..at].iter().map(|c| c.1).sum()
    }
    /// Rows with the character range before each line ending.
    fn rows(&self) -> Vec<(Range<usize>, usize)> {
        let (mut rows, mut start, mut i) = (Vec::new(), 0, 0);
        while i < self.chars.len() {
            let pair = (self.chars[i].0, self.chars.get(i + 1).map(|c| c.0));
            let n = match pair {
                ('\r', Some('\n')) => 2,
                ('\r' | '\n', _) => 1,
                _ => {
                    i += 1;
                    continue;
                }
            };
            rows.push((start..i, i + n));
            i += n;
            start = i;
        }
        rows.push((start..i, i));
        rows
    }
}

fn encoded(text: &str, encoding: &'static Encoding) -> Vec<u8> {
    let units = text.encode_utf16();
    match encoding.name() {
        "UTF-16LE" => [0xff, 0xfe]
            .into_iter()
            .chain(units.flat_map(u16::to_le_bytes))
            .collect(),
        "UTF-16BE" => [0xfe, 0xff]
            .into_iter()
            .chain(units.flat_map(u16::to_be_bytes))
            .collect(),
        _ => {
            let (bytes, _, lossy) = encoding.encode(text);
            assert!(!lossy);
            bytes.into_owned()
        }
    }
}

fn open(path: &Path, encoding: &str) -> Buffer {
    let source = FileSource::open_as(path, encoding).unwrap();
    let index = source.start_index().unwrap().finish(&source).unwrap();
    Buffer::new(index).unwrap()
}

fn all(buffer: &Buffer) -> String {
    buffer
        .text(0..buffer.len(), &AtomicBool::new(false))
        .unwrap()
}

/// Undo or redo, and see that nothing beside the reported change is different.
fn retrace(buffer: &mut Buffer, undo: bool) -> bool {
    let now = buffer.now();
    let change = if undo {
        buffer.undo().map(|c| c.1)
    } else {
        buffer.redo().map(|c| c.1)
    };
    let Some(Change { old, added }) = change else {
        return false;
    };
    let raw = |now: &Snapshot, range: Range<u64>| -> Vec<(bool, u64)> {
        let units = |p: Piece| (p.start..p.start + p.len).map(move |at| (p.added, at));
        let units = now.pieces.iter().copied().flat_map(units);
        let size = (range.end - range.start) as usize;
        units.skip(range.start as usize).take(size).collect()
    };
    let new = buffer.now();
    let (from, to) = (old.end, old.start + added);
    assert_eq!(raw(&now, 0..old.start), raw(&new, 0..old.start));
    assert_eq!(raw(&now, from..now.bytes()), raw(&new, to..new.bytes()));
    // Something is different at both ends of it.
    let ends = |now: &Snapshot, range: Range<u64>| {
        let units = raw(now, range);
        (units.first().copied(), units.last().copied())
    };
    let (was, is) = (ends(&now, old.clone()), ends(&new, old.start..to));
    assert!(old.is_empty() || added == 0 || was.0 != is.0 && was.1 != is.1);
    true
}

fn shown(row: &str, view: Viewport) -> String {
    let mut page = Page {
        rows: vec![String::new()],
        ..Page::default()
    };
    page.append(row, &mut 0, view);
    page.rows.pop().unwrap()
}

/// Compare every way to look at the document with the plain characters.
fn compare(buffer: &mut Buffer, model: &Model, base: &Model, spot: Index, left: usize) {
    let text = model.text();
    assert_eq!(all(buffer), text);
    let rows = model.rows();
    assert_eq!(buffer.lines(), rows.len() as u64, "{text:?}");
    let first = spot.index(rows.len());
    for (i, (row, next)) in rows.iter().enumerate().skip(first).take(4) {
        let line = i as u64 + 1;
        let want = Row {
            start: model.offset(row.start),
            end: model.offset(row.end),
            next: model.offset(*next),
        };
        assert_eq!(buffer.row(line).unwrap(), want, "{line} of {text:?}");
        for at in [want.start, want.end] {
            assert_eq!(buffer.line(at).unwrap(), line, "{at} of {text:?}");
        }
        let body: String = model.chars[row.clone()].iter().map(|c| c.0).collect();
        let (mut at, mut column, mut byte) = (want.start, 0, row.start);
        for g in body.graphemes(true) {
            assert_eq!(buffer.place(at).unwrap(), (line, column), "{body:?}");
            byte += g.chars().count();
            let next = model.offset(byte);
            assert_eq!(buffer.step(at, true).unwrap(), next, "{body:?}");
            assert_eq!(buffer.step(next, false).unwrap(), at, "{body:?}");
            column += page::cell_width(g, column);
            at = next;
        }
        assert_eq!(buffer.at(line, usize::MAX).unwrap(), want.end);
    }
    if let Some((line, at)) = buffer.landmark(first as u64 + 1) {
        let at = at - buffer.source().bom as u64;
        assert_eq!(
            at,
            model.offset(rows[line as usize - 1].0.start),
            "{text:?}"
        );
    }
    let view = Viewport {
        top: first as u64 + 1,
        left,
        rows: 5,
        width: 7,
    };
    let page = buffer.visible(view, &AtomicBool::new(false)).unwrap();
    let want: Vec<_> = rows
        .iter()
        .skip(first)
        .take(5)
        .map(|(row, _)| {
            let body: String = model.chars[row.clone()].iter().map(|c| c.0).collect();
            shown(&body, view)
        })
        .collect();
    assert_eq!(page.rows, want, "{text:?}");
    // A row without a mark exists on disk with the same line ending.
    let whole = |model: &Model| -> Vec<String> {
        let rows = model.rows();
        let whole = |(row, next): &(Range<usize>, usize)| {
            let chars = &model.chars[row.start..*next];
            chars.iter().map(|c| c.0).collect()
        };
        rows.iter().map(whole).collect()
    };
    let (disk, now) = (whole(base), whole(model));
    for i in 0..page.rows.len() {
        let marked = page.changed.get(i) == Some(&true);
        assert!(marked || disk.contains(&now[first + i]), "{i} of {text:?}");
    }
    assert!(buffer.dirty() || text == base.text());
}

#[derive(Clone, Debug)]
enum Action {
    Replace(Index, usize, String),
    Undo,
    Redo,
    Save,
}

fn action() -> impl Strategy<Value = Action> {
    let text = "[ab \t\r\n中é\u{301}👩\u{200d}💻]{0,5}";
    prop_oneof![
        4 => (any::<Index>(), 0..4usize, text).prop_map(|(at, n, s)| Action::Replace(at, n, s)),
        1 => Just(Action::Undo),
        1 => Just(Action::Redo),
        1 => Just(Action::Save),
    ]
}

proptest! {
    #![proptest_config(ProptestConfig { failure_persistence: None, ..ProptestConfig::with_cases(192) })]

    #[test]
    fn edits_match_plain_text(
        base in "[ab\t\r\n中]{0,24}",
        encoding in prop_oneof![
            Just("UTF-8"), Just("UTF-16LE"), Just("UTF-16BE"), Just("Big5"), Just("GB18030"),
        ],
        repeat in prop_oneof![15 => Just(1usize), 1 => 200..400usize],
        actions in vec((action(), any::<Index>(), 0..6usize), 1..12),
    ) {
        let encoding = Encoding::for_label(encoding.as_bytes()).unwrap();
        let text = base.repeat(repeat);
        sample(&encoded(&text, encoding), |path| {
            let mut buffer = open(path, encoding.name());
            let mut base = Model::new(&text, encoding);
            let mut model = base.clone();
            let (mut undo, mut redo) = (Vec::new(), Vec::new());
            for (action, spot, left) in actions {
                match action {
                    Action::Replace(at, n, text) => {
                        let at = at.index(model.chars.len() + 1);
                        let end = (at + n).min(model.chars.len());
                        let range = model.offset(at)..model.offset(end);
                        buffer.edit(range.clone(), &text, Edit::Other, range.clone()).unwrap();
                        if at < end || !text.is_empty() {
                            undo.push(model.clone());
                            redo.clear();
                            model.chars.splice(at..end, Model::new(&text, UTF_8).chars);
                        }
                    }
                    Action::Undo => {
                        prop_assert_eq!(retrace(&mut buffer, true), !undo.is_empty());
                        if let Some(old) = undo.pop() {
                            redo.push(std::mem::replace(&mut model, old));
                        }
                    }
                    Action::Redo => {
                        prop_assert_eq!(retrace(&mut buffer, false), !redo.is_empty());
                        if let Some(new) = redo.pop() {
                            undo.push(std::mem::replace(&mut model, new));
                        }
                    }
                    Action::Save => {
                        let snapshot = buffer.snapshot();
                        buffer.saved(&snapshot);
                        base = model.clone();
                    }
                }
                compare(&mut buffer, &model, &base, spot, left);
            }
            while buffer.undo().is_some() {}
            prop_assert_eq!(all(&buffer), text);
            prop_assert!(buffer.untouched());
            Ok(())
        })?;
    }
}

#[derive(Clone, Debug)]
enum Key {
    Type(char),
    Backspace,
    Delete,
    Move(Index),
}

fn key() -> impl Strategy<Value = Key> {
    prop_oneof![
        4 => prop_oneof![Just('a'), Just(' '), Just('中'), Just('\n')].prop_map(Key::Type),
        3 => Just(Key::Backspace),
        2 => Just(Key::Delete),
        1 => any::<Index>().prop_map(Key::Move),
    ]
}

proptest! {
    #![proptest_config(ProptestConfig { failure_persistence: None, ..ProptestConfig::with_cases(192) })]

    /// Neighbouring keys share an undo step, which must not lose any of them.
    #[test]
    fn joined_keys_are_undone_and_redone(
        base in "[ab \r\n中]{0,12}",
        keys in vec(key(), 1..40),
    ) {
        sample(base.as_bytes(), |path| {
            let mut buffer = open(path, "UTF-8");
            let mut text: Vec<char> = base.chars().collect();
            let mut at = text.len();
            let bytes = |text: &[char]| text.iter().map(|c| c.len_utf8() as u64).sum::<u64>();
            for key in keys {
                let (range, new, kind) = match key {
                    Key::Type(c) => (at..at, Some(c), Edit::Type),
                    Key::Backspace => (at.saturating_sub(1)..at, None, Edit::Erase),
                    Key::Delete => (at..(at + 1).min(text.len()), None, Edit::Erase),
                    Key::Move(to) => {
                        at = to.index(text.len() + 1);
                        continue;
                    }
                };
                let place = bytes(&text[..range.start])..bytes(&text[..range.end]);
                let caret = bytes(&text[..at]);
                let new: String = new.into_iter().collect();
                buffer.edit(place, &new, kind, caret..caret).unwrap();
                at = range.start + new.chars().count();
                text.splice(range, new.chars());
            }
            let text: String = text.into_iter().collect();
            prop_assert_eq!(all(&buffer), text.as_str());
            while buffer.undo().is_some() {}
            prop_assert_eq!(all(&buffer), base.as_str());
            while buffer.redo().is_some() {}
            prop_assert_eq!(all(&buffer), text.as_str());
            Ok(())
        })?;
    }
}

fn enter(buffer: &mut Buffer, at: u64, text: &str) {
    buffer.edit(at..at, text, Edit::Type, at..at).unwrap();
}

#[test]
fn typing_is_undone_by_words_and_erasing_as_a_whole() {
    sample(b"one two", |path| {
        let mut buffer = open(path, "UTF-8");
        for (i, c) in "中文 ab".chars().enumerate() {
            let at = 4 + "中文 ab".chars().take(i).map(char::len_utf8).sum::<usize>() as u64;
            enter(&mut buffer, at, c.encode_utf8(&mut [0; 4]));
        }
        assert_eq!(all(&buffer), "one 中文 abtwo");
        assert_eq!(buffer.undo().map(|u| u.0), Some(11..11));
        assert_eq!(all(&buffer), "one 中文 two");
        assert_eq!(buffer.undo().map(|u| u.0), Some(4..4));
        assert!(!buffer.dirty() && buffer.undo().is_none());
        let mut redo = || buffer.redo().map(|r| r.0);
        assert_eq!((redo(), redo()), (Some(11), Some(13)));
        // Erase backwards through typed text into the file.
        for at in (2..13).rev() {
            if [5, 6, 8, 9].contains(&at) {
                continue; // Inside a character.
            }
            let end = if [4, 7].contains(&at) { at + 3 } else { at + 1 };
            buffer.edit(at..end, "", Edit::Erase, end..end).unwrap();
        }
        assert_eq!(all(&buffer), "ontwo");
        assert_eq!(buffer.undo().map(|u| u.0), Some(13..13));
        assert_eq!(all(&buffer), "one 中文 abtwo");
        // A save or a moved caret ends the group.
        buffer.redo();
        enter(&mut buffer, 2, "x");
        buffer.seal();
        enter(&mut buffer, 3, "y");
        buffer.undo();
        assert_eq!(all(&buffer), "onxtwo");
    });
}

#[test]
fn marks_follow_the_file_on_disk() {
    let part = |buffer: &mut Buffer, top: u64, rows: usize| {
        let view = Viewport {
            top,
            left: 0,
            rows,
            width: 20,
        };
        let page = buffer.visible(view, &AtomicBool::new(false)).unwrap();
        let changed = page.changed.iter().map(|&c| if c { '*' } else { '.' });
        changed.collect::<String>()
    };
    let marks = |buffer: &mut Buffer| part(buffer, 1, 20);
    let edit = |buffer: &mut Buffer, range: Range<u64>, text: &str| {
        buffer
            .edit(range.clone(), text, Edit::Other, range)
            .unwrap();
    };
    sample(b"one\r\ntwo\r\nthree\r\n", |path| {
        let mut buffer = open(path, "UTF-8");
        assert_eq!(marks(&mut buffer), "");
        edit(&mut buffer, 6..6, "x");
        assert_eq!(marks(&mut buffer), ".*..");
        edit(&mut buffer, 0..0, "new\r\n");
        assert_eq!(marks(&mut buffer), "*.*..");
        // Removing a whole row leaves the others as they are on disk.
        edit(&mut buffer, 5..10, "");
        assert_eq!(marks(&mut buffer), "**..");
        let snapshot = buffer.snapshot();
        buffer.saved(&snapshot);
        assert_eq!(marks(&mut buffer), "....");
        buffer.undo();
        assert_eq!(marks(&mut buffer), ".*...");
        buffer.undo();
        buffer.undo();
        assert_eq!(marks(&mut buffer), "**..");
        while buffer.redo().is_some() {}
        assert_eq!(marks(&mut buffer), "....");
        // The last row counts as well, with or without a line ending.
        let end = buffer.len();
        edit(&mut buffer, end..end, "\r\n");
        assert_eq!(marks(&mut buffer), "...**");
        buffer.undo();
        edit(&mut buffer, end - 1..end, "");
        assert_eq!(marks(&mut buffer), "..**");
    });
    // Undoing past a save changes rows that look like the opened file again.
    for (at, text, want) in [(4, "x", ".*."), (0, "new\n", ""), (8, "end", "..*")] {
        sample(b"one\ntwo\n", |path| {
            let mut buffer = open(path, "UTF-8");
            edit(&mut buffer, at..at, text);
            let snapshot = buffer.snapshot();
            buffer.saved(&snapshot);
            buffer.undo();
            assert_eq!(marks(&mut buffer), want, "{text:?} at {at}");
            if text == "x" {
                assert_eq!(part(&mut buffer, 2, 1), "*");
            }
        });
    }
    // The last row on the page gets a longer line ending from its neighbour.
    sample(b"1\r2\r3\r", |path| {
        let mut buffer = open(path, "UTF-8");
        edit(&mut buffer, 4..4, "\n");
        assert_eq!(part(&mut buffer, 1, 2), ".*");
    });
    // The bytes 00 0D before the x are no line ending, so it began no row.
    sample(b"\x4e\0\r", |path| {
        let mut buffer = open(path, "UTF-16BE");
        edit(&mut buffer, 3..3, "x");
        let snapshot = buffer.snapshot();
        buffer.saved(&snapshot);
        edit(&mut buffer, 3..3, "\n");
        assert_eq!(marks(&mut buffer), "**");
    });
}

#[test]
fn a_large_paste_is_split_and_undone_as_a_whole() {
    sample(b"one\n", |path| {
        let mut buffer = open(path, "UTF-8");
        let text = "中\r\n".repeat(TYPED / 2);
        buffer.edit(4..4, &text, Edit::Other, 4..4).unwrap();
        assert!(buffer.pieces.iter().all(|p| p.len <= TYPED as u64));
        assert_eq!(buffer.lines(), 2 + TYPED as u64 / 2);
        let pieces = buffer.pieces.len();
        for _ in 0..3 {
            let at = buffer.len();
            enter(&mut buffer, at, "x");
        }
        assert_eq!(
            buffer.pieces.len(),
            pieces,
            "typing goes on in the last one"
        );
        assert_eq!(all(&buffer), format!("one\n{text}xxx"));
        buffer.undo();
        buffer.undo();
        assert!(buffer.untouched() && !buffer.dirty());
    });
}

#[test]
fn a_long_row_is_edited_far_from_its_start() {
    let unit = "中文\te\u{301}ab👩\u{200d}💻";
    let body = unit.repeat(3 * SAMPLE / unit.len());
    sample(format!("top\n{body}\nend").as_bytes(), |path| {
        let mut buffer = open(path, "UTF-8");
        let mut text = all(&buffer);
        let cancel = AtomicBool::new(false);
        let columns = crate::columns(&body);
        for (spot, insert) in [(2 * SAMPLE, "x"), (SAMPLE / 2, "\t中"), (4, "\u{301}y")] {
            let at = text.floor_char_boundary(spot);
            buffer
                .edit(at as u64..at as u64, insert, Edit::Other, 0..0)
                .unwrap();
            text.insert_str(at, insert);
            let row = text.lines().nth(1).unwrap();
            for left in [0, 700, columns / 2, columns - 90] {
                let view = Viewport {
                    top: 2,
                    left,
                    rows: 2,
                    width: 80,
                };
                let page = buffer.visible(view, &cancel).unwrap();
                assert_eq!(page.rows, [shown(row, view), shown("end", view)]);
                assert!(page.columns >= crate::columns(row));
                let at = buffer.at(2, left + 40).unwrap();
                let (line, column) = buffer.place(at).unwrap();
                assert!(line == 2 && column.abs_diff(left + 40) <= 2);
                let before = &text[4..at as usize];
                assert_eq!(column, crate::columns(before));
                let next = buffer.step(at, true).unwrap();
                assert_eq!(buffer.step(next, false).unwrap(), at);
            }
            assert_eq!(buffer.at(2, usize::MAX).unwrap(), 4 + row.len() as u64);
        }
        while buffer.undo().is_some() {}
        assert_eq!(all(&buffer), format!("top\n{body}\nend"));
    });
}

#[test]
fn parts_of_one_character_take_the_same_columns() {
    let parts = [0..1, 1..3, 3..3, 3..4, 4..5];
    let spans = crate::spans("e\u{301}z\t", 2, &parts);
    assert_eq!(spans, [(2, 3), (2, 3), (3, 3), (3, 4), (4, 8)]);
}

/// The end of an edited piece can leave a slice less room than a character has.
#[test]
fn a_long_row_is_measured_in_whole_characters() {
    let couple = "👩\u{200d}💻";
    for unit in [couple.into(), "👩\u{200d}".repeat(80) + couple] {
        let body = unit.repeat(2 * SAMPLE / unit.len());
        for extra in 1..=8 {
            sample(body.as_bytes(), |path| {
                let mut buffer = open(path, "UTF-8");
                let end = buffer.place(buffer.len()).unwrap();
                assert_eq!(end, (1, crate::columns(&body)));
                let at = (10 * unit.len()) as u64;
                let insert = "x".repeat(extra);
                buffer.edit(at..at, &insert, Edit::Other, 0..0).unwrap();
                let end = buffer.place(buffer.len()).unwrap();
                assert_eq!(end, (1, crate::columns(&body) + extra));
            });
        }
    }
}

#[test]
fn a_file_cut_inside_its_last_ending_is_edited() {
    sample(b"a\0\r\0\n", |path| {
        let mut buffer = open(path, "UTF-16LE");
        buffer.edit(4..4, "b", Edit::Other, 4..4).unwrap();
        assert_eq!(buffer.place(5).unwrap(), (2, 1));
        assert_eq!(all(&buffer), "a\rb\u{fffd}");
        // The byte that is left of the LF is none.
        buffer.edit(4..5, "", Edit::Other, 4..4).unwrap();
        assert_eq!((buffer.lines(), buffer.len()), (2, 5));
        assert_eq!(buffer.beside(&(4..4)).unwrap(), (true, false));
        assert_eq!(buffer.step(2, true).unwrap(), 4);
        assert_eq!(buffer.step(4, true).unwrap(), 5);
        assert_eq!(buffer.place(5).unwrap(), (2, 1));
        assert_eq!(all(&buffer), "a\r\u{fffd}");
    });
}

/// A file of whole units with one byte more, edited everywhere.
#[test]
fn half_a_unit_at_the_end_is_no_line_ending() {
    for label in ["UTF-16LE", "UTF-16BE"] {
        let units = [
            b"\0\n", b"\0\r", b"\n\0", b"\r\0", b"a\0", b"\0a", b"\x4e\0",
        ];
        for (a, b) in units.iter().flat_map(|a| units.iter().map(move |b| (a, b))) {
            for last in [b'\n', b'\r', 0, b'a'] {
                let data = [&a[..], &b[..], &[last]].concat();
                sample(&data, |path| {
                    for from in [0, 2, 4, 5] {
                        let to = from.max(4);
                        for (to, text) in [(from, "x"), (from, "\n"), (from, "\r"), (to, "")] {
                            let mut buffer = open(path, label);
                            let check = |buffer: &mut Buffer| {
                                let text = all(buffer);
                                let what = format!("{label} {data:x?} {from}..{to} {text:?}");
                                let mut lines = 1;
                                endings(text.as_bytes()).for_each(|_| lines += 1);
                                assert_eq!(buffer.lines(), lines, "{what}");
                                let (mut at, mut steps) = (0, 0);
                                while at < buffer.len() {
                                    let next = buffer.step(at, true).unwrap();
                                    assert!(next > at && next <= buffer.len(), "{what}");
                                    assert_eq!(buffer.step(next, false).unwrap(), at, "{what}");
                                    (at, steps) = (next, steps + 1);
                                }
                                assert_eq!(steps, text.graphemes(true).count(), "{what}");
                                let ends = (text.ends_with('\r'), false);
                                assert_eq!(buffer.beside(&(at..at)).unwrap(), ends, "{what}");
                            };
                            check(&mut buffer);
                            buffer.edit(from..to, text, Edit::Other, 0..0).unwrap();
                            check(&mut buffer);
                            let len = text.len() as u64;
                            buffer
                                .edit(from..from + len, "", Edit::Other, 0..0)
                                .unwrap();
                            check(&mut buffer);
                            while buffer.undo().is_some() {}
                            check(&mut buffer);
                        }
                    }
                });
            }
        }
    }
}

proptest! {
    #![proptest_config(ProptestConfig { failure_persistence: None, ..ProptestConfig::with_cases(4000) })]

    /// Every character reads the same without the ones before it.
    #[test]
    fn damaged_text_reads_the_same_from_every_character(
        label in proptest::sample::select(vec!["UTF-8", "UTF-16LE", "UTF-16BE", "Big5", "GB18030", "Shift_JIS", "EUC-JP", "EUC-KR"]),
        data in vec(proptest::sample::select(b"A05~\n\x81\x84\x8f\xa1\xa6\xa8\xd8\xdc\xe4\xf0\xff".to_vec()), 0..12),
    ) {
        let encoding = Encoding::for_label(label.as_bytes()).unwrap();
        let all = read(encoding, &data);
        if !label.starts_with("UTF-16") {
            assert_eq!(all.text, encoding.decode_without_bom_handling(&data).0);
        }
        for (i, _) in all.text.char_indices() {
            let rest = &data[all.offset(i) as usize..];
            assert_eq!(read(encoding, rest).text, all.text[i..], "{label} {data:x?}");
        }
        let whole = page::complete(encoding, &data);
        let (a, b) = data.split_at(whole);
        assert_eq!(read(encoding, a).text + &read(encoding, b).text, all.text);
        assert!(b.len() <= 3 && all.map.iter().any(|m| m.1 == whole as u64) || b.is_empty());
    }
}

proptest! {
    #![proptest_config(ProptestConfig { failure_persistence: None, ..ProptestConfig::with_cases(16) })]

    /// The index and the edited parts measure in blocks of their own.
    #[test]
    fn a_long_row_has_the_columns_of_its_whole_text(label in proptest::sample::select(vec!["UTF-8", "UTF-16LE", "UTF-16BE", "Big5", "GB18030", "Shift_JIS"]),
        parts in vec(prop_oneof![
            "[a\t中é\u{301}👩\u{200d}💻]{1,5}".prop_map(|s| (s, vec![])),
            vec(proptest::sample::select(b"A0\x81\x9f\xa4\xb4\xd8\xdc\xe4\xf0".to_vec()), 1..4).prop_map(|b| (String::new(), b)),
        ], 1..12), edits in vec((any::<Index>(), "[x中👩\u{200d}\u{301}]{0,3}"), 1..4)) {
        let encoding = Encoding::for_label(label.as_bytes()).unwrap();
        let mut unit = Vec::new();
        for (text, raw) in parts {
            unit.extend_from_slice(&raw);
            if text.is_empty() { continue; }
            unit.extend(match label {
                "UTF-16LE" => text.encode_utf16().flat_map(u16::to_le_bytes).collect::<Vec<_>>(),
                "UTF-16BE" => text.encode_utf16().flat_map(u16::to_be_bytes).collect(),
                _ => encoding.encode(&text).0.into_owned(),
            });
        }
        let data = unit.repeat(3 * SAMPLE / unit.len());
        sample(&data, |path| {
            let mut buffer = open(path, label);
            for (at, text) in edits {
                let at = at.index(buffer.len() as usize) as u64;
                let row = buffer.row(1).unwrap();
                if row.end != buffer.len() { return; }
                let at = buffer.stops(row, Goal::Offset(at)).unwrap()[0].0;
                buffer.edit(at..at, &text, Edit::Other, 0..0).unwrap();
            }
            let text = all(&buffer);
            // Joiners can make one character of a whole row.
            if text.graphemes(true).any(|g| g.len() >= SAMPLE) { return; }
            let mut want = 0;
            for g in text.graphemes(true) { want += page::cell_width(g, want); }
            assert_eq!(buffer.place(buffer.len()).unwrap(), (1, want), "{label}");
        });
    }
}

#[test]
fn words_are_steps_and_cross_rows() {
    sample("let a中 = foo(1);\r\n  end".as_bytes(), |path| {
        let mut buffer = open(path, "UTF-8");
        let mut at = 0;
        let mut seen = vec![0];
        while at < buffer.len() {
            at = buffer.word(at, true).unwrap();
            seen.push(at);
        }
        let text = all(&buffer);
        let words: Vec<_> = seen
            .windows(2)
            .map(|w| &text[w[0] as usize..w[1] as usize])
            .collect();
        assert_eq!(
            words,
            [
                "let ", "a", "中 ", "= ", "foo", "(", "1", ")", ";", "\r\n", "  ", "end"
            ]
        );
        while at > 0 {
            assert_eq!(seen.pop(), Some(at));
            at = buffer.word(at, false).unwrap();
        }
        for (at, want) in [(1, "let"), (3, " "), (12, "foo"), (23, "end"), (25, "end")] {
            let range = buffer.word_around(at).unwrap();
            assert_eq!(&text[range.start as usize..range.end as usize], want);
        }
    });
}

fn marked(buffer: &Buffer) -> Vec<u64> {
    buffer.marks.iter().copied().collect()
}

#[test]
fn bookmarks_follow_their_lines() {
    sample(b"a\nb\nc\nd\ne\n", |path| {
        let mut buffer = open(path, "UTF-8");
        buffer.marks.extend([2, 4]);
        for (range, text, marks) in [
            (0..0, "new\n", vec![3, 5]), // a line before
            (0..4, "", vec![2, 4]),      // and gone again
            (2..2, "x\n", vec![3, 5]),   // above the marked line
            (5..5, "\ny", vec![3, 6]),   // from its end
            (4..8, "", vec![4]),         // the marked line and the one after
            (3..5, "", vec![3]),         // a line joins the one before
            (0..0, "same row", vec![3]),
        ] {
            buffer.edit(range.clone(), text, Edit::Other, 0..0).unwrap();
            assert_eq!(marked(&buffer), marks, "{range:?} {text:?}");
        }
        while buffer.undo().is_some() {}
        assert_eq!(marked(&buffer), [2, 4], "a removed mark comes back");
        while buffer.redo().is_some() {}
        assert_eq!(marked(&buffer), [3]);
        // A mark set in between moves back with its line.
        buffer.marks.insert(1);
        while buffer.undo().is_some() {}
        assert_eq!(marked(&buffer), [1, 2, 4]);
        buffer.redo();
        buffer.redo();
        buffer.clear_marks();
        while buffer.redo().is_some() || buffer.can_redo() {}
        while buffer.undo().is_some() {}
        assert!(buffer.marks.is_empty(), "cleared marks stay away");
    });
}

proptest! {
    #![proptest_config(ProptestConfig { failure_persistence: None, ..ProptestConfig::with_cases(192) })]

    /// A row that is still whole keeps its bookmark, wherever it is now.
    #[test]
    fn bookmarks_stay_on_untouched_rows(
        marks in vec(1..9u64, 0..6),
        ending in prop_oneof![Just("\n"), Just("\r\n"), Just("\r")],
        actions in vec((any::<Index>(), any::<Index>(), "[x\n]{0,4}"), 1..8),
        undone in any::<Index>(),
    ) {
        let rows: Vec<String> = (1..9).map(|n| format!("row{n}")).collect();
        sample(rows.join(ending).as_bytes(), |path| {
            let mut buffer = open(path, "UTF-8");
            buffer.marks.extend(marks.iter().copied());
            let first = marked(&buffer);
            // The same edits, but the bookmarks come later.
            let mut late = open(path, "UTF-8");
            let mut text = rows.join(ending);
            // The bookmark of each row, for as long as no edit reaches into the row.
            let mut kept: Vec<bool> = (1..9).map(|n| first.contains(&n)).collect();
            for (from, to, new) in actions {
                let (a, b) = (from.index(text.len() + 1), to.index(text.len() + 1));
                let range = a.min(b)..a.max(b).min(a.min(b) + 9);
                // The caret never stops inside an ending.
                let snap = |at: usize| at - usize::from(text[..at].ends_with('\r') && text[at..].starts_with('\n'));
                let range = snap(range.start)..snap(range.end);
                let new = new.replace('\n', ending);
                let row = |at: usize| text[..at].matches(ending).count();
                let starts = |at: usize| at == 0 || text[..at].ends_with(ending);
                let ends = |at: usize| at == text.len() || text[at..].starts_with(ending);
                let (top, last) = (row(range.start), row(range.end));
                let mut rows = vec![false; new.matches(ending).count() + 1];
                if ends(range.start) && (new.starts_with(ending) || new.is_empty() && ends(range.end)) {
                    rows[0] = kept[top];
                }
                if starts(range.end) && (new.ends_with(ending) || new.is_empty() && starts(range.start)) {
                    *rows.last_mut().unwrap() |= kept[last];
                }
                kept.splice(top..=last, rows);
                for buffer in [&mut buffer, &mut late] {
                    buffer.edit(range.start as u64..range.end as u64, &new, Edit::Other, 0..0).unwrap();
                }
                text.replace_range(range, &new);
            }
            for (_, line) in kept.iter().zip(1..).filter(|(kept, _)| **kept) {
                prop_assert!(buffer.marks.contains(&line), "{} of {:?}", line, text);
            }
            prop_assert!(marked(&buffer).iter().all(|&line| line <= buffer.lines()));
            let last = marked(&buffer);
            // They end up where they would be by now, also in the text that was
            // saved before some edits were undone.
            late.saved = Some(late.undo.len());
            for _ in 0..undone.index(late.undo.len() + 1) {
                late.undo();
                buffer.undo();
            }
            let [saved, _] = late.late_marks(BTreeSet::from_iter(first.clone()));
            prop_assert_eq!(Vec::from_iter(saved), last.clone());
            prop_assert_eq!(marked(&late), marked(&buffer));
            while late.undo().is_some() {}
            prop_assert_eq!(&marked(&late), &first);
            while late.redo().is_some() {}
            prop_assert_eq!(&marked(&late), &last);
            while buffer.undo().is_some() {}
            prop_assert_eq!(marked(&buffer), first);
            while buffer.redo().is_some() {}
            prop_assert_eq!(marked(&buffer), last);
            Ok(())
        })?;
    }
}

#[test]
fn typed_lines_have_no_landmark() {
    for label in ["utf-8", "big5"] {
        sample(b"a\nb\n", |path| {
            let source = FileSource::open_as(path, label).unwrap();
            let index = source.start_index().unwrap().finish(&source).unwrap();
            let mut buffer = Buffer::new(index).unwrap();
            buffer
                .edit(0..0, &"new\n".repeat(5000), Edit::Other, 0..0)
                .unwrap();
            assert_eq!(buffer.landmark(4500), None, "{label}");
        });
    }
}

#[test]
fn a_landmark_is_known_before_the_first_edit() {
    let text: Vec<u8> = "ab\n"
        .repeat(3000)
        .encode_utf16()
        .flat_map(u16::to_le_bytes)
        .collect();
    // An open file could not be held for the edit.
    let path = tempfile::NamedTempFile::new().unwrap().into_temp_path();
    std::fs::write(&path, &text).unwrap();
    let mut buffer = open(&path, "utf-16le");
    let at = buffer.offset(2500).unwrap();
    buffer.edit(at..at, "x", Edit::Other, at..at).unwrap();
    assert_eq!(buffer.landmark(1500), Some((1001, 6000)));
    assert_eq!(buffer.landmark(2700), None);
}
