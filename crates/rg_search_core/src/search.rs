use std::fs::{self, Metadata};
use std::io;
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use fuzzy_matcher::skim::SkimMatcherV2;
use fuzzy_matcher::FuzzyMatcher;
use globset::{GlobBuilder, GlobSet, GlobSetBuilder};
use grep_searcher::{BinaryDetection, Searcher, SearcherBuilder, Sink, SinkContext, SinkMatch};
use ignore::overrides::{Override, OverrideBuilder};
use ignore::WalkBuilder;

use crate::cache::{FileCache, FileCacheKey};
use crate::error::SearchError;
use crate::matcher::{fuzzy_matcher_for_case, ContentMatcher};
use crate::options::{CaseMode, FileSearchSpec, SearchOptions};

/// One displayed line in a result block.
#[derive(Clone, Debug)]
pub struct ResultLine {
    /// 1-based line number in the source file.
    pub number: u64,
    /// Line text without the trailing CR/LF.
    pub text: String,
    /// True when this line matched the content query.
    pub is_match: bool,
    /// Byte ranges in `text` to highlight.
    pub spans: Vec<Range<usize>>,
}

/// A contiguous group of result lines; separate blocks represent a gap in the
/// source file and are rendered with an ellipsis marker.
#[derive(Clone, Debug, Default)]
pub struct ContextBlock {
    pub lines: Vec<ResultLine>,
}

/// All matches and context for one file.
#[derive(Clone, Debug, Default)]
pub struct FileSearchResult {
    pub path: PathBuf,
    pub blocks: Vec<ContextBlock>,
    pub matched_lines: usize,
    /// True when binary data was detected and the file was skipped.
    pub binary: bool,
}

impl FileSearchResult {
    pub fn first_match_line(&self) -> Option<&ResultLine> {
        self.blocks
            .iter()
            .flat_map(|block| block.lines.iter())
            .find(|line| line.is_match)
    }

    pub fn first_match_text(&self) -> Option<&str> {
        self.first_match_line().map(|line| line.text.as_str())
    }
}

/// Progress counters shared between a search worker and its UI.
#[derive(Debug, Default)]
pub struct SearchControl {
    cancel: AtomicBool,
    files_scanned: AtomicU64,
    files_matched: AtomicU64,
    hits: AtomicU64,
    errors: AtomicU64,
}

impl SearchControl {
    pub fn new() -> SearchControl {
        SearchControl::default()
    }

    pub fn cancel(&self) {
        self.cancel.store(true, Ordering::Relaxed);
    }

    pub fn is_cancelled(&self) -> bool {
        self.cancel.load(Ordering::Relaxed)
    }

    pub fn files_scanned(&self) -> u64 {
        self.files_scanned.load(Ordering::Relaxed)
    }

    pub fn files_matched(&self) -> u64 {
        self.files_matched.load(Ordering::Relaxed)
    }

    pub fn hits(&self) -> u64 {
        self.hits.load(Ordering::Relaxed)
    }

    pub fn errors(&self) -> u64 {
        self.errors.load(Ordering::Relaxed)
    }

    fn record_error(&self) {
        self.errors.fetch_add(1, Ordering::Relaxed);
    }
}

/// Final statistics for a completed (or cancelled) search.
#[derive(Clone, Debug, Default)]
pub struct SearchSummary {
    pub files_scanned: u64,
    pub files_matched: u64,
    pub hits: u64,
    pub errors: u64,
    pub elapsed: Duration,
    pub cancelled: bool,
}

/// Runs ripgrep's searcher over one file.
pub struct FileSearcher {
    searcher: Searcher,
    stop_after_first: bool,
}

impl FileSearcher {
    pub fn new(
        context_before: usize,
        context_after: usize,
        stop_after_first: bool,
    ) -> FileSearcher {
        let mut builder = SearcherBuilder::new();
        builder
            .line_number(true)
            .before_context(context_before)
            .after_context(context_after)
            .binary_detection(BinaryDetection::quit(b'\0'))
            .bom_sniffing(true)
            .multi_line(false);
        FileSearcher {
            searcher: builder.build(),
            stop_after_first,
        }
    }

