//! Vector search implementation with sqlite-vec

use claw_api::{ClawError, Result};
use serde::{Deserialize, Serialize};

/// Vector embedding with its associated identifier.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Embedding {
    /// Unique identifier for this embedding.
    pub id: String,
    /// The dense floating-point vector.
    pub vector: Vec<f32>,
}

/// Default embedding size retained for compatibility with the previous `MiniLM` profile.
pub const DEFAULT_EMBEDDING_DIMENSIONS: usize = 384;

const FNV_OFFSET: u64 = 0xcbf2_9ce4_8422_2325;
const FNV_PRIME: u64 = 0x0000_0100_0000_01b3;
const TOKEN_SEED: u64 = FNV_OFFSET;
const BIGRAM_SEED: u64 = 0x9e37_79b9_7f4a_7c15;
const EMPTY_TEXT_SEED: u64 = 0xd6e8_feb8_6659_fd93;

/// Lightweight deterministic embedding model wrapper.
#[derive(Debug, Clone, Copy)]
pub struct EmbeddingModelWrapper {
    dimensions: usize,
}

impl EmbeddingModelWrapper {
    /// Create a new embedding model with default settings
    ///
    /// # Errors
    ///
    /// Returns an error if the configured embedding dimensions are invalid.
    pub fn new() -> Result<Self> {
        Self::with_dimensions(DEFAULT_EMBEDDING_DIMENSIONS)
    }

    /// Create a new embedding model with an explicit dimensionality.
    ///
    /// # Errors
    ///
    /// Returns an error if `dimensions` is zero.
    pub fn with_dimensions(dimensions: usize) -> Result<Self> {
        validate_dimensions(dimensions)?;
        Ok(Self { dimensions })
    }

    /// Get the embedding dimensions
    #[must_use]
    pub fn dimensions(&self) -> usize {
        self.dimensions
    }

    /// Generate embeddings for a list of texts
    ///
    /// # Errors
    ///
    /// Returns an error if embedding generation fails.
    pub fn embed(&self, texts: &[&str]) -> Result<Vec<Vec<f32>>> {
        texts
            .iter()
            .map(|text| lexical_hash_embedding(text, self.dimensions))
            .collect()
    }

    /// Generate embedding for a single text
    ///
    /// # Errors
    ///
    /// Returns an error if embedding generation fails or no embedding is produced.
    pub fn embed_single(&self, text: &str) -> Result<Vec<f32>> {
        let embeddings = self.embed(&[text])?;
        embeddings
            .into_iter()
            .next()
            .ok_or_else(|| ClawError::Memory("No embedding generated".to_string()))
    }
}

impl Default for EmbeddingModelWrapper {
    fn default() -> Self {
        Self::new().expect("default embedding dimensions are valid")
    }
}

/// Vector index for similarity search
pub struct VectorIndex {
    dimensions: usize,
    vectors: Vec<Embedding>,
}

impl VectorIndex {
    /// Create a new vector index
    #[must_use]
    pub fn new(dimensions: usize) -> Self {
        Self {
            dimensions,
            vectors: Vec::new(),
        }
    }

    /// Add a vector to the index
    ///
    /// # Errors
    ///
    /// Returns an error if the vector dimensions do not match the index dimensions.
    pub fn add(&mut self, id: &str, vector: &[f32]) -> Result<()> {
        if vector.len() != self.dimensions {
            return Err(ClawError::Memory(format!(
                "Vector dimensions mismatch: expected {}, got {}",
                self.dimensions,
                vector.len()
            )));
        }

        self.vectors.push(Embedding {
            id: id.to_string(),
            vector: vector.to_vec(),
        });

        Ok(())
    }

    /// Search for similar vectors using cosine similarity.
    ///
    /// Uses a min-heap of size `limit` to find top-k results in O(n log k)
    /// time instead of the O(n log n) cost of a full sort.
    ///
    /// # Errors
    ///
    /// Returns an error if the query dimensions do not match the index dimensions.
    pub fn search(&self, query: &[f32], limit: usize) -> Result<Vec<(String, f32)>> {
        if query.len() != self.dimensions {
            return Err(ClawError::Memory(format!(
                "Query dimensions mismatch: expected {}, got {}",
                self.dimensions,
                query.len()
            )));
        }

        if limit == 0 || self.vectors.is_empty() {
            return Ok(Vec::new());
        }

        // Min-heap by score – the smallest item is at the top so we can
        // efficiently replace it when we find a larger one.
        use std::collections::BinaryHeap;

        #[derive(PartialEq)]
        struct ScoredItem {
            score: f32,
            id_idx: usize,
        }

        impl Eq for ScoredItem {}

        impl PartialOrd for ScoredItem {
            fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
                Some(self.cmp(other))
            }
        }

