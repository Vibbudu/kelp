use crate::storage::Storage;
use std::collections::HashMap;
use std::sync::{Arc, RwLock};
use std::time::{SystemTime, UNIX_EPOCH};
use tracing::{error, warn};

#[derive(Clone)]
pub struct LearningEngine {
    storage: Storage,
    // In-memory cache: query -> (path -> (selection_count, last_selected_at))
    cache: Arc<RwLock<HashMap<String, HashMap<String, (i64, i64)>>>>,
}

impl LearningEngine {
    /// Creates a new learning engine and pre-populates the in-memory frequency cache.
    pub fn new(storage: Storage) -> Self {
        let engine = Self {
            storage,
            cache: Arc::new(RwLock::new(HashMap::new())),
        };
        if let Err(e) = engine.load_cache() {
            warn!("Failed to load learning engine cache: {}", e);
        }
        engine
    }

    /// Loads the frequency and recency data from SQLite into the RAM cache on startup.
    fn load_cache(&self) -> Result<(), String> {
        let data = self.storage.get_learning_data().map_err(|e| e.to_string())?;
        let mut cache = match self.cache.write() {
            Ok(guard) => guard,
            Err(poisoned) => {
                warn!("LearningEngine write lock poisoned on load_cache(), recovering");
                poisoned.into_inner()
            }
        };
        for (query, path, count, timestamp) in data {
            let key = query.trim().to_lowercase();
            if key.is_empty() {
                continue;
            }
            let entry = cache
                .entry(key)
                .or_default()
                .entry(path)
                .or_insert((0, 0));
            entry.0 += count;
            if timestamp > entry.1 {
                entry.1 = timestamp;
            }
        }
        Ok(())
    }

    /// Logs that a user selected a specific path for a given query, updating cache and database.
    pub fn record_selection(&self, query: &str, path: &str) -> Result<(), String> {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs() as i64)
            .unwrap_or(0);

        let query_lower = query.trim().to_lowercase();
        let path_str = path.to_string();

        if query_lower.is_empty() || path_str.is_empty() {
            return Ok(());
        }

        // 1. Update in-memory cache immediately (O(1) write for subsequent searches)
        {
            let mut cache = match self.cache.write() {
                Ok(guard) => guard,
                Err(poisoned) => {
                    warn!("LearningEngine write lock poisoned on record_selection(), recovering");
                    poisoned.into_inner()
                }
            };
            let entry = cache
                .entry(query_lower.clone())
                .or_default()
                .entry(path_str.clone())
                .or_insert((0, 0));
            entry.0 += 1;
            entry.1 = now;
        }

        // 2. Persist normalized query to SQLite on a background thread pool
        let storage = self.storage.clone();
        let query_norm = query_lower;
        tokio::task::spawn_blocking(move || {
            if let Err(e) = storage.record_selection(&query_norm, &path_str, now) {
                error!("Failed to persist query selection: {:?}", e);
            }
        });

        Ok(())
    }

    /// Collects all matching history stats for a query under a single read lock,
    /// avoiding repeated lock acquisition and prefix scans during result ranking.
    pub fn snapshot_for_query(&self, query: &str) -> HashMap<String, (i64, i64)> {
        let query_lower = query.trim().to_lowercase();
        if query_lower.is_empty() {
            return HashMap::new();
        }
        let cache = match self.cache.read() {
            Ok(guard) => guard,
            Err(poisoned) => {
                warn!("LearningEngine read lock poisoned on snapshot_for_query(), recovering");
                poisoned.into_inner()
            }
        };

        let mut merged: HashMap<String, (i64, i64)> = HashMap::new();

        // Prefix matches first, then exact match overrides if present
        for (hist_query, paths) in cache.iter() {
            if hist_query != &query_lower && hist_query.starts_with(&query_lower) {
                for (path, &(count, ts)) in paths {
                    let entry = merged.entry(path.clone()).or_insert((0, 0));
                    if count > entry.0 {
                        entry.0 = count;
                    }
                    if ts > entry.1 {
                        entry.1 = ts;
                    }
                }
            }
        }

        if let Some(exact_paths) = cache.get(&query_lower) {
            for (path, &stats) in exact_paths {
                merged.insert(path.clone(), stats);
            }
        }

        merged
    }

    /// Looks up the selection statistics for a given query and file path.
    ///
    /// Implements "partial queries" support by checking if the query string matches
    /// the prefix of any query stored in the history cache.
    pub fn lookup(&self, query: &str, path: &str) -> Option<(i64, i64)> {
        let cache = match self.cache.read() {
            Ok(guard) => guard,
            Err(poisoned) => {
                warn!("LearningEngine read lock poisoned on lookup(), recovering");
                poisoned.into_inner()
            }
        };
        let query_lower = query.trim().to_lowercase();

        if query_lower.is_empty() {
            return None;
        }

        // 1. Try exact query lookup (fast path)
        if let Some(paths) = cache.get(&query_lower) {
            if let Some(&stats) = paths.get(path) {
                return Some(stats);
            }
        }

        // 2. Fallback prefix query lookup (for partial queries like 'hel' matching 'helium browser' history)
        // Aggregates statistics if the file was selected under queries matching this prefix
        let mut max_count = 0;
        let mut max_time = 0;
        let mut found = false;

        for (hist_query, paths) in cache.iter() {
            if hist_query.starts_with(&query_lower) {
                if let Some(&(count, timestamp)) = paths.get(path) {
                    found = true;
                    if count > max_count {
                        max_count = count;
                    }
                    if timestamp > max_time {
                        max_time = timestamp;
                    }
                }
            }
        }

        if found {
            Some((max_count, max_time))
        } else {
            None
        }
    }

    /// Checks if the cache read lock is intact and available
    pub fn is_ready(&self) -> bool {
        self.cache.read().is_ok()
    }

    /// Returns the top recently/frequently launched paths across all queries (for smart Home quick launch).
    pub fn get_top_recent_paths(&self, limit: usize) -> Vec<String> {
        let cache = match self.cache.read() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        };
        let mut by_path: HashMap<String, (i64, i64)> = HashMap::new();
        for paths in cache.values() {
            for (path, &(count, ts)) in paths {
                let entry = by_path.entry(path.clone()).or_insert((0, 0));
                entry.0 += count;
                if ts > entry.1 {
                    entry.1 = ts;
                }
            }
        }
        let mut ranked: Vec<(String, i64, i64)> = by_path
            .into_iter()
            .map(|(p, (c, t))| (p, c, t))
            .collect();
        // Sort primarily by recency bucket + frequency
        ranked.sort_unstable_by(|a, b| b.2.cmp(&a.2).then_with(|| b.1.cmp(&a.1)));
        ranked.into_iter().take(limit).map(|(p, _, _)| p).collect()
    }

    /// Clears the in-memory learning cache and purges stored query selections from database.
    pub fn clear_cache(&self) -> Result<(), String> {
        {
            let mut cache = match self.cache.write() {
                Ok(guard) => guard,
                Err(poisoned) => poisoned.into_inner(),
            };
            cache.clear();
        }
        self.storage.clear_learning_data().map_err(|e| e.to_string())?;
        Ok(())
    }
}
