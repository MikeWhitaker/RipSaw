use std::collections::{HashMap, VecDeque};
use std::fs::{self, Metadata};
use std::io;
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use fuzzy_matcher::skim::SkimMatcherV2;
use fuzzy_matcher::FuzzyMatcher;
use globset::{GlobBuilder, GlobSet, GlobSetBuilder};
use grep_searcher::{
    BinaryDetection, MmapChoice, Searcher, SearcherBuilder, Sink, SinkContext, SinkMatch,
};
use ignore::overrides::{Override, OverrideBuilder};
use ignore::WalkBuilder;

use crate::binary::is_binary_file;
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
    /// Dev-only byte counter for throughput reporting.
    #[cfg(feature = "perf-counters")]
    bytes_scanned: AtomicU64,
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

    #[cfg(feature = "perf-counters")]
    pub fn bytes_scanned(&self) -> u64 {
        self.bytes_scanned.load(Ordering::Relaxed)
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
            // Match ripgrep's default: when memory maps can be used, binary
            // detection only inspects the start of the file and matching or
            // context lines. Without this, a NUL anywhere stops the streaming
            // reader before later matches in the same binary file are seen.
            .memory_map(unsafe { MmapChoice::auto() })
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
    // Binary data may be detected after some matches have already been
    // reported (for example, a NUL byte in a later matching line, or anywhere
    // in the first 64 KiB). Keep those matches, as ripgrep does; only the
    // remainder of the file is skipped. The `binary` flag still records that
    // the file was treated as binary.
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
        return FileSearchResult {
            binary,
            ..FileSearchResult::default()
        };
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
        binary,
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
    exclude_binary: bool,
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
            exclude_binary: options.exclude_binary,
            context_before: options.context_before,
            context_after: options.context_after,
        })
    }

    /// Run the search, streaming each matching file through `on_file`.
    ///
    /// Returning `false` from `on_file` stops the search early. File-level read
    /// errors are counted and skipped rather than aborting the whole search.
    ///
    /// Results are delivered in the same deterministic sorted-walk order as a
    /// single-threaded search. Directory traversal stays sorted and serial, but
    /// files are searched concurrently by a worker pool and completed results
    /// are committed through a bounded reorder window.
    pub fn run<F>(
        self,
        cache: Option<&FileCache>,
        control: &SearchControl,
        revision: u64,
        on_file: F,
    ) -> SearchSummary
    where
        F: FnMut(Arc<FileSearchResult>) -> bool,
    {
        let workers = default_search_workers();
        self.run_with_workers(cache, control, revision, workers, on_file)
    }

    /// Run with an explicit worker count. A count of one uses the serial
    /// reference implementation; larger counts use the parallel pipeline.
    fn run_with_workers<F>(
        self,
        cache: Option<&FileCache>,
        control: &SearchControl,
        revision: u64,
        workers: usize,
        on_file: F,
    ) -> SearchSummary
    where
        F: FnMut(Arc<FileSearchResult>) -> bool,
    {
        if workers <= 1 {
            self.run_serial(cache, control, revision, on_file)
        } else {
            self.run_parallel(cache, control, revision, workers, on_file)
        }
    }

    fn run_serial<F>(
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
            exclude_binary,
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

        let walk_builder = configure_walk_builder(
            WalkBuilder::new(&root),
            search_hidden,
            respect_gitignore,
            overrides,
        );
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
            if exclude_binary && is_binary_file(path) {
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

    fn run_parallel<F>(
        self,
        cache: Option<&FileCache>,
        control: &SearchControl,
        revision: u64,
        workers: usize,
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
            exclude_binary,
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

        let workers = workers.max(2);
        // Bounded reorder window: at most two candidate files per worker may
        // be assigned but not yet committed. This limits speculative work and
        // buffered result memory without starving the workers.
        let max_in_flight = workers.saturating_mul(2);
        let queue = TaskQueue::new();

        let stopped_by_callback = std::thread::scope(|scope| {
            // Stop workers even if the coordinator unwinds (for example, if
            // the user callback panics) so `thread::scope` can join promptly.
            let _stop_guard = QueueStopGuard(&queue);
            let (result_tx, result_rx) = mpsc::channel::<Outcome>();

            let walk_builder = configure_walk_builder(
                WalkBuilder::new(&root),
                search_hidden,
                respect_gitignore,
                overrides,
            );
            let mut walk = walk_builder.build();

            let mut next_assign = 0u64;
            let mut next_commit = 0u64;
            let mut in_flight = 0usize;
            let mut pending: HashMap<u64, Outcome> = HashMap::new();
            let mut walk_done = false;
            let mut stopped_by_callback = false;
            let mut spawned_workers = 0usize;
            let mut result_tx = Some(result_tx);

            'coordinator: loop {
                if !pending.is_empty() {
                    match commit_ready(
                        &mut pending,
                        &mut next_commit,
                        &mut in_flight,
                        control,
                        &mut on_file,
                    ) {
                        CommitResult::Continue => {}
                        CommitResult::CallbackStopped => {
                            stopped_by_callback = true;
                            break 'coordinator;
                        }
                        CommitResult::Cancelled => break 'coordinator,
                    }
                }

                while in_flight < max_in_flight && !walk_done {
                    if control.is_cancelled() {
                        break 'coordinator;
                    }
                    let entry = match walk.next() {
                        Some(entry) => entry,
                        None => {
                            walk_done = true;
                            queue.close();
                            // No more workers can be spawned and no more
                            // results will be requested; dropping the last
                            // coordinator sender lets the channel disconnect
                            // once the workers exit.
                            drop(result_tx.take());
                            break;
                        }
                    };

                    // Resolve filters, metadata and the cache lookup before
                    // assigning a sequence. A walk or metadata error still
                    // consumes a sequence number so its error count is
                    // committed at the same ordered position as the serial
                    // walker. Cache hits avoid allocating a task path at all.
                    let file = match entry {
                        Ok(entry) => {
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
                            if exclude_binary && is_binary_file(path) {
                                continue;
                            }
                            match entry.metadata() {
                                Ok(metadata) => {
                                    let bytes = metadata.len();
                                    match cache {
                                        Some(cache) => {
                                            let key = FileCacheKey::new(path, &metadata, &spec);
                                            if let Some(hit) = cache.get(&key) {
                                                PreparedFile::Hit { bytes, result: hit }
                                            } else {
                                                PreparedFile::Miss {
                                                    path: path.to_path_buf(),
                                                    bytes,
                                                    key: Some(key),
                                                }
                                            }
                                        }
                                        None => PreparedFile::Miss {
                                            path: path.to_path_buf(),
                                            bytes,
                                            key: None,
                                        },
                                    }
                                }
                                Err(_) => PreparedFile::Error,
                            }
                        }
                        Err(_) => PreparedFile::Error,
                    };

                    let seq = next_assign;
                    next_assign += 1;
                    in_flight += 1;

                    match file {
                        PreparedFile::Error => match record_immediate(
                            seq,
                            OutcomeKind::Error,
                            &mut pending,
                            &mut next_commit,
                            &mut in_flight,
                            control,
                            &mut on_file,
                        ) {
                            CommitResult::Continue => {}
                            CommitResult::CallbackStopped => {
                                stopped_by_callback = true;
                                break 'coordinator;
                            }
                            CommitResult::Cancelled => break 'coordinator,
                        },
                        PreparedFile::Hit { bytes, result } => match record_immediate(
                            seq,
                            OutcomeKind::Scanned {
                                bytes,
                                result: Some(result),
                            },
                            &mut pending,
                            &mut next_commit,
                            &mut in_flight,
                            control,
                            &mut on_file,
                        ) {
                            CommitResult::Continue => {}
                            CommitResult::CallbackStopped => {
                                stopped_by_callback = true;
                                break 'coordinator;
                            }
                            CommitResult::Cancelled => break 'coordinator,
                        },
                        PreparedFile::Miss { path, bytes, key } => {
                            // Start workers lazily, one per miss up to the
                            // configured worker count. All-hit searches (the
                            // warm-cache case) and tiny trees then avoid
                            // paying for a mostly idle pool.
                            if spawned_workers < workers {
                                let worker_tx = result_tx
                                    .as_ref()
                                    .expect("result sender must exist while walking")
                                    .clone();
                                let queue_ref = &queue;
                                let matcher_ref = &matcher;
                                let control_ref = control;
                                let cache_ref = cache;
                                let worker_index = spawned_workers;
                                std::thread::Builder::new()
                                    .name(format!("us-search-{worker_index}"))
                                    .spawn_scoped(scope, move || {
                                        // Each worker owns its Searcher buffer
                                        // state. Cache lookups happen on the
                                        // coordinator; a task is only
                                        // dispatched after a cache miss.
                                        let mut searcher =
                                            FileSearcher::new(context_before, context_after, false);
                                        while let Some(task) = queue_ref.pop() {
                                            if queue_ref.is_stopped() || control_ref.is_cancelled()
                                            {
                                                break;
                                            }
                                            let result = search_miss(
                                                &task.path,
                                                &mut searcher,
                                                matcher_ref,
                                                cache_ref,
                                                task.key,
                                            );
                                            let outcome = Outcome {
                                                seq: task.seq,
                                                kind: OutcomeKind::Scanned {
                                                    bytes: task.bytes,
                                                    result: result.ok(),
                                                },
                                            };
                                            if worker_tx.send(outcome).is_err() {
                                                break;
                                            }
                                        }
                                    })
                                    .expect("failed to spawn UltimateSearch search worker");
                                spawned_workers += 1;
                            }
                            if !queue.push(SearchTask {
                                seq,
                                path,
                                bytes,
                                key,
                            }) {
                                break 'coordinator;
                            }
                        }
                    }

                    // If an immediate outcome completed a sequence that
                    // earlier worker outcomes were waiting behind, drain the
                    // newly ready run in order.
                    if !pending.is_empty() {
                        match commit_ready(
                            &mut pending,
                            &mut next_commit,
                            &mut in_flight,
                            control,
                            &mut on_file,
                        ) {
                            CommitResult::Continue => {}
                            CommitResult::CallbackStopped => {
                                stopped_by_callback = true;
                                break 'coordinator;
                            }
                            CommitResult::Cancelled => break 'coordinator,
                        }
                    }
                }

                if control.is_cancelled() {
                    break 'coordinator;
                }
                if walk_done && in_flight == 0 {
                    break 'coordinator;
                }

                // Drain worker outcomes without blocking. If nothing is
                // ready, wait for the next outcome while polling cancellation.
                let mut received = false;
                loop {
                    match result_rx.try_recv() {
                        Ok(outcome) => {
                            pending.insert(outcome.seq, outcome);
                            received = true;
                        }
                        Err(mpsc::TryRecvError::Empty) => break,
                        Err(mpsc::TryRecvError::Disconnected) => break,
                    }
                }
                if received {
                    continue;
                }

                match result_rx.recv_timeout(Duration::from_millis(10)) {
                    Ok(outcome) => {
                        pending.insert(outcome.seq, outcome);
                    }
                    Err(RecvTimeoutError::Timeout) => {}
                    Err(RecvTimeoutError::Disconnected) => {
                        // All workers exited. Commit anything already
                        // available; a remaining gap can only mean a stop.
                        if let CommitResult::CallbackStopped = commit_ready(
                            &mut pending,
                            &mut next_commit,
                            &mut in_flight,
                            control,
                            &mut on_file,
                        ) {
                            stopped_by_callback = true;
                        }
                        break 'coordinator;
                    }
                }
            }

            queue.stop();
            stopped_by_callback
        });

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

fn default_search_workers() -> usize {
    // Dev-only benchmark override; the normal release build has no environment
    // lookup on the search path.
    #[cfg(feature = "perf-counters")]
    if let Some(value) = std::env::var_os("ULTIMATESEARCH_SEARCH_THREADS") {
        if let Some(workers) = value.to_str().and_then(|value| value.parse::<usize>().ok()) {
            return workers;
        }
    }
    std::thread::available_parallelism()
        .map(|parallelism| parallelism.get())
        .unwrap_or(1)
        // Avoid creating an unreasonable number of threads on very large
        // machines while still covering ordinary desktop CPUs.
        .min(64)
}

/// Configure the ignore walker exactly as the serial reference does. Include
/// globs are applied as a filter on top of the hidden/.gitignore rules rather
/// than via `WalkBuilder::overrides`, because the ignore crate gives overrides
/// precedence over those rules.
pub(crate) fn configure_walk_builder(
    mut builder: WalkBuilder,
    search_hidden: bool,
    respect_gitignore: bool,
    overrides: Option<Override>,
) -> WalkBuilder {
    builder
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
        let overrides = Arc::new(overrides);
        builder.filter_entry(move |entry| {
            let is_dir = entry.file_type().is_some_and(|ft| ft.is_dir());
            !overrides.matched(entry.path(), is_dir).is_ignore()
        });
    }
    builder
}

/// Task queue for cache-miss searches. The coordinator bounds the number of
/// assigned-but-uncommitted sequences locally, so the queue itself never needs
/// a bounded capacity or credit handoff.
struct TaskQueue {
    state: Mutex<QueueState>,
    task_ready: Condvar,
    stop: AtomicBool,
}

struct QueueState {
    tasks: VecDeque<SearchTask>,
    closed: bool,
    waiting_workers: usize,
}

struct SearchTask {
    seq: u64,
    path: PathBuf,
    bytes: u64,
    key: Option<FileCacheKey>,
}

/// Stops the worker queue when the coordinator scope exits, including on
/// unwind, so waiting workers cannot deadlock the scope join.
struct QueueStopGuard<'a>(&'a TaskQueue);