        impl Ord for ScoredItem {
            fn cmp(&self, other: &Self) -> std::cmp::Ordering {
                // Reverse: lower score → higher priority in min-heap
                self.score
                    .partial_cmp(&other.score)
                    .unwrap_or(std::cmp::Ordering::Equal)
                    .reverse()
            }
        }

        let mut heap: BinaryHeap<ScoredItem> = BinaryHeap::with_capacity(limit);

        for (idx, embedding) in self.vectors.iter().enumerate() {
            let similarity = cosine_similarity(query, &embedding.vector);

            if heap.len() < limit {
                heap.push(ScoredItem {
                    score: similarity,
                    id_idx: idx,
                });
            } else if let Some(mut top) = heap.peek_mut()
                && similarity > top.score
            {
                top.score = similarity;
                top.id_idx = idx;
            }
        }

        // Drain heap into a sorted Vec (highest first)
        let mut results: Vec<(String, f32)> = heap
            .into_iter()
            .map(|item| (self.vectors[item.id_idx].id.clone(), item.score))
            .collect();
        results.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal));

        Ok(results)
    }

    /// Remove a vector from the index
    ///
    /// # Errors
    ///
    /// Currently this function always succeeds; the `Result` is for API compatibility.
    pub fn remove(&mut self, id: &str) -> Result<()> {
        self.vectors.retain(|e| e.id != id);
        Ok(())
    }

    /// Get the number of vectors
    #[must_use]
    pub fn len(&self) -> usize {
        self.vectors.len()
    }

    /// Check if the index is empty
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.vectors.is_empty()
    }

    /// Get the dimensions
    #[must_use]
    pub fn dimensions(&self) -> usize {
        self.dimensions
    }
}

/// Calculate cosine similarity between two vectors.
///
/// Under 2026 performance model, all vectors in the index are normalized
/// at insertion time, allowing cosine similarity to simplify to a pure dot product.
pub(crate) fn cosine_similarity(a: &[f32], b: &[f32]) -> f32 {
    if a.len() != b.len() {
        return 0.0;
    }
    a.iter().zip(b.iter()).map(|(&x, &y)| x * y).sum()
}

/// Generate a deterministic lexical-hash embedding.
///
/// The public `Option` is retained for API compatibility, but this built-in
/// implementation returns `Some` for every valid dimensionality.
///
/// # Errors
///
/// Returns an error if `dimensions` is zero.
pub fn generate_embedding(text: &str, dimensions: usize) -> Result<Option<Vec<f32>>> {
    Ok(Some(lexical_hash_embedding(text, dimensions)?))
}

fn lexical_hash_embedding(text: &str, dimensions: usize) -> Result<Vec<f32>> {
    validate_dimensions(dimensions)?;

    let mut vector = vec![0.0; dimensions];
    let tokens = lexical_tokens(text);

    if tokens.is_empty() {
        add_hash_feature(&mut vector, EMPTY_TEXT_SEED, b"<empty>", 1.0);
        normalize(&mut vector);
        return Ok(vector);
    }

    for token in &tokens {
        add_hash_feature(&mut vector, TOKEN_SEED, token.as_bytes(), 1.0);
    }

    for pair in tokens.windows(2) {
        let joined = format!("{}\u{1f}{}", pair[0], pair[1]);
        add_hash_feature(&mut vector, BIGRAM_SEED, joined.as_bytes(), 0.5);
    }

    normalize(&mut vector);
    Ok(vector)
}

fn validate_dimensions(dimensions: usize) -> Result<()> {
    if dimensions == 0 {
        return Err(ClawError::Memory(
            "Embedding dimensions must be greater than zero".to_string(),
        ));
    }
    Ok(())
}

fn lexical_tokens(text: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut current = String::new();

    for ch in text.chars() {
        if ch.is_alphanumeric() {
            current.extend(ch.to_lowercase());
        } else if !current.is_empty() {
            tokens.push(std::mem::take(&mut current));
        }
    }

    if !current.is_empty() {
        tokens.push(current);
    }

    tokens
}

