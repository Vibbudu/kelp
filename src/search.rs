use crate::models::{FileMetadata, FileType, SearchQuery, SearchResult};

/// Matches a single file against the search query, returning a `SearchResult` if it matches.
pub fn match_file(file: &FileMetadata, query: &SearchQuery) -> Option<SearchResult> {
    // 1. Check extension filter if present
    if let Some(ref ext_filter) = query.extension_filter {
        if !file.extension.eq_ignore_ascii_case(ext_filter) {
            return None;
        }
        // If query was ONLY the extension (e.g. ".pdf"), match with perfect score
        if query.terms.is_empty() {
            return Some(SearchResult {
                metadata: file.clone(),
                score: 1.0,
                match_type: "Extension".to_string(),
                icon_base64: None,
            });
        }
    }

    // 1b. Check semantic category filter if present (e.g. "image", "pdf", "music", "excel")
    if let Some(ref semantic_exts) = query.semantic_extensions {
        let matches_cat = semantic_exts
            .iter()
            .any(|ext| ext.eq_ignore_ascii_case(&file.extension));
        if query.terms.is_empty() {
            if matches_cat {
                return Some(SearchResult {
                    metadata: file.clone(),
                    score: 0.95,
                    match_type: "SemanticCategory".to_string(),
                    icon_base64: None,
                });
            }
            // Still allow apps, shortcuts, and folders whose names match the word directly
            // (e.g. "word" -> Microsoft Word, "code" -> Visual Studio Code, "music" -> Music folder)
            if matches!(
                file.file_type,
                FileType::Application | FileType::Shortcut | FileType::Folder
            ) && !query.raw.is_empty()
            {
                return match_name(file, &query.raw);
            }
            return None;
        } else if !matches_cat {
            return None;
        }
    }

    // If query has no terms (but had filter that passed), we already returned.
    // If query is empty altogether, no match.
    if query.terms.is_empty() && query.extension_filter.is_none() && query.semantic_extensions.is_none() {
        return None;
    }

    // Join remaining terms to search within the file name
    let search_term = &query.term_string;
    if search_term.is_empty() {
        return None;
    }

    match_name(file, search_term)
}

fn match_name(file: &FileMetadata, search_term: &str) -> Option<SearchResult> {
    // Perform matching algorithms in order of precedence:
    // 1. Exact Match (Score: 1.0)
    // 2. Prefix Match (Score: 0.8 - 0.9)
    // 3. Acronym Match (Score: 0.75)
    // 4. Camel Case Match (Score: 0.65)
    // 5. Contains Match (Score: 0.5 - 0.6)
    // 6. Fuzzy Match (Score: 0.3 - 0.49)
    // 7. Typo Match (Score: 0.2)

    let name = &file.name;
    let name_without_ext = match file.name.rfind('.') {
        Some(dot_idx) if dot_idx > 0 => &file.name[..dot_idx],
        _ => name.as_str(),
    };
    let has_distinct_stem = name_without_ext.len() != name.len();

    if is_exact_match(name, search_term)
        || (has_distinct_stem && is_exact_match(name_without_ext, search_term))
    {
        return Some(SearchResult {
            metadata: file.clone(),
            score: 1.0,
            match_type: "Exact".to_string(),
            icon_base64: None,
        });
    }

    let stem_prefix = has_distinct_stem && is_prefix_match(name_without_ext, search_term);
    let full_prefix = stem_prefix || is_prefix_match(name, search_term);
    if full_prefix {
        let len = if stem_prefix {
            name_without_ext.len()
        } else {
            name.len()
        };
        let ratio = if len > 0 { search_term.len() as f64 / len as f64 } else { 1.0 };
        let score = 0.80 + 0.09 * ratio.min(1.0);
        return Some(SearchResult {
            metadata: file.clone(),
            score,
            match_type: "Prefix".to_string(),
            icon_base64: None,
        });
    }

    if is_acronym_match(name, search_term)
        || (has_distinct_stem && is_acronym_match(name_without_ext, search_term))
    {
        return Some(SearchResult {
            metadata: file.clone(),
            score: 0.75,
            match_type: "Acronym".to_string(),
            icon_base64: None,
        });
    }

    let stem_contains = has_distinct_stem && is_contains_match(name_without_ext, search_term);
    let full_contains = stem_contains || is_contains_match(name, search_term);
    if full_contains {
        let len = if stem_contains {
            name_without_ext.len()
        } else {
            name.len()
        };
        let ratio = if len > 0 { search_term.len() as f64 / len as f64 } else { 1.0 };
        let score = 0.50 + 0.09 * ratio.min(1.0);
        return Some(SearchResult {
            metadata: file.clone(),
            score,
            match_type: "Contains".to_string(),
            icon_base64: None,
        });
    }

    if let Some(fuzzy_score) = compute_fuzzy_match(name_without_ext, search_term) {
        let score = 0.30 + 0.19 * (fuzzy_score / 0.90).min(1.0);
        return Some(SearchResult {
            metadata: file.clone(),
            score,
            match_type: "Fuzzy".to_string(),
            icon_base64: None,
        });
    }

    if has_distinct_stem {
        if let Some(fuzzy_score) = compute_fuzzy_match(name, search_term) {
            let score = 0.30 + 0.19 * (fuzzy_score / 0.90).min(1.0);
            return Some(SearchResult {
                metadata: file.clone(),
                score,
                match_type: "Fuzzy".to_string(),
                icon_base64: None,
            });
        }
    }

    if is_typo_match(name_without_ext, search_term)
        || (has_distinct_stem && is_typo_match(name, search_term))
    {
        return Some(SearchResult {
            metadata: file.clone(),
            score: 0.20,
            match_type: "Typo".to_string(),
            icon_base64: None,
        });
    }

    None
}

