use crate::models::{FileMetadata, FileType, SearchQuery, SearchResult};

/// Reusable zero-allocation scratch buffers shared across all candidate evaluations in a single search pass.
#[derive(Default)]
pub struct SearchScratch {
    target_chars: Vec<char>,
    query_chars: Vec<char>,
    boundary_bonus: Vec<f64>,
    prev_row: Vec<f64>,
    curr_row: Vec<f64>,
    q_typo_chars: Vec<char>,
    w_typo_chars: Vec<char>,
    lev_prev: Vec<usize>,
    lev_curr: Vec<usize>,
}

/// Computes a collision-free 36-bit ASCII alphanumeric presence bitmask (`0-9`, `a-z`).
#[inline]
pub fn compute_alnum_mask(s: &str) -> u64 {
    let mut mask: u64 = 0;
    for b in s.bytes() {
        if let Some(bit) = alnum_bit(b) {
            mask |= bit;
        }
    }
    mask
}

/// Fast 32-bit FNV-1a hash of an extension normalized to ASCII lowercase (0 for empty extension).
#[inline]
pub fn compute_ext_hash(ext: &str) -> u32 {
    if ext.is_empty() {
        return 0;
    }
    let mut h: u32 = 0x811c_9dc5;
    for b in ext.bytes() {
        h ^= b.to_ascii_lowercase() as u32;
        h = h.wrapping_mul(0x0100_0193);
    }
    h
}

/// Pre-prepared query context computed once per search instead of once per file.
pub struct PreparedQuery<'a> {
    pub query: &'a SearchQuery,
    pub term_lower: String,
    pub raw_lower: String,
    pub term_mask: u64,
    pub raw_mask: u64,
    pub term_char_len: usize,
    pub raw_char_len: usize,
    pub max_typo_bits: u32,
    pub ext_hash: Option<u32>,
    pub semantic_ext_hashes: Vec<u32>,
    pub terms_lower: Vec<String>,
    pub has_path_hint: bool,
}

impl<'a> PreparedQuery<'a> {
    pub fn new(query: &'a SearchQuery) -> Self {
        let term_lower = query.term_string.to_lowercase();
        let raw_lower = query.raw.to_lowercase();
        let term_mask = compute_alnum_mask(&term_lower);
        let raw_mask = compute_alnum_mask(&raw_lower);
        let term_char_len = term_lower.chars().count();
        let raw_char_len = raw_lower.chars().count();
        let max_typo_bits = if term_char_len < 3 {
            0
        } else if term_char_len <= 5 {
            1
        } else {
            2
        };
        let ext_hash = query.extension_filter.as_deref().map(compute_ext_hash);
        let semantic_ext_hashes = query
            .semantic_extensions
            .as_ref()
            .map(|exts| exts.iter().map(|e| compute_ext_hash(e)).collect())
            .unwrap_or_default();
        let terms_lower = query
            .terms
            .iter()
            .map(|t| t.replace('/', "\\").to_lowercase())
            .collect();
        let has_path_hint = query.terms.len() > 1
            || query.term_string.contains('\\')
            || query.term_string.contains('/');
        Self {
            query,
            term_lower,
            raw_lower,
            term_mask,
            raw_mask,
            term_char_len,
            raw_char_len,
            max_typo_bits,
            ext_hash,
            semantic_ext_hashes,
            terms_lower,
            has_path_hint,
        }
    }
}

