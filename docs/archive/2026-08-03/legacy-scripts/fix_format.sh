#!/bin/bash
# 批量修复format!变量直接使用警告

find crates -name "*.rs" -type f -exec sed -i \
  -e 's/format!("Failed to initialize embedding model: {}", e)/format!("Failed to initialize embedding model: {e}")/g' \
  -e 's/format!("Failed to lock model: {}", e)/format!("Failed to lock model: {e}")/g' \
  -e 's/format!("Failed to generate embeddings: {}", e)/format!("Failed to generate embeddings: {e}")/g' \
  -e 's/format!("Vector dimensions mismatch: expected {}, got {}", self.dimensions, vector.len())/format!("Vector dimensions mismatch: expected {}, got {}", self.dimensions, vector.len())/g' \
  -e 's/format!("Query dimensions mismatch: expected {}, got {}", self.dimensions, query.len())/format!("Query dimensions mismatch: expected {}, got {}", self.dimensions, query.len())/g' \
  {} \;

echo "Done fixing format! macros"