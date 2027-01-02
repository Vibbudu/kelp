use crate::models::{FileMetadata, FileType, SearchQuery, SearchResult};
use crate::ranking_engine::{
    compute_history_boost, compute_path_depth, compute_static_rank_score, is_system_app_path,
};
use crate::search::{
    compute_alnum_mask, compute_ext_hash, match_slices, PreparedQuery, SearchScratch,
};
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::RwLock;
use tracing::warn;

const MAX_CACHED_SUBSET_FILES: usize = 2000;

/// Compact `(offset, len)` span into a flat contiguous arena string (8 bytes, zero pointer chasing).
#[derive(Clone, Copy)]
struct ArenaSpan {
    start: u32,
    len: u32,
}

impl ArenaSpan {
    #[inline]
    fn slice<'a>(self, arena: &'a str) -> &'a str {
        let s = self.start as usize;
        &arena[s..s + self.len as usize]
    }
}

#[inline]
fn push_arena(arena: &mut String, s: &str) -> ArenaSpan {
    let start = arena.len() as u32;
    arena.push_str(s);
    ArenaSpan {
        start,
        len: s.len() as u32,
    }
}

/// Structure-of-Arrays (SoA) memory index with flat contiguous string arenas.
///
/// Hot scan arrays (`name_masks`: 8 B/entry, `ext_hashes`: 4 B/entry, `file_types`: 1 B/entry)
/// stay densely packed in L2 cache — scanning 50,000 files touches only ~400 KB of mask data
/// instead of streaming 10+ MB of cold `FileMetadata` heap structs.
struct MemoryIndexInner {
    // Hot scan arrays (accessed during candidate filtering)
    name_masks: Vec<u64>,
    path_masks: Vec<u64>,
    ext_hashes: Vec<u32>,
    stem_lens: Vec<u16>,
    file_types: Vec<FileType>,
    path_depths: Vec<u8>,
    is_system_app: Vec<u8>,

    // Flat contiguous string arenas (zero per-entry heap indirection)
    name_orig_spans: Vec<ArenaSpan>,
    name_lower_spans: Vec<ArenaSpan>,
    parent_lower_spans: Vec<ArenaSpan>,
    name_orig_arena: String,
    name_lower_arena: String,
    parent_lower_arena: String,

    // Cold metadata (NEVER touched during scan — materialized ONLY for top-K winners!)
    metas: Vec<FileMetadata>,

    // Case-insensitive path lookup table for O(1) incremental watcher updates
    path_to_idx: HashMap<String, usize>,
    dead_arena_bytes: usize,
}

impl MemoryIndexInner {
    fn new(files: Vec<FileMetadata>) -> Self {
        let cap = files.len();
        let mut inner = Self {
            name_masks: Vec::with_capacity(cap),
            path_masks: Vec::with_capacity(cap),
            ext_hashes: Vec::with_capacity(cap),
            stem_lens: Vec::with_capacity(cap),
            file_types: Vec::with_capacity(cap),
            path_depths: Vec::with_capacity(cap),
            is_system_app: Vec::with_capacity(cap),
            name_orig_spans: Vec::with_capacity(cap),
            name_lower_spans: Vec::with_capacity(cap),
            parent_lower_spans: Vec::with_capacity(cap),
            name_orig_arena: String::with_capacity(cap * 24),
            name_lower_arena: String::with_capacity(cap * 24),
            parent_lower_arena: String::with_capacity(cap * 48),
            metas: Vec::with_capacity(cap),
            path_to_idx: HashMap::with_capacity(cap),
            dead_arena_bytes: 0,
        };
        for f in files {
            inner.push_entry(f);
        }
        inner
    }

    #[inline]
    fn len(&self) -> usize {
        self.metas.len()
    }

