use crate::models::{FileMetadata, SearchResult};
use crate::search::{compute_alnum_mask, match_precomputed, PreparedQuery, SearchScratch};
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::RwLock;
use tracing::warn;

const MAX_CACHED_SUBSET_FILES: usize = 2000;

struct IndexedEntry {
    meta: FileMetadata,
    name_lower: String,
    parent_lower: String,
    name_mask: u64,
    path_mask: u64,
}

impl IndexedEntry {
    fn from_meta(meta: FileMetadata) -> Self {
        let name_lower = meta.name.to_lowercase();
        let parent_lower = meta.parent_folder.replace('/', "\\").to_lowercase();
        let name_mask = compute_alnum_mask(&name_lower);
        let path_mask = name_mask | compute_alnum_mask(&parent_lower);
        Self {
            meta,
            name_lower,
            parent_lower,
            name_mask,
            path_mask,
        }
    }
}

struct MemoryIndexInner {
    entries: Vec<IndexedEntry>,
    /// Case-insensitive path lookup table for O(1) incremental watcher updates
    path_to_idx: HashMap<String, usize>,
}

impl MemoryIndexInner {
    fn new(files: Vec<FileMetadata>) -> Self {
        let mut path_to_idx = HashMap::with_capacity(files.len());
        let mut entries = Vec::with_capacity(files.len());
        for (i, f) in files.into_iter().enumerate() {
            path_to_idx.insert(normalize_path_key(&f.full_path), i);
            entries.push(IndexedEntry::from_meta(f));
        }
        Self {
            entries,
            path_to_idx,
        }
    }

    fn rebuild_path_map(&mut self) {
        self.path_to_idx.clear();
        self.path_to_idx.reserve(self.entries.len());
        for (i, e) in self.entries.iter().enumerate() {
            self.path_to_idx
                .insert(normalize_path_key(&e.meta.full_path), i);
        }
    }
}

#[inline]
fn normalize_path_key(path: &str) -> String {
    path.replace('/', "\\")
        .trim_end_matches('\\')
        .to_lowercase()
}

#[inline]
fn matches_path_or_descendant(candidate_norm: &str, prefix_norm: &str) -> bool {
    if prefix_norm.is_empty() {
        return false;
    }
    candidate_norm == prefix_norm
        || (candidate_norm.starts_with(prefix_norm)
            && candidate_norm.as_bytes().get(prefix_norm.len()) == Some(&b'\\'))
}

pub struct MemoryIndex {
    inner: RwLock<MemoryIndexInner>,
}

impl MemoryIndex {
    /// Creates a new MemoryIndex containing the given list of files.
    pub fn new(files: Vec<FileMetadata>) -> Self {
        Self {
            inner: RwLock::new(MemoryIndexInner::new(files)),
        }
    }

    /// Replaces the index entirely with a new set of files.
    pub fn rebuild(&self, files: Vec<FileMetadata>) {
        let mut inner = match self.inner.write() {
            Ok(guard) => guard,
            Err(poisoned) => {
                warn!("MemoryIndex write lock poisoned on rebuild(), recovering");
                poisoned.into_inner()
            }
        };
        *inner = MemoryIndexInner::new(files);
    }

    /// O(1) incremental add or update for a single file (no full index resort!).
    pub fn add_or_update(&self, file: FileMetadata) {
        let mut inner = match self.inner.write() {
            Ok(guard) => guard,
            Err(poisoned) => {
                warn!("MemoryIndex write lock poisoned on add_or_update(), recovering");
                poisoned.into_inner()
            }
        };
        let key = normalize_path_key(&file.full_path);
        let entry = IndexedEntry::from_meta(file);
        if let Some(&pos) = inner.path_to_idx.get(&key) {
            inner.entries[pos] = entry;
        } else {
            let pos = inner.entries.len();
            inner.entries.push(entry);
            inner.path_to_idx.insert(key, pos);
        }
    }

    /// O(M) batch add or update for multiple files (no full index resort!).
    pub fn add_or_update_batch(&self, files: Vec<FileMetadata>) {
        if files.is_empty() {
            return;
        }
        let mut inner = match self.inner.write() {
            Ok(guard) => guard,
            Err(poisoned) => {
                warn!("MemoryIndex write lock poisoned on add_or_update_batch(), recovering");
                poisoned.into_inner()
            }
        };
        for file in files {
            let key = normalize_path_key(&file.full_path);
            let entry = IndexedEntry::from_meta(file);
            if let Some(&pos) = inner.path_to_idx.get(&key) {
                inner.entries[pos] = entry;
            } else {
                let pos = inner.entries.len();
                inner.entries.push(entry);
                inner.path_to_idx.insert(key, pos);
            }
        }
    }