    pub fn search(
        &mut self,
        path: &Path,
        matcher: &ContentMatcher,
    ) -> Result<FileSearchResult, SearchError> {
        let mut sink = CollectSink {
            matcher,
            stop_after_first: self.stop_after_first,
            lines: Vec::new(),
            binary: false,
        };

        if let Err(err) = self.searcher.search_path(matcher, path, &mut sink) {
            return Err(SearchError::file_io(path, err));
        }

        let binary = sink.binary;
        let mut result = build_result(sink.lines, binary);
        result.path = path.to_path_buf();
        Ok(result)
    }
}

/// Convenience wrapper that searches a single file with a fresh searcher.
pub fn search_file(
    path: &Path,
    matcher: &ContentMatcher,
    context_before: usize,
    context_after: usize,
    stop_after_first: bool,
) -> Result<FileSearchResult, SearchError> {
    FileSearcher::new(context_before, context_after, stop_after_first).search(path, matcher)
}

struct RawLine {
    number: u64,
    text: String,
    is_match: bool,
    spans: Vec<Range<usize>>,
}

struct CollectSink<'a> {
    matcher: &'a ContentMatcher,
    stop_after_first: bool,
    lines: Vec<RawLine>,
    binary: bool,
}

impl<'a> CollectSink<'a> {
    fn push_line(&mut self, bytes: &[u8], line_number: Option<u64>, is_match: bool) {
        let text = display_text(bytes);
        let spans = if is_match {
            self.matcher.find_spans(&text)
        } else {
            Vec::new()
        };
        let number = line_number.unwrap_or_else(|| {
            self.lines
                .last()
                .map_or(1, |line| line.number.saturating_add(1))
        });
        self.lines.push(RawLine {
            number,
            text,
            is_match,
            spans,
        });
    }
}

impl Sink for CollectSink<'_> {
    type Error = io::Error;

    fn matched(&mut self, _searcher: &Searcher, mat: &SinkMatch<'_>) -> Result<bool, Self::Error> {
        self.push_line(mat.bytes(), mat.line_number(), true);
        Ok(!self.stop_after_first)
    }

    fn context(
        &mut self,
        _searcher: &Searcher,
        context: &SinkContext<'_>,
    ) -> Result<bool, Self::Error> {
        self.push_line(context.bytes(), context.line_number(), false);
        Ok(true)
    }

    fn binary_data(
        &mut self,
        _searcher: &Searcher,
        _binary_byte_offset: u64,
    ) -> Result<bool, Self::Error> {
        self.binary = true;
        Ok(false)
    }
}

fn display_text(bytes: &[u8]) -> String {
    let mut bytes = bytes;
    if let Some(stripped) = bytes.strip_suffix(b"\n") {
        bytes = stripped;
        if let Some(stripped) = bytes.strip_suffix(b"\r") {
            bytes = stripped;
        }
    }
    String::from_utf8_lossy(bytes).into_owned()
}

fn build_result(mut lines: Vec<RawLine>, binary: bool) -> FileSearchResult {
    if binary {
        return FileSearchResult {
            binary: true,
            ..FileSearchResult::default()
        };
    }

    lines.sort_by_key(|line| line.number);
    let mut deduped: Vec<RawLine> = Vec::with_capacity(lines.len());
    for line in lines {
        if let Some(last) = deduped.last_mut() {
            if last.number == line.number {
                // The searcher normally emits each line once, but if a line is
                // reported with overlapping context, prefer the match variant.
                if line.is_match && !last.is_match {
                    *last = line;
                }
                continue;
            }
        }
        deduped.push(line);
    }

    let matched_lines = deduped.iter().filter(|line| line.is_match).count();
    if matched_lines == 0 {
        return FileSearchResult::default();
    }

    let mut blocks: Vec<ContextBlock> = Vec::new();
    let mut current: Vec<ResultLine> = Vec::new();
    let mut previous_number: Option<u64> = None;
    for line in deduped {
        if let Some(previous) = previous_number {
            if line.number > previous.saturating_add(1) {
                if !current.is_empty() {
                    blocks.push(ContextBlock {
                        lines: std::mem::take(&mut current),
                    });
                }
            }
        }
        previous_number = Some(line.number);
        current.push(ResultLine {
            number: line.number,
            text: line.text,
            is_match: line.is_match,
            spans: line.spans,
        });
    }
    if !current.is_empty() {
        blocks.push(ContextBlock { lines: current });
    }

    FileSearchResult {
        path: PathBuf::new(),
        blocks,
        matched_lines,
        binary: false,
    }
}