/// Zero-allocation slice matcher for Structure-of-Arrays (SoA) scanning with precomputed stem length.
/// Never reads or clones `FileMetadata` — returns `(base_score, match_type)` directly on the stack.
#[allow(clippy::too_many_arguments)]
#[inline]
pub fn match_slices_with_stem(
    name_orig: &str,
    name_lower: &str,
    stem_end_lower: usize,
    parent_lower: &str,
    ext_hash: u32,
    file_type: FileType,
    name_mask: u64,
    path_mask: u64,
    pq: &PreparedQuery<'_>,
    scratch: &mut SearchScratch,
) -> Option<(f64, &'static str)> {
    let query = pq.query;

    // 1. 1-cycle integer extension filter if present
    if let Some(target_ext_hash) = pq.ext_hash {
        if ext_hash != target_ext_hash {
            return None;
        }
        if query.terms.is_empty() {
            return Some((1.0, "Extension"));
        }
    }

    // 1b. 1-cycle semantic category extension filter if present
    if !pq.semantic_ext_hashes.is_empty() {
        let matches_cat = ext_hash != 0 && pq.semantic_ext_hashes.contains(&ext_hash);
        if query.terms.is_empty() {
            if matches_cat {
                return Some((0.95, "SemanticCategory"));
            }
            if matches!(
                file_type,
                FileType::Application | FileType::Shortcut | FileType::Folder
            ) && !query.raw.is_empty()
            {
                return match_name_slices(
                    name_orig,
                    name_lower,
                    stem_end_lower,
                    name_mask,
                    &query.raw,
                    &pq.raw_lower,
                    pq.raw_mask,
                    pq.raw_char_len,
                    scratch,
                );
            }
            return None;
        } else if !matches_cat {
            return None;
        }
    }

    if query.terms.is_empty()
        && query.extension_filter.is_none()
        && query.semantic_extensions.is_none()
    {
        return None;
    }

    if query.term_string.is_empty() {
        return None;
    }

    if let Some(res) = match_name_slices(
        name_orig,
        name_lower,
        stem_end_lower,
        name_mask,
        &query.term_string,
        &pq.term_lower,
        pq.term_mask,
        pq.term_char_len,
        scratch,
    ) {
        return Some(res);
    }

    // Everything-style path fallback: 1-cycle bitmask pre-filter across `parent_folder + name`
    if pq.has_path_hint && (pq.term_mask & path_mask) == pq.term_mask {
        let all_match = pq
            .terms_lower
            .iter()
            .all(|t| name_lower.contains(t.as_str()) || parent_lower.contains(t.as_str()));
        if all_match {
            return Some((0.45, "Path"));
        }
    }

    None
}

/// Zero-allocation slice matcher for Structure-of-Arrays (SoA) scanning.
#[allow(clippy::too_many_arguments)]
#[inline]
pub fn match_slices(
    name_orig: &str,
    name_lower: &str,
    parent_lower: &str,
    ext_hash: u32,
    file_type: FileType,
    name_mask: u64,
    path_mask: u64,
    pq: &PreparedQuery<'_>,
    scratch: &mut SearchScratch,
) -> Option<(f64, &'static str)> {
    let stem_end_lower = match name_lower.rfind('.') {
        Some(dot_idx) if dot_idx > 0 => dot_idx,
        _ => name_lower.len(),
    };
    match_slices_with_stem(
        name_orig,
        name_lower,
        stem_end_lower,
        parent_lower,
        ext_hash,
        file_type,
        name_mask,
        path_mask,
        pq,
        scratch,
    )
}

/// Fast path matching against precomputed index entry fields (`name_lower`, `parent_lower`, `name_mask`, `path_mask`)
/// using reusable scratch buffers.
pub fn match_precomputed(
    file: &FileMetadata,
    name_lower: &str,
    parent_lower: &str,
    name_mask: u64,
    path_mask: u64,
    pq: &PreparedQuery<'_>,
    scratch: &mut SearchScratch,
) -> Option<SearchResult> {
    let ext_hash = compute_ext_hash(&file.extension);
    match_slices(
        &file.name,
        name_lower,
        parent_lower,
        ext_hash,
        file.file_type,
        name_mask,
        path_mask,
        pq,
        scratch,
    )
    .map(|(score, match_type)| SearchResult {
        metadata: file.clone(),
        score,
        match_type: match_type.to_string(),
        icon_base64: None,
    })
}

/// Matches a single file against the search query, returning a `SearchResult` if it matches.
pub fn match_file(file: &FileMetadata, query: &SearchQuery) -> Option<SearchResult> {
    let pq = PreparedQuery::new(query);
    let name_lower = file.name.to_lowercase();
    let parent_lower = file.parent_folder.replace('/', "\\").to_lowercase();
    let name_mask = compute_alnum_mask(&name_lower);
    let path_mask = name_mask | compute_alnum_mask(&parent_lower);
    let mut scratch = SearchScratch::default();
    match_precomputed(
        file,
        &name_lower,
        &parent_lower,
        name_mask,
        path_mask,
        &pq,
        &mut scratch,
    )
}

