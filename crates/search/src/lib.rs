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

mod files;
mod matches;
pub use files::{Compose, Failure, Found, InFile, Names, Scope, Tally};
pub use matches::Matches;

/// This many matches are kept. Further ones only count.
pub const KEPT: usize = 1_000_000;

/// So many are handed over at once.
const BATCH: usize = 4096;

/// As much text can come in place of all matches. Without memory for it the
/// program would end, and with it what is not saved.
pub const MOST: usize = 256 << 20;

/// A longer text could match more than is looked at behind a cut in a line.
const SHORT: usize = 16_000;

/// For a pattern, and for what it keeps to be faster. Some would take many
/// times as much, and be very slow if only the second was limited.
const MEMORY: usize = 10 << 20;
/// Plain text beyond this never fits in there. To find that out takes seconds
/// and many times as much memory.
const LONGEST: usize = MEMORY / 32;
/// The library reports this in the same way as a mistake.
const TOO_LARGE: &str = "compiled regex exceeds size limit";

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
    #[error("the pattern needs too much memory")]
    TooLarge,
    #[error("there is no group {0}")]
    NoGroup(String),
}

#[derive(Debug, thiserror::Error)]
pub enum ReplaceError {
    #[error("more than {KEPT} matches")]
    TooMany,
    #[error("more than {MOST} bytes of new text")]
    TooLong,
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

/// What comes in place of a match.
pub struct Template {
    text: String,
    groups: bool,
}

/// Kept from one match to the next.
#[derive(Default)]
struct Spare {
    groups: Option<RegexCaptures>,
    text: Vec<u8>,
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

/// The groups of a match, as long as there is room for them.
struct Room<'a> {
    groups: &'a RegexCaptures,
    left: Cell<Option<usize>>,
}

impl Captures for Room<'_> {
    fn len(&self) -> usize {
        self.groups.len()
    }
    fn get(&self, i: usize) -> Option<Match> {
        let group = self.groups.get(i)?;
        let left = self
            .left
            .get()
            .and_then(|left| left.checked_sub(group.len()));
        self.left.set(left);
        left.map(|_| group)
    }
}

/// A match in the document, and how many are before it if they were counted.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Hit {
    pub nth: Option<u64>,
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
        let splits = |at| chunk.splits(at);
        let query = self.query;
        let stop = || self.cancel.load(Ordering::Relaxed);
        let Some(end) = query.scan(chunk.text, range, last, &splits, stop, each) else {
            return start;
        };
        self.end = Some(chunk.offset(end));
        end
    }
}

/// The start of the next character. Damaged text has none, so go on by bytes.
fn next_char(text: &[u8], at: usize) -> usize {
    let rest = &text[at.min(text.len())..text.len().min(at + 4)];
    let first = rest
        .utf8_chunks()
        .next()
        .and_then(|c| c.valid().chars().next());
    at + first.map_or(1, char::len_utf8)
}

fn line_ending(text: &[u8]) -> bool {
    memchr::memchr2(b'\r', b'\n', text).is_some()
}