/// A validated, compiled directory search. It is consumed by [`SearchPlan::run`].
pub struct SearchPlan {
    root: PathBuf,
    matcher: ContentMatcher,
    file_name_filter: FileNameFilter,
    overrides: Option<Override>,
    search_hidden: bool,
    respect_gitignore: bool,
    context_before: usize,
    context_after: usize,
}

impl SearchPlan {
    pub fn new(options: SearchOptions) -> Result<SearchPlan, SearchError> {
        match fs::metadata(&options.root) {
            Ok(metadata) => {
                if !metadata.is_dir() {
                    return Err(SearchError::NotADirectory(options.root));
                }
            }
            Err(err) if err.kind() == io::ErrorKind::NotFound => {
                return Err(SearchError::RootNotFound(options.root));
            }
            Err(err) => return Err(SearchError::file_io(&options.root, err)),
        }

        let matcher = ContentMatcher::compile(options.content.clone())?;
        let overrides = build_overrides(&options)?;
        let file_name_filter = FileNameFilter::new(
            &options.file_name,
            options.fuzzy_file_names,
            options.content.case_mode,
        )?;

        Ok(SearchPlan {
            root: options.root,
            matcher,
            file_name_filter,
            overrides,
            search_hidden: options.search_hidden,
            respect_gitignore: options.respect_gitignore,
            context_before: options.context_before,
            context_after: options.context_after,
        })
    }

    /// Run the search, streaming each matching file through `on_file`.
    ///
    /// Returning `false` from `on_file` stops the search early. File-level read
    /// errors are counted and skipped rather than aborting the whole search.
    pub fn run<F>(
        self,
        cache: Option<&FileCache>,
        control: &SearchControl,
        revision: u64,
        mut on_file: F,
    ) -> SearchSummary
    where
        F: FnMut(Arc<FileSearchResult>) -> bool,
    {
        let started = Instant::now();
        let SearchPlan {
            root,
            matcher,
            file_name_filter,
            overrides,
            search_hidden,
            respect_gitignore,
            context_before,
            context_after,
        } = self;

        let spec = FileSearchSpec {
            content: matcher.options().clone(),
            context_before,
            context_after,
            stop_after_first: false,
            revision,
        };

        let mut runner = Runner {
            searcher: FileSearcher::new(context_before, context_after, false),
            matcher: &matcher,
            cache,
            control,
            spec: &spec,
            on_file: &mut on_file,
        };

        let mut stopped_by_callback = false;

        let mut walk_builder = WalkBuilder::new(&root);
        walk_builder
            .hidden(!search_hidden)
            .git_ignore(respect_gitignore)
            .git_global(respect_gitignore)
            .git_exclude(respect_gitignore)
            .ignore(respect_gitignore)
            .parents(respect_gitignore)
            .require_git(false)
            .follow_links(false)
            .sort_by_file_path(|a, b| a.cmp(b));
        if let Some(overrides) = overrides {
            // Overrides have to be applied ourselves rather than via
            // WalkBuilder::overrides, because the ignore crate gives overrides
            // precedence over hidden-file and .gitignore rules. Passing this
            // through filter_entry keeps include globs as a filter on top of
            // the ignore rules: an explicit `*.rs` include must still respect
            // "skip hidden" and "respect .gitignore" toggles.
            let overrides = Arc::new(overrides);
            walk_builder.filter_entry(move |entry| {
                let is_dir = entry.file_type().is_some_and(|ft| ft.is_dir());
                !overrides.matched(entry.path(), is_dir).is_ignore()
            });
        }

        for entry in walk_builder.build() {
            if control.is_cancelled() {
                break;
            }
            let entry = match entry {
                Ok(entry) => entry,
                Err(_) => {
                    control.record_error();
                    continue;
                }
            };
            let Some(file_type) = entry.file_type() else {
                continue;
            };
            if !file_type.is_file() {
                continue;
            }

            let path = entry.path();
            let relative = path.strip_prefix(&root).unwrap_or(path);
            let file_name = entry.file_name().to_string_lossy();
            if !file_name_filter.matches(relative, &file_name) {
                continue;
            }

            let metadata = match entry.metadata() {
                Ok(metadata) => metadata,
                Err(_) => {
                    control.record_error();
                    continue;
                }
            };

            if !runner.process(path, &metadata) {
                stopped_by_callback = true;
                break;
            }
        }

        SearchSummary {
            files_scanned: control.files_scanned(),
            files_matched: control.files_matched(),
            hits: control.hits(),
            errors: control.errors(),
            elapsed: started.elapsed(),
            cancelled: control.is_cancelled() || stopped_by_callback,
        }
    }
}