impl Drop for QueueStopGuard<'_> {
    fn drop(&mut self) {
        self.0.stop();
    }
}

struct Outcome {
    seq: u64,
    kind: OutcomeKind,
}

enum OutcomeKind {
    Error,
    Scanned {
        bytes: u64,
        result: Option<Arc<FileSearchResult>>,
    },
}

/// Result of applying the walker/filter/cache checks to one entry before its
/// sequence number is assigned.
enum PreparedFile {
    Error,
    Hit {
        bytes: u64,
        result: Arc<FileSearchResult>,
    },
    Miss {
        path: PathBuf,
        bytes: u64,
        key: Option<FileCacheKey>,
    },
}

enum CommitResult {
    Continue,
    CallbackStopped,
    Cancelled,
}

impl TaskQueue {
    fn new() -> TaskQueue {
        TaskQueue {
            state: Mutex::new(QueueState {
                tasks: VecDeque::new(),
                closed: false,
                waiting_workers: 0,
            }),
            task_ready: Condvar::new(),
            stop: AtomicBool::new(false),
        }
    }

    fn lock_state(&self) -> MutexGuard<'_, QueueState> {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn is_stopped(&self) -> bool {
        self.stop.load(Ordering::Acquire)
    }

    fn stop(&self) {
        self.stop.store(true, Ordering::Release);
        let _state = self.lock_state();
        self.task_ready.notify_all();
    }

    fn close(&self) {
        let mut state = self.lock_state();
        state.closed = true;
        let wake = state.waiting_workers > 0;
        drop(state);
        if wake {
            self.task_ready.notify_all();
        }
    }

    fn push(&self, task: SearchTask) -> bool {
        let mut state = self.lock_state();
        if self.is_stopped() || state.closed {
            return false;
        }
        state.tasks.push_back(task);
        let wake = state.waiting_workers > 0;
        drop(state);
        if wake {
            self.task_ready.notify_one();
        }
        true
    }

    fn pop(&self) -> Option<SearchTask> {
        let mut state = self.lock_state();
        loop {
            if self.is_stopped() {
                return None;
            }
            if let Some(task) = state.tasks.pop_front() {
                return Some(task);
            }
            if state.closed {
                return None;
            }
            state.waiting_workers += 1;
            state = self
                .task_ready
                .wait(state)
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            state.waiting_workers -= 1;
        }
    }
}

