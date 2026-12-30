//! Bounded FIFO cache for recent search queries and candidate subsets.

use crate::models::{FileMetadata, SearchResult};
use std::collections::HashMap;
use std::sync::Mutex;
use tracing::warn;

struct CacheInner {
    // Map of raw lowercase query string to final ranked results (for exact backspace hits)
    exact_results: HashMap<String, Vec<SearchResult>>,
    // Map of raw lowercase query string to matching candidate metadata (for subset search filters)
    subset_files: HashMap<String, Vec<FileMetadata>>,
    // Insertion order tracking for simple FIFO eviction
    order: Vec<String>,
}

use std::sync::atomic::{AtomicUsize, Ordering};

pub struct ResultCache {
    inner: Mutex<CacheInner>,
    max_capacity: usize,
    pub hits: AtomicUsize,
    pub misses: AtomicUsize,
}

impl ResultCache {
    /// Returns (hits, misses) counters for cache diagnostics.
    pub fn stats(&self) -> (usize, usize) {
        (self.hits.load(Ordering::Relaxed), self.misses.load(Ordering::Relaxed))
    }

    /// Returns the configured maximum query capacity.
    pub fn capacity(&self) -> usize {
        self.max_capacity
    }

    /// Returns the number of cached queries currently stored.
    pub fn len(&self) -> usize {
        match self.inner.lock() {
            Ok(guard) => guard.order.len(),
            Err(poisoned) => poisoned.into_inner().order.len(),
        }
    }

    /// Returns true when the cache contains no entries.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

impl Default for ResultCache {
    fn default() -> Self {
        Self::new()
    }
}

impl ResultCache {
    /// Creates a new ResultCache with the default capacity of 20 queries.
    pub fn new() -> Self {
        Self::with_capacity(20)
    }

    /// Creates a ResultCache with a custom query capacity (minimum 1).
    pub fn with_capacity(max_capacity: usize) -> Self {
        Self {
            inner: Mutex::new(CacheInner {
                exact_results: HashMap::new(),
                subset_files: HashMap::new(),
                order: Vec::new(),
            }),
            max_capacity: max_capacity.max(1),
            hits: AtomicUsize::new(0),
            misses: AtomicUsize::new(0),
        }
    }

    /// Clears the cache completely (called on DB indexing, folder deletions, or watch events).
    pub fn clear(&self) {
        let mut inner = match self.inner.lock() {
            Ok(guard) => guard,
            Err(poisoned) => {
                warn!("ResultCache lock poisoned on clear(), recovering");
                poisoned.into_inner()
            }
        };
        inner.exact_results.clear();
        inner.subset_files.clear();
        inner.order.clear();
    }

    /// Inserts a query along with its matched files and final ranked results.
    pub fn insert(&self, query: &str, files: Vec<FileMetadata>, mut results: Vec<SearchResult>) {
        let query_lower = query.trim().to_lowercase();
        if query_lower.is_empty() {
            return;
        }
        // Strip inline base64 icon payloads before caching to keep RAM footprint tiny
        for r in &mut results {
            r.icon_base64 = None;
        }
        // Never cache overly large subsets (e.g. single-char queries matching thousands of files)
        let bounded_files = if files.len() <= 2000 {
            files
        } else {
            Vec::new()
        };

        let mut inner = match self.inner.lock() {
            Ok(guard) => guard,
            Err(poisoned) => {
                warn!("ResultCache lock poisoned on insert(), recovering");
                poisoned.into_inner()
            }
        };

        // If the entry already exists, update it and move to back of eviction queue
        if inner.exact_results.contains_key(&query_lower) {
            if let Some(pos) = inner.order.iter().position(|k| k == &query_lower) {
                inner.order.remove(pos);
            }
            inner.order.push(query_lower.clone());
            inner.exact_results.insert(query_lower.clone(), results);
            inner.subset_files.insert(query_lower, bounded_files);
            return;
        }

        // Handle capacity eviction (FIFO)
        if inner.order.len() >= self.max_capacity {
            let evicted = inner.order.remove(0);
            inner.exact_results.remove(&evicted);
            inner.subset_files.remove(&evicted);
        }

        inner.order.push(query_lower.clone());
        inner.exact_results.insert(query_lower.clone(), results);
        inner.subset_files.insert(query_lower, bounded_files);
    }