#[allow(clippy::too_many_arguments)]
fn match_name_slices(
    name: &str,
    name_lower: &str,
    stem_end_lower: usize,
    name_mask: u64,
    search_term: &str,
    term_lower: &str,
    term_mask: u64,
    term_char_len: usize,
    scratch: &mut SearchScratch,
) -> Option<(f64, &'static str)> {
    let missing_bits = (term_mask & !name_mask).count_ones();

    // Fast path: all ASCII alphanumeric characters of query exist in target filename
    if missing_bits == 0 {
        let lower_stem = &name_lower[..stem_end_lower];
        let has_distinct_stem = stem_end_lower != name_lower.len();
        let stem_end_orig = if name.len() == name_lower.len() {
            stem_end_lower
        } else {
            match name.rfind('.') {
                Some(dot_idx) if dot_idx > 0 => dot_idx,
                _ => name.len(),
            }
        };
        let name_without_ext = &name[..stem_end_orig];

        if name_lower == term_lower || (has_distinct_stem && lower_stem == term_lower) {
            return Some((1.0, "Exact"));
        }

        let stem_prefix = has_distinct_stem && lower_stem.starts_with(term_lower);
        let full_prefix = stem_prefix || name_lower.starts_with(term_lower);
        if full_prefix {
            let len = if stem_prefix {
                lower_stem.len()
            } else {
                name_lower.len()
            };
            let ratio = if len > 0 {
                term_lower.len() as f64 / len as f64
            } else {
                1.0
            };
            let score = 0.80 + 0.09 * ratio.min(1.0);
            return Some((score, "Prefix"));
        }

        if is_acronym_match(name, search_term)
            || (has_distinct_stem && is_acronym_match(name_without_ext, search_term))
        {
            return Some((0.75, "Acronym"));
        }

        let stem_contains = has_distinct_stem && lower_stem.contains(term_lower);
        let full_contains = stem_contains || name_lower.contains(term_lower);
        if full_contains {
            let len = if stem_contains {
                lower_stem.len()
            } else {
                name_lower.len()
            };
            let ratio = if len > 0 {
                term_lower.len() as f64 / len as f64
            } else {
                1.0
            };
            let score = 0.50 + 0.09 * ratio.min(1.0);
            return Some((score, "Contains"));
        }

        if let Some(fuzzy_score) = compute_fuzzy_match(name_without_ext, search_term, scratch) {
            let score = 0.30 + 0.19 * (fuzzy_score / 0.90).min(1.0);
            return Some((score, "Fuzzy"));
        }

        if has_distinct_stem {
            if let Some(fuzzy_score) = compute_fuzzy_match(name, search_term, scratch) {
                let score = 0.30 + 0.19 * (fuzzy_score / 0.90).min(1.0);
                return Some((score, "Fuzzy"));
            }
        }
    }

    // Typo match: mathematically impossible if more than `max_distance` distinct query chars are absent
    if term_char_len >= 3 {
        let max_distance: u32 = if term_char_len <= 5 { 1 } else { 2 };
        if missing_bits <= max_distance {
            let stem_end_lower = match name_lower.rfind('.') {
                Some(dot_idx) if dot_idx > 0 => dot_idx,
                _ => name_lower.len(),
            };
            let lower_stem = &name_lower[..stem_end_lower];
            if is_typo_match_lower(lower_stem, term_lower, term_char_len, scratch)
                || (stem_end_lower != name_lower.len()
                    && is_typo_match_lower(name_lower, term_lower, term_char_len, scratch))
            {
                return Some((0.20, "Typo"));
            }
        }
    }

    None
}

// ==========================================
// MATCHING ALGORITHM IMPLEMENTATIONS
// ==========================================

#[inline]
fn is_word_delimiter(c: char) -> bool {
    c.is_whitespace() || c == '_' || c == '-' || c == '.'
}

