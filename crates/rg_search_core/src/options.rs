use std::path::PathBuf;

/// How the content query is interpreted.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum MatchMode {
    Literal,
    Regex,
    Fuzzy,
}

impl MatchMode {
    pub fn label(self) -> &'static str {
        match self {
            MatchMode::Literal => "text",
            MatchMode::Regex => "regex",
            MatchMode::Fuzzy => "fuzzy",
        }
    }
}

/// Case-sensitivity policy for content and fuzzy file matching.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum CaseMode {
    Smart,
    Sensitive,
    Insensitive,
}

impl CaseMode {
    pub fn label(self) -> &'static str {
        match self {
            CaseMode::Smart => "smart-case",
            CaseMode::Sensitive => "case-sensitive",
            CaseMode::Insensitive => "case-insensitive",
        }
    }
}

/// A content query that can be compiled into a matcher.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct ContentOptions {
    pub pattern: String,
    pub mode: MatchMode,
    pub case_mode: CaseMode,
    pub whole_word: bool,
}

impl ContentOptions {
    pub fn new(pattern: impl Into<String>, mode: MatchMode, case_mode: CaseMode) -> Self {
        ContentOptions {
            pattern: pattern.into(),
            mode,
            case_mode,
            whole_word: false,
        }
    }
}

/// All inputs for a directory-tree search.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct SearchOptions {
    pub root: PathBuf,
    pub content: ContentOptions,
    /// Optional file-name text/glob filter, or fuzzy file-name query.
    pub file_name: String,
    pub fuzzy_file_names: bool,
    /// Semicolon/comma separated globs. These are whitelists.
    pub include_globs: String,
    /// Semicolon/comma separated globs. These are blacklists.
    pub exclude_globs: String,
    pub search_hidden: bool,
    pub respect_gitignore: bool,
    /// Skip files classified as binary by the desktop filter (known binary
    /// extension or NUL in the header). Text files are unaffected.
    pub exclude_binary: bool,
    pub context_before: usize,
    pub context_after: usize,
}

/// Everything that affects the result of searching one file.
///
/// `revision` is an opaque cache generation value. The WDX plugin uses the
/// modification time of rg_tc.ini; the desktop app uses 0 because its query
/// options are already part of this structure.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct FileSearchSpec {
    pub content: ContentOptions,
    pub context_before: usize,
    pub context_after: usize,
    pub stop_after_first: bool,
    pub revision: u64,
}