    /// O(1) incremental remove for a single file via swap_remove.
    pub fn remove(&self, path: &str) {
        let mut inner = match self.inner.write() {
            Ok(guard) => guard,
            Err(poisoned) => {
                warn!("MemoryIndex write lock poisoned on remove(), recovering");
                poisoned.into_inner()
            }
        };
        let key = normalize_path_key(path);
        if let Some(pos) = inner.path_to_idx.remove(&key) {
            inner.entries.swap_remove(pos);
            if pos < inner.entries.len() {
                let moved_key = normalize_path_key(&inner.entries[pos].meta.full_path);
                inner.path_to_idx.insert(moved_key, pos);
            }
        }
    }

    /// Batch remove for multiple exact paths.
    pub fn remove_batch(&self, paths: &[String]) {
        if paths.is_empty() {
            return;
        }
        let mut inner = match self.inner.write() {
            Ok(guard) => guard,
            Err(poisoned) => {
                warn!("MemoryIndex write lock poisoned on remove_batch(), recovering");
                poisoned.into_inner()
            }
        };
        let keys: std::collections::HashSet<String> =
            paths.iter().map(|p| normalize_path_key(p)).collect();
        let original_len = inner.entries.len();
        inner
            .entries
            .retain(|e| !keys.contains(&normalize_path_key(&e.meta.full_path)));
        if inner.entries.len() != original_len {
            inner.rebuild_path_map();
        }
    }

    /// Incremental folder prefix remove (removes a folder and its descendants with strict `\` boundary).
    pub fn remove_prefix(&self, prefix: &str) {
        let mut inner = match self.inner.write() {
            Ok(guard) => guard,
            Err(poisoned) => {
                warn!("MemoryIndex write lock poisoned on remove_prefix(), recovering");
                poisoned.into_inner()
            }
        };
        let original_len = inner.entries.len();
        let prefix_norm = normalize_path_key(prefix);
        inner.entries.retain(|e| {
            !matches_path_or_descendant(&normalize_path_key(&e.meta.full_path), &prefix_norm)
        });
        if inner.entries.len() != original_len {
            inner.rebuild_path_map();
        }
    }

    /// Batch prefix remove for multiple folders with strict path-separator boundary.
    pub fn remove_prefix_batch(&self, prefixes: &[String]) {
        if prefixes.is_empty() {
            return;
        }
        let mut inner = match self.inner.write() {
            Ok(guard) => guard,
            Err(poisoned) => {
                warn!("MemoryIndex write lock poisoned on remove_prefix_batch(), recovering");
                poisoned.into_inner()
            }
        };
        let original_len = inner.entries.len();
        let prefixes_norm: Vec<String> = prefixes
            .iter()
            .map(|p| normalize_path_key(p))
            .filter(|p| !p.is_empty())
            .collect();
        if prefixes_norm.is_empty() {
            return;
        }
        inner.entries.retain(|e| {
            let f_norm = normalize_path_key(&e.meta.full_path);
            !prefixes_norm
                .iter()
                .any(|prefix| matches_path_or_descendant(&f_norm, prefix))
        });
        if inner.entries.len() != original_len {
            inner.rebuild_path_map();
        }
    }