fn commit_ready<F>(
    pending: &mut HashMap<u64, Outcome>,
    next_commit: &mut u64,
    in_flight: &mut usize,
    control: &SearchControl,
    on_file: &mut F,
) -> CommitResult
where
    F: FnMut(Arc<FileSearchResult>) -> bool,
{
    while let Some(outcome) = pending.remove(next_commit) {
        *next_commit += 1;
        *in_flight = in_flight.saturating_sub(1);
        if commit_outcome(outcome, control, on_file) {
            return CommitResult::CallbackStopped;
        }
        if control.is_cancelled() {
            return CommitResult::Cancelled;
        }
    }
    CommitResult::Continue
}

/// Commit an outcome that is already available on the coordinator. The
/// in-order case (all cache hits and all walk errors during a warm search)
/// bypasses the reorder map entirely.
fn record_immediate<F>(
    seq: u64,
    kind: OutcomeKind,
    pending: &mut HashMap<u64, Outcome>,
    next_commit: &mut u64,
    in_flight: &mut usize,
    control: &SearchControl,
    on_file: &mut F,
) -> CommitResult
where
    F: FnMut(Arc<FileSearchResult>) -> bool,
{
    if seq == *next_commit {
        *next_commit += 1;
        *in_flight = in_flight.saturating_sub(1);
        if commit_outcome(Outcome { seq, kind }, control, on_file) {
            return CommitResult::CallbackStopped;
        }
        if control.is_cancelled() {
            return CommitResult::Cancelled;
        }
        CommitResult::Continue
    } else {
        pending.insert(seq, Outcome { seq, kind });
        CommitResult::Continue
    }
}

