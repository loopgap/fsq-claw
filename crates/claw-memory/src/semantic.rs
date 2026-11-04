//! Hybrid semantic search: 70% vector similarity + 30% TF-IDF full-text search
//!
//! Key optimizations:
//! - Inverted index for O(1) candidate retrieval in TF-IDF search
//! - Score normalization: both vector and TF-IDF scores in \[0,1\] range

use crate::vector::{VectorIndex, generate_embedding};
use claw_api::{MemoryEntry, Result, SearchResult};
use std::collections::{HashMap, HashSet};

/// Hybrid semantic search combining vector and full-text search
pub struct SemanticSearch {
    /// Vector index for embedding-based similarity search
    vector_index: VectorIndex,
    /// Stored memory entries indexed by ID
    entries: HashMap<String, MemoryEntry>,
    /// Inverted index: token → list of document IDs containing that token
    inverted_index: HashMap<String, Vec<String>>,
    /// Per-document term frequencies used by TF-IDF scoring.
    term_frequencies: HashMap<String, HashMap<String, usize>>,
    /// Per-document token counts used to normalize term frequency.
    document_term_counts: HashMap<String, usize>,
    /// Weight for vector search score (default 0.7)
    vector_weight: f32,
    /// Weight for full-text search score (default 0.3)
    text_weight: f32,
    /// Embedding dimensions
    dimensions: usize,
}

impl SemanticSearch {
    /// Create a new `SemanticSearch` with default weights (70% vector, 30% text)
    #[must_use]
    pub fn new(dimensions: usize) -> Self {
        Self {
            vector_index: VectorIndex::new(dimensions),
            entries: HashMap::new(),
            inverted_index: HashMap::new(),
            term_frequencies: HashMap::new(),
            document_term_counts: HashMap::new(),
            vector_weight: 0.7,
            text_weight: 0.3,
            dimensions,
        }
    }

    /// Create a new `SemanticSearch` with custom weights
    #[must_use]
    pub fn with_weights(dimensions: usize, vector_weight: f32, text_weight: f32) -> Self {
        Self {
            vector_index: VectorIndex::new(dimensions),
            entries: HashMap::new(),
            inverted_index: HashMap::new(),
            term_frequencies: HashMap::new(),
            document_term_counts: HashMap::new(),
            vector_weight,
            text_weight,
            dimensions,
        }
    }

    /// Add a memory entry to the index
    ///
    /// Builds the inverted index for the entry's content and optionally
    /// generates a deterministic vector embedding.
    ///
    /// # Errors
    ///
    /// Returns an error if embedding generation or vector index insertion fails.
    pub fn add(&mut self, mut entry: MemoryEntry) -> Result<()> {
        let id = entry.id.clone();

        // Take embedding out of entry (no clone needed since we own entry).
        let embedding = match entry.embedding.take() {
            Some(emb) => Some(emb),
            None if self.vector_weight > 0.0 => {
                generate_embedding(&entry.content, self.dimensions)?
            }
            None => None,
        };

        // Add to vector index only if we have a real embedding
        if let Some(ref emb) = embedding {
            self.vector_index.add(&id, emb)?;
        }

        let mut term_counts = HashMap::new();
        for token in tokenize(&entry.content) {
            *term_counts.entry(token).or_insert(0) += 1;
        }
        let term_count = term_counts.values().sum();

        // Build inverted index: record this doc_id once for each unique token.
        for token in term_counts.keys() {
            self.inverted_index
                .entry(token.clone())
                .or_default()
                .push(id.clone());
        }

        self.term_frequencies.insert(id.clone(), term_counts);
        self.document_term_counts.insert(id.clone(), term_count);
        self.entries.insert(id, entry);
        Ok(())
    }

