use std::ops::Range;

use fuzzy_matcher::skim::SkimMatcherV2;
use fuzzy_matcher::FuzzyMatcher;
use grep_matcher::{LineMatchKind, LineTerminator, Match, Matcher, NoCaptures, NoError};
use grep_regex::{RegexMatcher, RegexMatcherBuilder};

use crate::error::SearchError;
use crate::options::{CaseMode, ContentOptions, MatchMode};

/// Configure a Skim fuzzy matcher for one of our case policies.
pub(crate) fn fuzzy_matcher_for_case(case_mode: CaseMode) -> SkimMatcherV2 {
    let matcher = SkimMatcherV2::default();
    match case_mode {
        CaseMode::Smart => matcher,
        CaseMode::Sensitive => matcher.respect_case(),
        CaseMode::Insensitive => matcher.ignore_case(),
    }
}

/// A compiled content matcher backed by either ripgrep's regex engine or a
/// fuzzy subsequence matcher.
pub struct ContentMatcher {
    options: ContentOptions,
    engine: Engine,
}

enum Engine {
    Regex(RegexMatcher),
    Fuzzy(FuzzyEngine),
}

struct FuzzyEngine {
    matcher: SkimMatcherV2,
    pattern: String,
}

impl ContentMatcher {
    pub fn compile(mut options: ContentOptions) -> Result<ContentMatcher, SearchError> {
        if options.pattern.is_empty() {
            return Err(SearchError::EmptyPattern);
        }
        if options.mode == MatchMode::Fuzzy {
            // Whole-word matching is not meaningful for subsequence matching;
            // normalizing keeps cache keys consistent.
            options.whole_word = false;
        }
        if options.pattern.contains('\n') {
            return Err(SearchError::InvalidPattern {
                pattern: options.pattern.clone(),
                message: "the search pattern must fit on one line".to_string(),
            });
        }

        let engine = match options.mode {
            MatchMode::Literal | MatchMode::Regex => {
                let mut builder = RegexMatcherBuilder::new();
                builder.line_terminator(Some(b'\n'));
                builder.fixed_strings(options.mode == MatchMode::Literal);
                builder.word(options.whole_word);
                match options.case_mode {
                    CaseMode::Smart => {
                        builder.case_smart(true);
                    }
                    CaseMode::Sensitive => {
                        builder.case_smart(false);
                        builder.case_insensitive(false);
                    }
                    CaseMode::Insensitive => {
                        builder.case_smart(false);
                        builder.case_insensitive(true);
                    }
                }
                let regex =
                    builder
                        .build(&options.pattern)
                        .map_err(|err| SearchError::InvalidPattern {
                            pattern: options.pattern.clone(),
                            message: err.to_string(),
                        })?;
                Engine::Regex(regex)
            }
            MatchMode::Fuzzy => Engine::Fuzzy(FuzzyEngine {
                matcher: fuzzy_matcher_for_case(options.case_mode),
                pattern: options.pattern.clone(),
            }),
        };

        Ok(ContentMatcher { options, engine })
    }

    pub fn options(&self) -> &ContentOptions {
        &self.options
    }

    /// Return highlight spans (byte ranges in `line`) for all matches on a line.
    pub fn find_spans(&self, line: &str) -> Vec<Range<usize>> {
        match &self.engine {
            Engine::Regex(regex) => {
                let mut spans = Vec::new();
                // RegexMatcher never returns an error from find_iter, so the
                // Result can be ignored.
                let _ = regex.find_iter(line.as_bytes(), |m| {
                    if m.start() < m.end() {
                        spans.push(m.start()..m.end());
                    }
                    true
                });
                merge_ranges(spans)
            }
            Engine::Fuzzy(fuzzy) => fuzzy.find_spans(line),
        }
    }
}

impl Matcher for ContentMatcher {
    type Captures = NoCaptures;
    type Error = NoError;

    fn find_at(&self, haystack: &[u8], at: usize) -> Result<Option<Match>, Self::Error> {
        match &self.engine {
            Engine::Regex(regex) => regex.find_at(haystack, at),
            Engine::Fuzzy(fuzzy) => Ok(fuzzy.find_at(haystack, at)),
        }
    }

    fn new_captures(&self) -> Result<Self::Captures, Self::Error> {
        Ok(NoCaptures::new())
    }

    fn line_terminator(&self) -> Option<LineTerminator> {
        Some(LineTerminator::byte(b'\n'))
    }

