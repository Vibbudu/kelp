use crate::learning::LearningEngine;
use crate::models::{FileType, SearchQuery, SearchResult};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

/// Trait defining a ranking factor.
/// Allows adding new ranking signals without modifying core ranking code.
pub trait RankingSignal: Send + Sync {
    /// Evaluates the signal score for a search result.
    fn score(&self, result: &SearchResult, query: &SearchQuery) -> f64;
}

/// Evaluates the base structural matching score (Exact, Prefix, Contains, Fuzzy, etc.)
pub struct BaseMatchSignal;
impl RankingSignal for BaseMatchSignal {
    fn score(&self, result: &SearchResult, _query: &SearchQuery) -> f64 {
        // Boost match quality dominance
        result.score * 1.5
    }
}

/// Evaluates category/file type priority tiers
pub struct CategorySignal;
impl RankingSignal for CategorySignal {
    fn score(&self, result: &SearchResult, _query: &SearchQuery) -> f64 {
        match result.metadata.file_type {
            FileType::Application => 0.30,
            FileType::Shortcut => 0.25,
            FileType::Folder => 0.05,
            FileType::File => 0.00,
        }
    }
}

/// Evaluates user learning (frequency and recency) boosts
pub struct HistorySignal {
    learning: Arc<LearningEngine>,
}

impl HistorySignal {
    pub fn new(learning: Arc<LearningEngine>) -> Self {
        Self { learning }
    }
}

impl RankingSignal for HistorySignal {
    fn score(&self, result: &SearchResult, query: &SearchQuery) -> f64 {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs() as i64)
            .unwrap_or(0);

        if let Some((count, last_time)) = self.learning.lookup(&query.raw, &result.metadata.full_path) {
            // Frequency boost: logarithmic scaling, maxing out at 10 selections
            let f = ((count as f64).min(10.0) + 1.0).ln() / (11.0f64).ln();

            // Recency boost: decays based on elapsed time (half-life of 1 day)
            let diff = (now - last_time).max(0) as f64;
            let r = 1.0 / (1.0 + diff / 86400.0);

            // HistoryScore = (0.3 * frequency) + (0.2 * recency)
            (0.3 * f) + (0.2 * r)
        } else {
            0.0
        }
    }
}

/// Evaluates short path bonus (files/folders closer to root folders)
pub struct ShortPathSignal;
impl RankingSignal for ShortPathSignal {
    fn score(&self, result: &SearchResult, _query: &SearchQuery) -> f64 {
        let path = &result.metadata.full_path;
        let depth = path.chars().filter(|&c| c == '\\' || c == '/').count();
        0.10 * (1.0 - (depth as f64 / 10.0).min(1.0))
    }
}

/// Evaluates filename length compared to query length
pub struct NameLengthSignal;
impl RankingSignal for NameLengthSignal {
    fn score(&self, result: &SearchResult, _query: &SearchQuery) -> f64 {
        let name = &result.metadata.name;
        0.05 * (1.0 - (name.len() as f64 / 60.0).min(1.0))
    }
}

/// Zero-allocation ASCII case-insensitive substring check.
#[inline]
pub fn contains_ascii_ignore_case(haystack: &str, needle_lower: &str) -> bool {
    let h = haystack.as_bytes();
    let n = needle_lower.as_bytes();
    if n.is_empty() {
        return true;
    }
    if n.len() > h.len() {
        return false;
    }
    h.windows(n.len()).any(|w| {
        w.iter()
            .zip(n.iter())
            .all(|(&a, &b)| a.to_ascii_lowercase() == b)
    })
}

/// Zero-allocation ASCII case-insensitive suffix check.
#[inline]
pub fn ends_with_ascii_ignore_case(haystack: &str, suffix_lower: &str) -> bool {
    let h = haystack.as_bytes();
    let s = suffix_lower.as_bytes();
    if s.len() > h.len() {
        return false;
    }
    h[h.len() - s.len()..]
        .iter()
        .zip(s.iter())
        .all(|(&a, &b)| a.to_ascii_lowercase() == b)
}