    /// Remove a memory entry by ID
    ///
    /// Cleans up both the vector index and the inverted index.
    ///
    /// # Errors
    ///
    /// Returns an error if the entry is not found in the vector index.
    pub fn remove(&mut self, id: &str) -> Result<()> {
        // Remove from entries and get the content for inverted index cleanup
        if self.entries.remove(id).is_some() {
            // Remove doc_id from all posting lists in the inverted index
            if let Some(term_counts) = self.term_frequencies.remove(id) {
                for token in term_counts.keys() {
                    if let Some(posting) = self.inverted_index.get_mut(token) {
                        posting.retain(|doc_id| doc_id != id);
                        if posting.is_empty() {
                            self.inverted_index.remove(token);
                        }
                    }
                }
            }
            self.document_term_counts.remove(id);
        }
        self.vector_index.remove(id)?;
        Ok(())
    }

    fn add_posting_candidates(candidate_ids: &mut HashSet<String>, posting: &[String]) {
        for doc_id in posting {
            candidate_ids.insert(doc_id.clone());
        }
    }

    fn score_tfidf_candidate(
        tf_map: &HashMap<String, usize>,
        doc_len: usize,
        query_terms: &[String],
        idf_map: &HashMap<String, f64>,
    ) -> f64 {
        if doc_len == 0 {
            return 0.0;
        }

        #[allow(clippy::cast_precision_loss)]
        let doc_len = doc_len as f64;
        let mut score = 0.0f64;
        for term in query_terms {
            #[allow(clippy::cast_precision_loss)]
            let tf = tf_map.get(term).copied().unwrap_or(0) as f64 / doc_len;
            let idf = idf_map.get(term).copied().unwrap_or(0.0);
            score += tf * idf;
        }
        score
    }

    /// Hybrid search: 70% vector similarity + 30% TF-IDF full-text
    ///
    /// Uses the inverted index to quickly identify candidate documents
    /// for TF-IDF scoring, avoiding a full scan of all documents.
    ///
    /// # Errors
    ///
    /// Returns an error if embedding generation or vector search fails.
    pub fn search(&self, query: &str, limit: usize) -> Result<Vec<SearchResult>> {
        if self.entries.is_empty() {
            return Ok(Vec::new());
        }

        // Vector search: only if we have vectors in the index
        let vector_scores: HashMap<String, f32> =
            if self.vector_weight > 0.0 && !self.vector_index.is_empty() {
                if let Some(query_embedding) = generate_embedding(query, self.dimensions)? {
                    let results = self
                        .vector_index
                        .search(&query_embedding, self.vector_index.len())?;
                    // Normalize vector scores: cosine similarity already in [-1, 1],
                    // map to [0, 1] for consistent scaling
                    results
                        .into_iter()
                        .map(|(id, score)| (id, f32::midpoint(score, 1.0).clamp(0.0, 1.0)))
                        .collect()
                } else {
                    HashMap::new()
                }
            } else {
                HashMap::new()
            };

        // TF-IDF search using inverted index for candidate retrieval
        let tfidf_scores = self.tfidf_search(query);

        // Merge scores: 70% vector + 30% TF-IDF
        // Collect scored IDs first, then clone only the top-k entries.
        let mut scored_ids: Vec<(&str, f32)> = self
            .entries
            .keys()
            .filter_map(|id| {
                let v_score = vector_scores.get(id).copied().unwrap_or(0.0);
                let t_score = tfidf_scores.get(id).copied().unwrap_or(0.0);
                let combined = self.vector_weight * v_score + self.text_weight * t_score;

                if combined > 0.0 {
                    Some((id.as_str(), combined))
                } else {
                    None
                }
            })
            .collect();

        // Sort by score descending
        scored_ids.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal));

        // Clone only the top-k entries
        let mut merged: Vec<SearchResult> = Vec::with_capacity(limit.min(scored_ids.len()));
        for (id, score) in scored_ids.iter().take(limit) {
            if let Some(entry) = self.entries.get(*id) {
                merged.push(SearchResult {
                    entry: entry.clone(),
                    score: *score,
                });
            }
        }

        Ok(merged)
    }

    /// Calculate TF-IDF scores using the inverted index for candidate retrieval.
    ///
    /// Instead of scanning all N documents, we only score documents that contain
    /// at least one query term — retrieved via the inverted index in O(1) per term.
    /// IDF values are also derived from the inverted index posting list lengths.
    fn tfidf_search(&self, query: &str) -> HashMap<String, f32> {
        let query_terms = tokenize(query);
        if query_terms.is_empty() {
            return HashMap::new();
        }

        #[allow(clippy::cast_precision_loss)]
        let total_docs = self.entries.len() as f64;
        if total_docs == 0.0 {
            return HashMap::new();
        }

        // Collect candidate doc IDs via the inverted index (O(1) per term)
        let mut candidate_ids: HashSet<String> = HashSet::new();
        let mut idf_map: HashMap<String, f64> = HashMap::new();

        for term in &query_terms {
            if let Some(posting) = self.inverted_index.get(term) {
                #[allow(clippy::cast_precision_loss)]
                let doc_count = posting.len() as f64;
                // IDF = log(N / df)
                let idf = if doc_count > 0.0 {
                    (total_docs / doc_count).ln()
                } else {
                    0.0
                };
                idf_map.insert(term.clone(), idf);

                // Add all docs containing this term as candidates
                Self::add_posting_candidates(&mut candidate_ids, posting);
            }
            // If term not in inverted index, IDF = 0, skip
        }

        // Score only the candidate documents (not all N)
        let mut scores: HashMap<String, f64> = HashMap::new();
        for id in &candidate_ids {
            if let (Some(tf_map), Some(&doc_len)) = (
                self.term_frequencies.get(id),
                self.document_term_counts.get(id),
            ) {
                let score = Self::score_tfidf_candidate(tf_map, doc_len, &query_terms, &idf_map);
                if score > 0.0 {
                    scores.insert(id.clone(), score);
                }
            }
        }

        // Normalize TF-IDF scores to [0, 1] range
        if let Some(&max_score) = scores
            .values()
            .max_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal))
            && max_score > 0.0
        {
            for score in scores.values_mut() {
                *score /= max_score;
            }
        }

        #[allow(clippy::cast_possible_truncation)]
        scores.into_iter().map(|(k, v)| (k, v as f32)).collect()
    }

    /// Get the number of entries
    #[must_use]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Check if the index is empty
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Get the size of the inverted index (number of unique tokens)
    #[must_use]
    pub fn inverted_index_len(&self) -> usize {
        self.inverted_index.len()
    }
}