    /// Looks up a single file by exact path (case-insensitive).
    pub fn get_by_path(&self, path: &str) -> Option<FileMetadata> {
        let inner = match self.inner.read() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        };
        let key = normalize_path_key(path);
        inner
            .path_to_idx
            .get(&key)
            .map(|&idx| inner.entries[idx].meta.clone())
    }

    /// Returns the total number of files indexed.
    pub fn len(&self) -> usize {
        let inner = match self.inner.read() {
            Ok(guard) => guard,
            Err(poisoned) => {
                warn!("MemoryIndex read lock poisoned on len(), recovering");
                poisoned.into_inner()
            }
        };
        inner.entries.len()
    }

    /// Returns true when no files are indexed.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Returns a copy of all files in the index.
    pub fn get_all(&self) -> Vec<FileMetadata> {
        let inner = match self.inner.read() {
            Ok(guard) => guard,
            Err(poisoned) => {
                warn!("MemoryIndex read lock poisoned on get_all(), recovering");
                poisoned.into_inner()
            }
        };
        inner.entries.iter().map(|e| e.meta.clone()).collect()
    }

    /// Zero-allocation bitmask-accelerated candidate search under a single read lock.
    pub fn search_and_match(
        &self,
        query: &crate::models::SearchQuery,
    ) -> (Vec<SearchResult>, Vec<FileMetadata>) {
        self.search_and_match_cancellable(query, None, 0)
            .unwrap_or_default()
    }

    /// Cancellable, bitmask-accelerated search with reusable scratch buffers.
    pub fn search_and_match_cancellable(
        &self,
        query: &crate::models::SearchQuery,
        cancel_token: Option<&AtomicU64>,
        expected_id: u64,
    ) -> Option<(Vec<SearchResult>, Vec<FileMetadata>)> {
        let inner = match self.inner.read() {
            Ok(guard) => guard,
            Err(poisoned) => {
                warn!("MemoryIndex read lock poisoned on search_and_match(), recovering");
                poisoned.into_inner()
            }
        };

        let pq = PreparedQuery::new(query);
        let mut scratch = SearchScratch::default();
        let mut results = Vec::new();
        let mut matched_files = Vec::new();
        let mut subset_overflowed = false;

        for (i, entry) in inner.entries.iter().enumerate() {
            if let Some(token) = cancel_token {
                if (i & 0x3FF) == 0 && token.load(Ordering::Relaxed) != expected_id {
                    return None;
                }
            }
            if let Some(res) = match_precomputed(
                &entry.meta,
                &entry.name_lower,
                &entry.parent_lower,
                entry.name_mask,
                entry.path_mask,
                &pq,
                &mut scratch,
            ) {
                if !subset_overflowed {
                    if matched_files.len() < MAX_CACHED_SUBSET_FILES {
                        matched_files.push(entry.meta.clone());
                    } else {
                        matched_files.clear();
                        subset_overflowed = true;
                    }
                }
                results.push(res);
            }
        }
        Some((results, matched_files))
    }

    /// Returns copies of metadata for all files whose name starts with the given prefix.
    pub fn search_prefix(&self, prefix: &str) -> Vec<FileMetadata> {
        let prefix_lower = prefix.to_lowercase();
        if prefix_lower.is_empty() {
            return Vec::new();
        }
        let inner = match self.inner.read() {
            Ok(guard) => guard,
            Err(poisoned) => {
                warn!("MemoryIndex read lock poisoned on search_prefix(), recovering");
                poisoned.into_inner()
            }
        };
        inner
            .entries
            .iter()
            .filter(|e| e.name_lower.starts_with(&prefix_lower))
            .map(|e| e.meta.clone())
            .collect()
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

    fn mock_file_path(name: &str, full_path: &str) -> FileMetadata {
        FileMetadata {
            id: None,
            name: name.to_string(),
            extension: String::new(),
            parent_folder: String::new(),
            full_path: full_path.to_string(),
            modified_date: 0,
            size: 0,
            file_type: FileType::File,
        }
    }

    #[test]
    fn test_memory_index_search_prefix() {
        let files = vec![
            mock_file("Google Chrome"),
            mock_file("Helium Browser"),
            mock_file("Discord"),
            mock_file("GitHub Desktop"),
            mock_file("Visual Studio Code"),
        ];

        let index = MemoryIndex::new(files);
        assert_eq!(index.len(), 5);

        let res = index.search_prefix("gi");
        assert_eq!(res.len(), 1);
        assert_eq!(res[0].name, "GitHub Desktop");

        let res2 = index.search_prefix("he");
        assert_eq!(res2.len(), 1);
        assert_eq!(res2[0].name, "Helium Browser");

        let res3 = index.search_prefix("VISUAL");
        assert_eq!(res3.len(), 1);
        assert_eq!(res3[0].name, "Visual Studio Code");

        let res4 = index.search_prefix("xyz");
        assert!(res4.is_empty());
    }

    #[test]
    fn test_memory_index_batch_operations() {
        let index = MemoryIndex::new(vec![mock_file("File1"), mock_file("File2")]);
        assert_eq!(index.len(), 2);

        index.add_or_update_batch(vec![mock_file("File3"), mock_file("File4")]);
        assert_eq!(index.len(), 4);

        index.remove_prefix_batch(&["C:\\File1".to_string(), "C:\\File3".to_string()]);
        assert_eq!(index.len(), 2);
        let remaining = index.get_all();
        assert!(remaining.iter().any(|f| f.name == "File2"));
        assert!(remaining.iter().any(|f| f.name == "File4"));
    }

    #[test]
    fn test_remove_prefix_respects_directory_boundary() {
        let index = MemoryIndex::new(vec![
            mock_file_path("a.txt", "C:\\Users\\me\\Doc\\a.txt"),
            mock_file_path("b.txt", "C:\\Users\\me\\Documents\\b.txt"),
            mock_file_path("Doc", "C:\\Users\\me\\Doc"),
        ]);

        index.remove_prefix("C:\\Users\\me\\Doc");
        let remaining = index.get_all();
        assert_eq!(remaining.len(), 1);
        assert_eq!(remaining[0].full_path, "C:\\Users\\me\\Documents\\b.txt");
    }
}