    fn push_entry(&mut self, meta: FileMetadata) {
        let idx = self.metas.len();
        let key = normalize_path_key(&meta.full_path);

        let name_lower = meta.name.to_lowercase();
        let parent_lower = meta.parent_folder.replace('/', "\\").to_lowercase();
        let name_mask = compute_alnum_mask(&name_lower);
        let path_mask = name_mask | compute_alnum_mask(&parent_lower);
        let ext_hash = compute_ext_hash(&meta.extension);
        let stem_len = compute_stem_len(&name_lower);
        let path_depth = compute_path_depth(&meta.full_path);
        let sys_app = u8::from(is_system_app_path(&meta.full_path, meta.file_type));

        let orig_span = push_arena(&mut self.name_orig_arena, &meta.name);
        let lower_span = push_arena(&mut self.name_lower_arena, &name_lower);
        let parent_span = push_arena(&mut self.parent_lower_arena, &parent_lower);

        self.name_masks.push(name_mask);
        self.path_masks.push(path_mask);
        self.ext_hashes.push(ext_hash);
        self.stem_lens.push(stem_len);
        self.file_types.push(meta.file_type);
        self.path_depths.push(path_depth);
        self.is_system_app.push(sys_app);
        self.name_orig_spans.push(orig_span);
        self.name_lower_spans.push(lower_span);
        self.parent_lower_spans.push(parent_span);
        self.metas.push(meta);
        self.path_to_idx.insert(key, idx);
    }

    fn overwrite_entry(&mut self, pos: usize, meta: FileMetadata) {
        self.dead_arena_bytes += self.name_orig_spans[pos].len as usize
            + self.name_lower_spans[pos].len as usize
            + self.parent_lower_spans[pos].len as usize;

        let name_lower = meta.name.to_lowercase();
        let parent_lower = meta.parent_folder.replace('/', "\\").to_lowercase();
        let name_mask = compute_alnum_mask(&name_lower);
        let path_mask = name_mask | compute_alnum_mask(&parent_lower);
        let ext_hash = compute_ext_hash(&meta.extension);
        let stem_len = compute_stem_len(&name_lower);
        let path_depth = compute_path_depth(&meta.full_path);
        let sys_app = u8::from(is_system_app_path(&meta.full_path, meta.file_type));

        self.name_orig_spans[pos] = push_arena(&mut self.name_orig_arena, &meta.name);
        self.name_lower_spans[pos] = push_arena(&mut self.name_lower_arena, &name_lower);
        self.parent_lower_spans[pos] = push_arena(&mut self.parent_lower_arena, &parent_lower);
        self.name_masks[pos] = name_mask;
        self.path_masks[pos] = path_mask;
        self.ext_hashes[pos] = ext_hash;
        self.stem_lens[pos] = stem_len;
        self.file_types[pos] = meta.file_type;
        self.path_depths[pos] = path_depth;
        self.is_system_app[pos] = sys_app;
        self.metas[pos] = meta;
    }

    fn swap_remove_entry(&mut self, pos: usize) {
        self.dead_arena_bytes += self.name_orig_spans[pos].len as usize
            + self.name_lower_spans[pos].len as usize
            + self.parent_lower_spans[pos].len as usize;

        self.name_masks.swap_remove(pos);
        self.path_masks.swap_remove(pos);
        self.ext_hashes.swap_remove(pos);
        self.stem_lens.swap_remove(pos);
        self.file_types.swap_remove(pos);
        self.path_depths.swap_remove(pos);
        self.is_system_app.swap_remove(pos);
        self.name_orig_spans.swap_remove(pos);
        self.name_lower_spans.swap_remove(pos);
        self.parent_lower_spans.swap_remove(pos);
        self.metas.swap_remove(pos);

        if pos < self.metas.len() {
            let moved_key = normalize_path_key(&self.metas[pos].full_path);
            self.path_to_idx.insert(moved_key, pos);
        }
    }

    fn maybe_compact_arenas(&mut self) {
        let total_arena = self.name_orig_arena.len()
            + self.name_lower_arena.len()
            + self.parent_lower_arena.len();
        if self.dead_arena_bytes > 512 * 1024 && self.dead_arena_bytes * 2 > total_arena {
            let metas = std::mem::take(&mut self.metas);
            *self = Self::new(metas);
        }
    }
}