fn commit_outcome<F>(outcome: Outcome, control: &SearchControl, on_file: &mut F) -> bool
where
    F: FnMut(Arc<FileSearchResult>) -> bool,
{
    match outcome.kind {
        OutcomeKind::Error => control.record_error(),
        OutcomeKind::Scanned { bytes, result } => {
            control.files_scanned.fetch_add(1, Ordering::Relaxed);
            #[cfg(feature = "perf-counters")]
            control.bytes_scanned.fetch_add(bytes, Ordering::Relaxed);
            #[cfg(not(feature = "perf-counters"))]
            let _ = bytes;
            match result {
                Some(result) => {
                    if result.matched_lines > 0 {
                        control.files_matched.fetch_add(1, Ordering::Relaxed);
                        control
                            .hits
                            .fetch_add(result.matched_lines as u64, Ordering::Relaxed);
                        if !on_file(result) {
                            return true;
                        }
                    }
                }
                None => control.record_error(),
            }
        }
    }
    false
}

/// Search one file that missed the cache, using a worker's own searcher. The
/// key is only present when the cache is enabled; on success the result is
/// inserted into the shared sharded cache.
fn search_miss(
    path: &Path,
    searcher: &mut FileSearcher,
    matcher: &ContentMatcher,
    cache: Option<&FileCache>,
    key: Option<FileCacheKey>,
) -> Result<Arc<FileSearchResult>, ()> {
    match searcher.search(path, matcher) {
        Ok(result) => {
            let result = Arc::new(result);
            if let (Some(cache), Some(key)) = (cache, key) {
                cache.insert(key, result.clone());
            }
            Ok(result)
        }
        Err(_) => Err(()),
    }
}