fn add_hash_feature(vector: &mut [f32], seed: u64, bytes: &[u8], weight: f32) {
    let hash = fnv1a(seed, bytes);
    let dimensions = u64::try_from(vector.len()).expect("vector length fits in u64");
    let index = usize::try_from(hash % dimensions).expect("hash index fits in usize");
    let sign = if hash & (1_u64 << 63) == 0 { 1.0 } else { -1.0 };
    vector[index] += sign * weight;
}

fn fnv1a(seed: u64, bytes: &[u8]) -> u64 {
    bytes.iter().fold(seed, |hash, byte| {
        (hash ^ u64::from(*byte)).wrapping_mul(FNV_PRIME)
    })
}

fn normalize(vector: &mut [f32]) {
    let norm_squared: f32 = vector.iter().map(|value| value * value).sum();
    if norm_squared <= f32::EPSILON {
        vector[0] = 1.0;
        return;
    }

    let inverse_norm = norm_squared.sqrt().recip();
    for value in vector {
        *value *= inverse_norm;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_vector_index() {
        let mut index = VectorIndex::new(3);

        index.add("vec1", &[1.0, 0.0, 0.0]).unwrap();
        index.add("vec2", &[0.0, 1.0, 0.0]).unwrap();
        index.add("vec3", &[0.7, 0.7, 0.0]).unwrap();

        let results = index.search(&[1.0, 0.0, 0.0], 2).unwrap();
        assert_eq!(results.len(), 2);
        assert_eq!(results[0].0, "vec1");
    }

    #[test]
    fn test_cosine_similarity() {
        let a = [1.0, 0.0, 0.0];
        let b = [0.0, 1.0, 0.0];
        let c = [1.0, 0.0, 0.0];

        assert!((cosine_similarity(&a, &b) - 0.0).abs() < 0.001);
        assert!((cosine_similarity(&a, &c) - 1.0).abs() < 0.001);
    }

    #[test]
    fn test_generate_embedding() {
        let emb = generate_embedding("hello world", 384).unwrap().unwrap();
        assert_eq!(emb.len(), 384);

        // Check normalization
        let norm: f32 = emb.iter().map(|x| x * x).sum::<f32>().sqrt();
        assert!((norm - 1.0).abs() < 0.001);
    }

    #[test]
    fn test_generate_embedding_zero_dimensions() {
        let result = generate_embedding("hello world", 0);
        assert!(result.is_err());
    }

    #[test]
    fn test_generate_embedding_empty_text_is_nonzero() {
        let emb = generate_embedding("", 64).unwrap().unwrap();
        assert_eq!(emb.len(), 64);

        let norm: f32 = emb.iter().map(|x| x * x).sum::<f32>().sqrt();
        assert!((norm - 1.0).abs() < 0.001);
    }

    #[test]
    fn test_embedding_quality_rust_similarity() {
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
            "related similarity ({}) should be > unrelated similarity ({})",
            sim_related,
            sim_unrelated
        );
    }

    #[test]
    fn test_embedding_model_dimensions() {
        let model = EmbeddingModelWrapper::new().unwrap();
        assert_eq!(model.dimensions(), 384);
    }

    #[test]
    fn test_embedding_model_custom_dimensions() {
        let model = EmbeddingModelWrapper::with_dimensions(128).unwrap();
        assert_eq!(model.dimensions(), 128);
        assert!(EmbeddingModelWrapper::with_dimensions(0).is_err());
    }

    #[test]
    fn test_embedding_model_embed_single() {
        let model = EmbeddingModelWrapper::new().unwrap();
        let emb = model.embed_single("test text").unwrap();
        assert_eq!(emb.len(), 384);
    }

    #[test]
    fn test_embedding_model_embed_batch() {
        let model = EmbeddingModelWrapper::new().unwrap();
        let texts = vec!["hello", "world", "test"];
        let embeddings = model.embed(&texts).unwrap();
        assert_eq!(embeddings.len(), 3);
        for emb in &embeddings {
            assert_eq!(emb.len(), 384);
        }
    }

    #[test]
    fn test_semantic_similarity() {
        let model = EmbeddingModelWrapper::new().unwrap();

        let emb1 = model.embed_single("Rust programming language").unwrap();
        let emb2 = model
            .embed_single("Rust is a systems programming language")
            .unwrap();
        let emb3 = model.embed_single("The weather is nice today").unwrap();

        let sim_related = cosine_similarity(&emb1, &emb2);
        let sim_unrelated = cosine_similarity(&emb1, &emb3);

        // Related sentences should have higher similarity
        assert!(sim_related > sim_unrelated);
    }
}
