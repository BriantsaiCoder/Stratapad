//! Search in one document, line by line, and replace what was found.
use grep_matcher::{Captures, Match, Matcher};
use grep_regex::{RegexCaptures, RegexMatcher, RegexMatcherBuilder};
use std::{
    cell::Cell,
    io,
    ops::{ControlFlow, Range},
    sync::{
        Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
};
use stratapad_core::{Chunk, Replacement, Snapshot, Spot};

mod matches;
pub use matches::Matches;

/// This many matches are kept. Further ones only count.
pub const KEPT: usize = 1_000_000;

/// A longer text could match more than is looked at behind a cut in a line.
const SHORT: usize = 16_000;

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Options {
    /// Tell upper and lower case apart.
    pub case: bool,
    pub word: bool,
    pub regex: bool,
}

#[derive(Debug, PartialEq, thiserror::Error)]
pub enum QueryError {
    #[error("a match cannot go beyond its line")]
    LineEnding,
    /// Only the ends of lines are known while the text is read in parts.
    #[error("the ends of the whole text cannot be searched for")]
    WholeText,
    #[error("{0}")]
    Syntax(String),
    #[error("there is no group {0}")]
    NoGroup(String),
}

#[derive(Debug, thiserror::Error)]
pub enum ReplaceError {
    #[error("more than {KEPT} matches")]
    TooMany,
    /// Nobody can tell how far a match reaches in there.
    #[error("the line at {0} is too long for this pattern")]
    LongLine(u64),
    /// A group holds bytes that are no text.
    #[error("damaged text at {0}")]
    Damaged(u64),
    #[error(transparent)]
    Io(#[from] io::Error),
}

pub struct Query {
    matcher: RegexMatcher,
    /// Finds a sign of a word, if plain text has to be a whole one. The matcher
    /// would do without its fast search for that text.
    sign: Option<RegexMatcher>,
    regex: bool,
    /// A match can be of any length.
    open: bool,
}

/// For a short text.
static NEVER: AtomicBool = AtomicBool::new(false);

/// What comes in place of a match.
pub struct Template {
    text: String,
    groups: bool,
}

/// Notes the largest group that a template asks for.
#[derive(Default)]
struct Used(Cell<usize>);

impl Captures for Used {
    fn len(&self) -> usize {
        0
    }
    fn get(&self, i: usize) -> Option<Match> {
        self.0.set(self.0.get().max(i));
        None
    }
}

/// A match in the document, and how many are before it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Hit {
    pub nth: u64,
    pub start: u64,
    pub len: u32,
}

/// Goes on from one part of the text to the next.
struct Walk<'a> {
    query: &'a Query,
    cancel: &'a AtomicBool,
    /// Where the last match ends.
    end: Option<u64>,
}

impl Walk<'_> {
    /// Report the matches of a part. Return up to where it is done.
    fn scan(&mut self, chunk: &Chunk, each: impl FnMut(Range<usize>) -> bool) -> usize {
        let start = chunk.range.start;
        let last = (self.end == Some(chunk.offset(start))).then_some(start);
        let range = chunk.range.clone();
        let Some(end) = self.query.scan(chunk.text, range, last, self.cancel, each) else {
            return start;
        };
        self.end = Some(chunk.offset(end));
        end
    }
}

/// The start of the next character. Damaged text has none, so go on by bytes.
fn next_char(text: &[u8], at: usize) -> usize {
    let rest = text.get(at + 1..).unwrap_or_default();
    let inside = rest.iter().take(3).take_while(|b| **b & 0xc0 == 0x80);
    at + 1 + inside.count()
}

/// Whether a position is inside a character, or inside damaged bytes that are
/// shown as one sign.
fn splits(text: &[u8], at: usize) -> bool {
    let goes_on = |i: usize| text.get(i).is_some_and(|b| b & 0xc0 == 0x80);
    let first = |&i: &usize| !goes_on(i);
    goes_on(at)
        && (at.saturating_sub(3)..at)
            .rev()
            .find(first)
            .is_some_and(|i| {
                let mut parts = text[i..text.len().min(i + 4)].utf8_chunks();
                let part = parts.next().expect("text after the start");
                let size = part.valid().chars().next().map(char::len_utf8);
                i + size.unwrap_or(part.invalid().len()) > at
            })
}

fn line_ending(text: &[u8]) -> bool {
    memchr::memchr2(b'\r', b'\n', text).is_some()
}

