use claw_memory::vector::{VectorIndex, generate_embedding};

#[test]
fn test_single_document_index_and_search() {
    // 文本 → 嵌入 → 索引 → 搜索 → 验证结果
    let text = "Rust is a systems programming language";
    let dimensions = 384;

    // 生成嵌入
    let embedding = generate_embedding(text, dimensions)
        .unwrap()
        .expect("embedding generated");
    assert_eq!(embedding.len(), dimensions, "嵌入维度应为 {}", dimensions);

    // 创建索引并添加文档
    let mut index = VectorIndex::new(dimensions);
    index.add("doc1", &embedding).unwrap();

    // 搜索
    let results = index.search(&embedding, 1).unwrap();
    assert_eq!(results.len(), 1, "应返回 1 个结果");
    assert_eq!(results[0].0, "doc1", "应找到 doc1");

    // 验证相似度
    assert!(
        results[0].1 > 0.99,
        "自身相似度应接近 1.0，实际为 {}",
        results[0].1
    );
}

#[test]
fn test_multiple_documents_search() {
    let dimensions = 384;

    // 创建多个文档
    let documents = vec![
        ("doc1", "Rust programming language"),
        ("doc2", "Python is great for data science"),
        ("doc3", "JavaScript runs in the browser"),
        ("doc4", "Go is a compiled language"),
        ("doc5", "Rust systems programming"),
    ];

    // 生成嵌入并索引
    let mut index = VectorIndex::new(dimensions);
    let mut embeddings = Vec::new();

    for (id, text) in &documents {
        let embedding = generate_embedding(text, dimensions)
            .unwrap()
            .expect("embedding generated");
        index.add(id, &embedding).unwrap();
        embeddings.push((id, embedding));
    }

    // 搜索与 Rust 相关的文档
    let query = "Rust programming";
    let query_embedding = generate_embedding(query, dimensions)
        .unwrap()
        .expect("embedding generated");
    let results = index.search(&query_embedding, 3).unwrap();

    // 验证结果
    assert_eq!(results.len(), 3, "应返回 3 个结果");

    // 验证 Rust 相关文档排名靠前
    let top_ids: Vec<&str> = results.iter().map(|(id, _)| id.as_str()).collect();
    assert!(
        top_ids.contains(&"doc1") || top_ids.contains(&"doc5"),
        "Rust 相关文档应在前 3 名中，实际排名: {:?}",
        top_ids
    );
}

#[test]
fn test_similarity_ranking() {
    let dimensions = 384;

    // 创建语义相似和不相似的文档
    let documents = vec![
        ("similar1", "Rust is a systems programming language"),
        ("similar2", "Rust provides memory safety"),
        ("different", "The weather is nice today"),
    ];

    // 生成嵌入并索引
    let mut index = VectorIndex::new(dimensions);
    for (id, text) in &documents {
        let embedding = generate_embedding(text, dimensions)
            .unwrap()
            .expect("embedding generated");
        index.add(id, &embedding).unwrap();
    }

    // 查询 Rust 相关内容
    let query = "Rust programming language safety";
    let query_embedding = generate_embedding(query, dimensions)
        .unwrap()
        .expect("embedding generated");
    let results = index.search(&query_embedding, 3).unwrap();

    // 验证相似文档排名高于不相似文档
    assert_eq!(results.len(), 3, "应返回 3 个结果");

    let similar_score = results
        .iter()
        .find(|(id, _)| id == "similar1" || id == "similar2")
        .map(|(_, score)| *score)
        .unwrap_or(0.0);

    let different_score = results
        .iter()
        .find(|(id, _)| id == "different")
        .map(|(_, score)| *score)
        .unwrap_or(1.0);

    assert!(
        similar_score > different_score,
        "相似文档得分应高于不相似文档，相似: {}, 不相似: {}",
        similar_score,
        different_score
    );
}

#[test]
fn test_empty_index_search() {
    let dimensions = 384;
    let index = VectorIndex::new(dimensions);

    let query = vec![0.0; dimensions];
    let results = index.search(&query, 5).unwrap();

    assert!(results.is_empty(), "空索引应返回空结果");
}

#[test]
fn test_vector_dimension_validation() {
    let dimensions = 384;
    let mut index = VectorIndex::new(dimensions);

    // 正确维度
    let correct_vector = vec![0.1; dimensions];
    assert!(
        index.add("correct", &correct_vector).is_ok(),
        "正确维度应成功"
    );

    // 错误维度
    let wrong_vector = vec![0.1; dimensions + 1];
    assert!(index.add("wrong", &wrong_vector).is_err(), "错误维度应失败");
}

#[test]
fn test_generate_embedding_normalization() {
    let text = "Test normalization";
    let dimensions = 384;

    let embedding = generate_embedding(text, dimensions)
        .unwrap()
        .expect("embedding generated");

    // 验证嵌入已归一化
    let norm: f32 = embedding.iter().map(|x: &f32| x * x).sum::<f32>().sqrt();
    assert!(
        (norm - 1.0).abs() < 0.001,
        "嵌入应已归一化，实际范数: {}",
        norm
    );
}