/// Shared single-source-of-truth check for built-in Windows system apps.
#[inline]
pub fn is_system_app_path(path: &str, file_type: FileType) -> bool {
    if file_type != FileType::Application {
        return false;
    }
    contains_ascii_ignore_case(path, "\\windows\\")
        || ends_with_ascii_ignore_case(path, "explorer.exe")
        || ends_with_ascii_ignore_case(path, "calc.exe")
        || ends_with_ascii_ignore_case(path, "notepad.exe")
        || ends_with_ascii_ignore_case(path, "cmd.exe")
        || ends_with_ascii_ignore_case(path, "powershell.exe")
}

/// Precomputes path separator depth (clamped to u8) without UTF-8 char decoding.
#[inline]
pub fn compute_path_depth(path: &str) -> u8 {
    path.bytes()
        .filter(|&b| b == b'\\' || b == b'/')
        .count()
        .min(255) as u8
}

/// Exact static ranking score matching `RankingEngine::default_config` (all signals except HistorySignal).
#[inline]
pub fn compute_static_rank_score(
    base_score: f64,
    file_type: FileType,
    path_depth: u8,
    name_len: usize,
    is_sys_app: bool,
) -> f64 {
    let cat = match file_type {
        FileType::Application => 0.30,
        FileType::Shortcut => 0.25,
        FileType::Folder => 0.05,
        FileType::File => 0.00,
    };
    let short_path = 0.10 * (1.0 - (path_depth as f64 / 10.0).min(1.0));
    let name_bonus = 0.05 * (1.0 - (name_len as f64 / 60.0).min(1.0));
    let sys_bonus = if is_sys_app { 0.05 } else { 0.0 };
    (base_score * 1.5) + cat + short_path + name_bonus + sys_bonus
}

/// Evaluates system application status to boost built-in apps and terminal utilities
pub struct SystemAppSignal;
impl RankingSignal for SystemAppSignal {
    fn score(&self, result: &SearchResult, _query: &SearchQuery) -> f64 {
        if is_system_app_path(&result.metadata.full_path, result.metadata.file_type) {
            0.05
        } else {
            0.0
        }
    }
}

fn cmp_ignore_case(a: &str, b: &str) -> std::cmp::Ordering {
    if a.is_ascii() && b.is_ascii() {
        for (ba, bb) in a.bytes().zip(b.bytes()) {
            let ord = ba.to_ascii_lowercase().cmp(&bb.to_ascii_lowercase());
            if ord != std::cmp::Ordering::Equal {
                return ord;
            }
        }
        return a.len().cmp(&b.len());
    }
    a.to_lowercase().cmp(&b.to_lowercase())
}

pub fn compute_history_boost(count: i64, last_time: i64, now: i64) -> f64 {
    let f = ((count as f64).min(10.0) + 1.0).ln() / (11.0f64).ln();
    let diff = (now - last_time).max(0) as f64;
    let r = 1.0 / (1.0 + diff / 86400.0);
    (0.3 * f) + (0.2 * r)
}

pub struct RankingEngine {
    signals: Vec<Box<dyn RankingSignal>>,
    learning: Option<Arc<LearningEngine>>,
}

impl RankingEngine {
    /// Creates a RankingEngine with a customized set of signals.
    pub fn new(signals: Vec<Box<dyn RankingSignal>>) -> Self {
        Self {
            signals,
            learning: None,
        }
    }

    /// Default configuration combining match type, category, history, short path, name length, and system app.
    pub fn default_config(learning: Arc<LearningEngine>) -> Self {
        Self {
            signals: vec![
                Box::new(BaseMatchSignal),
                Box::new(CategorySignal),
                Box::new(ShortPathSignal),
                Box::new(NameLengthSignal),
                Box::new(SystemAppSignal),
            ],
            learning: Some(learning),
        }
    }