/// Search one file using the caller's searcher/cache state. This is used by
/// the serial reference path.
fn execute_file(
    path: &Path,
    metadata: &Metadata,
    searcher: &mut FileSearcher,
    matcher: &ContentMatcher,
    cache: Option<&FileCache>,
    spec: &FileSearchSpec,
) -> Result<Arc<FileSearchResult>, ()> {
    let key = FileCacheKey::new(path, metadata, spec);
    if let Some(cache) = cache {
        if let Some(hit) = cache.get(&key) {
            return Ok(hit);
        }
        match searcher.search(path, matcher) {
            Ok(result) => {
                let result = Arc::new(result);
                cache.insert(key, result.clone());
                Ok(result)
            }
            Err(_) => Err(()),
        }
    } else {
        searcher.search(path, matcher).map(Arc::new).map_err(|_| ())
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
        #[cfg(feature = "perf-counters")]
        self.control
            .bytes_scanned
            .fetch_add(metadata.len(), Ordering::Relaxed);

        match execute_file(
            path,
            metadata,
            &mut self.searcher,
            self.matcher,
            self.cache,
            self.spec,
        ) {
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
            Err(()) => {
                self.control.record_error();
                true
            }
        }
    }
}

fn build_overrides(options: &SearchOptions) -> Result<Option<Override>, SearchError> {
    build_glob_overrides(
        &options.root,
        &options.include_globs,
        &options.exclude_globs,
    )
}