// ==========================================
// MATCHING ALGORITHM IMPLEMENTATIONS
// ==========================================

/// Exact Match: The query matches the file name exactly (case-insensitive).
fn is_exact_match(target: &str, query: &str) -> bool {
    if target.is_ascii() && query.is_ascii() {
        if target.len() != query.len() {
            return false;
        }
        return target.eq_ignore_ascii_case(query);
    }
    target.to_lowercase() == query.to_lowercase()
}

/// Prefix Match: The file name starts with the query string (case-insensitive).
fn is_prefix_match(target: &str, query: &str) -> bool {
    if query.is_empty() {
        return true;
    }
    if target.is_ascii() && query.is_ascii() {
        if query.len() > target.len() {
            return false;
        }
        return target.as_bytes()[..query.len()].eq_ignore_ascii_case(query.as_bytes());
    }
    target.to_lowercase().starts_with(&query.to_lowercase())
}

/// Contains Match: The file name contains the query as a substring (case-insensitive).
fn is_contains_match(target: &str, query: &str) -> bool {
    if query.is_empty() {
        return true;
    }
    if target.is_ascii() && query.is_ascii() {
        if query.len() > target.len() {
            return false;
        }
        return target
            .as_bytes()
            .windows(query.len())
            .any(|w| w.eq_ignore_ascii_case(query.as_bytes()));
    }
    let target_lower = target.to_lowercase();
    let query_lower = query.to_lowercase();
    target_lower.contains(&query_lower)
}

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

