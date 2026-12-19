use std::collections::HashMap;
use std::fs::Metadata;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::SystemTime;

use crate::options::FileSearchSpec;
use crate::search::FileSearchResult;

/// Cache key for one file's search result.
///
/// In addition to the requested pattern/options, the key includes the file
/// path, size and modification time. That makes repeated searches instantaneous
/// while ensuring an edited or replaced file is never served from stale cache
/// data.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct FileCacheKey {
    path: PathBuf,
    size: u64,
    modified: Option<SystemTime>,
    spec: FileSearchSpec,
}

impl FileCacheKey {
    pub fn new(path: &Path, metadata: &Metadata, spec: &FileSearchSpec) -> FileCacheKey {
        FileCacheKey {
            path: path.to_path_buf(),
            size: metadata.len(),
            modified: metadata.modified().ok(),
            spec: spec.clone(),
        }
    }
}

/// A bounded, thread-safe, in-memory cache of per-file search results.
pub struct FileCache {
    entries: Mutex<HashMap<FileCacheKey, Arc<FileSearchResult>>>,
    max_entries: usize,
}

impl FileCache {
    pub fn new(max_entries: usize) -> FileCache {
        FileCache {
            entries: Mutex::new(HashMap::new()),
            max_entries: max_entries.max(1),
        }
    }

    pub fn get(&self, key: &FileCacheKey) -> Option<Arc<FileSearchResult>> {
        let entries = self
            .entries
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        entries.get(key).cloned()
    }

    pub fn insert(&self, key: FileCacheKey, result: Arc<FileSearchResult>) {
        let mut entries = self
            .entries
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if entries.len() >= self.max_entries && !entries.contains_key(&key) {
            entries.clear();
        }
        entries.insert(key, result);
    }

    pub fn len(&self) -> usize {
        let entries = self
            .entries
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::options::{CaseMode, ContentOptions, MatchMode};

    fn spec() -> FileSearchSpec {
        FileSearchSpec {
            content: ContentOptions {
                pattern: "x".to_string(),
                mode: MatchMode::Literal,
                case_mode: CaseMode::Smart,
                whole_word: false,
            },
            context_before: 0,
            context_after: 0,
            stop_after_first: false,
            revision: 7,
        }
    }

    #[test]
    fn insert_and_get_round_trip() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.txt");
        std::fs::write(&path, "x").unwrap();
        let metadata = std::fs::metadata(&path).unwrap();
        let key = FileCacheKey::new(&path, &metadata, &spec());
        let cache = FileCache::new(4);
        let result = Arc::new(FileSearchResult {
            path: path.clone(),
            blocks: Vec::new(),
            matched_lines: 0,
            binary: false,
        });
        cache.insert(key.clone(), result.clone());
        let got = cache.get(&key).unwrap();
        assert!(Arc::ptr_eq(&got, &result));

        let mut different = spec();
        different.revision += 1;
        let other_key = FileCacheKey::new(&path, &metadata, &different);
        assert!(cache.get(&other_key).is_none());
    }

    #[test]
    fn clears_when_full() {
        let dir = tempfile::tempdir().unwrap();
        let cache = FileCache::new(1);
        for (index, contents) in ["a", "bb"].iter().enumerate() {
            let path = dir.path().join(format!("{index}.txt"));
            std::fs::write(&path, contents).unwrap();
            let metadata = std::fs::metadata(&path).unwrap();
            cache.insert(
                FileCacheKey::new(&path, &metadata, &spec()),
                Arc::new(FileSearchResult {
                    path,
                    blocks: Vec::new(),
                    matched_lines: 0,
                    binary: false,
                }),
            );
        }
        assert_eq!(cache.len(), 1);
    }
}