impl Query {
    pub fn new(text: &str, options: Options) -> Result<Self, QueryError> {
        if line_ending(text.as_bytes()) {
            return Err(QueryError::LineEnding);
        }
        let matcher = RegexMatcherBuilder::new()
            .case_insensitive(!options.case)
            .word(options.word && options.regex)
            .fixed_strings(!options.regex)
            .multi_line(true)
            .crlf(true)
            .build(text)
            .map_err(|e| match e.kind() {
                grep_regex::ErrorKind::NotAllowed(_) => QueryError::LineEnding,
                _ => QueryError::Syntax(e.to_string()),
            })?;
        if matcher.line_terminator().is_none() {
            return Err(QueryError::WholeText);
        }
        let sign = (options.word && !options.regex)
            .then(|| RegexMatcher::new(r"\w").expect("a valid pattern"));
        Ok(Self {
            matcher,
            sign,
            regex: options.regex,
            open: options.regex && text.contains(['*', '+', '{']) || text.len() > SHORT,
        })
    }

    fn walk<'a>(&'a self, cancel: &'a AtomicBool) -> Walk<'a> {
        Walk {
            query: self,
            cancel,
            end: None,
        }
    }

    /// Prepare the text for a replacement. In a pattern `$1` and `${name}`
    /// stand for groups.
    pub fn template(&self, text: &str) -> Result<Template, QueryError> {
        if line_ending(text.as_bytes()) {
            return Err(QueryError::LineEnding);
        }
        let groups = self.regex && text.contains('$');
        if groups {
            // A group that does not exist would silently become nothing.
            let (used, mut missing) = (Used::default(), None);
            let name = |name: &str| {
                let found = self.matcher.capture_index(name);
                if found.is_none() {
                    missing.get_or_insert(name.to_owned());
                }
                found
            };
            used.interpolate(name, b"", text.as_bytes(), &mut Vec::new());
            if used.0.get() >= self.matcher.capture_count() {
                missing.get_or_insert(used.0.get().to_string());
            }
            if let Some(missing) = missing {
                return Err(QueryError::NoGroup(missing));
            }
        }
        Ok(Template {
            text: text.into(),
            groups,
        })
    }

    /// None also if it was cancelled.
    fn find_at(&self, text: &[u8], mut at: usize, cancel: &AtomicBool) -> Option<Match> {
        loop {
            if cancel.load(Ordering::Relaxed) {
                return None;
            }
            let found = self.matcher.find_at(text, at).ok()??;
            // A pattern can ask for single bytes, also those within a character.
            if splits(text, found.start()) || splits(text, found.end()) {
                at = next_char(text, found.start());
                continue;
            }
            let Some(sign) = &self.sign else {
                return Some(found);
            };
            let word = |part: &[u8]| match part {
                [b] if b.is_ascii() => b.is_ascii_alphanumeric() || *b == b'_',
                part => sign.is_match(part).expect("no limit"),
            };
            let (start, end) = (found.start(), found.end());
            let before = (start.saturating_sub(4)..start).rev();
            let mut before = before.skip_while(|&i| text[i] & 0xc0 == 0x80);
            let before = before.next().unwrap_or(start);
            let after = next_char(text, end).min(text.len());
            if !word(&text[before..start]) && !word(&text[end..after]) {
                return Some(found);
            }
            at = next_char(text, start);
        }
    }

    /// Report each match that starts in the range. `last` is where the one
    /// before ends. Return the same for the next part.
    fn scan(
        &self,
        text: &[u8],
        range: Range<usize>,
        mut last: Option<usize>,
        cancel: &AtomicBool,
        mut each: impl FnMut(Range<usize>) -> bool,
    ) -> Option<usize> {
        let mut at = range.start;
        while at <= text.len()
            && let Some(m) = self.find_at(text, at, cancel)
            && m.start() < range.end
        {
            let (start, end) = (m.start(), m.end());
            at = end;
            if m.is_empty() {
                at = next_char(text, start);
                let split = start > 0 && text[..start].ends_with(b"\r");
                if last == Some(start) || split && text[start..].starts_with(b"\n") {
                    continue;
                }
            }
            last = Some(end);
            if !each(start..end) {
                break;
            }
        }
        last
    }

    /// The matches in a part of a line.
    pub fn find(&self, text: &str) -> Vec<Range<usize>> {
        let mut found = Vec::new();
        self.scan(text.as_bytes(), 0..text.len() + 1, None, &NEVER, |m| {
            found.push(m);
            true
        });
        found
    }

    /// The text for a match that is in a part of a line, or None if there is
    /// no such match.
    pub fn expand(&self, text: &str, at: Range<usize>, new: &Template) -> Option<String> {
        let found = self.find_at(text.as_bytes(), at.start, &NEVER)?;
        if (found.start(), found.end()) != (at.start, at.end) {
            return None;
        }
        let mut out = Vec::new();
        self.fill(text.as_bytes(), at.start, new, &mut None, &mut out);
        String::from_utf8(out).ok()
    }