#[inline]
fn compute_stem_len(name_lower: &str) -> u16 {
    let end = match name_lower.rfind('.') {
        Some(dot_idx) if dot_idx > 0 => dot_idx,
        _ => name_lower.len(),
    };
    end.min(u16::MAX as usize) as u16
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

#[derive(Clone, Copy)]
struct ScoredHit {
    idx: u32,
    score: f64,
    match_type: &'static str,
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
        let new_inner = MemoryIndexInner::new(files);
        let mut inner = match self.inner.write() {
            Ok(guard) => guard,
            Err(poisoned) => {
                warn!("MemoryIndex write lock poisoned on rebuild(), recovering");
                poisoned.into_inner()
            }
        };
        *inner = new_inner;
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
        if let Some(&pos) = inner.path_to_idx.get(&key) {
            inner.overwrite_entry(pos, file);
            inner.maybe_compact_arenas();
        } else {
            inner.push_entry(file);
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
            if let Some(&pos) = inner.path_to_idx.get(&key) {
                inner.overwrite_entry(pos, file);
            } else {
                inner.push_entry(file);
            }
        }
        inner.maybe_compact_arenas();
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
            inner.swap_remove_entry(pos);
            inner.maybe_compact_arenas();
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
        for p in paths {
            let key = normalize_path_key(p);
            if let Some(pos) = inner.path_to_idx.remove(&key) {
                inner.swap_remove_entry(pos);
            }
        }
        inner.maybe_compact_arenas();
    }

    /// Incremental folder prefix remove (removes a folder and its descendants with strict `\` boundary).
    pub fn remove_prefix(&self, prefix: &str) {
        let prefix_norm = normalize_path_key(prefix);
        if prefix_norm.is_empty() {
            return;
        }
        let mut inner = match self.inner.write() {
            Ok(guard) => guard,
            Err(poisoned) => {
                warn!("MemoryIndex write lock poisoned on remove_prefix(), recovering");
                poisoned.into_inner()
            }
        };
        let mut i = 0;
        while i < inner.metas.len() {
            let key = normalize_path_key(&inner.metas[i].full_path);
            if matches_path_or_descendant(&key, &prefix_norm) {
                inner.path_to_idx.remove(&key);
                inner.swap_remove_entry(i);
            } else {
                i += 1;
            }
        }
        inner.maybe_compact_arenas();
    }

    /// Batch prefix remove for multiple folders with strict path-separator boundary.
    pub fn remove_prefix_batch(&self, prefixes: &[String]) {
        if prefixes.is_empty() {
            return;
        }
        let prefixes_norm: Vec<String> = prefixes
            .iter()
            .map(|p| normalize_path_key(p))
            .filter(|p| !p.is_empty())
            .collect();
        if prefixes_norm.is_empty() {
            return;
        }
        let mut inner = match self.inner.write() {
            Ok(guard) => guard,
            Err(poisoned) => {
                warn!("MemoryIndex write lock poisoned on remove_prefix_batch(), recovering");
                poisoned.into_inner()
            }
        };
        let mut i = 0;
        while i < inner.metas.len() {
            let key = normalize_path_key(&inner.metas[i].full_path);
            if prefixes_norm
                .iter()
                .any(|prefix| matches_path_or_descendant(&key, prefix))
            {
                inner.path_to_idx.remove(&key);
                inner.swap_remove_entry(i);
            } else {
                i += 1;
            }
        }
        inner.maybe_compact_arenas();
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
            .map(|&idx| inner.metas[idx].clone())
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
        inner.len()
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
        inner.metas.clone()
    }

    /// High-throughput fused SoA scan + ranking + top-K selection with deferred `FileMetadata` materialization.
    ///
    /// Scans densely packed `name_masks` (`8 B/entry`) and flat string arenas with ZERO heap allocations
    /// per candidate, scores matches using the exact same signals as `RankingEngine::default_config`,
    /// selects the top `top_k` winners via `select_nth_unstable_by`, and clones `FileMetadata` ONLY for
    /// those final top `K` results.
    pub fn search_ranked_top_k_cancellable(
        &self,
        query: &SearchQuery,
        history_snapshot: &HashMap<String, (i64, i64)>,
        now_ts: i64,
        top_k: usize,
        cancel_token: Option<&AtomicU64>,
        expected_id: u64,
    ) -> Option<Vec<SearchResult>> {
        if query.terms.is_empty()
            && query.extension_filter.is_none()
            && query.semantic_extensions.is_none()
        {
            return Some(Vec::new());
        }

        let inner = match self.inner.read() {
            Ok(guard) => guard,
            Err(poisoned) => {
                warn!("MemoryIndex read lock poisoned on search_ranked_top_k(), recovering");
                poisoned.into_inner()
            }
        };

        let n = inner.len();
        if n == 0 {
            return Some(Vec::new());
        }

        let pq = PreparedQuery::new(query);
        let has_history = !history_snapshot.is_empty();
        let simple_mask_gate = pq.ext_hash.is_none()
            && pq.semantic_ext_hashes.is_empty()
            && !pq.has_path_hint
            && !pq.term_lower.is_empty();

        // Exact tie-breaking comparator matching RankingEngine::cmp_results,
        // without cloning a single FileMetadata!
        let cmp_hits = |a: &ScoredHit, b: &ScoredHit| -> std::cmp::Ordering {
            b.score
                .partial_cmp(&a.score)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then_with(|| {
                    let na = inner.name_lower_spans[a.idx as usize].slice(&inner.name_lower_arena);
                    let nb = inner.name_lower_spans[b.idx as usize].slice(&inner.name_lower_arena);
                    na.cmp(nb)
                })
                .then_with(|| {
                    let pa = &inner.metas[a.idx as usize].full_path;
                    let pb = &inner.metas[b.idx as usize].full_path;
                    pa.len().cmp(&pb.len()).then_with(|| pa.cmp(pb))
                })
        };

        let compact_cap = if top_k > 0 { (top_k * 4).max(256) } else { usize::MAX };

        let scan_range = |start: usize, end: usize| -> Option<Vec<ScoredHit>> {
            let mut scratch = SearchScratch::default();
            let mut local_hits: Vec<ScoredHit> = Vec::with_capacity(compact_cap.min(512));
            let mut min_score_cutoff: f64 = f64::NEG_INFINITY;

            let name_masks = &inner.name_masks[start..end];
            let path_masks = &inner.path_masks[start..end];
            let ext_hashes = &inner.ext_hashes[start..end];
            let stem_lens = &inner.stem_lens[start..end];
            let file_types = &inner.file_types[start..end];
            let path_depths = &inner.path_depths[start..end];
            let is_sys = &inner.is_system_app[start..end];
            let orig_spans = &inner.name_orig_spans[start..end];
            let lower_spans = &inner.name_lower_spans[start..end];
            let parent_spans = &inner.parent_lower_spans[start..end];

            let name_orig_arena = inner.name_orig_arena.as_str();
            let name_lower_arena = inner.name_lower_arena.as_str();
            let parent_lower_arena = inner.parent_lower_arena.as_str();

            let term_mask = pq.term_mask;
            let max_typo_bits = pq.max_typo_bits;
            let target_ext_hash = pq.ext_hash;

            for (local_i, &nmask) in name_masks.iter().enumerate() {
                if let Some(token) = cancel_token {
                    if (local_i & 0x7FF) == 0 && token.load(Ordering::Relaxed) != expected_id {
                        return None;
                    }
                }

                // 1-cycle hot-array pre-filters before touching any string arena
                if simple_mask_gate {
                    if (term_mask & !nmask).count_ones() > max_typo_bits {
                        continue;
                    }
                } else if let Some(eh) = target_ext_hash {
                    if ext_hashes[local_i] != eh {
                        continue;
                    }
                }

                // Fast upper-bound score prune when no history boost applies and cutoff is already tight
                if !has_history && min_score_cutoff > 0.0 {
                    let max_possible = compute_static_rank_score(
                        1.0,
                        file_types[local_i],
                        path_depths[local_i],
                        orig_spans[local_i].len as usize,
                        is_sys[local_i] != 0,
                    );
                    if max_possible < min_score_cutoff {
                        continue;
                    }
                }

                let name_orig = orig_spans[local_i].slice(name_orig_arena);
                let name_lower = lower_spans[local_i].slice(name_lower_arena);
                let pmask = path_masks[local_i];
                let parent_lower = if pq.has_path_hint && (term_mask & pmask) == term_mask {
                    parent_spans[local_i].slice(parent_lower_arena)
                } else {
                    ""
                };

                let pre_stem = (stem_lens[local_i] as usize).min(name_lower.len());
                if let Some((base_score, match_type)) = crate::search::match_slices_with_stem(
                    name_orig,
                    name_lower,
                    pre_stem,
                    parent_lower,
                    ext_hashes[local_i],
                    file_types[local_i],
                    nmask,
                    pmask,
                    &pq,
                    &mut scratch,
                ) {
                    let global_idx = start + local_i;
                    let mut final_score = compute_static_rank_score(
                        base_score,
                        file_types[local_i],
                        path_depths[local_i],
                        orig_spans[local_i].len as usize,
                        is_sys[local_i] != 0,
                    );
                    if has_history {
                        if let Some(&(count, last_time)) =
                            history_snapshot.get(&inner.metas[global_idx].full_path)
                        {
                            final_score += compute_history_boost(count, last_time, now_ts);
                        }
                    }

                    // 1-cycle reject below the current top-K floor (keeps working set in L1 cache!)
                    if final_score < min_score_cutoff {
                        continue;
                    }

                    local_hits.push(ScoredHit {
                        idx: global_idx as u32,
                        score: final_score,
                        match_type,
                    });

                    // Periodically compact to top_k so worst-case 1-char queries never grow beyond L1
                    if top_k > 0 && local_hits.len() >= compact_cap {
                        local_hits.select_nth_unstable_by(top_k, cmp_hits);
                        local_hits.truncate(top_k);
                        // Minimum score among the retained top_k is now a strict lower bound
                        let mut floor = f64::INFINITY;
                        for h in &local_hits {
                            if h.score < floor {
                                floor = h.score;
                            }
                        }
                        min_score_cutoff = floor;
                    }
                }
            }

            Some(local_hits)
        };

        // Parallelize across CPU cores only when dataset size exceeds OS thread-spawn breakeven (~200k files).
        // Below 200k, a single-threaded L2/L3 scan avoids ~350us of CreateThread/join syscall overhead!
        let mut hits: Vec<ScoredHit> = if n >= 200_000 {
            let workers = std::thread::available_parallelism()
                .map(|c| c.get())
                .unwrap_or(2)
                .clamp(2, 4);
            let chunk_size = (n + workers - 1) / workers;
            let partial_vecs: Vec<Option<Vec<ScoredHit>>> = std::thread::scope(|s| {
                let mut handles = Vec::with_capacity(workers);
                for w in 0..workers {
                    let start = w * chunk_size;
                    if start >= n {
                        break;
                    }
                    let end = (start + chunk_size).min(n);
                    handles.push(s.spawn(move || scan_range(start, end)));
                }
                handles
                    .into_iter()
                    .map(|h| h.join().ok().flatten())
                    .collect()
            });
            let mut merged = Vec::new();
            for part in partial_vecs {
                let part = part?;
                merged.extend(part);
            }
            merged
        } else {
            scan_range(0, n)?
        };

        if top_k > 0 && hits.len() > top_k {
            hits.select_nth_unstable_by(top_k, cmp_hits);
            hits.truncate(top_k);
        }
        hits.sort_unstable_by(cmp_hits);

        // Materialize FileMetadata ONLY for the final top-K winners
        let results = hits
            .into_iter()
            .map(|h| SearchResult {
                metadata: inner.metas[h.idx as usize].clone(),
                score: h.score,
                match_type: h.match_type.to_string(),
                icon_base64: None,
            })
            .collect();

        Some(results)
    }

    /// Zero-allocation bitmask-accelerated candidate search under a single read lock.
    pub fn search_and_match(
        &self,
        query: &SearchQuery,
    ) -> (Vec<SearchResult>, Vec<FileMetadata>) {
        self.search_and_match_cancellable(query, None, 0)
            .unwrap_or_default()
    }

    /// Cancellable, SoA bitmask-accelerated search with reusable scratch buffers.
    pub fn search_and_match_cancellable(
        &self,
        query: &SearchQuery,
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

        let n = inner.len();
        let simple_mask_gate = pq.ext_hash.is_none()
            && pq.semantic_ext_hashes.is_empty()
            && !pq.has_path_hint
            && !pq.term_lower.is_empty();

        for i in 0..n {
            if let Some(token) = cancel_token {
                if (i & 0x3FF) == 0 && token.load(Ordering::Relaxed) != expected_id {
                    return None;
                }
            }

            let nmask = inner.name_masks[i];
            if simple_mask_gate && (pq.term_mask & !nmask).count_ones() > pq.max_typo_bits {
                continue;
            }

            let name_orig = inner.name_orig_spans[i].slice(&inner.name_orig_arena);
            let name_lower = inner.name_lower_spans[i].slice(&inner.name_lower_arena);
            let pmask = inner.path_masks[i];
            let parent_lower = if pq.has_path_hint && (pq.term_mask & pmask) == pq.term_mask {
                inner.parent_lower_spans[i].slice(&inner.parent_lower_arena)
            } else {
                ""
            };

            if let Some((score, match_type)) = match_slices(
                name_orig,
                name_lower,
                parent_lower,
                inner.ext_hashes[i],
                inner.file_types[i],
                nmask,
                pmask,
                &pq,
                &mut scratch,
            ) {
                let meta = inner.metas[i].clone();
                if !subset_overflowed {
                    if matched_files.len() < MAX_CACHED_SUBSET_FILES {
                        matched_files.push(meta.clone());
                    } else {
                        matched_files.clear();
                        subset_overflowed = true;
                    }
                }
                results.push(SearchResult {
                    metadata: meta,
                    score,
                    match_type: match_type.to_string(),
                    icon_base64: None,
                });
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
        let mut out = Vec::new();
        for i in 0..inner.len() {
            let nl = inner.name_lower_spans[i].slice(&inner.name_lower_arena);
            if nl.starts_with(&prefix_lower) {
                out.push(inner.metas[i].clone());
            }
        }
        out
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

    #[test]
    fn test_soa_ranked_top_k_perf_and_accuracy() {
        let mut files = Vec::with_capacity(50_000);
        for i in 0..49_998 {
            let ext = match i % 5 {
                0 => "rs",
                1 => "ts",
                2 => "pdf",
                3 => "png",
                _ => "txt",
            };
            files.push(FileMetadata {
                id: None,
                name: format!("project_module_{}_{}.{}", i % 97, i, ext),
                extension: ext.to_string(),
                parent_folder: format!("C:\\Antigravity_projects\\repo_{}\\src", i % 64),
                full_path: format!(
                    "C:\\Antigravity_projects\\repo_{}\\src\\project_module_{}_{}.{}",
                    i % 64,
                    i % 97,
                    i,
                    ext
                ),
                modified_date: 1700000000,
                size: 1024,
                file_type: FileType::File,
            });
        }
        files.push(FileMetadata {
            id: None,
            name: "VantaTerminal.exe".to_string(),
            extension: "exe".to_string(),
            parent_folder: "C:\\Antigravity_projects\\TERMINAL PLSSS\\dist".to_string(),
            full_path: "C:\\Antigravity_projects\\TERMINAL PLSSS\\dist\\VantaTerminal.exe"
                .to_string(),
            modified_date: 1700000000,
            size: 3_727_872,
            file_type: FileType::Application,
        });
        files.push(FileMetadata {
            id: None,
            name: "Monolith.exe".to_string(),
            extension: "exe".to_string(),
            parent_folder: "C:\\Antigravity_projects\\sys_widget".to_string(),
            full_path: "C:\\Antigravity_projects\\sys_widget\\Monolith.exe".to_string(),
            modified_date: 1700000000,
            size: 399_360,
            file_type: FileType::Application,
        });

        let index = MemoryIndex::new(files);
        let hist = HashMap::new();

        let q1 = crate::query_parser::parse_query("vanta");
        // Warm up + measure 20 iterations for steady-state L2 latency
        let res1 = index
            .search_ranked_top_k_cancellable(&q1, &hist, 0, 96, None, 0)
            .unwrap();
        let t0 = std::time::Instant::now();
        for _ in 0..20 {
            let _ = index.search_ranked_top_k_cancellable(&q1, &hist, 0, 96, None, 0);
        }
        let dt1 = t0.elapsed() / 20;
        assert!(!res1.is_empty());
        assert_eq!(res1[0].metadata.name, "VantaTerminal.exe");

        // Worst-case 1-char query matching ~50k files: must stay bounded at top_k=96
        let q2 = crate::query_parser::parse_query("p");
        let res2 = index
            .search_ranked_top_k_cancellable(&q2, &hist, 0, 96, None, 0)
            .unwrap();
        let t1 = std::time::Instant::now();
        for _ in 0..20 {
            let _ = index.search_ranked_top_k_cancellable(&q2, &hist, 0, 96, None, 0);
        }
        let dt2 = t1.elapsed() / 20;
        assert_eq!(res2.len(), 96);

        println!(
            "SoA 50k benchmark (avg/20): query='vanta' -> {:?} ({} hits), worst-case query='p' -> {:?} (top 96)",
            dt1,
            res1.len(),
            dt2
        );
    }
}