/// Acronym Match: The query characters match the initials of words in the target.
/// Words are defined by spaces, underscores, dashes, dots, or CamelCase transitions.
fn is_acronym_match(target: &str, query: &str) -> bool {
    let mut q_iter = query.chars().map(|c| c.to_ascii_lowercase());
    let mut next_q = match q_iter.next() {
        Some(c) => c,
        None => return false,
    };

    let mut prev: Option<char> = None;
    for c in target.chars() {
        let is_initial = match prev {
            None => !is_word_delimiter(c),
            Some(p) => {
                (is_word_delimiter(p) || (p.is_lowercase() && c.is_uppercase()))
                    && !is_word_delimiter(c)
            }
        };
        prev = Some(c);

        if is_initial && c.to_ascii_lowercase() == next_q {
            match q_iter.next() {
                Some(q) => next_q = q,
                None => return true,
            }
        }
    }

    false
}

/// Camel Case Match: Matches query characters against uppercase word boundaries.
#[cfg_attr(not(test), allow(dead_code))]
fn is_camel_case_match(target: &str, query: &str) -> bool {
    is_acronym_match(target, query)
}

#[inline]
fn alnum_bit(b: u8) -> Option<u64> {
    match b.to_ascii_lowercase() {
        b'0'..=b'9' => Some(1u64 << (b - b'0')),
        b'a'..=b'z' => Some(1u64 << (10 + (b.to_ascii_lowercase() - b'a'))),
        _ => None,
    }
}

#[inline]
fn is_ascii_word_delimiter(b: u8) -> bool {
    b == b' ' || b == b'_' || b == b'-' || b == b'.' || b == b'\t'
}

/// Direct ASCII byte-slice fuzzy matcher (zero UTF-8 decoding, 4x denser cache footprint).
fn compute_fuzzy_match_ascii(target: &[u8], query: &[u8], scratch: &mut SearchScratch) -> Option<f64> {
    let q_len = query.len();
    let t_len = target.len();
    if q_len == 0 || t_len == 0 || q_len > t_len {
        return None;
    }

    // Fast sequential subsequence gate before DP
    let mut t_idx = 0;
    let mut q_idx = 0;
    while q_idx < q_len && t_idx < t_len {
        if query[q_idx].to_ascii_lowercase() == target[t_idx].to_ascii_lowercase() {
            q_idx += 1;
        }
        t_idx += 1;
    }
    if q_idx != q_len {
        return None;
    }

    scratch.boundary_bonus.clear();
    scratch.boundary_bonus.resize(t_len, 0.0);
    for j in 0..t_len {
        if j == 0 {
            scratch.boundary_bonus[j] = 10.0;
        } else {
            let prev = target[j - 1];
            if is_ascii_word_delimiter(prev) {
                scratch.boundary_bonus[j] = 10.0;
            } else if prev.is_ascii_lowercase() && target[j].is_ascii_uppercase() {
                scratch.boundary_bonus[j] = 8.0;
            }
        }
    }

    scratch.prev_row.clear();
    scratch.prev_row.resize(t_len, f64::MIN);
    scratch.curr_row.clear();
    scratch.curr_row.resize(t_len, f64::MIN);

    let q0 = query[0];
    let q0_lower = q0.to_ascii_lowercase();
    for j in 0..t_len {
        if q0_lower == target[j].to_ascii_lowercase() {
            let mut score = 5.0 + scratch.boundary_bonus[j] - (j as f64) * 0.5;
            if q0 == target[j] {
                score += 2.0;
            }
            scratch.prev_row[j] = score;
        }
    }

    for &q_byte in &query[1..] {
        scratch.curr_row.fill(f64::MIN);
        let q_lower = q_byte.to_ascii_lowercase();
        let mut best_gapped = f64::MIN;

        for j in 1..t_len {
            if j >= 2 {
                let candidate_k = scratch.prev_row[j - 2];
                if candidate_k > f64::MIN {
                    let val = candidate_k + (j - 2) as f64;
                    if val > best_gapped {
                        best_gapped = val;
                    }
                }
            }

            if q_lower == target[j].to_ascii_lowercase() {
                let mut best_prev = f64::MIN;

                let consec = scratch.prev_row[j - 1];
                if consec > f64::MIN {
                    best_prev = consec + 15.0;
                }

                if best_gapped > f64::MIN {
                    let gapped_score = best_gapped - (j - 1) as f64;
                    if gapped_score > best_prev {
                        best_prev = gapped_score;
                    }
                }

                if best_prev > f64::MIN {
                    let mut score = best_prev + 5.0 + scratch.boundary_bonus[j];
                    if q_byte == target[j] {
                        score += 2.0;
                    }
                    scratch.curr_row[j] = score;
                }
            }
        }
        std::mem::swap(&mut scratch.prev_row, &mut scratch.curr_row);
    }

    let mut max_raw_score = f64::MIN;
    for &val in &scratch.prev_row {
        if val > max_raw_score {
            max_raw_score = val;
        }
    }

    if max_raw_score <= f64::MIN {
        return None;
    }

    max_raw_score -= (t_len as f64) * 0.05;
    let max_possible = (q_len as f64) * 32.0;
    let normalized = (max_raw_score / max_possible).clamp(0.01, 0.90);

    Some(normalized)
}