struct Runner<'a, F>
where
    F: FnMut(Arc<FileSearchResult>) -> bool,
{
    searcher: FileSearcher,
    matcher: &'a ContentMatcher,
    cache: Option<&'a FileCache>,
    control: &'a SearchControl,
    spec: &'a FileSearchSpec,
    on_file: &'a mut F,
}

impl<F> Runner<'_, F>
where
    F: FnMut(Arc<FileSearchResult>) -> bool,
{
    fn process(&mut self, path: &Path, metadata: &Metadata) -> bool {
        if self.control.is_cancelled() {
            return false;
        }
        self.control.files_scanned.fetch_add(1, Ordering::Relaxed);

        let key = FileCacheKey::new(path, metadata, self.spec);
        let result = if let Some(cache) = self.cache {
            if let Some(hit) = cache.get(&key) {
                Ok(hit)
            } else {
                match self.searcher.search(path, self.matcher) {
                    Ok(result) => {
                        let result = Arc::new(result);
                        cache.insert(key, result.clone());
                        Ok(result)
                    }
                    Err(err) => Err(err),
                }
            }
        } else {
            self.searcher.search(path, self.matcher).map(Arc::new)
        };

        match result {
            Ok(result) => {
                if result.matched_lines > 0 {
                    self.control.files_matched.fetch_add(1, Ordering::Relaxed);
                    self.control
                        .hits
                        .fetch_add(result.matched_lines as u64, Ordering::Relaxed);
                    if !(self.on_file)(result) {
                        return false;
                    }
                }
                true
            }
            Err(_) => {
                self.control.record_error();
                true
            }
        }
    }
}

fn build_overrides(options: &SearchOptions) -> Result<Option<Override>, SearchError> {
    let include = split_globs(&options.include_globs);
    let exclude = split_globs(&options.exclude_globs);
    if include.is_empty() && exclude.is_empty() {
        return Ok(None);
    }

    let mut builder = OverrideBuilder::new(&options.root);
    builder
        .case_insensitive(true)
        .map_err(|err| SearchError::InvalidGlob {
            pattern: "(case folding)".to_string(),
            message: err.to_string(),
        })?;
    for pattern in include {
        let normalized = normalize_glob(&pattern);
        builder
            .add(&normalized)
            .map_err(|err| SearchError::InvalidGlob {
                pattern,
                message: err.to_string(),
            })?;
    }
    for pattern in exclude {
        let normalized = format!("!{}", normalize_glob(&pattern));
        builder
            .add(&normalized)
            .map_err(|err| SearchError::InvalidGlob {
                pattern,
                message: err.to_string(),
            })?;
    }
    let overrides = builder.build().map_err(|err| SearchError::InvalidGlob {
        pattern: "(file filter)".to_string(),
        message: err.to_string(),
    })?;
    Ok(Some(overrides))
}

fn split_globs(value: &str) -> Vec<String> {
    value
        .split(|ch| matches!(ch, ';' | ',' | '\n' | '\r'))
        .map(str::trim)
        .filter(|part| !part.is_empty())
        .map(ToOwned::to_owned)
        .collect()
}

fn normalize_glob(pattern: &str) -> String {
    pattern.replace('\\', "/")
}

fn normalize_path_for_glob(path: &Path) -> String {
    path.to_string_lossy().replace('\\', "/")
}

enum FileNameFilter {
    None,
    Globs {
        basename: GlobSet,
        relpath: GlobSet,
    },
    Fuzzy {
        matcher: SkimMatcherV2,
        query: String,
        match_path: bool,
    },
}

