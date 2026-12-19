use std::collections::hash_map::RandomState;
use std::collections::HashMap;
use std::fs::Metadata;
use std::hash::BuildHasher;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::SystemTime;

#[cfg(feature = "perf-counters")]
use std::sync::atomic::AtomicU64;

use crate::options::FileSearchSpec;
use crate::search::FileSearchResult;

/// Number of internal cache shards.
///
/// Lookups only lock the shard for their key, so worker threads searching a
/// large tree no longer serialize on one global mutex. The total entry limit
/// and the clear-all-when-full behavior are still global: a per-shard limit
/// would evict entries much earlier than the configured capacity whenever the
/// key distribution is uneven.
const SHARD_COUNT: usize = 16;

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
///
/// The entries are striped across several mutex-protected shards so parallel
/// searches do not contend on one map lock. Capacity accounting is global and
/// retains the original clear-all eviction behavior: inserting a new key while
/// the cache holds `max_entries` keys clears the cache before inserting.
pub struct FileCache {
    shards: Vec<Mutex<HashMap<FileCacheKey, Arc<FileSearchResult>>>>,
    hash_builder: RandomState,
    total_entries: AtomicUsize,
    /// Shared for lookups of existing keys and the fast insert path; exclusive
    /// for a clear-all so the capacity decision and the clear are atomic with
    /// respect to other inserts.
    eviction_lock: RwLock<()>,
    max_entries: usize,
    #[cfg(feature = "perf-counters")]
    hits: AtomicU64,
    #[cfg(feature = "perf-counters")]
    misses: AtomicU64,
    #[cfg(feature = "perf-counters")]
    inserts: AtomicU64,
    #[cfg(feature = "perf-counters")]
    clears: AtomicU64,
}

impl FileCache {
    pub fn new(max_entries: usize) -> FileCache {
        let shards = (0..SHARD_COUNT)
            .map(|_| Mutex::new(HashMap::new()))
            .collect();
        FileCache {
            shards,
            hash_builder: RandomState::new(),
            total_entries: AtomicUsize::new(0),
            eviction_lock: RwLock::new(()),
            max_entries: max_entries.max(1),
            #[cfg(feature = "perf-counters")]
            hits: AtomicU64::new(0),
            #[cfg(feature = "perf-counters")]
            misses: AtomicU64::new(0),
            #[cfg(feature = "perf-counters")]
            inserts: AtomicU64::new(0),
            #[cfg(feature = "perf-counters")]
            clears: AtomicU64::new(0),
        }
    }

    fn shard_index(&self, key: &FileCacheKey) -> usize {
        // `SHARD_COUNT` is a power of two, so masking avoids a division.
        (self.hash_builder.hash_one(key) as usize) & (SHARD_COUNT - 1)
    }

    fn lock_shard(
        &self,
        index: usize,
    ) -> std::sync::MutexGuard<'_, HashMap<FileCacheKey, Arc<FileSearchResult>>> {
        self.shards[index]
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    pub fn get(&self, key: &FileCacheKey) -> Option<Arc<FileSearchResult>> {
        let index = self.shard_index(key);
        let value = self.lock_shard(index).get(key).cloned();
        #[cfg(feature = "perf-counters")]
        match &value {
            Some(_) => {
                self.hits.fetch_add(1, Ordering::Relaxed);
            }
            None => {
                self.misses.fetch_add(1, Ordering::Relaxed);
            }
        }
        value
    }

    pub fn insert(&self, key: FileCacheKey, result: Arc<FileSearchResult>) {
        let index = self.shard_index(&key);

        // Fast path: replace an existing entry or reserve one of the remaining
        // global capacity slots. Shared lock allows other inserts in parallel.
        {
            let _eviction = self
                .eviction_lock
                .read()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let mut entries = self.lock_shard(index);
            if let Some(existing) = entries.get_mut(&key) {
                *existing = result;
                self.record_insert();
                return;
            }
            loop {
                let current = self.total_entries.load(Ordering::Relaxed);
                if current >= self.max_entries {
                    break;
                }
                if self
                    .total_entries
                    .compare_exchange_weak(
                        current,
                        current + 1,
                        Ordering::Relaxed,
                        Ordering::Relaxed,
                    )
                    .is_ok()
                {
                    entries.insert(key, result);
                    self.record_insert();
                    return;
                }
            }
        }

        // Slow path: the cache is at capacity. Serialize clear-all operations
        // so only one thread clears and the capacity check remains exact.
        let _eviction = self
            .eviction_lock
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        {
            let mut entries = self.lock_shard(index);
            if let Some(existing) = entries.get_mut(&key) {
                *existing = result;
                self.record_insert();
                return;
            }
            if self.total_entries.load(Ordering::Relaxed) < self.max_entries {
                // Another thread may have cleared while we waited for the
                // exclusive lock; in that case just use the free slot.
                self.total_entries.fetch_add(1, Ordering::Relaxed);
                entries.insert(key, result);
                self.record_insert();
                return;
            }
        }

        // The exclusive lock prevents concurrent inserts, so the map can be
        // cleared shard by shard without racing the capacity accounting.
        for shard in &self.shards {
            shard
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .clear();
        }
        self.total_entries.store(0, Ordering::Relaxed);
        #[cfg(feature = "perf-counters")]
        self.clears.fetch_add(1, Ordering::Relaxed);

        let mut entries = self.lock_shard(index);
        self.total_entries.store(1, Ordering::Relaxed);
        entries.insert(key, result);
        self.record_insert();
    }

