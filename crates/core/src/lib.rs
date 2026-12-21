//! Shared document I/O and text metrics.
#![deny(unsafe_code)]

#[allow(unsafe_code)]
mod file_source;
pub use file_source::{Fixture, FixtureError, FixtureSource, publish_fixture_dir};

use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

pub fn columns(text: &str) -> usize {
    text.graphemes(true).fold(0, |col, g| {
        col + if g == "\t" { 4 - col % 4 } else { g.width() }
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RunKind {
    Mono,
    Wide,
    Control,
}

pub fn display_runs(text: &str) -> Vec<(usize, RunKind, &str)> {
    let mut result = Vec::new();
    let (mut start, mut origin, mut col, mut kind) = (0, 0, 0, RunKind::Mono);
    for (offset, g) in text.grapheme_indices(true) {
        let width = g.width();
        let next = if width == 2 {
            RunKind::Wide
        } else if g.starts_with(|c| matches!(c, '␀'..='␡')) {
            RunKind::Control
        } else {
            RunKind::Mono
        };
        if next != kind {
            if offset > start {
                result.push((origin, kind, &text[start..offset]));
            }
            start = offset;
            origin = col;
            kind = next;
        }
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
pub use document::{Drive, Eol, FileSource, IndexJob, LineIndex, Page, Viewport};