    /// Ranks results in-place based on all registered signals.
    pub fn rank(&self, results: &mut [SearchResult], query: &SearchQuery) {
        self.score_all(results, query);
        results.sort_unstable_by(Self::cmp_results);
    }

    /// O(N + K log K) top-K ranking using partial selection when result sets are large.
    pub fn rank_top_k(&self, results: &mut Vec<SearchResult>, query: &SearchQuery, top_k: usize) {
        self.score_all(results, query);
        if results.len() > top_k && top_k > 0 {
            results.select_nth_unstable_by(top_k, Self::cmp_results);
            results.truncate(top_k);
        }
        results.sort_unstable_by(Self::cmp_results);
    }

    fn score_all(&self, results: &mut [SearchResult], query: &SearchQuery) {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs() as i64)
            .unwrap_or(0);
        let history_snapshot = self
            .learning
            .as_ref()
            .map(|l| l.snapshot_for_query(&query.raw));

        for result in results.iter_mut() {
            let mut final_score = 0.0;
            for signal in &self.signals {
                final_score += signal.score(result, query);
            }
            if let Some(ref hist) = history_snapshot {
                if let Some(&(count, last_time)) = hist.get(&result.metadata.full_path) {
                    final_score += compute_history_boost(count, last_time, now);
                }
            }
            result.score = final_score;
        }
    }

    /// Exposes the underlying learning engine for zero-allocation SoA pre-ranking.
    pub fn learning(&self) -> Option<&Arc<LearningEngine>> {
        self.learning.as_ref()
    }

    #[inline]
    pub fn cmp_results(a: &SearchResult, b: &SearchResult) -> std::cmp::Ordering {
        b.score
            .partial_cmp(&a.score)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| cmp_ignore_case(&a.metadata.name, &b.metadata.name))
            .then_with(|| a.metadata.full_path.len().cmp(&b.metadata.full_path.len()))
            .then_with(|| a.metadata.full_path.cmp(&b.metadata.full_path))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::{FileMetadata, FileType};
    use crate::query_parser::parse_query;
    use crate::search::match_file;
    use crate::learning::LearningEngine;
    use crate::storage::Storage;

    fn mock_folder(name: &str) -> FileMetadata {
        FileMetadata {
            id: None,
            name: name.to_string(),
            extension: String::new(),
            parent_folder: "C:\\".to_string(),
            full_path: format!("C:\\{}", name),
            modified_date: 0,
            size: 0,
            file_type: FileType::Folder,
        }
    }

    #[test]
    fn test_aadhar_search_ranking() {
        let folder = mock_folder("Aadhar");
        let query_exact = parse_query("aadhar");
        let query_fuzzy = parse_query("adhr");

        let res_exact = match_file(&folder, &query_exact).expect("Should match exact");
        let res_fuzzy = match_file(&folder, &query_fuzzy).expect("Should match fuzzy");

        assert_eq!(res_exact.match_type, "Exact");
        assert_eq!(res_fuzzy.match_type, "Fuzzy");

        let storage = Storage::new(std::path::Path::new(":memory:")).unwrap();
        let learning = Arc::new(LearningEngine::new(storage));
        let ranker = RankingEngine::default_config(learning);

        // Test ranking under exact query
        let mut results = vec![res_fuzzy.clone(), res_exact.clone()];
        ranker.rank(&mut results, &query_exact);

        println!("--- RANKED RESULTS FOR QUERY 'aadhar' ---");
        for r in &results {
            println!("  - name='{}', score={}, match_type={}", r.metadata.name, r.score, r.match_type);
        }

        assert_eq!(results[0].metadata.name, "Aadhar");
        assert_eq!(results[0].match_type, "Exact");
        assert!(results[0].score > results[1].score);
    }
}