impl FileNameFilter {
    fn new(value: &str, fuzzy: bool, case_mode: CaseMode) -> Result<FileNameFilter, SearchError> {
        let value = value.trim();
        if value.is_empty() {
            return Ok(FileNameFilter::None);
        }

        if fuzzy {
            let query = normalize_glob(value);
            let match_path = query.contains('/');
            return Ok(FileNameFilter::Fuzzy {
                matcher: fuzzy_matcher_for_case(case_mode),
                query,
                match_path,
            });
        }

        let mut basename = GlobSetBuilder::new();
        let mut relpath = GlobSetBuilder::new();
        for pattern in split_globs(value) {
            let normalized = normalize_glob(&pattern);
            let is_path = normalized.contains('/');
            let has_meta = normalized
                .chars()
                .any(|ch| matches!(ch, '*' | '?' | '[' | ']' | '{' | '}'));
            let glob_pattern = if has_meta {
                normalized
            } else {
                // A plain file-name fragment is treated as a substring filter.
                format!("*{}*", normalized)
            };
            let glob = GlobBuilder::new(&glob_pattern)
                .case_insensitive(true)
                .literal_separator(true)
                .backslash_escape(false)
                .build()
                .map_err(|err| SearchError::InvalidGlob {
                    pattern,
                    message: err.to_string(),
                })?;
            if is_path {
                relpath.add(glob);
            } else {
                basename.add(glob);
            }
        }

        let basename = basename.build().map_err(|err| SearchError::InvalidGlob {
            pattern: value.to_string(),
            message: err.to_string(),
        })?;
        let relpath = relpath.build().map_err(|err| SearchError::InvalidGlob {
            pattern: value.to_string(),
            message: err.to_string(),
        })?;
        Ok(FileNameFilter::Globs { basename, relpath })
    }