    fn record_insert(&self) {
        #[cfg(feature = "perf-counters")]
        self.inserts.fetch_add(1, Ordering::Relaxed);
    }

    /// Dev-only counters. Reset before each benchmark trial.
    #[cfg(feature = "perf-counters")]
    pub fn reset_stats(&self) {
        self.hits.store(0, Ordering::Relaxed);
        self.misses.store(0, Ordering::Relaxed);
        self.inserts.store(0, Ordering::Relaxed);
        self.clears.store(0, Ordering::Relaxed);
    }

    #[cfg(feature = "perf-counters")]
    pub fn stats(&self) -> FileCacheStats {
        let len = self.len();
        FileCacheStats {
            hits: self.hits.load(Ordering::Relaxed),
            misses: self.misses.load(Ordering::Relaxed),
            inserts: self.inserts.load(Ordering::Relaxed),
            clears: self.clears.load(Ordering::Relaxed),
            len,
        }
    }

    #[cfg(feature = "perf-counters")]
    pub fn max_entries(&self) -> usize {
        self.max_entries
    }

    pub fn len(&self) -> usize {
        self.total_entries.load(Ordering::Relaxed)
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

/// Dev-only cache counters enabled by the `perf-counters` feature.
#[cfg(feature = "perf-counters")]
#[derive(Clone, Copy, Debug, Default)]
pub struct FileCacheStats {
    pub hits: u64,
    pub misses: u64,
    pub inserts: u64,
    pub clears: u64,
    pub len: usize,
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

    #[test]
    fn sharded_cache_preserves_global_capacity_and_clear_all() {
        let dir = tempfile::tempdir().unwrap();
        let cache = FileCache::new(3);
        let mut keys = Vec::new();
        for index in 0..8 {
            let path = dir.path().join(format!("{index}.txt"));
            std::fs::write(&path, "x").unwrap();
            let metadata = std::fs::metadata(&path).unwrap();
            let key = FileCacheKey::new(&path, &metadata, &spec());
            keys.push(key.clone());
            cache.insert(
                key,
                Arc::new(FileSearchResult {
                    path,
                    blocks: Vec::new(),
                    matched_lines: 0,
                    binary: false,
                }),
            );
            // The exact original clear-all policy leaves this length after
            // every insert.
            let expected = ((index % 3) + 1).min(3);
            assert_eq!(cache.len(), expected, "after insert {index}");
        }
        // Only the most recent generation survives; keys are spread across
        // shards but capacity is global, not per shard.
        assert!(cache.get(&keys[7]).is_some());
        assert!(cache.get(&keys[0]).is_none());
    }

    #[test]
    fn concurrent_inserts_respect_capacity() {
        let dir = tempfile::tempdir().unwrap();
        let cache = Arc::new(FileCache::new(64));
        // Every key only needs to be distinct; the cached result is never
        // inspected by this test.
        let metadata = std::fs::metadata(dir.path()).unwrap();
        let mut handles = Vec::new();
        for thread_index in 0..8u8 {
            let cache = cache.clone();
            let root = dir.path().to_path_buf();
            let metadata = metadata.clone();
            handles.push(std::thread::spawn(move || {
                for item in 0..50u32 {
                    let path = root.join(format!("{thread_index}_{item}.txt"));
                    let key = FileCacheKey::new(&path, &metadata, &spec());
                    cache.insert(
                        key,
                        Arc::new(FileSearchResult {
                            path,
                            blocks: Vec::new(),
                            matched_lines: 0,
                            binary: false,
                        }),
                    );
                }
            }));
        }
        for handle in handles {
            handle.join().unwrap();
        }
        assert!(cache.len() <= 64);
        assert!(!cache.is_empty());
    }
}
