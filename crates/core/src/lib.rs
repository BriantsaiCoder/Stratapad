//! Shared document I/O and text metrics.
#![deny(unsafe_code)]

#[allow(unsafe_code)]
mod file_source;
pub use encoding_rs::Encoding;
pub use file_source::{Fixture, FixtureError, FixtureSource, fold, publish_fixture_dir};

use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

pub fn columns(text: &str) -> usize {
    text.graphemes(true).fold(0, |col, g| {
        col + if g == "\t" { 4 - col % 4 } else { g.width() }
    })
}

/// The characters of a displayed row with their first column and byte range.
pub fn cells(text: &str) -> impl Iterator<Item = (usize, std::ops::Range<usize>)> {
    text.grapheme_indices(true).scan(0, |column, (at, g)| {
        let start = *column;
        *column += g.width();
        Some((start, at..at + g.len()))
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RunKind {
    Mono,
    Wide,
    Control,
}

/// Whether the text fonts draw this character as wide as its cells. Other
/// fonts step in for the rest. Right-to-left letters stay joined regardless,
/// because splitting them breaks their shapes and order. Armenian is missing.
fn fits(c: char) -> bool {
    matches!(c,
        '\0'..'\u{530}'
        | '\u{590}'..'\u{900}'
        | '─'..='▟'
        | '\u{3000}'..='\u{9fff}'
        | '\u{ac00}'..='\u{d7a3}'
        | '\u{fb1d}'..='\u{fdff}'
        | '\u{fe70}'..='\u{fefc}'
        | '\u{ff01}'..='\u{ff60}'
        | '\u{20000}'..='\u{3ffff}')
}

/// Split a row where the font changes. Each run starts at its own column.
pub fn display_runs(text: &str) -> Vec<(usize, RunKind, &str)> {
    let mut result = Vec::new();
    let (mut start, mut origin, mut col, mut kind) = (0, 0, 0, RunKind::Mono);
    let mut joins = true;
    for (offset, g) in text.grapheme_indices(true) {
        let width = g.width();
        let next = if width == 2 {
            RunKind::Wide
        } else if g.starts_with(|c| matches!(c, '␀'..='␡' | '␤')) {
            RunKind::Control
        } else {
            RunKind::Mono
        };
        // An emoji can start with a digit, a sign or an ideograph.
        let emoji = g.contains(['\u{fe0f}', '\u{20e3}']);
        let fit = next == RunKind::Control || g.starts_with(fits) && !emoji;
        if next != kind || !(fit && joins) {
            if offset > start {
                result.push((origin, kind, &text[start..offset]));
            }
            start = offset;
            origin = col;
            kind = next;
        }
        joins = fit;
        col += width;
    }
    if start < text.len() {
        result.push((origin, kind, &text[start..]));
    }
    result
}

fn expand_tabs(text: &str) -> String {
    let mut result = String::new();
    for g in text.graphemes(true) {
        if g == "\t" {
            let count = 4 - columns(&result) % 4;
            result.extend(std::iter::repeat_n(' ', count));
        } else {
            result.push_str(g);
        }
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use RunKind::*;

    #[test]
    fn run_origins_follow_grapheme_widths() {
        assert_eq!(
            display_runs("A中文Be\u{301}👩‍💻x"),
            [
                (0, Mono, "A"),
                (1, Wide, "中文"),
                (5, Mono, "Be\u{301}"),
                (7, Wide, "👩‍💻"),
                (9, Mono, "x")
            ]
        );
    }

    /// Another font draws these, and its glyphs are not as wide as their cells.
    #[test]
    fn substituted_glyphs_do_not_shift_the_text_after_them() {
        assert_eq!(
            display_runs("🎉🎉中文✓ｱｱab"),
            [
                (0, Wide, "🎉"),
                (2, Wide, "🎉"),
                (4, Wide, "中文"),
                (8, Mono, "✓"),
                (9, Mono, "ｱ"),
                (10, Mono, "ｱ"),
                (11, Mono, "ab")
            ]
        );
        assert_eq!(
            display_runs("1️⃣中文©️x"),
            [
                (0, Wide, "1️⃣"),
                (2, Wide, "中文"),
                (6, Wide, "©️"),
                (8, Mono, "x")
            ]
        );
        assert_eq!(display_runs("ԱԲ").len(), 2);
        // Right-to-left letters keep their order and joined forms.
        assert_eq!(display_runs("سلام"), [(0, Mono, "سلام")]);
    }

    #[test]
    fn control_pictures_have_their_own_run_without_shifting_text() {
        let runs = display_runs("X␀␁␡Y中␀Z");
        assert_eq!(
            runs,
            [
                (0, Mono, "X"),
                (1, Control, "␀␁␡"),
                (4, Mono, "Y"),
                (5, Wide, "中"),
                (7, Control, "␀"),
                (8, Mono, "Z")
            ]
        );
    }

    #[test]
    fn tab_stops_follow_display_cells() {
        assert_eq!(columns("A中B"), 4);
        assert_eq!(columns("e\u{301}👩‍💻"), 3);
        assert_eq!(expand_tabs("中\tA\tB"), "中  A   B");
    }
}

mod document;
pub use document::{
    Buffer, Change, Chunk, Drive, Edit, Eol, Excerpt, Expected, FileSource, Format, IndexJob,
    LineIndex, Page, Replacement, Row, SaveError, Saved, Snapshot, Spot, Stamp, Viewport, endings,
    spans, write_file,
};
