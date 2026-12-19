use std::fmt;
use std::path::PathBuf;

/// Errors produced while compiling a search or reading a file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SearchError {
    EmptyPattern,
    InvalidPattern { pattern: String, message: String },
    InvalidGlob { pattern: String, message: String },
    RootNotFound(PathBuf),
    NotADirectory(PathBuf),
    FileIo { path: PathBuf, message: String },
}

impl SearchError {
    pub(crate) fn file_io(path: impl Into<PathBuf>, err: impl fmt::Display) -> SearchError {
        SearchError::FileIo {
            path: path.into(),
            message: err.to_string(),
        }
    }
}

impl fmt::Display for SearchError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            SearchError::EmptyPattern => write!(f, "Enter a search pattern."),
            SearchError::InvalidPattern { message, .. } => {
                write!(f, "Invalid search pattern: {message}")
            }
            SearchError::InvalidGlob { pattern, message } => {
                write!(f, "Invalid file filter `{pattern}`: {message}")
            }
            SearchError::RootNotFound(path) => {
                write!(f, "Search folder not found: {}", path.display())
            }
            SearchError::NotADirectory(path) => {
                write!(f, "Search path is not a folder: {}", path.display())
            }
            SearchError::FileIo { path, message } => {
                write!(f, "Cannot read {}: {message}", path.display())
            }
        }
    }
}

impl std::error::Error for SearchError {}