    /// Performs an exact cache lookup for backspace actions or repeated queries.
    pub fn get_exact(&self, query: &str) -> Option<Vec<SearchResult>> {
        let query_lower = query.trim().to_lowercase();
        let inner = match self.inner.lock() {
            Ok(guard) => guard,
            Err(poisoned) => {
                warn!("ResultCache lock poisoned on get_exact(), recovering");
                poisoned.into_inner()
            }
        };
        if let Some(res) = inner.exact_results.get(&query_lower) {
            self.hits.fetch_add(1, Ordering::SeqCst);
            Some(res.clone())
        } else {
            self.misses.fetch_add(1, Ordering::SeqCst);
            None
        }
    }

    /// Finds the longest cached query prefix that matches the current query,
    /// returning the subset of matching files to dramatically reduce search space.
    pub fn get_longest_prefix_subset(&self, query: &str) -> Option<(String, Vec<FileMetadata>)> {
        let query_lower = query.trim().to_lowercase();
        if query_lower.is_empty() {
            return None;
        }

        let inner = match self.inner.lock() {
            Ok(guard) => guard,
            Err(poisoned) => {
                warn!("ResultCache lock poisoned on get_longest_prefix_subset(), recovering");
                poisoned.into_inner()
            }
        };
        let parsed_query = crate::query_parser::parse_query(&query_lower);
        let query_term_chars = parsed_query.term_string.chars().count();
        let query_typo_tier = typo_tier(query_term_chars);

        let mut best_prefix = String::new();
        let mut best_files = None;

        for (cached_query, files) in inner.subset_files.iter() {
            // Empty cached subsets cannot prune longer queries because typo matching may recover matches
            if files.is_empty() {
                continue;
            }

            // Extension & semantic filter check: do not use cached subset if filters differ
            let parsed_cached = crate::query_parser::parse_query(cached_query);
            if parsed_query.extension_filter != parsed_cached.extension_filter
                || parsed_query.semantic_extensions != parsed_cached.semantic_extensions
            {
                continue;
            }

            // Typo distance widens at lengths 3 and 6, so do not reuse a subset from a stricter tier
            let cached_typo_tier = typo_tier(parsed_cached.term_string.chars().count());
            if cached_typo_tier != query_typo_tier {
                continue;
            }

            // Check if cached query is a proper prefix and longer than our best match so far
            if query_lower.starts_with(cached_query)
                && cached_query.len() < query_lower.len()
                && cached_query.len() > best_prefix.len()
            {
                best_prefix = cached_query.clone();
                best_files = Some(files.clone());
            }
        }

        best_files.map(|files| (best_prefix, files))
    }
}

#[inline]
fn typo_tier(char_len: usize) -> u8 {
    if char_len < 3 {
        0
    } else if char_len <= 5 {
        1
    } else {
        2
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::FileType;

    fn mock_file(name: &str) -> FileMetadata {
        FileMetadata {
            id: None,
            name: name.to_string(),
            extension: String::new(),
            parent_folder: String::new(),
            full_path: format!("C:\\{}", name),
            modified_date: 0,
            size: 0,
            file_type: FileType::File,
        }
    }

    #[test]
    fn test_result_cache_flow() {
        let cache = ResultCache::new();

        // Exact hit test
        assert!(cache.get_exact("test").is_none());
        
        let files = vec![mock_file("Chrome"), mock_file("Chromium")];
        cache.insert("chr", files.clone(), Vec::new());

        // Subset hit test
        let subset = cache.get_longest_prefix_subset("chro");
        assert!(subset.is_some());
        let (prefix, cached_files) = subset.unwrap();
        assert_eq!(prefix, "chr");
        assert_eq!(cached_files.len(), 2);

        // Clears properly
        cache.clear();
        assert!(cache.get_longest_prefix_subset("chro").is_none());
    }

    #[test]
    fn test_result_cache_unicode_case_consistency() {
        let cache = ResultCache::new();
        let files = vec![mock_file("Café")];
        cache.insert("CAFÉ", files, Vec::new());
        assert!(cache.get_exact("café").is_some());
    }
}