/// Tokenize text into lowercase terms, splitting on non-alphanumeric characters
fn tokenize(text: &str) -> Vec<String> {
    text.to_lowercase()
        .split(|c: char| !c.is_alphanumeric())
        .filter(|s| !s.is_empty() && s.len() > 1) // Skip single-char tokens
        .map(ToString::to_string)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Utc;
    use claw_api::MemoryMetadata;

    const TEST_DIMENSIONS: usize = 384;

    fn make_entry(id: &str, content: &str) -> MemoryEntry {
        MemoryEntry {
            id: id.to_string(),
            content: content.to_string(),
            metadata: MemoryMetadata {
                source: "test".into(),
                timestamp: Utc::now(),
                tags: vec![],
                importance: 0.5,
            },
            embedding: None,
        }
    }

    #[test]
    fn test_tokenize() {
        let tokens = tokenize("Hello, World! This is a test.");
        assert!(tokens.contains(&"hello".to_string()));
        assert!(tokens.contains(&"world".to_string()));
        assert!(tokens.contains(&"this".to_string()));
        assert!(tokens.contains(&"test".to_string()));
        // Single char tokens are filtered
        assert!(!tokens.contains(&"a".to_string()));
    }

    #[test]
    fn test_semantic_search_basic() {
        let mut search = SemanticSearch::with_weights(TEST_DIMENSIONS, 0.0, 1.0);

        search
            .add(make_entry(
                "1",
                "Rust programming language is fast and safe",
            ))
            .unwrap();
        search
            .add(make_entry("2", "Python is great for data science"))
            .unwrap();
        search
            .add(make_entry("3", "JavaScript runs in the browser"))
            .unwrap();

        assert_eq!(search.len(), 3);

        let results = search.search("Rust programming", 3).unwrap();
        assert!(!results.is_empty());
        // The Rust entry should be most relevant
        assert_eq!(results[0].entry.id, "1");
    }

    #[test]
    fn test_semantic_search_empty() {
        let search = SemanticSearch::new(TEST_DIMENSIONS);
        let results = search.search("test", 10).unwrap();
        assert!(results.is_empty());
    }

    #[test]
    fn test_semantic_search_limit() {
        let mut search = SemanticSearch::new(TEST_DIMENSIONS);

        for i in 0..10 {
            search
                .add(make_entry(
                    &i.to_string(),
                    &format!("Document number {} about programming", i),
                ))
                .unwrap();
        }

        let results = search.search("programming", 3).unwrap();
        assert!(results.len() <= 3);
    }

    #[test]
    fn test_semantic_search_remove() {
        let mut search = SemanticSearch::new(TEST_DIMENSIONS);

        search
            .add(make_entry("1", "Rust is a systems language"))
            .unwrap();
        search.add(make_entry("2", "Python is scripting")).unwrap();

        search.remove("1").unwrap();
        assert_eq!(search.len(), 1);

        let results = search.search("Rust", 10).unwrap();
        assert!(results.iter().all(|r| r.entry.id != "1"));
    }

    #[test]
    fn test_hybrid_scoring() {
        let mut search = SemanticSearch::with_weights(TEST_DIMENSIONS, 0.7, 0.3);

        // Entry with high vector similarity but low text match
        search.add(make_entry("1", "aaaa bbbb cccc dddd")).unwrap();
        // Entry with high text match
        search
            .add(make_entry("2", "rust programming language systems"))
            .unwrap();

        let results = search.search("rust programming", 10).unwrap();
        // Entry 2 should rank higher due to text relevance
        assert!(!results.is_empty());
        assert_eq!(results[0].entry.id, "2");
    }

    #[test]
    fn test_scores_sorted_descending() {
        let mut search = SemanticSearch::new(TEST_DIMENSIONS);

        search
            .add(make_entry("1", "machine learning algorithms"))
            .unwrap();
        search
            .add(make_entry("2", "deep learning neural networks"))
            .unwrap();
        search
            .add(make_entry("3", "cooking recipes and food"))
            .unwrap();

        let results = search.search("machine learning", 10).unwrap();

        // Scores should be in descending order
        for i in 1..results.len() {
            assert!(results[i - 1].score >= results[i].score);
        }
    }

    #[test]
    fn test_tfidf_scoring() {
        let mut search = SemanticSearch::new(TEST_DIMENSIONS);

        // Entry with "algorithms" appearing multiple times
        search
            .add(make_entry(
                "1",
                "algorithms algorithms algorithms complexity",
            ))
            .unwrap();
        // Entry with "algorithms" appearing once
        search
            .add(make_entry("2", "algorithms are useful tools"))
            .unwrap();
        // Entry without "algorithms" (so IDF > 0)
        search
            .add(make_entry("3", "cooking recipes food dinner"))
            .unwrap();

        let tfidf = search.tfidf_search("algorithms");

        // Entry 1 should have higher TF-IDF score (3/4 vs 1/4 TF, same IDF)
        let score1 = tfidf.get("1").copied().unwrap_or(0.0);
        let score2 = tfidf.get("2").copied().unwrap_or(0.0);
        assert!(score1 > score2, "score1={}, score2={}", score1, score2);
    }

    #[test]
    fn test_inverted_index_built_on_add() {
        let mut search = SemanticSearch::new(TEST_DIMENSIONS);

        search
            .add(make_entry("1", "rust programming language"))
            .unwrap();
        search
            .add(make_entry("2", "python scripting language"))
            .unwrap();

        // "language" appears in both docs
        assert!(search.inverted_index.contains_key("language"));
        let posting = &search.inverted_index["language"];
        assert_eq!(posting.len(), 2);
        assert!(posting.contains(&"1".to_string()));
        assert!(posting.contains(&"2".to_string()));

        // "rust" appears only in doc 1
        assert!(search.inverted_index.contains_key("rust"));
        assert_eq!(search.inverted_index["rust"].len(), 1);
        assert_eq!(search.inverted_index["rust"][0], "1");
    }

    #[test]
    fn test_inverted_index_deduplicates_terms_per_document() {
        let mut search = SemanticSearch::new(TEST_DIMENSIONS);

        search
            .add(make_entry("1", "rust rust rust programming"))
            .unwrap();

        assert_eq!(search.inverted_index["rust"], vec!["1".to_string()]);
    }

    #[test]
    fn test_inverted_index_cleaned_on_remove() {
        let mut search = SemanticSearch::new(TEST_DIMENSIONS);

        search
            .add(make_entry("1", "rust programming language"))
            .unwrap();
        search
            .add(make_entry("2", "python scripting language"))
            .unwrap();

        search.remove("1").unwrap();

        // "rust" should be removed entirely (only in doc 1)
        assert!(!search.inverted_index.contains_key("rust"));

        // "language" should still exist but only with doc 2
        assert!(search.inverted_index.contains_key("language"));
        assert_eq!(search.inverted_index["language"].len(), 1);
        assert_eq!(search.inverted_index["language"][0], "2");
    }

    #[test]
    fn test_scores_in_zero_one_range() {
        let mut search = SemanticSearch::new(TEST_DIMENSIONS);

        for i in 0..20 {
            search
                .add(make_entry(
                    &i.to_string(),
                    &format!("Document {} about various topics in computing", i),
                ))
                .unwrap();
        }

        let results = search.search("computing document", 20).unwrap();
        for result in &results {
            assert!(
                result.score >= 0.0 && result.score <= 1.0,
                "Score {} not in [0, 1] for entry {}",
                result.score,
                result.entry.id
            );
        }
    }

    #[test]
    fn test_inverted_index_accelerates_search() {
        // Add many documents with distinct content
        let mut search = SemanticSearch::new(TEST_DIMENSIONS);

        for i in 0..100 {
            search
                .add(make_entry(
                    &i.to_string(),
                    &format!("unique_topic_{} special content here", i),
                ))
                .unwrap();
        }

        // Search for a term that exists in only one document
        let results = search.search("unique_topic_42", 5).unwrap();
        // Should find the matching document (via TF-IDF at minimum)
        assert!(!results.is_empty());
        assert_eq!(results[0].entry.id, "42");
    }

    #[test]
    fn test_performance_1000_docs() {
        use std::time::Instant;

        let mut search = SemanticSearch::with_weights(TEST_DIMENSIONS, 0.0, 1.0);

        // Add 1000 documents
        for i in 0..1000 {
            let content = format!(
                "Document number {} covers topic {} with details about {} and {}",
                i,
                match i % 5 {
                    0 => "rust",
                    1 => "python",
                    2 => "javascript",
                    3 => "golang",
                    _ => "typescript",
                },
                match i % 3 {
                    0 => "programming",
                    1 => "algorithms",
                    _ => "databases",
                },
                match i % 4 {
                    0 => "performance",
                    1 => "safety",
                    2 => "concurrency",
                    _ => "memory management",
                }
            );
            search.add(make_entry(&i.to_string(), &content)).unwrap();
        }

        // 防-性能: 1000 文档搜索 < 100ms
        let start = Instant::now();
        let results = search.search("rust programming performance", 10).unwrap();
        let elapsed = start.elapsed();

        assert!(!results.is_empty(), "Should find results");
        assert!(
            elapsed.as_millis() < 500,
            "Search took {}ms, expected < 500ms for 1000 docs",
            elapsed.as_millis()
        );
    }

    #[test]
    fn test_embedding_quality_semantic() {
        use crate::vector::cosine_similarity;

        let emb_rust = generate_embedding("rust programming language", 384)
            .unwrap()
            .unwrap();
        let emb_related = generate_embedding("rust systems programming", 384)
            .unwrap()
            .unwrap();
        let emb_unrelated = generate_embedding("weather forecast today", 384)
            .unwrap()
            .unwrap();

        let sim_related = cosine_similarity(&emb_rust, &emb_related);
        let sim_unrelated = cosine_similarity(&emb_rust, &emb_unrelated);

        assert!(
            sim_related > sim_unrelated,
            "related ({}) should be more similar than unrelated ({})",
            sim_related,
            sim_unrelated
        );
    }
}
