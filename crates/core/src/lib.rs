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
    fn tab_stops_follow_display_cells() {
        assert_eq!(columns("A中B"), 4);
        assert_eq!(columns("e\u{301}👩‍💻"), 3);
        assert_eq!(expand_tabs("中\tA\tB"), "中  A   B");
    }
}

mod document;
pub use document::{Drive, Eol, FileSource, IndexJob, LineIndex, Page, Viewport};