    fn find_candidate_line(&self, haystack: &[u8]) -> Result<Option<LineMatchKind>, Self::Error> {
        match &self.engine {
            Engine::Regex(regex) => regex.find_candidate_line(haystack),
            Engine::Fuzzy(fuzzy) => Ok(fuzzy.find_at(haystack, 0).map(|m| {
                // The fuzzy matcher has already confirmed the match; the
                // searcher only needs to know that the line matches.
                LineMatchKind::Confirmed(m.start())
            })),
        }
    }
}

impl FuzzyEngine {
    fn find_at(&self, haystack: &[u8], at: usize) -> Option<Match> {
        let slice = haystack.get(at..)?;
        let text = std::str::from_utf8(slice).ok()?;
        let (_, indices) = self.matcher.fuzzy_indices(text, &self.pattern)?;
        if indices.is_empty() {
            return None;
        }
        let offsets = char_offsets(text);
        let first = *indices.iter().min()?;
        let last = *indices.iter().max()?;
        let start = *offsets.get(first)?;
        let last_start = *offsets.get(last)?;
        let last_char = text[last_start..].chars().next()?;
        Some(Match::new(
            at + start,
            at + last_start + last_char.len_utf8(),
        ))
    }

    fn find_spans(&self, line: &str) -> Vec<Range<usize>> {
        let Some((_, indices)) = self.matcher.fuzzy_indices(line, &self.pattern) else {
            return Vec::new();
        };
        let offsets = char_offsets(line);
        let mut spans = Vec::with_capacity(indices.len());
        for char_index in indices {
            let Some(&start) = offsets.get(char_index) else {
                continue;
            };
            let Some(ch) = line[start..].chars().next() else {
                continue;
            };
            spans.push(start..start + ch.len_utf8());
        }
        merge_ranges(spans)
    }
}

fn char_offsets(text: &str) -> Vec<usize> {
    text.char_indices().map(|(offset, _)| offset).collect()
}

fn merge_ranges(mut ranges: Vec<Range<usize>>) -> Vec<Range<usize>> {
    ranges.retain(|range| range.start < range.end);
    ranges.sort_by_key(|range| range.start);
    let mut merged: Vec<Range<usize>> = Vec::with_capacity(ranges.len());
    for range in ranges {
        if let Some(last) = merged.last_mut() {
            if range.start <= last.end {
                if range.end > last.end {
                    last.end = range.end;
                }
                continue;
            }
        }
        merged.push(range);
    }
    merged
}

#[cfg(test)]
mod tests {
    use super::*;

    fn matcher(pattern: &str, mode: MatchMode, case_mode: CaseMode, word: bool) -> ContentMatcher {
        ContentMatcher::compile(ContentOptions {
            pattern: pattern.to_string(),
            mode,
            case_mode,
            whole_word: word,
        })
        .unwrap()
    }

    #[test]
    fn literal_mode_treats_metacharacters_literally() {
        let m = matcher("a.b", MatchMode::Literal, CaseMode::Sensitive, false);
        assert_eq!(
            m.find_spans("a.b axb"),
            vec![0..3],
            "literal mode must only highlight the literal text"
        );
        let regex = matcher("a.b", MatchMode::Regex, CaseMode::Sensitive, false);
        assert_eq!(regex.find_spans("a.b axb").len(), 2);
    }

    #[test]
    fn case_modes_work() {
        let smart_lower = matcher("hello", MatchMode::Literal, CaseMode::Smart, false);
        assert_eq!(smart_lower.find_spans("Hello HELLO hello").len(), 3);

        let smart_upper = matcher("Hello", MatchMode::Literal, CaseMode::Smart, false);
        assert_eq!(smart_upper.find_spans("Hello hello").len(), 1);

        let sensitive = matcher("hello", MatchMode::Literal, CaseMode::Sensitive, false);
        assert_eq!(sensitive.find_spans("Hello hello").len(), 1);
    }

    #[test]
    fn whole_word_works() {
        let m = matcher("foo", MatchMode::Literal, CaseMode::Sensitive, true);
        assert_eq!(m.find_spans("foo foobar foo.").len(), 2);
    }

    #[test]
    fn fuzzy_highlights_subsequence_characters() {
        let m = matcher("abc", MatchMode::Fuzzy, CaseMode::Insensitive, false);
        assert_eq!(m.find_spans("axbycz"), vec![0..1, 2..3, 4..5]);
        assert!(m.find_spans("acb").is_empty());
    }

    #[test]
    fn empty_pattern_is_rejected() {
        let result = ContentMatcher::compile(ContentOptions {
            pattern: String::new(),
            mode: MatchMode::Literal,
            case_mode: CaseMode::Smart,
            whole_word: false,
        });
        assert!(matches!(result, Err(SearchError::EmptyPattern)));
    }
}