pub(crate) fn build_glob_overrides(
    root: &Path,
    include_globs: &str,
    exclude_globs: &str,
) -> Result<Option<Override>, SearchError> {
    let include = split_globs(include_globs);
    let exclude = split_globs(exclude_globs);
    if include.is_empty() && exclude.is_empty() {
        return Ok(None);
    }

    let mut builder = OverrideBuilder::new(root);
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

/// Whether a single glob token is accepted by the file-name glob compiler.
///
/// The desktop UI uses this to avoid suggesting tokens (for example from a
/// hand-edited history file) that a search could not parse.
pub fn is_valid_glob_token(pattern: &str) -> bool {
    let normalized = normalize_glob(pattern);
    if normalized.trim().is_empty() {
        return false;
    }
    GlobBuilder::new(&normalized)
        .case_insensitive(true)
        .literal_separator(true)
        .backslash_escape(false)
        .build()
        .is_ok()
}

fn normalize_path_for_glob(path: &Path) -> String {
    path.to_string_lossy().replace('\\', "/")
}

pub(crate) enum FileNameFilter {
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
    pub(crate) fn new(
        value: &str,
        fuzzy: bool,
        case_mode: CaseMode,
    ) -> Result<FileNameFilter, SearchError> {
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

    pub(crate) fn matches(&self, relative: &Path, file_name: &str) -> bool {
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
    use std::io::Write;
    use std::sync::mpsc;
    use std::thread;
    use std::time::Duration;
    use tempfile::tempdir;

    type SearchRun = (Vec<Arc<FileSearchResult>>, SearchSummary);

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
            exclude_binary: false,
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
    fn binary_detection_keeps_matches_found_before_it() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("late-binary.dat");
        // The first match is in the first line. The matching line that trips
        // binary detection comes after enough filler that it is outside the
        // searcher's initial binary probe (64 KiB), so it is reached by both
        // the streaming and memory-mapped readers.
        let mut contents = b"needle\n".to_vec();
        contents.extend(std::iter::repeat(b'a').take(80 * 1024));
        contents.extend_from_slice(b"\nneedle\0tail\n");
        fs::write(&path, contents).unwrap();

        let matcher = ContentMatcher::compile(content(
            "needle",
            MatchMode::Literal,
            CaseMode::Smart,
            false,
        ))
        .unwrap();
        let result = search_file(&path, &matcher, 0, 0, false).unwrap();
        assert!(result.binary, "the NUL in the second match marks the file");
        assert_eq!(result.matched_lines, 1);
        assert_eq!(result.first_match_text(), Some("needle"));
    }

    #[cfg(windows)]
    #[test]
    fn nuls_past_the_initial_probe_do_not_hide_later_matches() {
        // Mirrors the reported PDF case: a NUL far past the first 64 KiB,
        // inside a non-matching line, followed by a real match. The default
        // Windows memory-mapped path must still find the later match, as
        // ripgrep does.
        let dir = tempdir().unwrap();
        let path = dir.path().join("late-nul.dat");
        let mut contents = vec![b'a'; 80 * 1024];
        contents.push(0);
        contents.extend_from_slice(b"\nneedle\n");
        fs::write(&path, contents).unwrap();

        let matcher = ContentMatcher::compile(content(
            "needle",
            MatchMode::Literal,
            CaseMode::Smart,
            false,
        ))
        .unwrap();
        let result = search_file(&path, &matcher, 0, 0, false).unwrap();
        assert_eq!(result.matched_lines, 1);
        assert_eq!(result.first_match_text(), Some("needle"));
    }

    #[test]
    fn exclude_binary_skips_known_and_sniffed_binary_files() {
        let dir = tempdir().unwrap();
        write(&dir.path().join("notes.txt"), "needle in text\n");
        write(&dir.path().join("book.pdf"), "needle in a PDF-named file\n");
        fs::write(dir.path().join("blob"), b"needle\0binary\n").unwrap();

        let mut options = base_options(dir.path(), "needle");
        options.exclude_binary = true;
        let (files, summary) = run(options);
        assert_eq!(summary.files_scanned, 1);
        assert_eq!(summary.files_matched, 1);
        assert_eq!(files.len(), 1);
        assert!(files[0].path.ends_with("notes.txt"));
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

    fn run_counted(options: SearchOptions, workers: usize, cache: &FileCache) -> SearchRun {
        let plan = SearchPlan::new(options).unwrap();
        let control = SearchControl::new();
        let mut files = Vec::new();
        let summary = plan.run_with_workers(Some(cache), &control, 0, workers, |result| {
            files.push(result);
            true
        });
        (files, summary)
    }

    fn run_pair(options: SearchOptions, workers: usize) -> (SearchRun, SearchRun) {
        let serial_cache = FileCache::new(10_000);
        let parallel_cache = FileCache::new(10_000);
        let serial = run_counted(options.clone(), 1, &serial_cache);
        let parallel = run_counted(options, workers, &parallel_cache);
        (serial, parallel)
    }

    fn assert_result_equivalent(serial: &FileSearchResult, parallel: &FileSearchResult) {
        assert_eq!(serial.path, parallel.path);
        assert_eq!(serial.matched_lines, parallel.matched_lines);
        assert_eq!(serial.binary, parallel.binary);
        assert_eq!(serial.blocks.len(), parallel.blocks.len());
        for (serial_block, parallel_block) in serial.blocks.iter().zip(&parallel.blocks) {
            assert_eq!(serial_block.lines.len(), parallel_block.lines.len());
            for (serial_line, parallel_line) in serial_block.lines.iter().zip(&parallel_block.lines)
            {
                assert_eq!(serial_line.number, parallel_line.number);
                assert_eq!(serial_line.text, parallel_line.text);
                assert_eq!(serial_line.is_match, parallel_line.is_match);
                assert_eq!(serial_line.spans, parallel_line.spans);
            }
        }
    }

    fn assert_equivalent(serial: &SearchRun, parallel: &SearchRun) {
        assert_eq!(serial.0.len(), parallel.0.len(), "matched file count");
        for (serial_file, parallel_file) in serial.0.iter().zip(&parallel.0) {
            assert_result_equivalent(serial_file, parallel_file);
        }
        assert_eq!(
            serial.1.files_scanned, parallel.1.files_scanned,
            "files_scanned"
        );
        assert_eq!(
            serial.1.files_matched, parallel.1.files_matched,
            "files_matched"
        );
        assert_eq!(serial.1.hits, parallel.1.hits, "hits");
        assert_eq!(serial.1.errors, parallel.1.errors, "errors");
        assert_eq!(serial.1.cancelled, parallel.1.cancelled, "cancelled");
    }

    #[test]
    fn parallel_matches_serial_for_modes_case_and_context() {
        let dir = tempdir().unwrap();
        write(
            &dir.path().join("a.txt"),
            "01 alpha\n02 needle here\n03\n04 needle again\n05\n06\n07\n08\n09\n10\n11 needle end\n12\n",
        );
        write(
            &dir.path().join("sub").join("b.rs"),
            "needle\nNeedle\nNEEDLE\nxneedle\nneedleY\n",
        );
        write(&dir.path().join("sub").join("c.md"), "no match\n");
        write(&dir.path().join("d.txt"), "alpha\nbeta\ngamma\n");

        let cases = [
            ("needle", MatchMode::Literal, CaseMode::Smart, false),
            ("needle", MatchMode::Literal, CaseMode::Insensitive, true),
            ("needle", MatchMode::Literal, CaseMode::Sensitive, true),
            ("n[e]+dle", MatchMode::Regex, CaseMode::Insensitive, false),
            ("needle", MatchMode::Fuzzy, CaseMode::Sensitive, false),
        ];
        for (pattern, mode, case_mode, whole_word) in cases {
            for context in [0usize, 2, 10] {
                let mut options = base_options(dir.path(), pattern);
                options.content.mode = mode;
                options.content.case_mode = case_mode;
                options.content.whole_word = whole_word;
                options.context_before = context;
                options.context_after = context;
                let (serial, parallel) = run_pair(options, 4);
                assert_equivalent(&serial, &parallel);
                assert!(serial.1.files_scanned >= 2);
                assert!(serial.1.hits > 0);
            }
        }
    }

    #[test]
    fn parallel_matches_serial_for_filters_hidden_and_gitignore() {
        let dir = tempdir().unwrap();
        write(
            &dir.path().join(".gitignore"),
            "ignored.txt\nignored_dir/\ntarget/\n",
        );
        write(&dir.path().join("a.rs"), "needle\n");
        write(&dir.path().join("b.txt"), "needle\n");
        write(&dir.path().join("target").join("c.rs"), "needle\n");
        write(&dir.path().join("ignored.txt"), "needle\n");
        write(&dir.path().join("ignored_dir").join("d.rs"), "needle\n");
        write(&dir.path().join(".hidden").join("e.rs"), "needle\n");
        write(&dir.path().join("sub").join("f.rs"), "needle\n");

        let globs = [
            (String::new(), String::new()),
            ("*.rs".to_string(), String::new()),
            (String::new(), "target".to_string()),
            ("*.rs".to_string(), "target".to_string()),
            ("*.txt".to_string(), "ignored*".to_string()),
        ];
        for (include, exclude) in globs {
            for search_hidden in [false, true] {
                for respect_gitignore in [false, true] {
                    let mut options = base_options(dir.path(), "needle");
                    options.include_globs = include.clone();
                    options.exclude_globs = exclude.clone();
                    options.search_hidden = search_hidden;
                    options.respect_gitignore = respect_gitignore;
                    let (serial, parallel) = run_pair(options, 4);
                    assert_equivalent(&serial, &parallel);
                }
            }
        }
    }

    #[test]
    fn parallel_matches_serial_for_binary_and_utf16_files() {
        let dir = tempdir().unwrap();
        write(&dir.path().join("plain.txt"), "needle\n");
        fs::write(dir.path().join("binary.dat"), b"prefix\0needle\n").unwrap();

        let text = "alpha\r\nneedle here\r\nomega\r\n";
        let mut little_endian = vec![0xFF, 0xFE];
        for unit in text.encode_utf16() {
            little_endian.extend_from_slice(&unit.to_le_bytes());
        }
        fs::write(dir.path().join("utf16le.txt"), little_endian).unwrap();
        let mut big_endian = vec![0xFE, 0xFF];
        for unit in text.encode_utf16() {
            big_endian.extend_from_slice(&unit.to_be_bytes());
        }
        fs::write(dir.path().join("utf16be.txt"), big_endian).unwrap();

        let options = base_options(dir.path(), "needle");
        let (serial, parallel) = run_pair(options, 4);
        assert_equivalent(&serial, &parallel);
        assert_eq!(parallel.1.files_scanned, 4);
        assert_eq!(parallel.1.files_matched, 3);
        assert_eq!(parallel.1.hits, 3);
        let names: Vec<String> = parallel
            .0
            .iter()
            .map(|file| {
                file.path
                    .file_name()
                    .unwrap()
                    .to_string_lossy()
                    .into_owned()
            })
            .collect();
        assert_eq!(names, vec!["plain.txt", "utf16be.txt", "utf16le.txt"]);
    }

    fn run_until_second_match(
        options: SearchOptions,
        workers: usize,
    ) -> (Vec<PathBuf>, SearchSummary) {
        let plan = SearchPlan::new(options).unwrap();
        let cache = FileCache::new(1000);
        let control = SearchControl::new();
        let mut paths = Vec::new();
        let summary = plan.run_with_workers(Some(&cache), &control, 0, workers, |result| {
            paths.push(result.path.clone());
            paths.len() < 2
        });
        (paths, summary)
    }

    #[test]
    fn parallel_stops_at_the_same_ordered_point_when_callback_returns_false() {
        let dir = tempdir().unwrap();
        for index in 0..40 {
            let name = format!("file_{index:02}.txt");
            let contents = if index % 3 == 0 {
                "needle\n"
            } else {
                "nothing here\n"
            };
            write(&dir.path().join(name), contents);
        }
        let options = base_options(dir.path(), "needle");
        let serial = run_until_second_match(options.clone(), 1);
        let parallel = run_until_second_match(options, 4);
        assert_eq!(serial.0, parallel.0);
        assert_eq!(serial.0.len(), 2);
        assert_eq!(serial.1.files_scanned, parallel.1.files_scanned);
        assert_eq!(serial.1.files_matched, parallel.1.files_matched);
        assert_eq!(serial.1.files_matched, 2);
        assert_eq!(serial.1.hits, parallel.1.hits);
        assert_eq!(serial.1.errors, parallel.1.errors);
        assert!(serial.1.cancelled);
        assert!(parallel.1.cancelled);
    }

    #[test]
    fn cancellation_during_large_file_search_is_prompt() {
        let dir = tempdir().unwrap();
        let large = dir.path().join("large.txt");
        let line = b"no match on this line\n";
        let mut block = Vec::with_capacity(1 << 20);
        while block.len() + line.len() <= (1 << 20) {
            block.extend_from_slice(line);
        }
        let mut file = fs::File::create(&large).unwrap();
        for _ in 0..64 {
            file.write_all(&block).unwrap();
        }
        file.flush().unwrap();
        drop(file);

        let options = base_options(dir.path(), "needle");
        let plan = SearchPlan::new(options).unwrap();
        let control = Arc::new(SearchControl::new());
        let worker_control = control.clone();
        let (sender, receiver) = mpsc::channel();
        let handle = thread::spawn(move || {
            let summary = plan.run_with_workers(None, &worker_control, 0, 4, |_| true);
            let _ = sender.send(summary);
        });
        thread::sleep(Duration::from_millis(1));
        control.cancel();
        let summary = receiver
            .recv_timeout(Duration::from_secs(5))
            .expect("cancelled search did not stop promptly");
        assert!(summary.cancelled);
        handle.join().unwrap();
    }

    #[test]
    fn parallel_repeated_searches_reuse_cache_and_see_file_changes() {
        let dir = tempdir().unwrap();
        for index in 0..30 {
            let contents = if index % 2 == 0 {
                "needle\n"
            } else {
                "other\n"
            };
            write(&dir.path().join(format!("file_{index:02}.txt")), contents);
        }
        let cache = FileCache::new(1000);
        let options = base_options(dir.path(), "needle");
        let first = run_counted(options.clone(), 4, &cache);
        assert_eq!(first.1.files_scanned, 30);
        assert_eq!(cache.len(), 30);

        // A repeat with the same options should serve every file from the
        // per-file cache and produce identical ordered results.
        let second = run_counted(options.clone(), 4, &cache);
        assert_equivalent(&first, &second);
        assert_eq!(cache.len(), 30);

        // A size change invalidates that one entry; the next pass must rescan
        // it and report the additional hit while reusing the other 29.
        write(&dir.path().join("file_00.txt"), "changed needle\nneedle\n");
        let third = run_counted(options.clone(), 4, &cache);
        assert_eq!(third.1.files_scanned, 30);
        assert_eq!(third.1.hits, first.1.hits + 1);
        assert_eq!(cache.len(), 31);

        let fourth = run_counted(options, 4, &cache);
        assert_equivalent(&third, &fourth);
        assert_eq!(cache.len(), 31);
    }

    #[cfg(feature = "perf-counters")]
    #[test]
    fn parallel_cache_counters_report_hits_and_misses() {
        let dir = tempdir().unwrap();
        for index in 0..30 {
            write(&dir.path().join(format!("file_{index:02}.txt")), "needle\n");
        }
        let cache = FileCache::new(1000);
        let options = base_options(dir.path(), "needle");

        cache.reset_stats();
        let first = run_counted(options.clone(), 4, &cache);
        let stats = cache.stats();
        assert_eq!(stats.misses, first.1.files_scanned);
        assert_eq!(stats.hits, 0);
        assert_eq!(stats.inserts, first.1.files_scanned);
        assert_eq!(stats.clears, 0);

        cache.reset_stats();
        let second = run_counted(options, 4, &cache);
        assert_equivalent(&first, &second);
        let stats = cache.stats();
        assert_eq!(stats.hits, second.1.files_scanned);
        assert_eq!(stats.misses, 0);
        assert_eq!(stats.inserts, 0);
        assert_eq!(stats.clears, 0);
    }
}