/// Fuzzy Match using reusable scratch buffers (zero heap allocations per candidate).
fn compute_fuzzy_match(target: &str, query: &str, scratch: &mut SearchScratch) -> Option<f64> {
    if query.is_empty() || target.is_empty() {
        return None;
    }

    if target.is_ascii() && query.is_ascii() {
        return compute_fuzzy_match_ascii(target.as_bytes(), query.as_bytes(), scratch);
    }

    scratch.target_chars.clear();
    scratch.target_chars.extend(target.chars());
    scratch.query_chars.clear();
    scratch.query_chars.extend(query.chars());

    let q_len = scratch.query_chars.len();
    let t_len = scratch.target_chars.len();
    if q_len > t_len {
        return None;
    }

    // Quick sequential verification before DP
    let mut t_idx = 0;
    let mut q_idx = 0;
    while q_idx < q_len && t_idx < t_len {
        if scratch.query_chars[q_idx].to_ascii_lowercase()
            == scratch.target_chars[t_idx].to_ascii_lowercase()
        {
            q_idx += 1;
        }
        t_idx += 1;
    }
    if q_idx != q_len {
        return None;
    }

    scratch.boundary_bonus.clear();
    scratch.boundary_bonus.resize(t_len, 0.0);
    for j in 0..t_len {
        if j == 0 {
            scratch.boundary_bonus[j] = 10.0;
        } else {
            let prev = scratch.target_chars[j - 1];
            if is_word_delimiter(prev) {
                scratch.boundary_bonus[j] = 10.0;
            } else if prev.is_lowercase() && scratch.target_chars[j].is_uppercase() {
                scratch.boundary_bonus[j] = 8.0;
            }
        }
    }

    scratch.prev_row.clear();
    scratch.prev_row.resize(t_len, f64::MIN);
    scratch.curr_row.clear();
    scratch.curr_row.resize(t_len, f64::MIN);

    let q0_lower = scratch.query_chars[0].to_ascii_lowercase();
    for j in 0..t_len {
        if q0_lower == scratch.target_chars[j].to_ascii_lowercase() {
            let mut score = 5.0 + scratch.boundary_bonus[j] - (j as f64) * 0.5;
            if scratch.query_chars[0] == scratch.target_chars[j] {
                score += 2.0;
            }
            scratch.prev_row[j] = score;
        }
    }

    for i in 1..q_len {
        scratch.curr_row.fill(f64::MIN);
        let q_char = scratch.query_chars[i];
        let q_lower = q_char.to_ascii_lowercase();
        let mut best_gapped = f64::MIN;

        for j in 1..t_len {
            if j >= 2 {
                let candidate_k = scratch.prev_row[j - 2];
                if candidate_k > f64::MIN {
                    let val = candidate_k + (j - 2) as f64;
                    if val > best_gapped {
                        best_gapped = val;
                    }
                }
            }

            if q_lower == scratch.target_chars[j].to_ascii_lowercase() {
                let mut best_prev = f64::MIN;

                let consec = scratch.prev_row[j - 1];
                if consec > f64::MIN {
                    best_prev = consec + 15.0;
                }

                if best_gapped > f64::MIN {
                    let gapped_score = best_gapped - (j - 1) as f64;
                    if gapped_score > best_prev {
                        best_prev = gapped_score;
                    }
                }

                if best_prev > f64::MIN {
                    let mut score = best_prev + 5.0 + scratch.boundary_bonus[j];
                    if q_char == scratch.target_chars[j] {
                        score += 2.0;
                    }
                    scratch.curr_row[j] = score;
                }
            }
        }
        std::mem::swap(&mut scratch.prev_row, &mut scratch.curr_row);
    }

    let mut max_raw_score = f64::MIN;
    for &val in &scratch.prev_row {
        if val > max_raw_score {
            max_raw_score = val;
        }
    }

    if max_raw_score <= f64::MIN {
        return None;
    }

    max_raw_score -= (t_len as f64) * 0.05;
    let max_possible = (q_len as f64) * 32.0;
    let normalized = (max_raw_score / max_possible).clamp(0.01, 0.90);

    Some(normalized)
}