/// Fuzzy Match: Alignment algorithm matching characters in sequence with gaps.
/// Computes score based on matching positions, word boundaries, and gap penalties in O(q * t).
fn compute_fuzzy_match(target: &str, query: &str) -> Option<f64> {
    if query.is_empty() || target.is_empty() {
        return None;
    }

    // 1. Collision-free 36-bit ASCII alphanumeric pre-filter
    let mut q_mask: u64 = 0;
    for b in query.bytes() {
        if let Some(bit) = alnum_bit(b) {
            q_mask |= bit;
        }
    }
    let mut t_mask: u64 = 0;
    for b in target.bytes() {
        if let Some(bit) = alnum_bit(b) {
            t_mask |= bit;
        }
    }
    if (q_mask & t_mask) != q_mask {
        return None;
    }

    let target_chars: Vec<char> = target.chars().collect();
    let query_chars: Vec<char> = query.chars().collect();

    let q_len = query_chars.len();
    let t_len = target_chars.len();
    if q_len > t_len {
        return None;
    }

    // Quick verification that all query characters exist in target sequentially
    let mut t_idx = 0;
    let mut q_idx = 0;
    while q_idx < q_len && t_idx < t_len {
        if query_chars[q_idx].to_ascii_lowercase() == target_chars[t_idx].to_ascii_lowercase() {
            q_idx += 1;
        }
        t_idx += 1;
    }
    if q_idx != q_len {
        return None;
    }

    // Precompute boundary bonus for each target position
    let mut boundary_bonus = vec![0.0f64; t_len];
    for j in 0..t_len {
        if j == 0 {
            boundary_bonus[j] = 10.0;
        } else {
            let prev = target_chars[j - 1];
            if is_word_delimiter(prev) {
                boundary_bonus[j] = 10.0;
            } else if prev.is_lowercase() && target_chars[j].is_uppercase() {
                boundary_bonus[j] = 8.0;
            }
        }
    }

    // Two rolling rows instead of full q_len * t_len matrix, O(q * t) time
    let mut prev_row = vec![f64::MIN; t_len];
    let mut curr_row = vec![f64::MIN; t_len];

    let q0_lower = query_chars[0].to_ascii_lowercase();
    for j in 0..t_len {
        if q0_lower == target_chars[j].to_ascii_lowercase() {
            let mut score = 5.0 + boundary_bonus[j] - (j as f64) * 0.5;
            if query_chars[0] == target_chars[j] {
                score += 2.0;
            }
            prev_row[j] = score;
        }
    }

    for i in 1..q_len {
        curr_row.fill(f64::MIN);
        let q_char = query_chars[i];
        let q_lower = q_char.to_ascii_lowercase();
        // Tracks max_{k <= j-2} (prev_row[k] + k) so gapped transition is O(1)
        let mut best_gapped = f64::MIN;

        for j in 1..t_len {
            if j >= 2 {
                let candidate_k = prev_row[j - 2];
                if candidate_k > f64::MIN {
                    let val = candidate_k + (j - 2) as f64;
                    if val > best_gapped {
                        best_gapped = val;
                    }
                }
            }

            if q_lower == target_chars[j].to_ascii_lowercase() {
                let mut best_prev = f64::MIN;

                // Consecutive match (k == j - 1)
                let consec = prev_row[j - 1];
                if consec > f64::MIN {
                    best_prev = consec + 15.0;
                }

                // Gapped match (k <= j - 2): prev_row[k] - (j - k - 1) == (prev_row[k] + k) - (j - 1)
                if best_gapped > f64::MIN {
                    let gapped_score = best_gapped - (j - 1) as f64;
                    if gapped_score > best_prev {
                        best_prev = gapped_score;
                    }
                }

                if best_prev > f64::MIN {
                    let mut score = best_prev + 5.0 + boundary_bonus[j];
                    if q_char == target_chars[j] {
                        score += 2.0;
                    }
                    curr_row[j] = score;
                }
            }
        }
        std::mem::swap(&mut prev_row, &mut curr_row);
    }

    let mut max_raw_score = f64::MIN;
    for &val in &prev_row {
        if val > max_raw_score {
            max_raw_score = val;
        }
    }

    if max_raw_score <= f64::MIN {
        return None;
    }

    // Apply target length penalty
    max_raw_score -= (t_len as f64) * 0.05;

    // Normalize score. Maximum potential score is around (q_len * 32.0)
    let max_possible = (q_len as f64) * 32.0;
    let normalized = (max_raw_score / max_possible).clamp(0.01, 0.90);

    Some(normalized)
}

/// Typo Match: Checks if any word in the target filename matches the query
/// with a Levenshtein distance of <= 1 (query length 3-5) or <= 2 (query length > 5).
fn is_typo_match(target: &str, query: &str) -> bool {
    let q_chars: Vec<char> = query.to_lowercase().chars().collect();
    let q_len = q_chars.len();
    if q_len < 3 {
        return false;
    }

    let max_distance = if q_len <= 5 { 1 } else { 2 };
    let mut prev = vec![0usize; q_len + 1];
    let mut curr = vec![0usize; q_len + 1];

    let words = target.split(|c: char| is_word_delimiter(c));
    for word in words {
        let w_len = word.chars().count();
        if w_len >= q_len.saturating_sub(max_distance) && w_len <= q_len + max_distance {
            let w_chars: Vec<char> = word.to_lowercase().chars().collect();
            let dist = levenshtein_chars(&w_chars, &q_chars, &mut prev, &mut curr);
            if dist <= max_distance {
                return true;
            }
        }
    }

    false
}