    fn fill(
        &self,
        text: &[u8],
        start: usize,
        new: &Template,
        groups: &mut Option<RegexCaptures>,
        out: &mut Vec<u8>,
    ) {
        if !new.groups {
            out.extend_from_slice(new.text.as_bytes());
            return;
        }
        // The error type has no value, so neither call can fail.
        let fresh = || self.matcher.new_captures().expect("groups");
        let groups = groups.get_or_insert_with(fresh);
        self.matcher
            .captures_at(text, start, groups)
            .expect("groups");
        let name = |name: &str| self.matcher.capture_index(name);
        groups.interpolate(name, text, new.text.as_bytes(), out);
    }

    /// Find everything. `tick` runs after each part of the text.
    pub fn search(
        &self,
        document: &Snapshot,
        cancel: &AtomicBool,
        found: &Mutex<Matches>,
        mut tick: impl FnMut(u64),
    ) -> io::Result<()> {
        // Whether the last match is on the line that goes on in this part.
        let mut same = false;
        let (mut batch, mut walk) = (Vec::new(), self.walk(cancel));
        document.read(cancel, self.open, |chunk| {
            same &= chunk.inside;
            let mut before = chunk.range.start;
            let done = walk.scan(chunk, |m| {
                let joined = same && !line_ending(&chunk.text[before..m.start]);
                (same, before) = (true, m.start);
                batch.push((chunk.offset(m.start), length(chunk, &m), joined));
                true
            });
            let rough = self.open && chunk.cut;
            if rough || !batch.is_empty() {
                let mut found = found.lock().expect("matches");
                found.rough |= rough;
                batch
                    .drain(..)
                    .for_each(|(start, len, joined)| found.push(start, len, joined));
            }
            tick(chunk.offset(chunk.range.end.min(chunk.text.len())));
            ControlFlow::Continue(done)
        })
    }

    /// The first match at or after a position, or the last one before it.
    pub fn seek(
        &self,
        document: &Snapshot,
        at: u64,
        forward: bool,
        cancel: &AtomicBool,
    ) -> io::Result<Option<Hit>> {
        let (mut nth, mut hit, mut walk) = (0, None, self.walk(cancel));
        document.read(cancel, self.open, |chunk| {
            let mut over = false;
            let done = walk.scan(chunk, |m| {
                let start = chunk.offset(m.start);
                over = start >= at;
                if forward == over {
                    let len = length(chunk, &m);
                    hit = Some(Hit { nth, start, len });
                }
                nth += 1;
                !over
            });
            if over {
                ControlFlow::Break(())
            } else {
                ControlFlow::Continue(done)
            }
        })?;
        Ok(hit)
    }

    /// Prepare to replace every match. Return how many there are.
    pub fn replace(
        &self,
        document: &Snapshot,
        new: &Template,
        cancel: &AtomicBool,
        progress: &AtomicU64,
    ) -> Result<(Replacement, usize), ReplaceError> {
        let (mut spots, mut text) = (Vec::new(), Vec::new());
        let (mut groups, mut walk, mut long) = (None, self.walk(cancel), None);
        document.read(cancel, self.open, |chunk| {
            if self.open && chunk.cut {
                long = Some(chunk.offset(chunk.range.start));
                return ControlFlow::Break(());
            }
            let done = walk.scan(chunk, |m| {
                let before = text.len();
                self.fill(chunk.text, m.start, new, &mut groups, &mut text);
                spots.push(Spot {
                    start: chunk.offset(m.start),
                    len: length(chunk, &m),
                    text: (text.len() - before) as u32,
                });
                spots.len() <= KEPT
            });
            // Finding them takes about as long as putting the text together.
            let at = chunk.offset(chunk.range.end.min(chunk.text.len()));
            progress.store(at / 2, Ordering::Relaxed);
            if spots.len() > KEPT {
                ControlFlow::Break(())
            } else {
                ControlFlow::Continue(done)
            }
        })?;
        if let Some(at) = long {
            return Err(ReplaceError::LongLine(at));
        }
        if spots.len() > KEPT {
            return Err(ReplaceError::TooMany);
        }
        let text = String::from_utf8(text).map_err(|e| {
            let at = e.utf8_error().valid_up_to();
            let mut end = 0;
            let spot = spots.iter().find(|spot| {
                end += spot.text as usize;
                end > at
            });
            ReplaceError::Damaged(spot.map_or(0, |spot| spot.start))
        })?;
        let count = spots.len();
        let new = document.replace(&spots, text, cancel, progress)?;
        Ok((new, count))
    }
}

fn length(chunk: &Chunk, m: &Range<usize>) -> u32 {
    (chunk.offset(m.end) - chunk.offset(m.start)) as u32
}

#[cfg(test)]
mod tests;