/// Zero-allocation typo match operating on pre-lowercased slices (with fast ASCII byte path).
fn is_typo_match_lower(
    target_lower: &str,
    query_lower: &str,
    q_len: usize,
    scratch: &mut SearchScratch,
) -> bool {
    if q_len < 3 {
        return false;
    }
    let max_distance = if q_len <= 5 { 1 } else { 2 };

    // Fast ASCII byte path: avoids Vec<char> decoding completely for 99.9% of filenames
    if target_lower.is_ascii() && query_lower.is_ascii() {
        let q_bytes = query_lower.as_bytes();
        let qb_len = q_bytes.len();
        let min_w = qb_len.saturating_sub(max_distance);
        let max_w = qb_len + max_distance;
        scratch.lev_prev.clear();
        scratch.lev_prev.resize(qb_len + 1, 0);
        scratch.lev_curr.clear();
        scratch.lev_curr.resize(qb_len + 1, 0);

        for word in target_lower.as_bytes().split(|&b| is_ascii_word_delimiter(b)) {
            if word.len() >= min_w && word.len() <= max_w {
                let dist = levenshtein_bytes(
                    word,
                    q_bytes,
                    &mut scratch.lev_prev,
                    &mut scratch.lev_curr,
                );
                if dist <= max_distance {
                    return true;
                }
            }
        }
        return false;
    }

    scratch.q_typo_chars.clear();
    scratch.q_typo_chars.extend(query_lower.chars());
    scratch.lev_prev.clear();
    scratch.lev_prev.resize(q_len + 1, 0);
    scratch.lev_curr.clear();
    scratch.lev_curr.resize(q_len + 1, 0);

    for word in target_lower.split(is_word_delimiter) {
        let w_len = word.chars().count();
        if w_len >= q_len.saturating_sub(max_distance) && w_len <= q_len + max_distance {
            scratch.w_typo_chars.clear();
            scratch.w_typo_chars.extend(word.chars());
            let dist = levenshtein_chars(
                &scratch.w_typo_chars,
                &scratch.q_typo_chars,
                &mut scratch.lev_prev,
                &mut scratch.lev_curr,
            );
            if dist <= max_distance {
                return true;
            }
        }
    }

    false
}

#[inline]
fn levenshtein_bytes(v1: &[u8], v2: &[u8], prev: &mut [usize], curr: &mut [usize]) -> usize {
    for (j, slot) in prev.iter_mut().enumerate() {
        *slot = j;
    }

    for (i, &c1) in v1.iter().enumerate() {
        curr[0] = i + 1;
        for (j, &c2) in v2.iter().enumerate() {
            let cost = usize::from(c1 != c2);
            curr[j + 1] = (curr[j] + 1)
                .min(prev[j + 1] + 1)
                .min(prev[j] + cost);
        }
        prev.copy_from_slice(curr);
    }

    prev[v2.len()]
}

#[cfg(test)]
fn is_typo_match(target: &str, query: &str) -> bool {
    let t_lower = target.to_lowercase();
    let q_lower = query.to_lowercase();
    let q_len = q_lower.chars().count();
    let mut scratch = SearchScratch::default();
    is_typo_match_lower(&t_lower, &q_lower, q_len, &mut scratch)
}

