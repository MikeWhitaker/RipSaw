//! Shared ripgrep-based search core for UltimateSearch and the rg_tc WDX plugin.

pub mod binary;
pub mod browse;
pub mod cache;
pub mod error;
pub mod ini;
pub mod matcher;
pub mod options;
pub mod search;

pub use binary::is_binary_file;
pub use browse::{BrowseEntry, BrowseListing, BrowseOptions, BrowsePlan};
pub use cache::{FileCache, FileCacheKey};
pub use error::SearchError;
pub use ini::{read_ini, read_ini_if_exists, read_text_auto, Ini};
pub use matcher::ContentMatcher;
pub use options::{CaseMode, ContentOptions, FileSearchSpec, MatchMode, SearchOptions};
pub use search::{
    is_valid_glob_token, search_file, ContextBlock, FileSearchResult, FileSearcher, ResultLine,
    SearchControl, SearchPlan, SearchSummary,
};