/// Reusable-buffer Levenshtein distance over character slices.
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
        assert!(is_typo_match("Chrome", "chorme")); // Transposed (dist 2, len 6 -> matches)
        assert!(is_typo_match("Discord", "disord")); // Missing letter (dist 1, len 6 -> matches)
        assert!(!is_typo_match("Chrome", "abc"));
    }

    #[test]
    fn test_parse_query() {
        let q = parse_query(".pdf report");
        assert_eq!(q.extension_filter, Some("pdf".to_string()));
        assert_eq!(q.terms, vec!["report".to_string()]);

        let q2 = parse_query("vsc");
        assert_eq!(q2.extension_filter, None);
        assert_eq!(q2.terms, vec!["vsc".to_string()]);

        let q3 = parse_query(".pdf");
        assert_eq!(q3.extension_filter, Some("pdf".to_string()));
        assert!(q3.terms.is_empty());
    }

    #[test]
    fn test_acronym_match() {
        assert!(is_acronym_match("Visual Studio Code", "vsc"));
        assert!(is_acronym_match("GitHub Desktop", "ghd"));
        assert!(!is_acronym_match("Visual Studio Code", "vsd"));
    }

    #[test]
    fn test_camel_case_match() {
        assert!(is_camel_case_match("HeliumBrowser", "hb"));
        assert!(is_camel_case_match("Helium Browser", "hb"));
        assert!(!is_camel_case_match("HeliumBrowser", "hr"));
    }

    #[test]
    fn test_fuzzy_match() {
        let score1 = compute_fuzzy_match("Helium Browser", "hlbr");
        assert!(score1.is_some());
        
        let score2 = compute_fuzzy_match("Discord", "dsc");
        assert!(score2.is_some());

        let score3 = compute_fuzzy_match("Google Chrome", "chr");
        assert!(score3.is_some());

        // Better alignment should score higher
        let score_consec = compute_fuzzy_match("Chrome", "chr").unwrap();
        let score_scatter = compute_fuzzy_match("Camera Hotrod", "chr").unwrap();
        assert!(score_consec > score_scatter);
    }

    fn mock_file(name: &str) -> FileMetadata {
        FileMetadata {
            id: None,
            name: name.to_string(),
            extension: String::new(),
            parent_folder: String::new(),
            full_path: format!("C:\\{}", name),
            modified_date: 0,
            size: 0,
            file_type: crate::models::FileType::Folder,
        }
    }

    #[test]
    fn test_exact_match_aadhar() {
        let file = mock_file("Aadhar");
        let query = parse_query("aadhar");
        let res = match_file(&file, &query);
        assert!(res.is_some());
        let res_val = res.unwrap();
        assert_eq!(res_val.match_type, "Exact");
        assert_eq!(res_val.score, 1.0);
    }

    #[test]
    fn test_aadhar_variations() {
        let folder = mock_file("Aadhar");
        let queries = vec!["aadhar", "aad", "adhr", "AADHAR", "Aadhar"];
        for q_str in queries {
            let query = parse_query(q_str);
            let res = match_file(&folder, &query);
            assert!(
                res.is_some(),
                "Query '{}' should match the folder 'Aadhar'",
                q_str
            );
        }
    }

    #[test]
    fn test_semantic_category_match() {
        let img_file = FileMetadata {
            id: None,
            name: "vacation.png".to_string(),
            extension: "png".to_string(),
            parent_folder: "C:\\Photos".to_string(),
            full_path: "C:\\Photos\\vacation.png".to_string(),
            modified_date: 0,
            size: 1024,
            file_type: crate::models::FileType::File,
        };

        let pdf_file = FileMetadata {
            id: None,
            name: "tax_return.pdf".to_string(),
            extension: "pdf".to_string(),
            parent_folder: "C:\\Docs".to_string(),
            full_path: "C:\\Docs\\tax_return.pdf".to_string(),
            modified_date: 0,
            size: 2048,
            file_type: crate::models::FileType::File,
        };

        // Query "images" should match img_file and not pdf_file
        let q_img = parse_query("images");
        assert!(match_file(&img_file, &q_img).is_some());
        assert!(match_file(&pdf_file, &q_img).is_none());

        // Query "pdf" should match pdf_file
        let q_pdf = parse_query("pdf");
        assert!(match_file(&pdf_file, &q_pdf).is_some());
        assert!(match_file(&img_file, &q_pdf).is_none());

        // Compound query "tax pdf" should match tax_return.pdf
        let q_compound = parse_query("tax pdf");
        assert!(match_file(&pdf_file, &q_compound).is_some());
    }
}
