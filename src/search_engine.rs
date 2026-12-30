use crate::memory_index::MemoryIndex;
use crate::models::{FileMetadata, SearchQuery, SearchResult};
use crate::result_cache::ResultCache;
use crate::search::{compute_alnum_mask, match_precomputed, PreparedQuery, SearchScratch};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

pub struct SearchEngine {
    index: Arc<MemoryIndex>,
    cache: Arc<ResultCache>,
}

impl SearchEngine {
    /// Creates a new SearchEngine with shared index and query cache.
    pub fn new(index: Arc<MemoryIndex>, cache: Arc<ResultCache>) -> Self {
        Self { index, cache }
    }

    /// Searches the memory index or result cache for matches.
    pub fn search(&self, query: &SearchQuery) -> (Vec<SearchResult>, Vec<FileMetadata>) {
        self.search_cancellable(query, None, 0).unwrap_or_default()
    }

    /// Cancellable search that aborts early if a newer query supersedes `expected_id`.
    pub fn search_cancellable(
        &self,
        query: &SearchQuery,
        cancel_token: Option<&AtomicU64>,
        expected_id: u64,
    ) -> Option<(Vec<SearchResult>, Vec<FileMetadata>)> {
        if query.terms.is_empty()
            && query.extension_filter.is_none()
            && query.semantic_extensions.is_none()
        {
            return Some((Vec::new(), Vec::new()));
        }

        let raw_query = &query.raw;

        if let Some((_prefix, subset_files)) = self.cache.get_longest_prefix_subset(raw_query) {
            let pq = PreparedQuery::new(query);
            let mut scratch = SearchScratch::default();
            let mut results = Vec::new();
            let mut matched_files = Vec::new();

            for (i, file) in subset_files.into_iter().enumerate() {
                if let Some(token) = cancel_token {
                    if (i & 0xFF) == 0 && token.load(Ordering::Relaxed) != expected_id {
                        return None;
                    }
                }
                let name_lower = file.name.to_lowercase();
                let parent_lower = file.parent_folder.replace('/', "\\").to_lowercase();
                let name_mask = compute_alnum_mask(&name_lower);
                let path_mask = name_mask | compute_alnum_mask(&parent_lower);
                if let Some(result) = match_precomputed(
                    &file,
                    &name_lower,
                    &parent_lower,
                    name_mask,
                    path_mask,
                    &pq,
                    &mut scratch,
                ) {
                    results.push(result);
                    matched_files.push(file);
                }
            }
            Some((results, matched_files))
        } else {
            self.index
                .search_and_match_cancellable(query, cancel_token, expected_id)
        }
    }
}
