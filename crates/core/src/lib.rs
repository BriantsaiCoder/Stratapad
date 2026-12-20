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

pub fn display_runs(text: &str) -> Vec<(usize, bool, &str)> {
    let mut result = Vec::new();
    let (mut start, mut origin, mut col, mut wide) = (0, 0, 0, false);
    for (offset, g) in text.grapheme_indices(true) {
        let width = g.width();
        if (width == 2) != wide {
            if offset > start {
                result.push((origin, wide, &text[start..offset]));
            }
            start = offset;
            origin = col;
            wide = width == 2;
        }
        col += width;
    }
    if start < text.len() {
        result.push((origin, wide, &text[start..]));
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

    #[test]
    fn run_origins_follow_grapheme_widths() {
        assert_eq!(
            display_runs("A中文Be\u{301}👩‍💻x"),
            [
                (0, false, "A"),
                (1, true, "中文"),
                (5, false, "Be\u{301}"),
                (7, true, "👩‍💻"),
                (9, false, "x")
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