impl Query {
    pub fn new(text: &str, options: Options) -> Result<Self, QueryError> {
        if line_ending(text.as_bytes()) {
            return Err(QueryError::LineEnding);
        }
        if text.len() > LONGEST {
            return Err(QueryError::TooLarge);
        }
        let matcher = RegexMatcherBuilder::new()
            .case_insensitive(!options.case)
            .word(options.word && options.regex)
            .fixed_strings(!options.regex)
            .multi_line(true)
            .crlf(true)
            .size_limit(MEMORY)
            .dfa_size_limit(MEMORY)
            .build(text)
            .map_err(|e| match e.kind() {
                grep_regex::ErrorKind::NotAllowed(_) => QueryError::LineEnding,
                _ if e.to_string().starts_with(TOO_LARGE) => QueryError::TooLarge,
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
        let mut text = text.to_owned();
        if groups {
            text = self.numbered(&text)?;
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
        Ok(Template { text, groups })
    }

    /// Put numbers in the place of names in brackets, because `interpolate`
    /// takes a name that is not in ASCII for plain text.
    fn numbered(&self, mut text: &str) -> Result<String, QueryError> {
        let mut new = String::new();
        while let Some(at) = text.find('$') {
            let (before, sign) = text.split_at(at);
            new.push_str(before);
            let group = sign.strip_prefix("${").and_then(|name| {
                // Only what a name in a pattern can hold.
                let end = name.find(|c: char| !c.is_alphanumeric() && !"_.[]".contains(c))?;
                Some((&name[..end], name[end..].strip_prefix('}')?))
            });
            text = match group {
                _ if sign.starts_with("$$") => {
                    new.push_str("$$");
                    &sign[2..]
                }
                Some((name, rest)) if !name.is_empty() => {
                    let index = match self.matcher.capture_index(name) {
                        Some(index) => index.to_string(),
                        None if name.bytes().all(|b| b.is_ascii_digit()) => name.into(),
                        None => return Err(QueryError::NoGroup(name.into())),
                    };
                    new.extend(["${", &index, "}"]);
                    rest
                }
                _ => {
                    new.push('$');
                    &sign[1..]
                }
            };
        }
        Ok(new + text)
    }

    /// Whether a match of the pattern is one for the reader. A pattern can ask
    /// for single bytes, also those within a character.
    fn accepts(&self, text: &[u8], found: &Match, splits: &dyn Fn(usize) -> bool) -> bool {
        let (start, end) = (found.start(), found.end());
        if splits(start) || splits(end) {
            return false;
        }
        let Some(sign) = &self.sign else { return true };
        let word = |part: &[u8]| match part {
            [b] if b.is_ascii() => b.is_ascii_alphanumeric() || *b == b'_',
            // What is damaged is no part of a word.
            part => str::from_utf8(part).is_ok() && sign.is_match(part).expect("no limit"),
        };
        let before = (start.saturating_sub(4)..start).rev();
        let mut before = before.skip_while(|&i| text[i] & 0xc0 == 0x80);
        let before = before.next().unwrap_or(start);
        let after = next_char(text, end).min(text.len());
        !word(&text[before..start]) && !word(&text[end..after])
    }

    /// None also if it was stopped.
    fn find_at(
        &self,
        text: &[u8],
        mut at: usize,
        splits: &dyn Fn(usize) -> bool,
        stop: impl Fn() -> bool,
    ) -> Option<Match> {
        while !stop() {
            let found = self.matcher.find_at(text, at).ok()??;
            if self.accepts(text, &found, splits) {
                return Some(found);
            }
            at = next_char(text, found.start());
        }
        None
    }

    /// Report each match that starts in the range. `last` is where the one
    /// before ends. Return the same for the next part.
    fn scan(
        &self,
        text: &[u8],
        range: Range<usize>,
        mut last: Option<usize>,
        splits: &dyn Fn(usize) -> bool,
        stop: impl Fn() -> bool,
        mut each: impl FnMut(Range<usize>) -> bool,
    ) -> Option<usize> {
        let mut at = range.start;
        while at <= text.len()
            && let Some(m) = self.find_at(text, at, splits, &stop)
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

    /// The matches in a line, or in a part that is `cut` at its start or end.
    /// It is not all of them if that was stopped, which works between two.
    pub fn find(
        &self,
        text: &str,
        cut: (bool, bool),
        stop: impl Fn() -> bool,
    ) -> Vec<Range<usize>> {
        let (mut found, end) = (Vec::new(), text.len());
        // With another character at a cut, no line starts or ends there.
        let longer = cut.1.then(|| format!("{text}\0"));
        let text = longer.as_deref().unwrap_or(text);
        let first = if cut.0 {
            next_char(text.as_bytes(), 0)
        } else {
            0
        };
        let (all, splits) = (first..text.len() + 1, |at| !text.is_char_boundary(at));
        self.scan(text.as_bytes(), all, None, &splits, stop, |m| {
            if m.start < end || !cut.1 {
                found.push(m.start..m.end.min(end));
            }
            true
        });
        found
    }

    /// Whether a search finds just this range. It does not if another match
    /// covers its start, or if it has no text and another one ends there. So
    /// this takes the matches from the start of the line.
    pub fn finds(
        &self,
        document: &Snapshot,
        line: u64,
        range: Range<u64>,
        cancel: &AtomicBool,
    ) -> io::Result<bool> {
        let (mut found, mut walk) = (false, self.walk(cancel));
        document.read_at((line, line), cancel, self.open, |chunk| {
            let mut over = false;
            let done = walk.scan(chunk, |m| {
                let start = chunk.offset(m.start);
                over = start >= range.start;
                found = (start..chunk.offset(m.end)) == range;
                !over
            });
            if over || chunk.offset(chunk.range.end.min(chunk.text.len())) > range.start {
                ControlFlow::Break(())
            } else {
                ControlFlow::Continue(done)
            }
        })?;
        Ok(found)
    }

    /// The text for the match at a range, or None if there is no such match.
    /// `line` is the start of its line. A search can pass it over, see `finds`.
    pub fn expand(
        &self,
        document: &Snapshot,
        line: u64,
        range: Range<u64>,
        new: &Template,
        cancel: &AtomicBool,
    ) -> Result<Option<String>, ReplaceError> {
        let (mut result, mut cut, start) = (Ok(None), false, range.start);
        document.read_at((line, start), cancel, self.open, |chunk| {
            // The search took the line in parts then, and not this one.
            cut |= chunk.cut || chunk.long((line, start));
            let end = chunk.range.end;
            if end <= chunk.text.len() && chunk.offset(end) <= start {
                return ControlFlow::Continue(end);
            }
            if self.open && cut {
                result = Err(ReplaceError::LongLine(start));
                return ControlFlow::Break(());
            }
            let at = chunk.find(start);
            let found = self.matcher.find_at(chunk.text, at).ok().flatten();
            let found = found.filter(|m| {
                (chunk.offset(m.start()), chunk.offset(m.end())) == (start, range.end)
                    && self.accepts(chunk.text, m, &|at| chunk.splits(at))
            });
            if let Some(m) = found {
                let mut text = String::new();
                result = self
                    .fill(chunk, m.start(), new, &mut Spare::default(), &mut text)
                    .map(|()| Some(text));
            }
            ControlFlow::Break(())
        })?;
        result
    }

    /// Append the text for the match at a place.
    fn fill(
        &self,
        chunk: &Chunk,
        at: usize,
        new: &Template,
        spare: &mut Spare,
        out: &mut String,
    ) -> Result<(), ReplaceError> {
        let left = MOST.checked_sub(out.len() + new.text.len());
        let left = left.ok_or(ReplaceError::TooLong)?;
        if !new.groups {
            out.push_str(&new.text);
            return Ok(());
        }
        // The error type has no value, so neither call can fail.
        let fresh = || self.matcher.new_captures().expect("groups");
        let groups = spare.groups.get_or_insert_with(fresh);
        self.matcher
            .captures_at(chunk.text, at, groups)
            .expect("groups");
        let name = |name: &str| self.matcher.capture_index(name);
        spare.text.clear();
        let room = Room {
            groups,
            left: Cell::new(Some(left)),
        };
        room.interpolate(name, chunk.text, new.text.as_bytes(), &mut spare.text);
        if room.left.get().is_none() {
            return Err(ReplaceError::TooLong);
        }
        let signs = |text: &str| text.matches(char::REPLACEMENT_CHARACTER).count();
        match str::from_utf8(&spare.text) {
            Ok(text) if !chunk.decoded() || signs(text) == signs(&new.text) => {
                out.push_str(text);
                Ok(())
            }
            _ => Err(ReplaceError::Damaged(chunk.offset(at))),
        }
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
        let keep = |batch: &mut Vec<_>, rough| {
            let mut found = found.lock().expect("matches");
            found.rough |= rough;
            batch
                .drain(..)
                .for_each(|(start, len, joined)| _ = found.push(start, len, joined));
        };
        document.read(cancel, self.open, |chunk| {
            same &= chunk.inside;
            let mut before = chunk.range.start;
            let done = walk.scan(chunk, |m| {
                let joined = same && !line_ending(&chunk.text[before..m.start]);
                (same, before) = (true, m.start);
                batch.push((chunk.offset(m.start), length(chunk, &m), joined));
                if batch.len() == BATCH {
                    keep(&mut batch, false);
                }
                true
            });
            let rough = self.open && chunk.cut;
            if rough || !batch.is_empty() {
                keep(&mut batch, rough);
            }
            tick(chunk.offset(chunk.range.end.min(chunk.text.len())));
            ControlFlow::Continue(done)
        })
    }

    /// The first match at or after a position, or the last one before it. If
    /// the place is `filled`, a match without text there is none. `line` is where
    /// to start, which is 0 or a line that is not behind the match.
    pub fn seek(
        &self,
        document: &Snapshot,
        (line, at): (u64, u64),
        forward: bool,
        filled: bool,
        cancel: &AtomicBool,
    ) -> io::Result<Option<Hit>> {
        let (mut nth, mut hit, mut walk) = (0, None, self.walk(cancel));
        let each = |chunk: &Chunk| {
            let mut over = false;
            let done = walk.scan(chunk, |m| {
                let start = chunk.offset(m.start);
                over = start >= at && !(filled && start == at && m.is_empty());
                if forward == over {
                    let len = length(chunk, &m);
                    let nth = (line == 0).then_some(nth);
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
        };
        if line == 0 {
            document.read(cancel, self.open, each)?;
        } else {
            document.read_at((line, line), cancel, self.open, each)?;
        }
        Ok(hit)
    }

    /// Prepare to replace every match. Return how many there are, or 0 if
    /// nothing would change.
    pub fn replace(
        &self,
        document: &Snapshot,
        new: &Template,
        cancel: &AtomicBool,
        progress: &AtomicU64,
    ) -> Result<(Replacement, usize), ReplaceError> {
        let (mut spots, mut text, mut failed) = (Vec::new(), String::new(), None);
        let mut count = 0;
        let (mut spare, mut walk) = (Spare::default(), self.walk(cancel));
        document.read(cancel, self.open, |chunk| {
            if self.open && chunk.cut {
                let at = chunk.offset(chunk.range.start);
                failed = Some(ReplaceError::LongLine(at));
                return ControlFlow::Break(());
            }
            let done = walk.scan(chunk, |m| {
                let before = text.len();
                if let Err(e) = self.fill(chunk, m.start, new, &mut spare, &mut text) {
                    failed = Some(e);
                } else if count == KEPT {
                    failed = Some(ReplaceError::TooMany);
                }
                count += 1;
                let (old, new) = (&chunk.text[m.clone()], &text.as_bytes()[before..]);
                // A sign can stand for damaged bytes, so it is never the same.
                let sign = || chunk.decoded() && old.windows(3).any(|s| s == "\u{fffd}".as_bytes());
                if old == new && !sign() {
                    text.truncate(before);
                } else {
                    spots.push(Spot {
                        start: chunk.offset(m.start),
                        len: length(chunk, &m),
                        text: new.len() as u32,
                    });
                }
                failed.is_none()
            });
            // Finding them takes about as long as putting the text together.
            let at = chunk.offset(chunk.range.end.min(chunk.text.len()));
            progress.store(at / 2, Ordering::Relaxed);
            if failed.is_some() {
                ControlFlow::Break(())
            } else {
                ControlFlow::Continue(done)
            }
        })?;
        if let Some(e) = failed {
            return Err(e);
        }
        if spots.is_empty() {
            count = 0;
        }
        let new = document.replace(&spots, text, cancel, progress)?;
        Ok((new, count))
    }
}

fn length(chunk: &Chunk, m: &Range<usize>) -> u32 {
    (chunk.offset(m.end) - chunk.offset(m.start)) as u32
}

#[cfg(test)]
mod tests;
