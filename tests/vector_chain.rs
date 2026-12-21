use claw_memory::vector::{VectorIndex, generate_embedding};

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