fn levenshtein_chars(v1: &[char], v2: &[char], prev: &mut [usize], curr: &mut [usize]) -> usize {
    for (j, slot) in prev.iter_mut().enumerate() {
        *slot = j;
    }

    for (i, &c1) in v1.iter().enumerate() {
        curr[0] = i + 1;
        for (j, &c2) in v2.iter().enumerate() {
            let cost = if c1 == c2 { 0 } else { 1 };
            curr[j + 1] = (curr[j] + 1)
                .min(prev[j + 1] + 1)
                .min(prev[j] + cost);
        }
        prev.copy_from_slice(curr);
    }

    prev[v2.len()]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::query_parser::parse_query;

    #[test]
    fn test_typo_match() {
        assert!(is_typo_match("Helium Browser", "heliu"));
        assert!(is_typo_match("Chrome", "chorme"));
        assert!(is_typo_match("Discord", "disord"));
        assert!(!is_typo_match("Chrome", "abc"));
    }

    #[test]
    fn test_parse_query() {
        let q = parse_query(".pdf report");
        assert_eq!(q.extension_filter, Some("pdf".to_string()));
        assert_eq!(q.terms, vec!["report".to_string()]);
    }

    #[test]
    fn test_acronym_match() {
        assert!(is_acronym_match("Visual Studio Code", "vsc"));
        assert!(is_acronym_match("Google Chrome", "gc"));
        assert!(!is_acronym_match("Visual Studio Code", "xyz"));
    }

    #[test]
    fn test_camel_case_match() {
        assert!(is_camel_case_match("UserAccountManager", "uam"));
        assert!(is_camel_case_match("SearchEngineResult", "ser"));
    }

    #[test]
    fn test_fuzzy_match() {
        let mut scratch = SearchScratch::default();
        assert!(compute_fuzzy_match("Helium Browser", "hlmbr", &mut scratch).is_some());
        assert!(compute_fuzzy_match("Visual Studio Code", "vscde", &mut scratch).is_some());
        assert!(compute_fuzzy_match("Notepad", "xyz", &mut scratch).is_none());
    }

    #[test]
    fn test_exact_match_aadhar() {
        let file = FileMetadata {
            id: None,
            name: "Aadhar".to_string(),
            extension: String::new(),
            parent_folder: "C:\\Users\\test\\Documents".to_string(),
            full_path: "C:\\Users\\test\\Documents\\Aadhar".to_string(),
            modified_date: 0,
            size: 0,
            file_type: FileType::Folder,
        };
        let q = parse_query("aadhar");
        let res = match_file(&file, &q).unwrap();
        assert_eq!(res.match_type, "Exact");
        assert_eq!(res.score, 1.0);
    }

    #[test]
    fn test_aadhar_variations() {
        let file = FileMetadata {
            id: None,
            name: "Aadhar_Card_2025.pdf".to_string(),
            extension: "pdf".to_string(),
            parent_folder: "C:\\Users\\test\\Documents".to_string(),
            full_path: "C:\\Users\\test\\Documents\\Aadhar_Card_2025.pdf".to_string(),
            modified_date: 0,
            size: 1024,
            file_type: FileType::File,
        };
        assert!(match_file(&file, &parse_query("aadhar")).is_some());
        assert!(match_file(&file, &parse_query("adhr")).is_some());
        assert!(match_file(&file, &parse_query(".pdf aadhar")).is_some());
    }

    #[test]
    fn test_semantic_category_match() {
        let img = FileMetadata {
            id: None,
            name: "vacation.png".to_string(),
            extension: "png".to_string(),
            parent_folder: "C:\\Pictures".to_string(),
            full_path: "C:\\Pictures\\vacation.png".to_string(),
            modified_date: 0,
            size: 2048,
            file_type: FileType::File,
        };
        let res = match_file(&img, &parse_query("images")).unwrap();
        assert_eq!(res.match_type, "SemanticCategory");
    }

    #[test]
    fn test_path_multi_term_match() {
        let file = FileMetadata {
            id: None,
            name: "Cargo.toml".to_string(),
            extension: "toml".to_string(),
            parent_folder: "C:\\Antigravity_projects\\kelp".to_string(),
            full_path: "C:\\Antigravity_projects\\kelp\\Cargo.toml".to_string(),
            modified_date: 0,
            size: 512,
            file_type: FileType::File,
        };
        let res = match_file(&file, &parse_query("kelp cargo")).unwrap();
        assert_eq!(res.match_type, "Path");
    }
}