    fn matches(&self, relative: &Path, file_name: &str) -> bool {
        match self {
            FileNameFilter::None => true,
            FileNameFilter::Globs { basename, relpath } => {
                basename.is_match(file_name)
                    || (!relpath.is_empty() && relpath.is_match(normalize_path_for_glob(relative)))
            }
            FileNameFilter::Fuzzy {
                matcher,
                query,
                match_path,
            } => {
                let haystack = if *match_path {
                    normalize_path_for_glob(relative)
                } else {
                    file_name.to_owned()
                };
                matcher.fuzzy_match(&haystack, query).is_some()
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::options::{CaseMode, ContentOptions, MatchMode};
    use std::fs;
    use tempfile::tempdir;

    fn content(pattern: &str, mode: MatchMode, case_mode: CaseMode, word: bool) -> ContentOptions {
        ContentOptions {
            pattern: pattern.to_string(),
            mode,
            case_mode,
            whole_word: word,
        }
    }

    fn base_options(root: &Path, pattern: &str) -> SearchOptions {
        SearchOptions {
            root: root.to_path_buf(),
            content: content(pattern, MatchMode::Literal, CaseMode::Smart, false),
            file_name: String::new(),
            fuzzy_file_names: false,
            include_globs: String::new(),
            exclude_globs: String::new(),
            search_hidden: false,
            respect_gitignore: true,
            context_before: 0,
            context_after: 0,
        }
    }

    fn run(options: SearchOptions) -> (Vec<Arc<FileSearchResult>>, SearchSummary) {
        let plan = SearchPlan::new(options).unwrap();
        let cache = FileCache::new(1000);
        let control = SearchControl::new();
        let mut files = Vec::new();
        let summary = plan.run(Some(&cache), &control, 0, |result| {
            files.push(result);
            true
        });
        (files, summary)
    }

    fn write(path: &Path, contents: &str) {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(path, contents).unwrap();
    }

    #[test]
    fn context_blocks_merge_and_split() {
        let dir = tempdir().unwrap();
        let file = dir.path().join("a.txt");
        write(
            &file,
            "01\n02\n03 needle\n04\n05\n06 needle\n07\n08\n09\n10\n11\n12\n13 needle\n14\n",
        );
        let mut options = base_options(dir.path(), "needle");
        options.context_before = 1;
        options.context_after = 1;
        let (files, summary) = run(options);
        assert_eq!(summary.files_matched, 1);
        assert_eq!(summary.hits, 3);
        let result = &files[0];
        assert_eq!(result.matched_lines, 3);
        assert_eq!(result.blocks.len(), 2, "blocks: {:#?}", result.blocks);

        let first = &result.blocks[0];
        let numbers: Vec<u64> = first.lines.iter().map(|line| line.number).collect();
        assert_eq!(numbers, vec![2, 3, 4, 5, 6, 7]);

        let second = &result.blocks[1];
        let numbers: Vec<u64> = second.lines.iter().map(|line| line.number).collect();
        assert_eq!(numbers, vec![12, 13, 14]);

        let matched = first.lines.iter().find(|line| line.is_match).unwrap();
        assert_eq!(matched.text, "03 needle");
        assert_eq!(matched.spans, vec![3..9]);
    }

    #[test]
    fn regex_literal_and_case_options() {
        let dir = tempdir().unwrap();
        write(&dir.path().join("a.txt"), "Hello\nhello\nHELLO\nfoobar\n");

        let mut options = base_options(dir.path(), "hello");
        options.content.mode = MatchMode::Regex;
        options.content.case_mode = CaseMode::Insensitive;
        let (files, summary) = run(options);
        assert_eq!(summary.hits, 3);
        assert_eq!(files.len(), 1);

        let mut options = base_options(dir.path(), "Hello");
        options.content.case_mode = CaseMode::Smart;
        let (_, summary) = run(options);
        assert_eq!(
            summary.hits, 1,
            "smart case should make an uppercase pattern sensitive"
        );

        let mut options = base_options(dir.path(), "a.b");
        let (_, summary) = run(options.clone());
        assert_eq!(summary.hits, 0, "literal dot must not act as a wildcard");
        options.content.mode = MatchMode::Regex;
        write(&dir.path().join("b.txt"), "axb\n");
        let (_, summary) = run(options);
        assert_eq!(summary.hits, 1);
    }

    #[test]
    fn fuzzy_content_and_fuzzy_file_names() {
        let dir = tempdir().unwrap();
        write(&dir.path().join("main.rs"), "axbycz\nnot here\n");
        write(&dir.path().join("other.txt"), "axbycz\n");

        let mut options = base_options(dir.path(), "abc");
        options.content.mode = MatchMode::Fuzzy;
        options.file_name = "mnrs".to_string();
        options.fuzzy_file_names = true;
        let (files, summary) = run(options);
        assert_eq!(summary.hits, 1);
        assert_eq!(files.len(), 1);
        assert!(files[0].path.ends_with("main.rs"));
        let line = &files[0].blocks[0].lines[0];
        assert_eq!(line.spans, vec![0..1, 2..3, 4..5]);
    }

    #[test]
    fn include_exclude_and_hidden_filters() {
        let dir = tempdir().unwrap();
        write(&dir.path().join("a.rs"), "needle\n");
        write(&dir.path().join("b.txt"), "needle\n");
        write(&dir.path().join("target").join("c.rs"), "needle\n");
        write(&dir.path().join("sub").join("d.rs"), "needle\n");
        write(&dir.path().join(".hidden.rs"), "needle\n");

        let mut options = base_options(dir.path(), "needle");
        options.include_globs = "*.rs".to_string();
        options.exclude_globs = "target".to_string();
        let (files, summary) = run(options);
        let mut names: Vec<String> = files
            .iter()
            .map(|file| {
                file.path
                    .file_name()
                    .unwrap()
                    .to_string_lossy()
                    .into_owned()
            })
            .collect();
        names.sort();
        assert_eq!(names, vec!["a.rs", "d.rs"]);
        assert_eq!(summary.files_matched, 2);

        let mut options = base_options(dir.path(), "needle");
        options.search_hidden = true;
        let (files, _) = run(options);
        let names: Vec<String> = files
            .iter()
            .map(|file| {
                file.path
                    .file_name()
                    .unwrap()
                    .to_string_lossy()
                    .into_owned()
            })
            .collect();
        assert!(names.contains(&".hidden.rs".to_string()));
    }

    #[test]
    fn gitignore_is_respected_without_a_git_directory() {
        let dir = tempdir().unwrap();
        write(&dir.path().join(".gitignore"), "ignored.txt\n");
        write(&dir.path().join("ignored.txt"), "needle\n");
        write(&dir.path().join("kept.txt"), "needle\n");

        let options = base_options(dir.path(), "needle");
        let (files, summary) = run(options);
        assert_eq!(summary.hits, 1);
        assert!(files[0].path.ends_with("kept.txt"));

        // An include glob filters the candidates; it must not un-ignore a
        // .gitignore'd file.
        let mut options = base_options(dir.path(), "needle");
        options.include_globs = "*.txt".to_string();
        let (files, summary) = run(options);
        assert_eq!(summary.hits, 1);
        assert!(files[0].path.ends_with("kept.txt"));

        let mut options = base_options(dir.path(), "needle");
        options.respect_gitignore = false;
        let (files, summary) = run(options);
        assert_eq!(summary.hits, 2);
        assert_eq!(files.len(), 2);
    }

    #[test]
    fn file_name_globs_and_substrings() {
        let dir = tempdir().unwrap();
        write(&dir.path().join("main.rs"), "needle\n");
        write(&dir.path().join("readme.md"), "needle\n");
        write(&dir.path().join("extra").join("lib.rs"), "needle\n");

        let mut options = base_options(dir.path(), "needle");
        options.file_name = "*.md".to_string();
        let (files, _) = run(options);
        assert_eq!(files.len(), 1);
        assert!(files[0].path.ends_with("readme.md"));

        let mut options = base_options(dir.path(), "needle");
        options.file_name = "main".to_string();
        let (files, _) = run(options);
        assert_eq!(files.len(), 1);
        assert!(files[0].path.ends_with("main.rs"));

        let mut options = base_options(dir.path(), "needle");
        options.file_name = "extra/*.rs".to_string();
        let (files, _) = run(options);
        assert_eq!(files.len(), 1);
        assert!(
            files[0].path.ends_with("extra\\lib.rs") || files[0].path.ends_with("extra/lib.rs")
        );
    }

    #[test]
    fn utf16_bom_and_binary_files() {
        let dir = tempdir().unwrap();
        let file = dir.path().join("utf16.txt");
        let text = "alpha\r\nneedle here\r\nomega\r\n";
        let mut bytes = vec![0xFF, 0xFE];
        for unit in text.encode_utf16() {
            bytes.extend_from_slice(&unit.to_le_bytes());
        }
        fs::write(&file, bytes).unwrap();
        let binary = dir.path().join("binary.dat");
        fs::write(&binary, b"text\x00needle\n").unwrap();

        let options = base_options(dir.path(), "needle");
        let (files, summary) = run(options);
        assert_eq!(summary.files_scanned, 2);
        assert_eq!(summary.files_matched, 1);
        assert_eq!(summary.hits, 1);
        assert_eq!(files[0].path, file);
        assert_eq!(files[0].first_match_text(), Some("needle here"));
    }

    #[test]
    fn context_is_not_emitted_without_matches() {
        let dir = tempdir().unwrap();
        write(&dir.path().join("a.txt"), "alpha\nbeta\n");
        let mut options = base_options(dir.path(), "missing");
        options.context_before = 2;
        options.context_after = 2;
        let (files, summary) = run(options);
        assert!(files.is_empty());
        assert_eq!(summary.hits, 0);
    }

    #[test]
    fn cache_reuses_per_file_result() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("a.txt");
        write(&path, "needle\n");
        let metadata = fs::metadata(&path).unwrap();
        let matcher = ContentMatcher::compile(content(
            "needle",
            MatchMode::Literal,
            CaseMode::Smart,
            false,
        ))
        .unwrap();
        let spec = FileSearchSpec {
            content: matcher.options().clone(),
            context_before: 0,
            context_after: 0,
            stop_after_first: false,
            revision: 5,
        };
        let cache = FileCache::new(10);
        let key = FileCacheKey::new(&path, &metadata, &spec);
        assert!(cache.get(&key).is_none());
        let result = Arc::new(crate::search::search_file(&path, &matcher, 0, 0, false).unwrap());
        cache.insert(key.clone(), result);
        assert!(cache.get(&key).is_some());
    }

    #[test]
    fn stop_after_first_returns_first_match_only() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("a.txt");
        write(&path, "first needle\nsecond needle\n");
        let matcher = ContentMatcher::compile(content(
            "needle",
            MatchMode::Literal,
            CaseMode::Smart,
            false,
        ))
        .unwrap();
        let result = search_file(&path, &matcher, 0, 0, true).unwrap();
        assert_eq!(result.matched_lines, 1);
        assert_eq!(result.first_match_text(), Some("first needle"));
    }
}
